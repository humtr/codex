use crate::paths::{
    atomic_write_private, current_uid, ensure_private_dir, require_owned_regular_file, ExtPaths,
};
use codex_daemon_client::{daemon_version_via_cli, discover_control_socket, DaemonError};
use serde::Serialize;
use std::env;
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileTarget {
    Default,
    Named { name: String, home: PathBuf },
}

impl ProfileTarget {
    pub fn name(&self) -> &str {
        match self {
            Self::Default => "default",
            Self::Named { name, .. } => name,
        }
    }

    pub fn codex_home(&self, paths: &ExtPaths) -> PathBuf {
        match self {
            Self::Default => paths.shared_home.clone(),
            Self::Named { home, .. } => home.clone(),
        }
    }

    pub fn shared_home_opt<'a>(&self, paths: &'a ExtPaths) -> Option<&'a Path> {
        match self {
            Self::Default => None,
            Self::Named { .. } => Some(&paths.shared_home),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileInfo {
    pub name: String,
    pub codex_home: String,
    pub is_default: bool,
    pub has_auth: bool,
    pub daemon_status: String,
    pub daemon_pid: Option<u32>,
}

pub fn validate_profile_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err(format!("profile name must be 1..=64 characters: '{name}'"));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!("invalid profile name: '{name}'"));
    }
    if matches!(name, "default" | "home" | "wrapper" | "termux") {
        return Err(format!("reserved profile name: '{name}'"));
    }
    Ok(())
}

fn verify_profile_meta(meta_path: &Path, name: &str) -> Result<(), String> {
    require_owned_regular_file(meta_path, "profile metadata")?;
    let content = fs::read_to_string(meta_path)
        .map_err(|e| format!("cannot read {}: {e}", meta_path.display()))?;
    if matches!(
        content.as_str(),
        "codex-manager-profile\n" | "codex-manager-profile-v2\n"
    ) || content
        .strip_prefix("codex-manager-profile-v1\nid\t")
        .and_then(|identity| identity.strip_suffix('\n'))
        == Some(name)
    {
        Ok(())
    } else {
        Err(format!(
            "unrecognized or mismatched profile metadata: {}",
            meta_path.display()
        ))
    }
}

pub fn read_default_profile(paths: &ExtPaths) -> Result<Option<String>, String> {
    if !paths.default_profile_file.exists()
        && fs::symlink_metadata(&paths.default_profile_file).is_err()
    {
        return Ok(None);
    }
    require_owned_regular_file(&paths.default_profile_file, "default-profile")?;
    let raw = fs::read_to_string(&paths.default_profile_file)
        .map_err(|e| format!("cannot read default-profile: {e}"))?;
    let mut lines = raw.lines();
    let header = lines.next().unwrap_or("");
    let entry = lines.next().unwrap_or("");
    if header != "codex-manager-default-profile" || lines.next().is_some() {
        return Err("malformed default-profile file".to_owned());
    }
    let Some(target) = entry.strip_prefix("profile\t") else {
        return Err("malformed default-profile entry".to_owned());
    };
    if target == "default" || target == "home" {
        return Ok(None);
    }
    validate_profile_name(target)?;
    Ok(Some(target.to_owned()))
}

pub fn write_default_profile(paths: &ExtPaths, target: Option<&str>) -> Result<(), String> {
    match target {
        None | Some("default") | Some("home") => {
            if fs::symlink_metadata(&paths.default_profile_file).is_ok() {
                require_owned_regular_file(&paths.default_profile_file, "default-profile")?;
                fs::remove_file(&paths.default_profile_file)
                    .map_err(|e| format!("cannot clear default-profile: {e}"))?;
            }
            Ok(())
        }
        Some(name) => {
            let _ = resolve_profile(paths, name)?;
            let body = format!("codex-manager-default-profile\nprofile\t{name}\n");
            atomic_write_private(&paths.default_profile_file, body.as_bytes(), 0o600)
        }
    }
}

