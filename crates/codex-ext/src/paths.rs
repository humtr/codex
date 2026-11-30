use std::env;
use std::ffi::CString;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static ATOMIC_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct ExtPaths {
    pub prefix: PathBuf,
    pub tmpdir: PathBuf,
    pub codex_bin: PathBuf,
    pub shared_home: PathBuf,
    pub manager_dir: PathBuf,
    pub profiles_dir: PathBuf,
    pub default_profile_file: PathBuf,
    pub sessions_dir: PathBuf,
    pub handoff_dir: PathBuf,
    pub notify_config_file: PathBuf,
}

impl ExtPaths {
    pub fn from_env() -> Result<Self, String> {
        let home = env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is unset or empty".to_owned())?;
        validate_abs_path(&home, "HOME")?;

        let prefix = env::var_os("PREFIX")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/data/com.termux/files/usr"));
        validate_abs_path(&prefix, "PREFIX")?;

        let tmpdir = env::var_os("TMPDIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| prefix.join("tmp"));
        validate_abs_path(&tmpdir, "TMPDIR")?;

        let codex_bin = env::var_os("CODEX_EXT_CODEX_BIN")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| prefix.join("bin").join("codex"));

        let shared_home = home.join(".codex");
        let manager_dir = home.join(".local/share/codex/manager");
        let profiles_dir = manager_dir.join("profiles");
        let default_profile_file = manager_dir.join("default-profile");
        let state_dir = home.join(".local/state/codex/ext");
        let sessions_dir = state_dir.join("sessions");
        let handoff_dir = state_dir.join("handoff");
        let config_dir = home.join(".config/codex/ext");
        let notify_config_file = config_dir.join("notify.json");

        Ok(Self {
            prefix,
            tmpdir,
            codex_bin,
            shared_home,
            manager_dir,
            profiles_dir,
            default_profile_file,
            sessions_dir,
            handoff_dir,
            notify_config_file,
        })
    }
}

pub fn validate_abs_path(path: &Path, label: &str) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!(
            "{label} must be an absolute path: {}",
            path.display()
        ));
    }
    for comp in path.components() {
        if matches!(comp, Component::CurDir | Component::ParentDir) {
            return Err(format!(
                "{label} must not contain dot segments: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

pub fn current_uid() -> u32 {
    unsafe { libc::geteuid() }
}

fn validate_private_dir(dir: &Path) -> Result<(), String> {
    let owned_directory = || -> Result<fs::Metadata, String> {
        let meta = fs::symlink_metadata(dir)
            .map_err(|e| format!("cannot stat directory {}: {e}", dir.display()))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!("expected real directory: {}", dir.display()));
        }
        if meta.uid() != current_uid() {
            return Err(format!(
                "directory not owned by current user: {}",
                dir.display()
            ));
        }
        Ok(meta)
    };
    if owned_directory()?.mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
            format!(
                "cannot restrict directory permissions {}: {e}",
                dir.display()
            )
        })?;
        if owned_directory()?.mode() & 0o077 != 0 {
            return Err(format!(
                "directory permissions are too broad (expected 0700): {}",
                dir.display()
            ));
        }
    }
    Ok(())
}

pub fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    if fs::symlink_metadata(dir).is_ok() {
        return validate_private_dir(dir);
    }
    if let Some(parent) = dir.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create parent {}: {e}", parent.display()))?;
        }
    }
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => validate_private_dir(dir),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => validate_private_dir(dir),
        Err(err) => Err(format!(
            "failed to create directory {}: {err}",
            dir.display()
        )),
    }
}

pub fn require_owned_regular_file(path: &Path, label: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("cannot stat {label} {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "{label} must be a regular non-symlink file: {}",
            path.display()
        ));
    }
    if meta.uid() != current_uid() {
        return Err(format!(
            "{label} is not owned by current user: {}",
            path.display()
        ));
    }
    Ok(())
}

pub fn atomic_write_private(path: &Path, content: &[u8], mode: u32) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("path has no parent: {}", path.display()))?;
    ensure_private_dir(parent)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!(
                "refusing to overwrite non-regular or symlink file: {}",
                path.display()
            ));
        }
    }
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let seq = ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp = parent.join(format!(".{fname}.tmp.{}.{nanos}.{seq}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)
        .map_err(|e| format!("failed to stage {}: {e}", tmp.display()))?;
    let write_res = (|| -> io::Result<()> {
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.write_all(content)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to write {}: {err}", tmp.display()));
    }
    drop(file);
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("failed to commit {}: {err}", path.display()));
    }
    sync_directory(parent)
}

pub fn sync_directory(path: &Path) -> Result<(), String> {
    fs::File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| format!("cannot synchronize directory {}: {e}", path.display()))
}

/// Publish a complete directory without replacing any existing entry, including
/// an empty directory or dangling symlink. An absence check followed by rename
/// cannot provide this boundary when two profile creators race.
pub fn rename_directory_new(source: &Path, destination: &Path) -> Result<(), String> {
    let source_c = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| "source path contains NUL".to_owned())?;
    let destination_c = CString::new(destination.as_os_str().as_bytes())
        .map_err(|_| "destination path contains NUL".to_owned())?;
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            source_c.as_ptr(),
            libc::AT_FDCWD,
            destination_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result != 0 {
        return Err(format!(
            "cannot publish {} without replacement: {}",
            destination.display(),
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn proc_start_ticks(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(") ")?.1;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    if fields.len() < 20 {
        return None;
    }
    // Field 0 after ") " is state; field 19 is starttime (22nd field overall).
    if matches!(fields[0], "Z" | "X") {
        return None;
    }
    fields[19].parse::<u64>().ok()
}

pub fn is_live_matching_process(pid: u32, expected_start_ticks: u64) -> bool {
    proc_start_ticks(pid).is_some_and(|ticks| ticks == expected_start_ticks)
}

#[cfg(test)]
mod private_dir_tests {
    use super::*;

    #[test]
    fn existing_directories_must_be_owned_private_and_non_symlink() {
        let root = std::env::temp_dir().join(format!(
            "cdx-private-dir-{}-{}",
            std::process::id(),
            now_millis()
        ));
        fs::create_dir(&root).unwrap();
        let broad = root.join("broad");
        fs::create_dir(&broad).unwrap();
        fs::set_permissions(&broad, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ensure_private_dir(&broad).is_ok());
        assert_eq!(
            fs::symlink_metadata(&broad).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let link = root.join("link");
        std::os::unix::fs::symlink(&broad, &link).unwrap();
        assert!(ensure_private_dir(&link).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn directory_publication_never_replaces_an_existing_destination() {
        let root = std::env::temp_dir().join(format!(
            "cdx-directory-publish-{}-{}",
            std::process::id(),
            now_millis()
        ));
        fs::create_dir(&root).unwrap();
        let staged = root.join("staged");
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("complete"), b"candidate").unwrap();
        let destination = root.join("destination");
        fs::create_dir(&destination).unwrap();
        let existing_inode = fs::metadata(&destination).unwrap().ino();
        assert!(rename_directory_new(&staged, &destination).is_err());
        assert_eq!(fs::metadata(&destination).unwrap().ino(), existing_inode);
        assert_eq!(fs::read(staged.join("complete")).unwrap(), b"candidate");
        fs::remove_dir(&destination).unwrap();
        rename_directory_new(&staged, &destination).unwrap();
        assert!(!staged.exists());
        assert_eq!(
            fs::read(destination.join("complete")).unwrap(),
            b"candidate"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
