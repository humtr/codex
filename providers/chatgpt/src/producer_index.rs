//! Exact read-only lookup in the configured upstream thread index. SQLite owns
//! WAL consistency; this adapter never scans a corpus or maintains an index.
use crate::error::{ProviderError, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn unavailable() -> ProviderError {
    ProviderError::unavailable(
        "producer_index_unavailable",
        "the configured upstream index cannot provide an exact read-only thread binding",
    )
}

fn owned_file(path: &Path) -> Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path).map_err(|_| unavailable())?;
    if !meta.is_file()
        || meta.file_type().is_symlink()
        || meta.uid() != unsafe { libc::geteuid() }
        || fs::canonicalize(path).map_err(|_| unavailable())? != path
    {
        return Err(unavailable());
    }
    Ok((meta.dev(), meta.ino()))
}

fn readonly_uri(path: &Path) -> String {
    let mut uri = String::from("file:");
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/._-".contains(byte) {
            uri.push(*byte as char);
        } else {
            use std::fmt::Write;
            write!(uri, "%{byte:02X}").expect("writing to String");
        }
    }
    // The bundled Unix VFS opens -shm with O_RDONLY for readonly_shm=1.
    // mode=ro alone may create or write shared memory even on a read connection.
    // immutable/nolock are deliberately absent: upstream may still be writing.
    uri.push_str("?mode=ro&readonly_shm=1&cache=private");
    uri
}