pub fn resolve_profile(paths: &ExtPaths, name: &str) -> Result<ProfileTarget, String> {
    if matches!(name, "default" | "home") {
        return Ok(ProfileTarget::Default);
    }
    validate_profile_name(name)?;
    ensure_private_dir(&paths.manager_dir)?;
    ensure_private_dir(&paths.profiles_dir)?;
    inspect_profile(paths, name)
}

fn owned_directory(dir: &Path) -> Result<fs::Metadata, String> {
    let meta = fs::symlink_metadata(dir)
        .map_err(|err| format!("cannot inspect {}: {err}", dir.display()))?;
    if !meta.is_dir() || meta.uid() != current_uid() {
        return Err(format!(
            "unsafe or unowned profile directory: {}",
            dir.display()
        ));
    }
    Ok(meta)
}

fn inspect_profile(paths: &ExtPaths, name: &str) -> Result<ProfileTarget, String> {
    let profile_dir = paths.profiles_dir.join(name);
    let profile_home = profile_dir.join("home");
    let meta_path = profile_dir.join("profile.meta");
    for dir in [&profile_dir, &profile_home] {
        if owned_directory(dir)?.mode() & 0o077 != 0 {
            return Err(format!(
                "unsafe profile directory permissions: {}",
                dir.display()
            ));
        }
    }
    verify_profile_meta(&meta_path, name)?;
    Ok(ProfileTarget::Named {
        name: name.to_owned(),
        home: profile_home,
    })
}

pub fn resolve_default_target(paths: &ExtPaths) -> Result<ProfileTarget, String> {
    if let Some(saved) = read_default_profile(paths)? {
        resolve_profile(paths, &saved)
    } else {
        Ok(ProfileTarget::Default)
    }
}

/// Determine which profile matches a given `$CODEX_HOME` path.
pub fn profile_name_for_codex_home(paths: &ExtPaths, codex_home: &Path) -> String {
    if codex_home == paths.shared_home {
        return "default".to_owned();
    }
    if let Ok(rel) = codex_home.strip_prefix(&paths.profiles_dir) {
        let comps: Vec<_> = rel.components().collect();
        if comps.len() == 2 && comps[1].as_os_str() == "home" {
            if let Some(name) = comps[0].as_os_str().to_str() {
                return name.to_owned();
            }
        }
    }
    codex_home.display().to_string()
}

pub fn effective_current_profile(paths: &ExtPaths) -> Result<String, String> {
    if let Some(env_home) = env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return Ok(profile_name_for_codex_home(paths, Path::new(&env_home)));
    }
    Ok(read_default_profile(paths)?.unwrap_or_else(|| "default".to_owned()))
}

pub fn is_daemon_running(paths: &ExtPaths, target: &ProfileTarget) -> (String, Option<u32>) {
    let home = target.codex_home(paths);
    let sock = home.join("app-server-control/app-server-control.sock");
    if fs::symlink_metadata(&sock).is_err() {
        return ("stopped".to_owned(), None);
    }
    if !paths.codex_bin.is_file() {
        return ("unknown".to_owned(), None);
    }
    match daemon_version_via_cli(&paths.codex_bin, &home, target.shared_home_opt(paths)) {
        Ok(info) => (info.status, info.pid),
        // Control socket exists, so fail closed ("error") if daemon inspection fails
        // rather than misreporting "stopped" and permitting destructive rename/delete.
        Err(_) => ("error".to_owned(), None),
    }
}

fn connect_for_peer_credentials(path: &Path) -> Option<OwnedFd> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: sockaddr_un is a C struct with integer fields. Zeroes also
    // provide the terminating NUL after the validated pathname.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return None;
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (destination, byte) in address.sun_path.iter_mut().zip(bytes) {
        *destination = *byte as libc::c_char;
    }
    let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;

    // Set nonblocking mode before connect: a full listener queue can block
    // even though no bytes will be read from this socket.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return None;
    }
    // SAFETY: socket returned a fresh descriptor. address covers length bytes.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    let result = unsafe {
        libc::connect(
            socket.as_raw_fd(),
            std::ptr::from_ref(&address).cast(),
            length as libc::socklen_t,
        )
    };
    (result == 0).then_some(socket)
}

