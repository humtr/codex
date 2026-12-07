//! Opt-in external profile shared-home preparation (`CODEX_SHARED_HOME`).
//! Minimal Wrapper owns no profile registry or CRUD; callers set `CODEX_HOME`
//! for per-account auth/daemon state and `CODEX_SHARED_HOME` to share
//! conversations, SQLite state, and configuration without touching `auth.json`.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};

use crate::fs_util;
use crate::json::{JsonParser, JsonValue};

const SHARED_DIRS: &[&str] = &[
    "sessions",
    "archived_sessions",
    "thread-writer-locks",
    "rollout-migrations",
    "memories",
    "memories_v2",
    "tui-thread-reference-capabilities",
    "skills",
    "plugins",
    "rules",
];

const SHARED_APPEND_LOGS: &[&str] = &["session_index.jsonl", "history.jsonl"];
const SHARED_OPTIONAL_FILES: &[&str] = &["installation_id", "config.toml"];
const OPTIONAL_FILE_MAX_BYTES: u64 = 4 * 1024 * 1024;
const MERGE_MAX_BYTES: u64 = 64 * 1024 * 1024;
const INDEX: &str = "session_index.jsonl";
const INDEX_LOCK: &str = "session_index.jsonl.lock";

fn index_maintenance_required() -> io::Error {
    err_invalid("session index lock layout requires controlled maintenance: exclude all old writers and waiters, then establish the canonical official lock and index aliases")
}

fn index_conflict() -> io::Error {
    err_invalid(
        "detached session index is ambiguous; preserve both copies for supervised reconciliation",
    )
}

// Published homes must already have a compatible layout. Only the fresh
// creator may provision aliases, before atomic publication of a new home.
fn index_file_meta(meta: &fs::Metadata) -> io::Result<()> {
    if !meta.is_file()
        || meta.uid() != fs_util::current_uid()?
        || meta.nlink() != 1
        || meta.mode() & 0o022 != 0
    {
        return Err(index_maintenance_required());
    }
    Ok(())
}

fn same_inode(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn verify_canonical_lock(canonical: &Path, lock: &File) -> io::Result<()> {
    let named = fs::symlink_metadata(canonical)?;
    let held = lock.metadata()?;
    index_file_meta(&named)?;
    index_file_meta(&held)?;
    if !same_inode(&named, &held) {
        return Err(index_maintenance_required());
    }
    Ok(())
}

fn verify_index_lock(profile: &Path, canonical: &Path, lock: &File) -> io::Result<()> {
    verify_canonical_lock(canonical, lock)?;
    let alias = fs::symlink_metadata(profile)?;
    if !alias.file_type().is_symlink()
        || alias.uid() != lock.metadata()?.uid()
        || fs::read_link(profile)? != canonical
        || !same_inode(&fs::metadata(profile)?, &lock.metadata()?)
    {
        return Err(index_maintenance_required());
    }
    Ok(())
}

fn open_canonical_index_lock(canonical: &Path, create: bool) -> io::Result<File> {
    let open = || {
        let named = fs::symlink_metadata(canonical)?;
        index_file_meta(&named)?;
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(fs_util::O_NOFOLLOW | 0o4000)
            .open(canonical)
    };
    let lock = if create {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(fs_util::O_NOFOLLOW | 0o4000)
            .open(canonical)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => open()?,
            Err(e) => return Err(e),
        }
    } else {
        open()?
    };
    verify_canonical_lock(canonical, &lock)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for official session index lock",
                ))
            }
            Err(std::fs::TryLockError::Error(err)) => return Err(err),
        }
    }
    verify_canonical_lock(canonical, &lock)?;
    Ok(lock)
}

fn acquire_index_lock(profile: &Path, canonical: &Path) -> io::Result<File> {
    // A published incompatible home must not acquire or create another lock.
    if fs::read_link(profile).ok().as_deref() != Some(canonical) {
        return Err(index_maintenance_required());
    }
    let lock = open_canonical_index_lock(canonical, false)?;
    verify_index_lock(profile, canonical, &lock)?;
    Ok(lock)
}

// Historical positive UTC leap transitions (NTP seconds, IANA tzdb
// leap-seconds.list updated 2026-07-06; SHA256
// db5a895f16853b03bfc865e8d68f9fc8710ef1740e3400c701cd46a5bbbc3433).
// The initial 1972 offset is not an insertion. Unknown future :60 values
// are unverified, not normalized to an ordinary civil second.
const LEAP_TRANSITIONS: &[i64] = &[
    2287785600, 2303683200, 2335219200, 2366755200, 2398291200, 2429913600, 2461449600, 2492985600,
    2524521600, 2571782400, 2603318400, 2634854400, 2698012800, 2776982400, 2840140800, 2871676800,
    2918937600, 2950473600, 2982009600, 3029443200, 3076704000, 3124137600, 3345062400, 3439756800,
    3550089600, 3644697600, 3692217600,
];
type IndexTimestamp = (i64, u8, String);

fn index_timestamp(raw: &str) -> Option<IndexTimestamp> {
    let b = raw.as_bytes();
    let number = |start: usize, end: usize| -> Option<i64> {
        let digits = b.get(start..end)?;
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(digits).ok()?.parse().ok()
    };
    if b.get(4) != Some(&b'-')
        || b.get(7) != Some(&b'-')
        || !matches!(b.get(10), Some(b'T' | b't'))
        || b.get(13) != Some(&b':')
        || b.get(16) != Some(&b':')
    {
        return None;
    }
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let lengths = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1..=12).contains(&month)
        || !(1..=lengths[month as usize - 1]).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let y = year - 1;
    let days = 365 * y + y.div_euclid(4) - y.div_euclid(100)
        + y.div_euclid(400)
        + lengths[..month as usize - 1].iter().sum::<i64>()
        + day
        - 1;
    let mut at = 19;
    let fraction = if b.get(at) == Some(&b'.') {
        at += 1;
        let start = at;
        while b.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        if at == start {
            return None;
        }
        raw.get(start..at)?.trim_end_matches('0').to_owned()
    } else {
        String::new()
    };
    let offset = match b.get(at) {
        Some(b'Z' | b'z') if b.len() == at + 1 => 0,
        Some(sign @ (b'+' | b'-')) if b.len() == at + 6 && b.get(at + 3) == Some(&b':') => {
            let (h, m) = (number(at + 1, at + 3)?, number(at + 4, at + 6)?);
            if h > 23 || m > 59 {
                return None;
            }
            (h * 3600 + m * 60) * if *sign == b'+' { 1 } else { -1 }
        }
        _ => return None,
    };
    // Four-digit year and validated offset bound all integer arithmetic.
    let nominal = days * 86400 + hour * 3600 + minute * 60 + second.min(59) - offset;
    let leap_phase = u8::from(second == 60);
    if leap_phase == 1
        && LEAP_TRANSITIONS
            .binary_search(&(nominal - 59_926_608_000 + 1))
            .is_err()
    {
        return None;
    }
    Some((nominal, leap_phase, fraction))
}

fn index_record(line: &str) -> io::Result<(String, IndexTimestamp)> {
    let JsonValue::Object(fields) = JsonParser::new(line.as_bytes()).parse_document()? else {
        return Err(index_conflict());
    };
    let mut strings = BTreeMap::new();
    let mut keys = HashSet::new();
    for (key, value) in fields {
        if !keys.insert(key.clone()) {
            return Err(index_conflict());
        }
        if matches!(key.as_str(), "id" | "thread_name" | "updated_at") {
            let JsonValue::String(value) = value else {
                return Err(index_conflict());
            };
            strings.insert(key, value);
        }
    }
    let id = strings.remove("id").ok_or_else(index_conflict)?;
    if id.len() != 36
        || !id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
        || !strings.contains_key("thread_name")
    {
        return Err(index_conflict());
    }
    let stamp = strings
        .get("updated_at")
        .and_then(|s| index_timestamp(s))
        .ok_or_else(index_conflict)?;
    Ok((id.to_ascii_lowercase(), stamp))
}

fn index_edge(edges: &mut [Vec<usize>], incoming: &mut [usize], from: usize, to: usize) {
    if from != to {
        edges[from].push(to);
        incoming[to] += 1;
    }
}