pub fn lookup_thread(
    index: &Path,
    sqlite_home: &Path,
    thread: &str,
    provider: &str,
) -> Result<PathBuf> {
    if !index.is_absolute()
        || index.parent() != Some(sqlite_home)
        || fs::canonicalize(sqlite_home).map_err(|_| unavailable())? != sqlite_home
    {
        return Err(unavailable());
    }
    let home = fs::symlink_metadata(sqlite_home).map_err(|_| unavailable())?;
    if !home.is_dir() || home.uid() != unsafe { libc::geteuid() } {
        return Err(unavailable());
    }
    let identity = owned_file(index)?;
    // Check existing sidecars without manufacturing any. Their absence remains
    // SQLite's read-only decision; a live WAL lacking readable shm fails closed.
    let sidecars: Vec<_> = ["-wal", "-shm", "-journal"]
        .into_iter()
        .map(|suffix| {
            let mut path = index.as_os_str().to_os_string();
            path.push(suffix);
            let path = PathBuf::from(path);
            let identity = match fs::symlink_metadata(&path) {
                Ok(_) => Some(owned_file(&path)?),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => return Err(unavailable()),
            };
            Ok((path, identity))
        })
        .collect::<Result<_>>()?;
    let db = Connection::open_with_flags(
        readonly_uri(index),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| unavailable())?;
    db.busy_timeout(Duration::from_millis(250))
        .map_err(|_| unavailable())?;
    db.execute_batch(
        "PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; BEGIN;",
    )
    .map_err(|_| unavailable())?;
    let result = (|| -> rusqlite::Result<Option<(String, String, String)>> {
        // The stock owner schema has a real threads table with one text primary
        // key. Reject a view, virtual table, ambiguous index or changed contract.
        let table: Option<String> = db
            .query_row(
                "SELECT type FROM pragma_table_list WHERE schema='main' AND name='threads'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if table.as_deref() != Some("table") {
            return Ok(None);
        }
        let mut columns = db.prepare("SELECT name,type,\"notnull\",pk,hidden FROM pragma_table_xinfo('threads')")?;
        let columns = columns
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?, row.get::<_, i64>(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (name, primary) in [("id", true), ("rollout_path", false), ("model_provider", false)] {
            if !columns.iter().any(|(n, ty, not_null, pk, hidden)| {
                n == name && ty.eq_ignore_ascii_case("TEXT") && *hidden == 0
                    && if primary { *pk == 1 } else { *not_null == 1 && *pk == 0 }
            }) {
                return Ok(None);
            }
        }
        if columns.iter().filter(|(_, _, _, pk, _)| *pk > 0).count() != 1 {
            return Ok(None);
        }
        db.query_row(
            "SELECT id,rollout_path,model_provider FROM main.threads WHERE id=?1 AND length(rollout_path) BETWEEN 1 AND 4096 AND length(model_provider) BETWEEN 1 AND 256",
            [thread],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()
    })()
    .map_err(|_| unavailable())?;
    db.execute_batch("ROLLBACK;").map_err(|_| unavailable())?;
    db.close().map_err(|_| unavailable())?;
    if owned_file(index)? != identity {
        return Err(unavailable());
    }
    for (path, original) in sidecars {
        match (original, fs::symlink_metadata(&path)) {
            (Some(expected), Ok(_)) if owned_file(&path)? == expected => {}
            (None, Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            // A concurrent owner sidecar replacement or WAL transition invalidates
            // this lookup. A later request may observe it; this one cannot effect.
            _ => return Err(unavailable()),
        }
    }
    let (actual_thread, path, actual_provider) = result.ok_or_else(unavailable)?;
    if actual_thread != thread {
        return Err(unavailable());
    }
    if actual_provider != provider {
        return Err(ProviderError::bad_request(
            "producer_provenance_conflict",
            "the upstream thread belongs to another model provider",
        ));
    }
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(unavailable());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, Command, Stdio};

    struct Writer(Child);
    impl Drop for Writer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn root() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "provider-index-{}",
            crate::config::random_hex(8).unwrap()
        ));
        fs::create_dir(&root).unwrap();
        root.canonicalize().unwrap()
    }

    fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>, u64, u32)> {
        let mut entries: Vec<_> = fs::read_dir(root)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let stat = fs::symlink_metadata(&path).unwrap();
                (
                    path.clone(),
                    fs::read(path).unwrap(),
                    stat.ino(),
                    stat.mode(),
                )
            })
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries
    }

    #[test]
    fn live_wal_reads_committed_owner_updates_without_persistent_writes() {
        let root = root();
        let index = root.join("state ?#%.sqlite");
        let script = r#"
import sqlite3,sys
db=sqlite3.connect(sys.argv[1])
db.execute('PRAGMA journal_mode=WAL')
db.execute('PRAGMA wal_autocheckpoint=0')
db.execute('CREATE TABLE threads(id TEXT PRIMARY KEY,rollout_path TEXT NOT NULL,model_provider TEXT NOT NULL)')
db.execute("INSERT INTO threads VALUES('exact','/sessions/first.jsonl','chatgpt')")
db.execute("INSERT INTO threads VALUES('unrelated','/sessions/unrelated.jsonl','other')")
db.commit()
print('ready',flush=True)
for command in sys.stdin:
 if command.strip() == 'update':
  db.execute("UPDATE threads SET rollout_path='/sessions/second.jsonl' WHERE id='exact'")
  db.commit()
  print('updated',flush=True)
 else: break
"#;
        let mut writer = Writer(
            Command::new("python3")
                .args(["-u", "-c", script])
                .arg(&index)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut stdout = BufReader::new(writer.0.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ready");
        let before = snapshot(&root);
        assert_eq!(
            lookup_thread(&index, &root, "exact", "chatgpt").unwrap(),
            Path::new("/sessions/first.jsonl")
        );
        assert_eq!(snapshot(&root), before);
        assert!(lookup_thread(&index, &root, "exact' OR 1=1 --", "chatgpt").is_err());
        assert_eq!(
            lookup_thread(&index, &root, "unrelated", "chatgpt")
                .unwrap_err()
                .code,
            "producer_provenance_conflict"
        );
        assert_eq!(snapshot(&root), before);
        writeln!(writer.0.stdin.as_mut().unwrap(), "update").unwrap();
        line.clear();
        stdout.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "updated");
        let updated = snapshot(&root);
        assert_eq!(
            lookup_thread(&index, &root, "exact", "chatgpt").unwrap(),
            Path::new("/sessions/second.jsonl")
        );
        assert_eq!(snapshot(&root), updated);
        drop(writer);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_unsafe_or_unknown_indexes_fail_without_creating_files() {
        let root = root();
        let index = root.join("state.sqlite");
        assert!(lookup_thread(&index, &root, "exact", "chatgpt").is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        let db = Connection::open(&index).unwrap();
        db.execute_batch("CREATE TABLE threads(id TEXT,rollout_path TEXT,model_provider TEXT);")
            .unwrap();
        drop(db);
        let before = snapshot(&root);
        assert!(lookup_thread(&index, &root, "exact", "chatgpt").is_err());
        assert_eq!(snapshot(&root), before);
        let link = root.join("alias.sqlite");
        std::os::unix::fs::symlink(&index, &link).unwrap();
        assert!(lookup_thread(&link, &root, "exact", "chatgpt").is_err());
        fs::remove_file(&link).unwrap();
        fs::remove_file(&index).unwrap();
        fs::write(&index, b"not an sqlite database").unwrap();
        let before = snapshot(&root);
        assert!(lookup_thread(&index, &root, "exact", "chatgpt").is_err());
        assert_eq!(snapshot(&root), before);
        fs::remove_dir_all(root).unwrap();
    }
}