fn inspect_daemon_socket(paths: &ExtPaths, target: &ProfileTarget) -> (String, Option<u32>) {
    let home = target.codex_home(paths);
    let socket = match discover_control_socket(&home, &paths.tmpdir) {
        Ok(socket) => socket,
        Err(DaemonError::SocketNotFound(_)) => return ("stopped".to_owned(), None),
        Err(_) => return ("unknown".to_owned(), None),
    };
    let pid = connect_for_peer_credentials(&socket.connect_path).and_then(|stream| {
        let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
        let credential_size = std::mem::size_of_val(&credentials) as libc::socklen_t;
        let mut size = credential_size;
        // SO_PEERCRED provides the kernel identity of this socket's listener.
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                std::ptr::from_mut(&mut credentials).cast(),
                &mut size,
            )
        };
        (result == 0
            && size == credential_size
            && credentials.uid == current_uid()
            && credentials.pid > 0)
            .then_some(credentials.pid as u32)
    });
    (
        if pid.is_some() { "running" } else { "unknown" }.to_owned(),
        pid,
    )
}

pub fn list_profiles(paths: &ExtPaths, query_daemons: bool) -> Result<Vec<ProfileInfo>, String> {
    let default_name = read_default_profile(paths)?.unwrap_or_else(|| "default".to_owned());
    let mut out = Vec::new();

    let (def_status, def_pid) = if query_daemons {
        inspect_daemon_socket(paths, &ProfileTarget::Default)
    } else {
        ("unchecked".to_owned(), None)
    };
    out.push(ProfileInfo {
        name: "default".to_owned(),
        codex_home: paths.shared_home.display().to_string(),
        is_default: default_name == "default",
        has_auth: paths.shared_home.join("auth.json").is_file(),
        daemon_status: def_status,
        daemon_pid: def_pid,
    });

    match fs::symlink_metadata(&paths.profiles_dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        _ => {
            owned_directory(&paths.manager_dir)?;
            owned_directory(&paths.profiles_dir)?;
        }
    }
    let mut names = Vec::new();
    for entry in
        fs::read_dir(&paths.profiles_dir).map_err(|e| format!("cannot read profiles dir: {e}"))?
    {
        let entry = entry.map_err(|e| format!("profiles dir entry error: {e}"))?;
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        if validate_profile_name(name).is_ok() {
            if let Ok(target) = inspect_profile(paths, name) {
                names.push(target);
            }
        }
    }
    names.sort_by(|a, b| a.name().cmp(b.name()));

    for target in names {
        let name = target.name().to_owned();
        let home = target.codex_home(paths);
        let (daemon_status, daemon_pid) = if query_daemons {
            inspect_daemon_socket(paths, &target)
        } else {
            ("unchecked".to_owned(), None)
        };
        out.push(ProfileInfo {
            is_default: default_name == name,
            has_auth: home.join("auth.json").is_file(),
            codex_home: home.display().to_string(),
            name,
            daemon_status,
            daemon_pid,
        });
    }
    Ok(out)
}

pub fn create_profile(paths: &ExtPaths, name: &str) -> Result<ProfileTarget, String> {
    create_profile_with_publish(paths, name, crate::paths::rename_profile_noreplace)
}