// Deduplicate exact rows, but preserve both inputs' physical subsequences.
// For each ID add increasing distinct timestamp order as the explicit merge
// policy. Conflicting constraints have no valid linearization; keep both.
fn merge_session_index(shared: &str, detached: &str) -> io::Result<String> {
    let mut rows = Vec::new();
    let mut row_ids = HashMap::new();
    let mut by_id: BTreeMap<String, Vec<(IndexTimestamp, usize)>> = BTreeMap::new();
    let mut orders = Vec::new();
    let mut id_sets = Vec::new();
    let mut bytes = 0u64;
    for input in [shared, detached] {
        if !input.is_empty() && !input.ends_with('\n') {
            return Err(index_conflict());
        }
        let mut order = Vec::new();
        let mut ids = HashSet::new();
        for line in input.split_terminator('\n') {
            let (id, stamp) = index_record(line)?;
            ids.insert(id.clone());
            let row = if let Some(&row) = row_ids.get(line) {
                row
            } else {
                bytes += line.len() as u64 + 1;
                if bytes > MERGE_MAX_BYTES {
                    return Err(index_conflict());
                }
                let row = rows.len();
                rows.push(line);
                row_ids.insert(line, row);
                by_id.entry(id).or_default().push((stamp, row));
                row
            };
            order.push(row);
        }
        orders.push(order);
        id_sets.push(ids);
    }
    // No native deletion lineage is available for one-sided IDs. A new
    // insertion and a deletion have indistinguishable detached snapshots.
    if id_sets[0] != id_sets[1] {
        return Err(index_conflict());
    }
    let mut edges = vec![Vec::new(); rows.len()];
    let mut incoming = vec![0usize; rows.len()];
    for order in &orders {
        for pair in order.windows(2) {
            index_edge(&mut edges, &mut incoming, pair[0], pair[1]);
        }
    }
    for group in by_id.values_mut() {
        group.sort_unstable();
        for pair in group.windows(2) {
            if pair[0].0 == pair[1].0 {
                return Err(index_conflict());
            }
            index_edge(&mut edges, &mut incoming, pair[0].1, pair[1].1);
        }
    }
    let mut ready: BTreeSet<usize> = incoming
        .iter()
        .enumerate()
        .filter_map(|(i, &n)| (n == 0).then_some(i))
        .collect();
    let mut output = String::with_capacity(bytes as usize);
    let mut emitted = 0;
    while let Some(row) = ready.pop_first() {
        output.push_str(rows[row]);
        output.push('\n');
        emitted += 1;
        for &next in &edges[row] {
            incoming[next] -= 1;
            if incoming[next] == 0 {
                ready.insert(next);
            }
        }
    }
    if emitted != rows.len() {
        return Err(index_conflict());
    }
    Ok(output)
}

struct IndexSnapshot {
    meta: fs::Metadata,
    text: String,
}

fn same_index_snapshot(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    same_inode(a, b)
        && a.len() == b.len()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
        && a.mode() == b.mode()
        && a.uid() == b.uid()
        && a.nlink() == b.nlink()
}

impl IndexSnapshot {
    fn read(path: &Path) -> io::Result<Self> {
        let named = fs::symlink_metadata(path)?;
        index_file_meta(&named)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(fs_util::O_NOFOLLOW | 0o4000)
            .open(path)?;
        let meta = file.metadata()?;
        index_file_meta(&meta)?;
        if !same_index_snapshot(&named, &meta) || meta.len() > MERGE_MAX_BYTES {
            return Err(index_conflict());
        }
        let mut bytes = Vec::new();
        (&file).take(MERGE_MAX_BYTES + 1).read_to_end(&mut bytes)?;
        let after = fs::symlink_metadata(path)?;
        if bytes.len() as u64 > MERGE_MAX_BYTES
            || !same_index_snapshot(&meta, &after)
            || !same_index_snapshot(&meta, &file.metadata()?)
        {
            return Err(index_conflict());
        }
        let text = String::from_utf8(bytes).map_err(|_| index_conflict())?;
        Ok(Self { meta, text })
    }
    fn verify(&self, path: &Path) -> io::Result<()> {
        let actual = Self::read(path)?;
        if !same_index_snapshot(&self.meta, &actual.meta) || self.text != actual.text {
            return Err(index_conflict());
        }
        Ok(())
    }
}