fn create_profile_with_publish(
    paths: &ExtPaths,
    name: &str,
    publish: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<ProfileTarget, String> {
    use crate::paths::{real_directory_path, sync_profile_dir};
    use std::fs::{DirBuilder, OpenOptions};
    use std::io::{self, Write};
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);
    const INDEX: &str = "session_index.jsonl";
    const LOCK: &str = "session_index.jsonl.lock";
    let invalid =
        || io::Error::other("unsafe or incompatible canonical index/profile creation layout");
    let same = |a: &fs::Metadata, b: &fs::Metadata| a.dev() == b.dev() && a.ino() == b.ino();
    let regular = |meta: &fs::Metadata| -> io::Result<()> {
        if meta.is_file()
            && meta.uid() == current_uid()
            && meta.nlink() == 1
            && meta.mode() & 0o022 == 0
        {
            Ok(())
        } else {
            Err(invalid())
        }
    };
    let owned_dir = |path: &Path| -> io::Result<fs::Metadata> {
        real_directory_path(path)?;
        let meta = fs::symlink_metadata(path)?;
        if meta.is_dir() && meta.uid() == current_uid() && meta.mode() & 0o022 == 0 {
            Ok(meta)
        } else {
            Err(invalid())
        }
    };

    validate_profile_name(name)?;
    let profile_dir = paths.profiles_dir.join(name);
    let profile_home = profile_dir.join("home");
    let create = || -> io::Result<()> {
        // Do not adopt an existing name, even if its directory looks empty.
        real_directory_path(&paths.profiles_dir)?;
        real_directory_path(&paths.shared_home)?;
        ensure_private_dir(&paths.manager_dir).map_err(io::Error::other)?;
        ensure_private_dir(&paths.profiles_dir).map_err(io::Error::other)?;
        match fs::symlink_metadata(&profile_dir) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "profile already exists",
                ))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        match DirBuilder::new().mode(0o700).create(&paths.shared_home) {
            Ok(()) => sync_profile_dir(paths.shared_home.parent().ok_or_else(invalid)?)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        let shared = &paths.shared_home;
        let shared_before = owned_dir(shared)?;
        let parent_before = owned_dir(&paths.profiles_dir)?;
        let canonical = shared.join(LOCK);
        let index = shared.join(INDEX);
        let open = || {
            regular(&fs::symlink_metadata(&canonical)?)?;
            OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&canonical)
        };
        let lock = match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&canonical)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => open()?,
            Err(e) => return Err(e),
        };
        let verify_shared = || -> io::Result<()> {
            let named = fs::symlink_metadata(&canonical)?;
            let held = lock.metadata()?;
            regular(&named)?;
            regular(&held)?;
            if !same(&named, &held)
                || !same(&shared_before, &owned_dir(shared)?)
                || !same(&parent_before, &owned_dir(&paths.profiles_dir)?)
            {
                return Err(invalid());
            }
            match fs::symlink_metadata(&index) {
                Ok(meta) => regular(&meta),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            }
        };
        verify_shared()?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for official session index lock",
                    ))
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        verify_shared()?;
        lock.sync_all()?;
        sync_profile_dir(shared)?;

        // Dot-prefixed names cannot be resolved as normal profiles. An
        // interrupted creator may leave an unpublished stage; never adopt it
        // or remove an unknown stage. Only rename publishes the new name.
        let stage = paths.profiles_dir.join(format!(
            ".profile-create.{}.{}.{}.tmp",
            std::process::id(),
            crate::paths::now_millis(),
            STAGE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&stage)?;
        let stage_meta = owned_dir(&stage)?;
        let home = stage.join("home");
        DirBuilder::new().mode(0o700).create(&home)?;
        let home_meta = owned_dir(&home)?;
        std::os::unix::fs::symlink(&canonical, home.join(LOCK))?;
        std::os::unix::fs::symlink(&index, home.join(INDEX))?;
        let mut meta = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(stage.join("profile.meta"))?;
        meta.write_all(b"codex-manager-profile\n")?;
        meta.sync_all()?;
        let verify_profile = |dir: &Path| -> io::Result<()> {
            verify_shared()?;
            let home = dir.join("home");
            let dir_meta = owned_dir(dir)?;
            let current_home = owned_dir(&home)?;
            if !same(&stage_meta, &dir_meta)
                || !same(&home_meta, &current_home)
                || (dir_meta.mode() | current_home.mode()) & 0o077 != 0
            {
                return Err(invalid());
            }
            for (name, target) in [(LOCK, &canonical), (INDEX, &index)] {
                let alias = home.join(name);
                if fs::symlink_metadata(&alias)?.uid() != current_uid()
                    || fs::read_link(&alias)? != *target
                {
                    return Err(invalid());
                }
            }
            if !same(&fs::metadata(home.join(LOCK))?, &lock.metadata()?) {
                return Err(invalid());
            }
            let meta_path = dir.join("profile.meta");
            let named = fs::symlink_metadata(&meta_path)?;
            regular(&named)?;
            if !same(&named, &meta.metadata()?)
                || fs::read(&meta_path)? != b"codex-manager-profile\n"
            {
                return Err(invalid());
            }
            Ok(())
        };
        verify_profile(&stage)?;
        sync_profile_dir(&home)?;
        sync_profile_dir(&stage)?;
        publish(&stage, &profile_dir)?;
        sync_profile_dir(&paths.profiles_dir)?;
        verify_profile(&profile_dir)?;
        // Keep the native lock through final readback. No account or daemon
        // operation is involved in provisioning.
        drop(lock);
        Ok(())
    };
    create().map_err(|e| format!("cannot create profile '{name}': {e}"))?;
    Ok(ProfileTarget::Named {
        name: name.to_owned(),
        home: profile_home,
    })
}

pub fn rename_profile(paths: &ExtPaths, old_name: &str, new_name: &str) -> Result<(), String> {
    let old_target = resolve_profile(paths, old_name)?;
    if matches!(old_target, ProfileTarget::Default) {
        return Err("cannot rename the built-in 'default' profile".to_owned());
    }
    validate_profile_name(new_name)?;
    let new_dir = paths.profiles_dir.join(new_name);
    if fs::symlink_metadata(&new_dir).is_ok() {
        return Err(format!("target profile '{new_name}' already exists"));
    }
    let (status, _) = is_daemon_running(paths, &old_target);
    if status != "stopped" {
        return Err(format!(
            "profile '{old_name}' daemon state is '{status}' (not stopped); stop it before renaming"
        ));
    }
    let old_dir = paths.profiles_dir.join(old_name);
    fs::rename(&old_dir, &new_dir)
        .map_err(|e| format!("failed to rename profile '{old_name}' -> '{new_name}': {e}"))?;
    let meta_path = new_dir.join("profile.meta");
    atomic_write_private(&meta_path, b"codex-manager-profile\n", 0o600)?;
    if read_default_profile(paths)?.as_deref() == Some(old_name) {
        write_default_profile(paths, Some(new_name))?;
    }
    Ok(())
}

pub fn delete_profile(paths: &ExtPaths, name: &str) -> Result<(), String> {
    let target = resolve_profile(paths, name)?;
    if matches!(target, ProfileTarget::Default) {
        return Err("cannot delete the built-in 'default' profile".to_owned());
    }
    let (status, _) = is_daemon_running(paths, &target);
    if status != "stopped" {
        return Err(format!(
            "profile '{name}' daemon state is '{status}' (not stopped); stop it before deleting"
        ));
    }
    let profile_dir = paths.profiles_dir.join(name);
    fs::remove_dir_all(&profile_dir)
        .map_err(|e| format!("failed to remove profile '{name}': {e}"))?;
    if read_default_profile(paths)?.as_deref() == Some(name) {
        write_default_profile(paths, None)?;
    }
    Ok(())
}

pub fn merge_shared_extra_files(existing: Option<&str>, required: &str) -> String {
    let mut items: Vec<&str> = existing
        .unwrap_or("")
        .split(':')
        .filter(|s| !s.is_empty())
        .collect();
    if !items.contains(&required) {
        items.push(required);
    }
    items.join(":")
}