fn publish_index(
    path: &Path,
    output: &str,
    before: &IndexSnapshot,
    validate: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    // Exclusive creation; never remove an unrelated preexisting staging file.
    let parent = path.parent().ok_or_else(index_conflict)?;
    let tmp = parent.join(format!(
        ".session-index.{}.{}.tmp",
        std::process::id(),
        fs_util::LOCAL_STAGING_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(fs_util::O_NOFOLLOW)
        .open(&tmp)?;
    let result = (|| {
        file.write_all(output.as_bytes())?;
        file.set_permissions(fs::Permissions::from_mode(before.meta.mode() & 0o777))?;
        file.sync_all()?;
        validate()?;
        before.verify(path)?;
        fs::rename(&tmp, path)?;
        fs_util::sync_directory(parent)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn reconcile_session_index(profile: &Path, shared: &Path) -> io::Result<()> {
    let canonical_lock = shared.join(INDEX_LOCK);
    let profile_lock = profile.join(INDEX_LOCK);
    let lock = acquire_index_lock(&profile_lock, &canonical_lock)?;
    let canonical = shared.join(INDEX);
    let detached = profile.join(INDEX);
    let meta = fs::symlink_metadata(&detached).map_err(|_| index_maintenance_required())?;
    if meta.file_type().is_symlink() {
        if meta.uid() != fs_util::current_uid()? || fs::read_link(&detached)? != canonical {
            return Err(index_maintenance_required());
        }
        // An empty fresh index may not yet have been created by native append.
        // Never parse or rewrite a correctly linked ordinary index on launch.
        return match fs::symlink_metadata(&canonical) {
            Ok(meta) => index_file_meta(&meta),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        };
    }
    index_file_meta(&meta)?;
    let before = IndexSnapshot::read(&canonical).map_err(|_| index_conflict())?;
    let original = IndexSnapshot::read(&detached)?;
    let output = merge_session_index(&before.text, &original.text)?;
    if output != before.text {
        publish_index(&canonical, &output, &before, || {
            verify_index_lock(&profile_lock, &canonical_lock, &lock)?;
            original.verify(&detached)
        })?;
    } else {
        before.verify(&canonical)?;
        // Also finish durability after a previous replace/dir-sync interruption.
        File::open(&canonical)?.sync_all()?;
        fs_util::sync_directory(shared)?;
    }
    verify_index_lock(&profile_lock, &canonical_lock, &lock)?;
    if IndexSnapshot::read(&canonical)?.text != output {
        return Err(index_conflict());
    }
    original.verify(&detached)?;
    // The canonical image is durable and both inputs were revalidated under
    // the official lock. A crash before relink leaves the detached copy intact.
    ensure_symlink_target(&detached, &canonical)?;
    if fs::read_link(&detached)? != canonical || IndexSnapshot::read(&canonical)?.text != output {
        return Err(index_conflict());
    }
    verify_index_lock(&profile_lock, &canonical_lock, &lock)?;
    Ok(())
}

fn extra_files(raw: &OsStr) -> io::Result<Vec<&str>> {
    let invalid_name =
        || err_invalid("CODEX_SHARED_EXTRA_FILES contains an invalid or reserved filename");
    let raw = raw.to_str().ok_or_else(invalid_name)?;
    let mut files = Vec::new();
    for name in raw.split(':').filter(|item| !item.is_empty()) {
        if name.len() > 128
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && byte != b'/')
            || matches!(
                name,
                "." | ".."
                    | "auth.json"
                    | "auth.json.lock"
                    | "auth.lock"
                    | "version.json"
                    | "models_cache.json"
                    | "app-server-control"
                    | "app-server-daemon"
            )
            || SHARED_DIRS.contains(&name)
            || SHARED_APPEND_LOGS.contains(&name)
            || SHARED_OPTIONAL_FILES.contains(&name)
            || name.starts_with("state_")
            || [".sqlite", ".sqlite-wal", ".sqlite-shm", ".lock"]
                .iter()
                .any(|suffix| name.ends_with(suffix))
        {
            return Err(invalid_name());
        }
        if !files.contains(&name) {
            if files.len() == 16 {
                return Err(err_invalid(
                    "CODEX_SHARED_EXTRA_FILES exceeds 16 unique filenames",
                ));
            }
            files.push(name);
        }
    }
    Ok(files)
}

fn err_invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

fn validate_real_dir_path(path: &Path) -> io::Result<()> {
    if !fs_util::wrapper_safe_absolute_path(path) {
        return Err(err_invalid(format!(
            "CODEX_SHARED_HOME/CODEX_HOME path must be safe and absolute: {}",
            path.display()
        )));
    }
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(meta) if fs_util::is_real_directory(&meta) => {}
            Ok(_) => {
                return Err(err_invalid(format!(
                    "directory path contains non-directory or symlink component: {}",
                    ancestor.display()
                )));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn validate_owned_real_dir(path: &Path) -> io::Result<()> {
    validate_real_dir_path(path)?;
    let expected_uid = fs_util::current_uid()?;
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            // Create parent chain privately when needed without altering existing dirs.
            let mut cursor = PathBuf::from("/");
            for component in path.components().skip(1) {
                cursor.push(component);
                match fs::symlink_metadata(&cursor) {
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        match DirBuilder::new().mode(0o700).create(&cursor) {
                            Ok(()) => {
                                if let Some(p) = cursor.parent() {
                                    let _ = fs_util::sync_directory(p);
                                }
                            }
                            Err(e2) if e2.kind() == io::ErrorKind::AlreadyExists => {}
                            Err(e2) => return Err(e2),
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Err(err) => return Err(err),
    }
    let meta = fs::symlink_metadata(path)?;
    if !fs_util::is_owned_directory(&meta, expected_uid) || meta.permissions().mode() & 0o022 != 0 {
        return Err(err_invalid(format!(
            "directory must be an owned, non-group/world-writable real directory: {}",
            path.display()
        )));
    }
    Ok(())
}

fn ensure_symlink_target(link_path: &Path, expected_target: &Path) -> io::Result<()> {
    let parent = link_path
        .parent()
        .ok_or_else(|| err_invalid("symlink path has no parent"))?;
    let tmp_name = format!(
        ".{}.link.{}.tmp",
        link_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("shared"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);
    let _ = fs::remove_file(&tmp_path);
    std::os::unix::fs::symlink(expected_target, &tmp_path)?;
    if let Err(err) = fs::rename(&tmp_path, link_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    fs_util::sync_directory(parent)?;
    Ok(())
}

fn check_shared_dir_entry(codex_home: &Path, shared_home: &Path, name: &str) -> io::Result<()> {
    let shared_target = shared_home.join(name);
    validate_owned_real_dir(&shared_target)?;
    let link_path = codex_home.join(name);
    match fs::symlink_metadata(&link_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = fs::read_link(&link_path)?;
            if target == shared_target {
                Ok(())
            } else {
                Err(err_invalid(format!(
                    "shared directory symlink '{}' points to '{}' instead of '{}'",
                    link_path.display(),
                    target.display(),
                    shared_target.display()
                )))
            }
        }
        Ok(meta) if meta.is_dir() => {
            if fs::read_dir(&link_path)?.next().is_none() {
                fs::remove_dir(&link_path)?;
                std::os::unix::fs::symlink(&shared_target, &link_path)?;
                fs_util::sync_directory(codex_home)?;
                Ok(())
            } else {
                Err(err_invalid(format!(
                    "profile directory '{}' is non-empty while CODEX_SHARED_HOME is set; migrate it before sharing",
                    link_path.display()
                )))
            }
        }
        Ok(_) => Err(err_invalid(format!(
            "profile entry '{}' must be a symlink to '{}'",
            link_path.display(),
            shared_target.display()
        ))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            std::os::unix::fs::symlink(&shared_target, &link_path)?;
            fs_util::sync_directory(codex_home)?;
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn read_capped_text(path: &Path) -> io::Result<String> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if meta.len() > MERGE_MAX_BYTES {
        return Err(err_invalid(format!(
            "shared log '{}' exceeds 64 MiB merge bound",
            path.display()
        )));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MERGE_MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MERGE_MAX_BYTES {
        return Err(err_invalid(format!(
            "shared log '{}' exceeds 64 MiB merge bound",
            path.display()
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| err_invalid(format!("shared log '{}' is not UTF-8", path.display())))
}

fn reconcile_history_log(codex_home: &Path, shared_home: &Path) -> io::Result<()> {
    let name = "history.jsonl";
    let shared_file = shared_home.join(name);
    let expected_uid = fs_util::current_uid()?;
    match fs::symlink_metadata(&shared_file) {
        Ok(meta) if meta.file_type().is_file() && meta.uid() == expected_uid => {}
        Ok(_) => {
            return Err(err_invalid(format!(
                "shared log target '{}' must be an owned regular file",
                shared_file.display()
            )));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&shared_file)
            {
                Ok(file) => {
                    file.sync_all()?;
                    fs_util::sync_directory(shared_home)?;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(err) => return Err(err),
    }

    let profile_file = codex_home.join(name);
    match fs::symlink_metadata(&profile_file) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = fs::read_link(&profile_file)?;
            if target == shared_file {
                Ok(())
            } else {
                Err(err_invalid(format!(
                    "profile log symlink '{}' points to '{}' instead of '{}'",
                    profile_file.display(),
                    target.display(),
                    shared_file.display()
                )))
            }
        }
        Ok(meta) if meta.file_type().is_file() && meta.uid() == expected_uid => {
            // Upstream atomic rename can detach symlinked JSONL files; merge unseen lines into
            // the shared log under flock before relinking.
            let lock_path = shared_home.join(format!(".{name}.wrapper-merge.lock"));
            let lock_file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .mode(0o600)
                .custom_flags(fs_util::O_NOFOLLOW)
                .open(&lock_path)?;
            fs_util::flock_with_timeout(
                &lock_file,
                fs_util::LOCK_EX,
                std::time::Duration::from_secs(5),
                "timed out locking shared session log for merge",
            )?;

            let shared_text = read_capped_text(&shared_file)?;
            let profile_fd = OpenOptions::new()
                .read(true)
                .custom_flags(fs_util::O_NOFOLLOW | 0o4000)
                .open(&profile_file)?;
            let profile_meta_before = profile_fd.metadata()?;
            if !profile_meta_before.is_file()
                || profile_meta_before.uid() != expected_uid
                || profile_meta_before.nlink() != 1
            {
                return Err(err_invalid(
                    "detached profile log changed or is not a private regular file",
                ));
            }
            let mut profile_bytes = Vec::new();
            profile_fd
                .try_clone()?
                .take(MERGE_MAX_BYTES + 1)
                .read_to_end(&mut profile_bytes)?;
            if profile_bytes.len() as u64 > MERGE_MAX_BYTES {
                return Err(err_invalid("profile log exceeds merge bound"));
            }
            let profile_meta_after = profile_fd.metadata()?;
            if profile_meta_before.len() != profile_meta_after.len()
                || profile_meta_before.mtime() != profile_meta_after.mtime()
                || profile_meta_before.mtime_nsec() != profile_meta_after.mtime_nsec()
            {
                return Err(err_invalid(
                    "profile log changed while being merged; retry after writer is idle",
                ));
            }
            let profile_text = String::from_utf8(profile_bytes)
                .map_err(|_| err_invalid("profile log is not UTF-8"))?;
            let mut seen: HashSet<&str> = shared_text.split_terminator('\n').collect();
            let mut to_append = String::new();
            for line in profile_text
                .split_terminator('\n')
                .filter(|line| !line.trim().is_empty())
            {
                if seen.insert(line) {
                    to_append.push_str(line);
                    to_append.push('\n');
                }
            }
            if !to_append.is_empty() {
                let mut shared_out = OpenOptions::new()
                    .read(true)
                    .append(true)
                    .custom_flags(fs_util::O_NOFOLLOW)
                    .open(&shared_file)?;
                let existing_meta = shared_out.metadata()?;
                if existing_meta.len() > 0 && !shared_text.ends_with('\n') {
                    shared_out.write_all(b"\n")?;
                }
                shared_out.write_all(to_append.as_bytes())?;
                shared_out.sync_all()?;
            }
            let final_meta = fs::symlink_metadata(&profile_file)?;
            if final_meta.dev() != profile_meta_before.dev()
                || final_meta.ino() != profile_meta_before.ino()
                || final_meta.len() != profile_meta_before.len()
                || final_meta.mtime() != profile_meta_before.mtime()
                || final_meta.mtime_nsec() != profile_meta_before.mtime_nsec()
            {
                return Err(err_invalid(
                    "profile log changed before rebinding symlink; retry after writer is idle",
                ));
            }
            ensure_symlink_target(&profile_file, &shared_file)?;
            Ok(())
        }
        Ok(_) => Err(err_invalid(format!(
            "profile log '{}' has unsupported type or owner",
            profile_file.display()
        ))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            std::os::unix::fs::symlink(&shared_file, &profile_file)?;
            fs_util::sync_directory(codex_home)?;
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn ensure_optional_shared_file(
    codex_home: &Path,
    shared_home: &Path,
    name: &str,
) -> io::Result<()> {
    let shared_file = shared_home.join(name);
    let expected_uid = fs_util::current_uid()?;
    match fs::symlink_metadata(&shared_file) {
        Ok(meta) if meta.file_type().is_file() && meta.uid() == expected_uid => {}
        Ok(_) => {
            return Err(err_invalid(format!(
                "shared file '{}' must be an owned regular file",
                shared_file.display()
            )));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    }

    let profile_file = codex_home.join(name);
    match fs::symlink_metadata(&profile_file) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = fs::read_link(&profile_file)?;
            if target == shared_file {
                Ok(())
            } else {
                Err(err_invalid(format!(
                    "profile symlink '{}' points to '{}' instead of '{}'",
                    profile_file.display(),
                    target.display(),
                    shared_file.display()
                )))
            }
        }
        Ok(meta) if meta.file_type().is_file() && meta.uid() == expected_uid => {
            let read = |path| {
                fs_util::read_bounded_regular(
                    path,
                    OPTIONAL_FILE_MAX_BYTES,
                    false,
                    "shared file must be a bounded, owned regular file",
                )
            };
            if read(&shared_file)? == read(&profile_file)? {
                ensure_symlink_target(&profile_file, &shared_file)?;
                Ok(())
            } else {
                Err(err_invalid(format!(
                    "profile file '{}' differs from shared '{}' while CODEX_SHARED_HOME is set; unify or remove it before sharing",
                    profile_file.display(),
                    shared_file.display()
                )))
            }
        }
        Ok(_) => Err(err_invalid(format!(
            "profile file '{}' has unsupported type or owner",
            profile_file.display()
        ))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            std::os::unix::fs::symlink(&shared_file, &profile_file)?;
            fs_util::sync_directory(codex_home)?;
            Ok(())
        }
        Err(err) => Err(err),
    }
}

// Only invoked for a genuinely new path in the supported creator domain.
// A private sibling stage is never adopted or deleted on an ambiguous
// failure. The canonical official lock is stable even if publication fails.
fn provision_fresh_index_home(
    profile: &Path,
    shared: &Path,
    publish: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let parent = profile.parent().ok_or_else(index_maintenance_required)?;
    validate_owned_real_dir(parent)?;
    validate_real_dir_path(profile)?;
    match fs::symlink_metadata(profile) {
        Ok(_) => return Err(index_maintenance_required()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let canonical = shared.join(INDEX_LOCK);
    let index = shared.join(INDEX);
    let shared_before = fs::symlink_metadata(shared)?;
    let parent_before = fs::symlink_metadata(parent)?;
    let lock = open_canonical_index_lock(&canonical, true)?;
    let verify_shared = || {
        verify_canonical_lock(&canonical, &lock)?;
        validate_real_dir_path(shared)?;
        validate_real_dir_path(parent)?;
        let shared_now = fs::symlink_metadata(shared)?;
        let parent_now = fs::symlink_metadata(parent)?;
        if !same_inode(&shared_before, &shared_now)
            || !same_inode(&parent_before, &parent_now)
            || !fs_util::is_owned_directory(&shared_now, fs_util::current_uid()?)
            || !fs_util::is_owned_directory(&parent_now, fs_util::current_uid()?)
            || (shared_now.mode() | parent_now.mode()) & 0o022 != 0
        {
            return Err(index_maintenance_required());
        }
        match fs::symlink_metadata(&index) {
            Ok(meta) => index_file_meta(&meta),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    };
    verify_shared()?;
    lock.sync_all()?;
    fs_util::sync_directory(shared)?;
    let stage = parent.join(format!(
        ".shared-index-home.{}.{}.tmp",
        std::process::id(),
        fs_util::LOCAL_STAGING_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    DirBuilder::new().mode(0o700).create(&stage)?;
    let stage_meta = fs::symlink_metadata(&stage)?;
    std::os::unix::fs::symlink(&canonical, stage.join(INDEX_LOCK))?;
    std::os::unix::fs::symlink(&index, stage.join(INDEX))?;
    let verify_home = |home: &Path| {
        verify_shared()?;
        let now = fs::symlink_metadata(home)?;
        if !same_inode(&stage_meta, &now)
            || !fs_util::is_owned_directory(&now, fs_util::current_uid()?)
            || now.mode() & 0o077 != 0
            || fs::read_link(home.join(INDEX))? != index
            || fs::symlink_metadata(home.join(INDEX))?.uid() != fs_util::current_uid()?
        {
            return Err(index_maintenance_required());
        }
        verify_index_lock(&home.join(INDEX_LOCK), &canonical, &lock)
    };
    verify_home(&stage)?;
    fs_util::sync_directory(&stage)?;
    // Commit point: no overwrite, even of an existing empty directory.
    publish(&stage, profile)?;
    fs_util::sync_directory(parent)?;
    verify_home(profile)
}

/// Ensures `codex_home` shares conversations, SQLite DBs, and shared config with `shared_home`
/// while leaving `auth.json` and daemon sockets isolated per `codex_home`.
pub(super) fn prepare_shared_home(
    codex_home: &Path,
    shared_home_raw: &OsStr,
) -> io::Result<Option<PathBuf>> {
    let extra = std::env::var_os("CODEX_SHARED_EXTRA_FILES").unwrap_or_default();
    let extra = extra_files(&extra)?;
    let shared_home = Path::new(shared_home_raw);
    validate_real_dir_path(shared_home)?;
    validate_real_dir_path(codex_home)?;
    let shared_home: PathBuf = shared_home.components().collect();
    let codex_home: PathBuf = codex_home.components().collect();
    if shared_home == codex_home {
        validate_owned_real_dir(&shared_home)?;
        return Ok(None);
    }

    match fs::symlink_metadata(&codex_home) {
        Ok(_) => {
            validate_owned_real_dir(&codex_home)?;
            // Do not even initialize a missing canonical namespace on behalf
            // of an already published, incompatible external home.
            if fs::read_link(codex_home.join(INDEX_LOCK)).ok().as_deref()
                != Some(shared_home.join(INDEX_LOCK).as_path())
                || !fs::symlink_metadata(&shared_home)?.is_dir()
            {
                return Err(index_maintenance_required());
            }
            validate_owned_real_dir(&shared_home)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // Creating the canonical directory must not publish the final
            // profile as an ancestor of that directory.
            if shared_home.starts_with(&codex_home) {
                return Err(index_maintenance_required());
            }
            validate_owned_real_dir(&shared_home)?;
            provision_fresh_index_home(&codex_home, &shared_home, fs_util::rename_noreplace)?;
        }
        Err(e) => return Err(e),
    }

    let codex_home = codex_home.as_path();
    reconcile_session_index(codex_home, &shared_home)?;
    for dir in SHARED_DIRS {
        check_shared_dir_entry(codex_home, &shared_home, dir)?;
    }
    reconcile_history_log(codex_home, &shared_home)?;
    for file_name in SHARED_OPTIONAL_FILES.iter().copied().chain(extra) {
        ensure_optional_shared_file(codex_home, &shared_home, file_name)?;
    }
    Ok(Some(shared_home))
}

// Test-only maintenance setup. These fresh fixture roots have no other
// participants and are not published to any runtime before both aliases exist.
#[cfg(test)]
pub(super) fn fixture_index_layout(profile: &Path, shared: &Path) {
    fs::create_dir_all(profile).unwrap();
    fs::create_dir_all(shared).unwrap();
    let canonical = shared.join(INDEX_LOCK);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&canonical)
        .unwrap();
    std::os::unix::fs::symlink(&canonical, profile.join(INDEX_LOCK)).unwrap();
    std::os::unix::fs::symlink(shared.join(INDEX), profile.join(INDEX)).unwrap();
    fs_util::sync_directory(shared).unwrap();
    fs_util::sync_directory(profile).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{remove_temp_root, temp_root};

    const ID: &str = "00000000-0000-4000-8000-000000000009";
    const OTHER: &str = "00000000-0000-4000-8000-000000000010";
    fn record(id: &str, name: &str, stamp: &str) -> String {
        format!("{{\"id\":\"{id}\",\"thread_name\":\"{name}\",\"updated_at\":\"{stamp}\"}}\n")
    }
    fn old() -> String {
        record(ID, "old", "2026-12-01T00:00:00Z")
    }
    fn new() -> String {
        record(ID, "new", "2026-12-02T00:00:00Z")
    }
    fn fixture(label: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = temp_root(label);
        let shared = root.join("shared");
        let profile = root.join("profile");
        prepare_shared_home(&profile, shared.as_os_str()).unwrap();
        (root, shared, profile)
    }
    fn detach(profile: &Path, text: &str) {
        let path = profile.join(INDEX);
        let tmp = profile.join("official-delete-fixture.tmp");
        fs::write(&tmp, text).unwrap();
        fs::rename(tmp, path).unwrap();
    }
    #[test]
    fn v7_known_leap_instants_and_both_detached_directions() {
        let stamps = [
            "1990-12-31T23:59:59.999999999999Z",
            "1990-12-31T23:59:60Z",
            "1990-12-31T23:59:60.0000000000001Z",
            "1990-12-31T23:59:60.999999999999Z",
            "1991-01-01T00:00:00Z",
        ];
        let keys: Vec<_> = stamps.iter().map(|s| index_timestamp(s).unwrap()).collect();
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
        let leap = index_timestamp(stamps[1]).unwrap();
        for equivalent in [
            "1990-12-31T15:59:60-08:00",
            "1991-01-01T05:29:60+05:30",
            "1990-12-31t23:59:60.000-00:00",
            "1990-12-31T23:59:60.0z",
        ] {
            assert_eq!(index_timestamp(equivalent), Some(leap.clone()));
        }
        let before = record(ID, "before", "1990-12-31T23:59:59Z");
        let after = record(ID, "leap", stamps[1]);
        for (label, a, b) in [("leap-old", &before, &after), ("leap-new", &after, &before)] {
            let (root, shared, profile) = fixture(label);
            fs::write(shared.join(INDEX), a).unwrap();
            detach(&profile, b);
            reconcile_session_index(&profile, &shared).unwrap();
            assert_eq!(
                fs::read_to_string(shared.join(INDEX)).unwrap(),
                format!("{before}{after}")
            );
            assert_eq!(
                fs::read_link(profile.join(INDEX)).unwrap(),
                shared.join(INDEX)
            );
            println!("{label}: exact leap rows retained and relinked");
            remove_temp_root(root);
        }
        let (root, shared, profile) = fixture("leap-conflict");
        let equivalent = record(ID, "different", "1991-01-01T05:29:60.0+05:30");
        fs::write(shared.join(INDEX), &after).unwrap();
        detach(&profile, &equivalent);
        let a = IndexSnapshot::read(&shared.join(INDEX)).unwrap();
        let b = IndexSnapshot::read(&profile.join(INDEX)).unwrap();
        assert!(reconcile_session_index(&profile, &shared).is_err());
        a.verify(&shared.join(INDEX)).unwrap();
        b.verify(&profile.join(INDEX)).unwrap();
        detach(&profile, &after);
        reconcile_session_index(&profile, &shared).unwrap();
        assert_eq!(fs::read_to_string(shared.join(INDEX)).unwrap(), after);
        remove_temp_root(root);
    }

    #[test]
    fn v7_pinned_leap_table_and_bounds() {
        // Every actual positive insertion from V7 sealed leap-dates.tsv.
        let dates = [
            "1972-06-30",
            "1972-12-31",
            "1973-12-31",
            "1974-12-31",
            "1975-12-31",
            "1976-12-31",
            "1977-12-31",
            "1978-12-31",
            "1979-12-31",
            "1981-06-30",
            "1982-06-30",
            "1983-06-30",
            "1985-06-30",
            "1987-12-31",
            "1989-12-31",
            "1990-12-31",
            "1992-06-30",
            "1993-06-30",
            "1994-06-30",
            "1995-12-31",
            "1997-06-30",
            "1998-12-31",
            "2005-12-31",
            "2008-12-31",
            "2012-06-30",
            "2015-06-30",
            "2016-12-31",
        ];
        assert_eq!(dates.len(), 27);
        assert_eq!(LEAP_TRANSITIONS.len(), dates.len());
        for (date, &transition) in dates.iter().zip(LEAP_TRANSITIONS) {
            let stamp = format!("{date}T23:59:60Z");
            let (nominal, phase, fraction) = index_timestamp(&stamp).unwrap();
            assert_eq!(nominal - 59_926_608_000 + 1, transition);
            assert_eq!(phase, 1);
            assert!(fraction.is_empty());
        }
        for bad in [
            "1971-12-31T23:59:60Z",
            "1990-12-30T23:59:60Z",
            "1990-12-31T23:59:60+01:00",
            "1991-01-01T00:00:60Z",
            "2016-12-31T23:59:61Z",
            "2027-06-30T23:59:60Z",
            "1990-12-31T23:59:60.Z",
            "1990-12-31T23:59:60+24:00",
            "1990-12-31T23:59:60+00:60",
            "1900-02-29T23:59:60Z",
            "10000-01-01T00:00:00Z",
            "1990-12-31 23:59:60Z",
        ] {
            assert!(index_timestamp(bad).is_none(), "{bad}");
        }
        assert!(index_timestamp("0000-01-01T00:00:00+23:59").is_some());
        assert!(index_timestamp("9999-12-31T23:59:59-23:59").is_some());
        let (root, shared, profile) = fixture("future-leap");
        let future = record(ID, "future", "2027-06-30T23:59:60Z");
        fs::write(shared.join(INDEX), new()).unwrap();
        detach(&profile, &future);
        let a = IndexSnapshot::read(&shared.join(INDEX)).unwrap();
        let b = IndexSnapshot::read(&profile.join(INDEX)).unwrap();
        assert!(reconcile_session_index(&profile, &shared).is_err());
        a.verify(&shared.join(INDEX)).unwrap();
        b.verify(&profile.join(INDEX)).unwrap();
        remove_temp_root(root);
    }

    #[test]
    fn v7_fresh_creator_and_existing_unknown_paths() {
        let root = temp_root("v7-fresh");
        let shared = root.join("shared");
        let profile = root.join("profile");
        assert!(!shared.exists() && !profile.exists());
        assert_eq!(
            prepare_shared_home(&profile, shared.as_os_str()).unwrap(),
            Some(shared.clone())
        );
        let canonical = shared.join(INDEX_LOCK);
        let lock_meta = fs::metadata(&canonical).unwrap();
        assert_eq!(fs::read_link(profile.join(INDEX_LOCK)).unwrap(), canonical);
        assert_eq!(
            fs::read_link(profile.join(INDEX)).unwrap(),
            shared.join(INDEX)
        );
        assert!(same_inode(
            &lock_meta,
            &fs::metadata(profile.join(INDEX_LOCK)).unwrap()
        ));
        assert!(!shared.join(INDEX).exists());
        let second = root.join("second");
        prepare_shared_home(&second, shared.as_os_str()).unwrap();
        assert!(same_inode(
            &lock_meta,
            &fs::metadata(second.join(INDEX_LOCK)).unwrap()
        ));
        let legacy = root.join("legacy");
        fs::create_dir(&legacy).unwrap();
        let missing = root.join("missing-canonical");
        assert!(prepare_shared_home(&legacy, missing.as_os_str()).is_err());
        assert!(!missing.exists());
        assert!(fs::read_dir(&legacy).unwrap().next().is_none());
        assert!(prepare_shared_home(&legacy, shared.as_os_str()).is_err());
        assert!(fs::read_dir(&legacy).unwrap().next().is_none());
        std::os::unix::fs::symlink(&canonical, legacy.join(INDEX_LOCK)).unwrap();
        assert!(prepare_shared_home(&legacy, shared.as_os_str()).is_err());
        assert_eq!(fs::read_dir(&legacy).unwrap().count(), 1);
        let same = root.join("same");
        assert_eq!(prepare_shared_home(&same, same.as_os_str()).unwrap(), None);
        assert!(!same.join(INDEX_LOCK).exists());
        remove_temp_root(root);
    }

    #[test]
    fn v7_concurrent_native_lock_creation_and_no_replace() {
        use std::sync::{Arc, Barrier};
        let root = temp_root("v7-concurrent");
        let shared = root.join("shared");
        let profile = root.join("profile");
        fs::create_dir(&shared).unwrap();
        // A conforming native first creator racing two Wrapper creators.
        let barrier = Arc::new(Barrier::new(4));
        let native_shared = shared.clone();
        let b = barrier.clone();
        let native = std::thread::spawn(move || {
            b.wait();
            let file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .mode(0o600)
                .open(native_shared.join(INDEX_LOCK))
                .unwrap();
            file.lock().unwrap();
            let meta = file.metadata().unwrap();
            file.sync_all().unwrap();
            meta
        });
        let mut workers = Vec::new();
        for name in [&profile, &profile, &root.join("other")] {
            let p = name.clone();
            let s = shared.clone();
            let b = barrier.clone();
            workers.push(std::thread::spawn(move || {
                b.wait();
                provision_fresh_index_home(&p, &s, fs_util::rename_noreplace)
            }));
        }
        let meta = native.join().unwrap();
        let results: Vec<_> = workers.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(results[..2].iter().filter(|r| r.is_ok()).count(), 1);
        assert!(results[2].is_ok());
        for p in [&profile, &root.join("other")] {
            assert!(same_inode(
                &meta,
                &fs::metadata(p.join(INDEX_LOCK)).unwrap()
            ));
            assert_eq!(fs::read_link(p.join(INDEX)).unwrap(), shared.join(INDEX));
            prepare_shared_home(p, shared.as_os_str()).unwrap();
        }
        let empty = root.join("empty");
        let result = provision_fresh_index_home(&empty, &shared, |stage, target| {
            fs::create_dir(target)?;
            fs_util::rename_noreplace(stage, target)
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(fs::read_dir(&empty).unwrap().next().is_none());
        assert!(prepare_shared_home(&empty, shared.as_os_str()).is_err());
        println!("native first lock and two independent creator names share one inode; same-name and empty-destination no-replace proven");
        remove_temp_root(root);
    }

    #[test]
    fn v7_actual_fresh_process_exit_at_publication_boundary() {
        const ENV: &str = "CODEX_TEST_R7_FRESH_EXIT";
        const ROOT: &str = "CODEX_TEST_R7_FRESH_ROOT";
        if let (Ok(stage), Some(root)) = (std::env::var(ENV), std::env::var_os(ROOT)) {
            let root = PathBuf::from(root);
            provision_fresh_index_home(&root.join("profile"), &root.join("shared"), |from, to| {
                if stage == "before" {
                    std::process::exit(37);
                }
                fs_util::rename_noreplace(from, to)?;
                std::process::exit(37)
            })
            .unwrap();
            unreachable!();
        }
        for stage in ["before", "after"] {
            let root = temp_root(stage);
            let shared = root.join("shared");
            let profile = root.join("profile");
            fs::create_dir(&shared).unwrap();
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "shared_home::tests::v7_actual_fresh_process_exit_at_publication_boundary",
                    "--nocapture",
                ])
                .env(ENV, stage)
                .env(ROOT, &root)
                .output()
                .unwrap();
            assert_eq!(child.status.code(), Some(37), "{child:?}");
            let meta = fs::metadata(shared.join(INDEX_LOCK)).unwrap();
            let stale: Vec<_> = fs::read_dir(&root)
                .unwrap()
                .filter_map(|p| {
                    let p = p.unwrap().path();
                    p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(".shared-index-home.")
                        .then_some(p)
                })
                .collect();
            if stage == "before" {
                assert!(!profile.exists());
                assert_eq!(stale.len(), 1);
            } else {
                assert_eq!(
                    fs::read_link(profile.join(INDEX)).unwrap(),
                    shared.join(INDEX)
                );
                assert!(same_inode(
                    &meta,
                    &fs::metadata(profile.join(INDEX_LOCK)).unwrap()
                ));
            }
            prepare_shared_home(&profile, shared.as_os_str()).unwrap();
            // Sync completed directory entry during explicit recovery of this
            // owned fixture; no claim of physical power-loss qualification.
            fs_util::sync_directory(&root).unwrap();
            for path in stale {
                assert!(path.is_dir());
            }
            assert!(same_inode(
                &meta,
                &fs::metadata(profile.join(INDEX_LOCK)).unwrap()
            ));
            println!(
                "fresh {stage}: exit37; final absent or complete, stable lock and retry verified"
            );
            remove_temp_root(root);
        }
    }

    #[test]
    fn shares_sessions_skills_config_and_merges_detached_session_index_while_isolating_auth() {
        let (root, shared, profile) = fixture("shared-home");
        fs::write(shared.join("auth.json"), b"{\"token\":\"default\"}\n").unwrap();
        fs::write(profile.join("auth.json"), b"{\"token\":\"profile-a\"}\n").unwrap();
        fs::write(shared.join("config.toml"), b"model = \"gpt-6.2-sol\"\n").unwrap();
        fs::write(shared.join(INDEX), old()).unwrap();
        detach(&profile, &new());
        fs::write(shared.join("history.jsonl"), "A\n").unwrap();
        fs::write(profile.join("history-detached.tmp"), "A\nB\n").unwrap();
        fs::rename(
            profile.join("history-detached.tmp"),
            profile.join("history.jsonl"),
        )
        .unwrap();
        assert_eq!(
            prepare_shared_home(&profile, shared.as_os_str()).unwrap(),
            Some(shared.clone())
        );
        for name in [
            "sessions",
            "skills",
            "config.toml",
            INDEX,
            INDEX_LOCK,
            "history.jsonl",
        ] {
            assert_eq!(
                fs::read_link(profile.join(name)).unwrap(),
                shared.join(name)
            );
        }
        assert_eq!(
            fs::read_to_string(shared.join(INDEX)).unwrap(),
            old() + &new()
        );
        assert_eq!(
            fs::read_to_string(shared.join("history.jsonl")).unwrap(),
            "A\nB\n"
        );
        assert_eq!(
            fs::read_to_string(profile.join("auth.json")).unwrap(),
            "{\"token\":\"profile-a\"}\n"
        );
        assert_eq!(
            fs::read_to_string(shared.join("auth.json")).unwrap(),
            "{\"token\":\"default\"}\n"
        );
        assert!(!shared
            .join(".session_index.jsonl.wrapper-merge.lock")
            .exists());
        remove_temp_root(root);
    }

    // Exact H1 old/new row and physical-last-reader assertions. Only fixture
    // setup adds the now-required stable official lock namespace.
    #[test]
    fn h1_detached_index_order_probe() {
        let old = old();
        let new = new();
        let mut outcomes = Vec::new();
        for (label, shared_line, detached_line) in [
            ("newer_detached", &old, &new),
            ("older_detached", &new, &old),
        ] {
            let (root, shared, profile) = fixture(label);
            fs::write(shared.join(INDEX), shared_line).unwrap();
            detach(&profile, detached_line);
            let lock_before = fs::metadata(shared.join(INDEX_LOCK)).unwrap();
            reconcile_session_index(&profile, &shared).unwrap();
            let merged = fs::read_to_string(shared.join(INDEX)).unwrap();
            let newest_physical = merged.lines().last().unwrap();
            let ok = newest_physical.contains("\"thread_name\":\"new\"");
            println!(
                "{label}: merged={merged:?}, current_name_new={ok}, relinked={}",
                fs::symlink_metadata(profile.join(INDEX))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(merged, format!("{old}{new}"));
            assert_eq!(
                fs::read_link(profile.join(INDEX)).unwrap(),
                shared.join(INDEX)
            );
            assert!(same_inode(
                &lock_before,
                &fs::metadata(profile.join(INDEX_LOCK)).unwrap()
            ));
            outcomes.push(ok);
            remove_temp_root(root);
        }
        assert_eq!(outcomes, vec![true, true]);
    }

    #[test]
    fn index_ambiguous_deletion_order_equal_and_invalid_preserve_exact_copies() {
        let old = old();
        let new = new();
        let other = record(OTHER, "other", "2026-12-01T00:00:00Z");
        let equal = record(ID, "conflict", "2026-12-01T09:00:00+09:00");
        let bad = record(ID, "invalid", "2026-02-30T00:00:00Z");
        let reversed = format!("{new}{old}");
        let shared_order = format!("{old}{other}");
        let detached_order = format!("{other}{old}");
        for (label, a, b) in [
            ("absent-detached", shared_order.as_str(), old.as_str()),
            ("absent-canonical", old.as_str(), shared_order.as_str()),
            ("deleted-all", old.as_str(), ""),
            ("conflicting-time", old.as_str(), equal.as_str()),
            ("invalid-time", old.as_str(), bad.as_str()),
            ("partial-row", old.as_str(), new.trim_end_matches('\n')),
            ("invalid-row", old.as_str(), "{broken}\n"),
            (
                "missing-official-fields",
                old.as_str(),
                "{\"id\":\"t1\",\"thread_name\":\"old\"}\n",
            ),
            (
                "duplicate-known-key",
                old.as_str(),
                "{\"id\":\"x\",\"id\":\"y\"}\n",
            ),
            ("backwards-same-id", reversed.as_str(), old.as_str()),
            (
                "cross-order-cycle",
                shared_order.as_str(),
                detached_order.as_str(),
            ),
        ] {
            let (root, shared, profile) = fixture(label);
            fs::write(shared.join(INDEX), a).unwrap();
            detach(&profile, b);
            let x = IndexSnapshot::read(&shared.join(INDEX)).unwrap();
            let y = IndexSnapshot::read(&profile.join(INDEX)).unwrap();
            assert!(
                reconcile_session_index(&profile, &shared).is_err(),
                "{label}"
            );
            x.verify(&shared.join(INDEX)).unwrap();
            y.verify(&profile.join(INDEX)).unwrap();
            assert!(!fs::symlink_metadata(profile.join(INDEX))
                .unwrap()
                .file_type()
                .is_symlink());
            remove_temp_root(root);
        }
    }

    #[test]
    fn index_timestamp_and_order_policy_controls() {
        assert_eq!(
            index_timestamp("2000-02-29T23:59:59.100Z"),
            index_timestamp("2000-03-01t08:59:59.1+09:00")
        );
        assert!(
            index_timestamp("2026-12-01T00:00:00.1Z")
                < index_timestamp("2026-12-01T00:00:00.10001Z")
        );
        for bad in [
            "1900-02-29T00:00:00Z",
            "2026-01-00T00:00:00Z",
            "2026-01-01T24:00:00Z",
            "2026-01-01T00:60:00Z",
            "2026-01-01T00:00:00+24:00",
            "2026-01-01T00:00:00.Z",
            "2026-01-01T00:00:00",
            "unknown",
        ] {
            assert!(index_timestamp(bad).is_none(), "{bad}");
        }
        let old = old();
        let new = new();
        let other = record(OTHER, "other", "2026-11-30T00:00:00Z");
        assert_eq!(
            merge_session_index(&format!("{old}{other}"), &format!("{other}{new}{new}")).unwrap(),
            format!("{old}{other}{new}")
        );
        assert_eq!(
            merge_session_index(&format!("{old}{other}"), &format!("{old}{other}")).unwrap(),
            format!("{old}{other}")
        );
    }

    #[test]
    fn official_alias_contends_both_directions_and_steady_state_does_not_rewrite() {
        let (root, shared, profile) = fixture("index-lock");
        // Positive fresh, privately provisioned fixture before any writer.
        assert!(!shared.join(INDEX).exists());
        prepare_shared_home(&profile, shared.as_os_str()).unwrap();
        let canonical = shared.join(INDEX_LOCK);
        let alias = profile.join(INDEX_LOCK);
        let a = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&canonical)
            .unwrap();
        let b = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&alias)
            .unwrap();
        assert!(same_inode(&a.metadata().unwrap(), &b.metadata().unwrap()));
        a.try_lock().unwrap();
        assert!(matches!(
            b.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        a.unlock().unwrap();
        b.try_lock().unwrap();
        assert!(matches!(
            a.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        // Actual conforming native append through a profile alias.
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(profile.join(INDEX))
            .unwrap()
            .write_all(old().as_bytes())
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let p = profile.clone();
        let s = shared.clone();
        let worker = std::thread::spawn(move || {
            tx.send(reconcile_session_index(&p, &s)).unwrap();
        });
        assert!(rx
            .recv_timeout(std::time::Duration::from_millis(100))
            .is_err());
        b.unlock().unwrap();
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        worker.join().unwrap();
        let x = IndexSnapshot::read(&shared.join(INDEX)).unwrap();
        prepare_shared_home(&profile, shared.as_os_str()).unwrap();
        x.verify(&shared.join(INDEX)).unwrap();
        assert!(same_inode(
            &a.metadata().unwrap(),
            &fs::metadata(&alias).unwrap()
        ));
        assert!(!shared
            .join(".session_index.jsonl.wrapper-merge.lock")
            .exists());
        remove_temp_root(root);
    }

    #[test]
    fn unknown_legacy_and_queued_old_waiter_refuse_without_mutation_then_isolated_migration() {
        let root = temp_root("index-legacy");
        let shared = root.join("shared");
        let profile = root.join("profile");
        fs::create_dir(&shared).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(shared.join(INDEX), new()).unwrap();
        fs::write(profile.join(INDEX), old()).unwrap();
        let c = shared.join(INDEX_LOCK);
        let p = profile.join(INDEX_LOCK);
        let x = IndexSnapshot::read(&shared.join(INDEX)).unwrap();
        let y = IndexSnapshot::read(&profile.join(INDEX)).unwrap();
        assert!(prepare_shared_home(&profile, shared.as_os_str()).is_err());
        assert!(!c.exists() && !p.exists());
        let canonical = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&c)
            .unwrap();
        let holder = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&p)
            .unwrap();
        holder.try_lock().unwrap();
        let old_meta = holder.metadata().unwrap();
        let (ready, started) = std::sync::mpsc::channel();
        let (acquired, done) = std::sync::mpsc::channel();
        let waiter_path = p.clone();
        let waiter = std::thread::spawn(move || {
            let fd = OpenOptions::new()
                .read(true)
                .write(true)
                .open(waiter_path)
                .unwrap();
            ready.send(()).unwrap();
            fd.lock().unwrap();
            acquired.send(fd.metadata().unwrap()).unwrap();
        });
        started.recv().unwrap();
        assert!(done
            .recv_timeout(std::time::Duration::from_millis(100))
            .is_err());
        assert!(prepare_shared_home(&profile, shared.as_os_str()).is_err());
        assert!(same_inode(&old_meta, &fs::metadata(&p).unwrap()));
        x.verify(&shared.join(INDEX)).unwrap();
        y.verify(&profile.join(INDEX)).unwrap();
        holder.unlock().unwrap();
        drop(holder);
        assert!(same_inode(
            &old_meta,
            &done
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
        ));
        waiter.join().unwrap();
        // Even no current lock holder is not authority for automatic migration.
        assert!(prepare_shared_home(&profile, shared.as_os_str()).is_err());
        // Test-only controlled migration: inventory is precisely these two
        // fixture homes, all threads/FDs joined, no future external writers.
        // Acquire the existing inodes in path order and verify them, then
        // replace only the old alias. This is NOT a product migration command.
        let old_fd = OpenOptions::new().read(true).write(true).open(&p).unwrap();
        assert!(p < c);
        old_fd.try_lock().unwrap();
        canonical.try_lock().unwrap();
        assert!(same_inode(
            &old_fd.metadata().unwrap(),
            &fs::metadata(&p).unwrap()
        ));
        assert!(same_inode(
            &canonical.metadata().unwrap(),
            &fs::metadata(&c).unwrap()
        ));
        ensure_symlink_target(&p, &c).unwrap();
        assert!(same_inode(
            &canonical.metadata().unwrap(),
            &fs::metadata(&p).unwrap()
        ));
        drop(old_fd);
        drop(canonical);
        prepare_shared_home(&profile, shared.as_os_str()).unwrap();
        assert_eq!(
            fs::read_to_string(shared.join(INDEX)).unwrap(),
            old() + &new()
        );
        remove_temp_root(root);
    }

    #[test]
    fn index_publish_readback_failure_and_crash_before_relink_recover_without_losing_detached() {
        let (root, shared, profile) = fixture("index-crash");
        let c = shared.join(INDEX);
        let p = profile.join(INDEX);
        fs::write(&c, new()).unwrap();
        detach(&profile, &old());
        let guard =
            acquire_index_lock(&profile.join(INDEX_LOCK), &shared.join(INDEX_LOCK)).unwrap();
        let before = IndexSnapshot::read(&c).unwrap();
        let original = IndexSnapshot::read(&p).unwrap();
        let merged = merge_session_index(&before.text, &original.text).unwrap();
        // Inject readback mismatch at the pre-publication boundary.
        fs::write(&p, format!("{}{}", old(), old())).unwrap();
        assert!(publish_index(&c, &merged, &before, || original.verify(&p)).is_err());
        before.verify(&c).unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), old() + &old());
        fs::write(&p, old()).unwrap();
        let original = IndexSnapshot::read(&p).unwrap();
        publish_index(&c, &merged, &before, || original.verify(&p)).unwrap();
        // Stop precisely after real file+directory fsync and rename, before
        // relinking. The detached input still retains its complete image.
        original.verify(&p).unwrap();
        assert_eq!(fs::read_to_string(&c).unwrap(), merged);
        drop(guard);
        let canonical = IndexSnapshot::read(&c).unwrap();
        reconcile_session_index(&profile, &shared).unwrap();
        canonical.verify(&c).unwrap();
        assert_eq!(fs::read_link(&p).unwrap(), c);
        assert_eq!(fs::read_to_string(&p).unwrap(), merged);
        remove_temp_root(root);
    }

    #[test]
    fn index_rejects_wrong_alias_lock_mode_and_detached_missing_canonical() {
        let (root, shared, profile) = fixture("index-unsafe-layout");
        let c = shared.join(INDEX_LOCK);
        let p = profile.join(INDEX_LOCK);
        fs::write(shared.join(INDEX), new()).unwrap();
        detach(&profile, &old());
        let x = IndexSnapshot::read(&shared.join(INDEX)).unwrap();
        let y = IndexSnapshot::read(&profile.join(INDEX)).unwrap();
        fs::set_permissions(&c, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(reconcile_session_index(&profile, &shared).is_err());
        fs::set_permissions(&c, fs::Permissions::from_mode(0o600)).unwrap();
        let saved = root.join("original-lock");
        fs::rename(&c, &saved).unwrap();
        std::os::unix::fs::symlink(&saved, &c).unwrap();
        assert!(reconcile_session_index(&profile, &shared).is_err());
        fs::remove_file(&c).unwrap();
        fs::rename(&saved, &c).unwrap();
        fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink(&saved, &p).unwrap();
        assert!(reconcile_session_index(&profile, &shared).is_err());
        fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink(&c, &p).unwrap();
        x.verify(&shared.join(INDEX)).unwrap();
        y.verify(&profile.join(INDEX)).unwrap();
        fs::remove_file(shared.join(INDEX)).unwrap();
        assert!(reconcile_session_index(&profile, &shared).is_err());
        assert!(!shared.join(INDEX).exists());
        y.verify(&profile.join(INDEX)).unwrap();
        remove_temp_root(root);
    }

    #[test]
    fn actual_index_process_exit_before_publish_and_before_relink() {
        const ENV: &str = "CODEX_TEST_R7_CRASH_STAGE";
        const ROOT: &str = "CODEX_TEST_R7_CRASH_ROOT";
        if let (Ok(stage), Some(root)) = (std::env::var(ENV), std::env::var_os(ROOT)) {
            let root = PathBuf::from(root);
            let shared = root.join("shared");
            let profile = root.join("profile");
            let c = shared.join(INDEX);
            let p = profile.join(INDEX);
            let cl = shared.join(INDEX_LOCK);
            let pl = profile.join(INDEX_LOCK);
            let lock = acquire_index_lock(&pl, &cl).unwrap();
            let before = IndexSnapshot::read(&c).unwrap();
            let original = IndexSnapshot::read(&p).unwrap();
            let output = merge_session_index(&before.text, &original.text).unwrap();
            publish_index(&c, &output, &before, || {
                verify_index_lock(&pl, &cl, &lock)?;
                original.verify(&p)?;
                if stage == "prepublish" {
                    std::process::exit(37);
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(stage, "prerelink");
            std::process::exit(37);
        }
        for stage in ["prepublish", "prerelink"] {
            let (root, shared, profile) = fixture(stage);
            let c = shared.join(INDEX);
            let p = profile.join(INDEX);
            fs::write(&c, new()).unwrap();
            detach(&profile, &old());
            let before = IndexSnapshot::read(&c).unwrap();
            let original = IndexSnapshot::read(&p).unwrap();
            let mut reader = File::open(&c).unwrap();
            let child=std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact","shared_home::tests::actual_index_process_exit_before_publish_and_before_relink","--nocapture"])
                .env(ENV,stage).env(ROOT,&root).output().unwrap();
            assert_eq!(child.status.code(), Some(37), "{child:?}");
            original.verify(&p).unwrap();
            let expected = old() + &new();
            if stage == "prepublish" {
                before.verify(&c).unwrap();
                assert!(fs::read_dir(&shared).unwrap().any(|entry| entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".session-index.")));
            } else {
                assert_eq!(fs::read_to_string(&c).unwrap(), expected);
            }
            reconcile_session_index(&profile, &shared).unwrap();
            let mut observed = String::new();
            reader.read_to_string(&mut observed).unwrap();
            assert_eq!(observed, new());
            assert_eq!(fs::read_to_string(&c).unwrap(), expected);
            assert_eq!(fs::read_link(&p).unwrap(), c);
            println!("{stage}: child exit37, detached retained, old reader complete, retry relinked exact merged image");
            remove_temp_root(root);
        }
    }

    #[test]
    fn opt_in_extra_files_are_validated_before_binding_and_bounded_on_conflict() {
        let root = temp_root("extra-shared-files");
        let profile = root.join("profile");
        let shared = root.join("shared");
        fs::create_dir(&shared).unwrap();
        fs::write(shared.join("extra.toml"), b"shared content").unwrap();
        fs::write(shared.join("private.toml"), b"not opted in").unwrap();
        let guard = crate::tests::EnvRestoreGuard::new(&[(
            "CODEX_SHARED_EXTRA_FILES",
            Some(Path::new("auth.json:extra.toml")),
        )]);
        assert_eq!(
            prepare_shared_home(&profile, shared.as_os_str())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert!(!profile.exists());
        assert!(!shared.join("sessions").exists());
        drop(guard);
        let guard = crate::tests::EnvRestoreGuard::new(&[(
            "CODEX_SHARED_EXTRA_FILES",
            Some(Path::new(":extra.toml::extra.toml:")),
        )]);
        prepare_shared_home(&profile, shared.as_os_str()).unwrap();
        assert_eq!(
            fs::read_link(profile.join("extra.toml")).unwrap(),
            shared.join("extra.toml")
        );
        assert!(!profile.join("private.toml").exists());
        fs::remove_file(profile.join("extra.toml")).unwrap();
        File::create(profile.join("extra.toml"))
            .unwrap()
            .set_len(OPTIONAL_FILE_MAX_BYTES + 1)
            .unwrap();
        assert_eq!(
            prepare_shared_home(&profile, shared.as_os_str())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert!(profile.join("extra.toml").is_file());
        drop(guard);
        remove_temp_root(root);
    }

    #[test]
    fn extra_file_names_reject_sensitive_paths_and_enforce_unique_count() {
        use std::os::unix::ffi::OsStrExt as _;

        for name in [
            "auth.json",
            "auth.json.lock",
            "auth.lock",
            ".",
            "..",
            "a/b",
            "a b",
            "a\0b",
            "한",
            "config.toml",
            "installation_id",
            "session_index.jsonl",
            "history.jsonl",
            "version.json",
            "models_cache.json",
            "state_data",
            "a.sqlite",
            "a.sqlite-wal",
            "a.sqlite-shm",
            "a.lock",
        ] {
            assert_eq!(
                extra_files(OsStr::new(name)).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{name:?}"
            );
        }
        assert!(extra_files(OsStr::from_bytes(b"extra-\xff")).is_err());
        assert!(extra_files(OsStr::new(&"a".repeat(129))).is_err());
        assert_eq!(extra_files(OsStr::new(&"a".repeat(128))).unwrap().len(), 1);
        let names = (0..16)
            .map(|n| format!("file-{n}"))
            .collect::<Vec<_>>()
            .join(":");
        assert_eq!(
            extra_files(OsStr::new(&format!("{names}:file-0")))
                .unwrap()
                .len(),
            16
        );
        assert!(extra_files(OsStr::new(&format!("{names}:file-16"))).is_err());
    }

    #[test]
    fn session_index_retains_same_id_renames_and_deduplicates_exact_lines() {
        let (root, shared, profile) = fixture("index-rename");
        let original = old();
        let renamed = new();
        fs::write(shared.join(INDEX), &original).unwrap();
        detach(&profile, &format!("{original}{renamed}{renamed}"));
        prepare_shared_home(&profile, shared.as_os_str()).unwrap();
        assert_eq!(
            fs::read_to_string(shared.join(INDEX)).unwrap(),
            format!("{original}{renamed}")
        );
        assert_eq!(
            fs::read_link(profile.join(INDEX)).unwrap(),
            shared.join(INDEX)
        );
        remove_temp_root(root);
    }

    #[test]
    fn rejects_conflicting_non_empty_sessions_or_config_without_overwrite() {
        let root = temp_root("shared-home-conflict");
        let shared = root.join("shared");
        let profile = root.join("profile-b/home");
        fs::create_dir_all(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(shared.join("config.toml"), b"a = 1\n").unwrap();
        fs::create_dir_all(profile.join("sessions")).unwrap();
        fs::set_permissions(profile.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(profile.join("sessions"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(profile.join("sessions/local.jsonl"), b"keep-me").unwrap();
        fixture_index_layout(&profile, &shared);

        assert!(prepare_shared_home(&profile, shared.as_os_str()).is_err());
        assert_eq!(
            fs::read(profile.join("sessions/local.jsonl")).unwrap(),
            b"keep-me"
        );
        fs::remove_dir_all(profile.join("sessions")).unwrap();

        fs::write(profile.join("config.toml"), b"a = 2\n").unwrap();
        assert!(prepare_shared_home(&profile, shared.as_os_str()).is_err());
        assert_eq!(fs::read(profile.join("config.toml")).unwrap(), b"a = 2\n");

        remove_temp_root(root);
    }
}