pub fn normalize_provider_name(provider: Option<&str>) -> Option<String> {
    let trimmed = provider?.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || matches!(trimmed, "openai" | "default" | "." | "..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

pub fn apply_profile_env(
    cmd: &mut Command,
    target: &ProfileTarget,
    paths: &ExtPaths,
    provider: Option<&str>,
) {
    match target {
        ProfileTarget::Default => {
            cmd.env_remove("CODEX_HOME");
            cmd.env_remove("CODEX_SHARED_HOME");
            cmd.env_remove("CODEX_SQLITE_HOME");
        }
        ProfileTarget::Named { home, .. } => {
            cmd.env("CODEX_HOME", home);
            cmd.env("CODEX_SHARED_HOME", &paths.shared_home);
            cmd.env("CODEX_SQLITE_HOME", &paths.shared_home);
            let mut merged = merge_shared_extra_files(
                env::var("CODEX_SHARED_EXTRA_FILES").ok().as_deref(),
                "hooks.json",
            );
            if let Some(prov) = normalize_provider_name(provider) {
                let extra = format!("{prov}.config.toml");
                let has_local_config =
                    require_owned_regular_file(&home.join(&extra), "profile provider config")
                        .is_ok();
                if !has_local_config && paths.shared_home.join(&extra).is_file() {
                    merged = merge_shared_extra_files(Some(&merged), &extra);
                }
            }
            cmd.env("CODEX_SHARED_EXTRA_FILES", merged);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::now_millis;
    use std::os::unix::fs::PermissionsExt;

    fn test_paths(prefix: &str) -> (PathBuf, ExtPaths) {
        let root =
            std::env::temp_dir().join(format!("{prefix}-{}-{}", std::process::id(), now_millis()));
        fs::create_dir_all(root.join(".codex")).unwrap();
        let paths = ExtPaths {
            prefix: root.join("usr"),
            tmpdir: root.join("tmp"),
            codex_bin: root.join("usr/bin/codex"),
            shared_home: root.join(".codex"),
            manager_dir: root.join(".local/share/codex/manager"),
            profiles_dir: root.join(".local/share/codex/manager/profiles"),
            default_profile_file: root.join(".local/share/codex/manager/default-profile"),
            sessions_dir: root.join(".local/state/codex/ext/sessions"),
            handoff_dir: root.join(".local/state/codex/ext/handoff"),
            notify_config_file: root.join(".config/codex/ext/notify.json"),
        };
        (root, paths)
    }

    fn assert_fresh_pair(paths: &ExtPaths, name: &str) {
        let dir = paths.profiles_dir.join(name);
        let home = dir.join("home");
        let lock = paths.shared_home.join("session_index.jsonl.lock");
        assert_eq!(
            fs::read_link(home.join("session_index.jsonl.lock")).unwrap(),
            lock
        );
        assert_eq!(
            fs::read_link(home.join("session_index.jsonl")).unwrap(),
            paths.shared_home.join("session_index.jsonl")
        );
        let canonical = fs::metadata(&lock).unwrap();
        let alias = fs::metadata(home.join("session_index.jsonl.lock")).unwrap();
        assert_eq!(
            (canonical.dev(), canonical.ino()),
            (alias.dev(), alias.ino())
        );
        assert_eq!(
            fs::read(dir.join("profile.meta")).unwrap(),
            b"codex-manager-profile\n"
        );
        assert!(resolve_profile(paths, name).is_ok());
    }

    #[test]
    fn v7_actual_creator_concurrency_native_lock_and_existing_refusal() {
        use std::fs::OpenOptions;
        use std::os::unix::fs::OpenOptionsExt;
        use std::sync::{Arc, Barrier};
        let (root, paths) = test_paths("cdx-v7-create");
        let barrier = Arc::new(Barrier::new(4));
        let b = barrier.clone();
        let canonical = paths.shared_home.join("session_index.jsonl.lock");
        let path = canonical.clone();
        let native = std::thread::spawn(move || {
            b.wait();
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(path)
                .unwrap();
            file.lock().unwrap();
            file.sync_all().unwrap();
            file.metadata().unwrap()
        });
        let mut children = Vec::new();
        for name in ["same", "same", "other"] {
            let b = barrier.clone();
            let p = paths.clone();
            children.push(std::thread::spawn(move || {
                b.wait();
                create_profile(&p, name)
            }));
        }
        let meta = native.join().unwrap();
        let results: Vec<_> = children.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(results[..2].iter().filter(|r| r.is_ok()).count(), 1);
        assert!(results[2].is_ok());
        assert_fresh_pair(&paths, "same");
        assert_fresh_pair(&paths, "other");
        let readback = fs::metadata(&canonical).unwrap();
        assert_eq!((meta.dev(), meta.ino()), (readback.dev(), readback.ino()));
        let old = paths.profiles_dir.join("legacy");
        fs::create_dir(&old).unwrap();
        assert!(create_profile(&paths, "legacy").is_err());
        assert!(fs::read_dir(&old).unwrap().next().is_none());
        // Force a competing empty publication at the exact commit point.
        let result = create_profile_with_publish(&paths, "racer", |from, to| {
            fs::create_dir(to)?;
            crate::paths::rename_profile_noreplace(from, to)
        });
        assert!(result.is_err());
        assert!(fs::read_dir(paths.profiles_dir.join("racer"))
            .unwrap()
            .next()
            .is_none());
        assert!(resolve_profile(&paths, "racer").is_err());
        assert!(paths.profiles_dir.read_dir().unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".profile-create.")));
        println!("named concurrent creators: same-name one complete publication, different names/native first lock stable, no empty-dir adoption");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn v7_actual_named_fresh_process_exit_at_commit() {
        const ENV: &str = "CODEX_TEST_V7_NAMED_EXIT";
        const ROOT: &str = "CODEX_TEST_V7_NAMED_ROOT";
        if let (Ok(stage), Some(root)) = (std::env::var(ENV), std::env::var_os(ROOT)) {
            let root = PathBuf::from(root);
            let mut paths = ExtPaths::from_env().unwrap();
            // Exact test-owned HOME was supplied by the spawning test.
            paths.shared_home = root.join(".codex");
            create_profile_with_publish(&paths, "fresh", |from, to| {
                if stage == "before" {
                    std::process::exit(37);
                }
                crate::paths::rename_profile_noreplace(from, to)?;
                std::process::exit(37)
            })
            .unwrap();
            unreachable!();
        }
        for stage in ["before", "after"] {
            let (root, paths) = test_paths("cdx-v7-crash");
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "profiles::tests::v7_actual_named_fresh_process_exit_at_commit",
                    "--nocapture",
                ])
                .env(ENV, stage)
                .env(ROOT, &root)
                .env("HOME", &root)
                .output()
                .unwrap();
            assert_eq!(child.status.code(), Some(37), "{child:?}");
            let canonical = paths.shared_home.join("session_index.jsonl.lock");
            let meta = fs::metadata(&canonical).unwrap();
            let stages: Vec<_> = fs::read_dir(&paths.profiles_dir)
                .unwrap()
                .filter_map(|p| {
                    let p = p.unwrap().path();
                    p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(".profile-create.")
                        .then_some(p)
                })
                .collect();
            if stage == "before" {
                assert!(!paths.profiles_dir.join("fresh").exists());
                assert_eq!(stages.len(), 1);
                assert!(resolve_profile(&paths, "fresh").is_err());
                create_profile(&paths, "fresh").unwrap();
            } else {
                assert_fresh_pair(&paths, "fresh");
                // A duplicate create must report existing, not overwrite or
                // claim that the original interrupted create succeeded.
                assert!(create_profile(&paths, "fresh").is_err());
                crate::paths::sync_profile_dir(&paths.profiles_dir).unwrap();
            }
            assert_fresh_pair(&paths, "fresh");
            for p in stages {
                assert!(p.is_dir());
            }
            let actual = fs::metadata(canonical).unwrap();
            assert_eq!((meta.dev(), meta.ino()), (actual.dev(), actual.ino()));
            println!("named fresh {stage}: exit37, unpublished stage preserved or complete pair, retry safe");
            let _ = fs::remove_dir_all(root);
        }
    }

    #[test]
    fn v7_invalid_canonical_lock_or_index_refuses_before_publication() {
        let (root, paths) = test_paths("cdx-v7-unsafe");
        let canonical = paths.shared_home.join("session_index.jsonl.lock");
        let wrong = root.join("wrong");
        fs::write(&wrong, b"keep").unwrap();
        std::os::unix::fs::symlink(&wrong, &canonical).unwrap();
        assert!(create_profile(&paths, "fresh").is_err());
        assert!(!paths.profiles_dir.join("fresh").exists());
        assert_eq!(fs::read(&wrong).unwrap(), b"keep");
        assert_eq!(fs::read_link(&canonical).unwrap(), wrong);
        fs::remove_file(&canonical).unwrap();
        fs::write(&canonical, b"untouched").unwrap();
        fs::set_permissions(&canonical, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(create_profile(&paths, "fresh").is_err());
        assert_eq!(fs::read(&canonical).unwrap(), b"untouched");
        fs::set_permissions(&canonical, fs::Permissions::from_mode(0o600)).unwrap();
        let index = paths.shared_home.join("session_index.jsonl");
        std::os::unix::fs::symlink(&wrong, &index).unwrap();
        assert!(create_profile(&paths, "fresh").is_err());
        assert_eq!(fs::read_link(&index).unwrap(), wrong);
        assert!(!paths.profiles_dir.join("fresh").exists());
        fs::remove_file(&index).unwrap();
        create_profile(&paths, "fresh").unwrap();
        assert_fresh_pair(&paths, "fresh");
        assert_eq!(fs::read(&canonical).unwrap(), b"untouched");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn profile_crud_and_meta_validation() {
        let (root, paths) = test_paths("cdx-prof");
        assert!(validate_profile_name("default").is_err());
        assert!(validate_profile_name("wrapper").is_err());
        assert!(validate_profile_name("../bad").is_err());
        assert!(validate_profile_name("szob-1").is_ok());

        let created = create_profile(&paths, "work").unwrap();
        assert_eq!(created.name(), "work");
        assert!(create_profile(&paths, "work").is_err());

        // Malformed metadata must fail closed
        let bad_dir = paths.profiles_dir.join("badmeta");
        fs::create_dir_all(bad_dir.join("home")).unwrap();
        atomic_write_private(&bad_dir.join("profile.meta"), b"invalid-header\n", 0o600).unwrap();
        assert!(resolve_profile(&paths, "badmeta").is_err());

        let bad_permissions = paths.profiles_dir.join("badpermissions");
        fs::create_dir_all(bad_permissions.join("home")).unwrap();
        atomic_write_private(
            &bad_permissions.join("profile.meta"),
            b"codex-manager-profile\n",
            0o600,
        )
        .unwrap();
        fs::set_permissions(&bad_permissions, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(resolve_profile(&paths, "badpermissions").is_err());
        fs::set_permissions(&bad_permissions, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(&bad_permissions).unwrap();

        let work_meta = paths.profiles_dir.join("work/profile.meta");
        for metadata in [
            b"codex-manager-profile-v1\nid\twork\n".as_slice(),
            b"codex-manager-profile-v2\n",
        ] {
            atomic_write_private(&work_meta, metadata, 0o600).unwrap();
            assert!(resolve_profile(&paths, "work").is_ok());
        }
        atomic_write_private(
            &bad_dir.join("profile.meta"),
            b"codex-manager-profile-v1\nid\twork\n",
            0o600,
        )
        .unwrap();
        assert!(resolve_profile(&paths, "badmeta").is_err());

        write_default_profile(&paths, Some("work")).unwrap();
        assert_eq!(
            read_default_profile(&paths).unwrap().as_deref(),
            Some("work")
        );

        rename_profile(&paths, "work", "work2").unwrap();
        assert_eq!(
            read_default_profile(&paths).unwrap().as_deref(),
            Some("work2")
        );
        assert!(resolve_profile(&paths, "work").is_err());
        assert!(resolve_profile(&paths, "work2").is_ok());

        let list = list_profiles(&paths, false).unwrap();
        let names: Vec<&str> = list.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["default", "work2"]);

        delete_profile(&paths, "work2").unwrap();
        assert_eq!(read_default_profile(&paths).unwrap(), None);

        assert_eq!(
            merge_shared_extra_files(Some("review.config.toml"), "hooks.json"),
            "review.config.toml:hooks.json"
        );
        assert_eq!(
            merge_shared_extra_files(Some("hooks.json:review.config.toml"), "hooks.json"),
            "hooks.json:review.config.toml"
        );
        assert_eq!(
            normalize_provider_name(Some(" chatgpt ")),
            Some("chatgpt".to_owned())
        );
        assert_eq!(normalize_provider_name(Some("openai")), None);
        assert_eq!(normalize_provider_name(Some("default")), None);
        assert_eq!(normalize_provider_name(Some("../evil")), None);
        assert_eq!(normalize_provider_name(Some("")), None);
        let _ = fs::remove_dir_all(&root);
    }
}
