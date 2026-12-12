//! One operator-selected, read-only directory capability. Every resolution
//! happens beneath its retained descriptor, never by a caller's host path.
use super::{
    pinned_read::{openat2, BENEATH, MAX_BYTES, NO_MAGICLINKS, NO_SYMLINKS, NO_XDEV},
    Action, Authority, Caller, ReadOptions,
};
use serde_json::{json, Map, Value};
use std::ffi::CStr;
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const REFERENCE: &str = "/__termux_codex_read_root__";
const RESOLUTION: u64 = BENEATH | NO_XDEV | NO_SYMLINKS | NO_MAGICLINKS;
const MAX_ENTRIES: usize = 128;
const MAX_PATH_BYTES: usize = 1024;
// Keep denied lookup results independent of the existence, type or reason
// for an object that has not passed the scoped file or directory checks.
const OBJECT_UNAVAILABLE: &str = "scoped object unavailable";

pub(super) struct ScopedRead {
    scope: PathBuf,
    root: File,
    uid: u32,
    dev: u64,
}

fn metadata(file: &File) -> Result<Metadata, &'static str> {
    file.metadata()
        .map_err(|_| "scoped descriptor metadata unavailable")
}

fn same_object(a: &Metadata, b: &Metadata) -> bool {
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

fn same_view(a: &Metadata, b: &Metadata) -> bool {
    same_object(a, b)
        && (
            a.len(),
            a.mtime(),
            a.mtime_nsec(),
            a.ctime(),
            a.ctime_nsec(),
        ) == (
            b.len(),
            b.mtime(),
            b.mtime_nsec(),
            b.ctime(),
            b.ctime_nsec(),
        )
}

impl ScopedRead {
    pub(super) fn open(scope: PathBuf, workspace: &Path) -> Result<Self, String> {
        let raw = workspace.to_str().ok_or("scoped root must be UTF-8")?;
        if !scope.is_absolute() || !absolute_components(raw) {
            return Err("scoped read requires an explicit absolute directory".into());
        }
        let root = openat2(
            libc::AT_FDCWD,
            workspace,
            libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
            NO_SYMLINKS | NO_MAGICLINKS,
        )
        .map_err(|e| format!("scoped root openat2: {e}"))?;
        let uid = unsafe { libc::geteuid() };
        let info = metadata(&root)?;
        let this = Self {
            scope,
            root,
            uid,
            dev: info.dev(),
        };
        this.check_root()?;
        // Probe all subtree resolution flags immediately. No fallback.
        let probe = this
            .resolve(Path::new("."))
            .map_err(|e| format!("scoped root confinement probe: {e}"))?;
        if !same_object(&info, &metadata(&probe)?) {
            return Err("scoped root identity changed".into());
        }
        // Admission also requires the root to be independently reopenable for
        // actual I/O; advertise nothing if procfd or read access is unavailable.
        this.reopen(&probe, &info).map_err(|_| OBJECT_UNAVAILABLE)?;
        Ok(this)
    }

    fn check_root(&self) -> Result<(), &'static str> {
        let info = metadata(&self.root)?;
        if !info.is_dir()
            || info.uid() != self.uid
            || info.mode() & 0o077 != 0
            || info.dev() != self.dev
        {
            return Err("scoped root must be a private, worker-owned directory");
        }
        Ok(())
    }

    fn resolve(&self, relative: &Path) -> io::Result<File> {
        openat2(
            self.root.as_raw_fd(),
            relative,
            libc::O_PATH | libc::O_CLOEXEC,
            RESOLUTION,
        )
    }

    fn permitted(&self, info: &Metadata) -> Result<(), &'static str> {
        let eligible =
            info.is_dir() || (info.is_file() && info.nlink() == 1 && info.len() <= MAX_BYTES);
        if info.dev() == self.dev && info.uid() == self.uid && eligible {
            Ok(())
        } else {
            Err(OBJECT_UNAVAILABLE)
        }
    }

    fn object(&self, request: &str) -> Result<(File, Metadata), &'static str> {
        self.check_root()?;
        let rel = relative_path(request)?;
        let path_fd = self.resolve(rel).map_err(|_| OBJECT_UNAVAILABLE)?;
        let info = metadata(&path_fd).map_err(|_| OBJECT_UNAVAILABLE)?;
        let io_fd = self
            .reopen(&path_fd, &info)
            .map_err(|_| OBJECT_UNAVAILABLE)?;
        Ok((io_fd, info))
    }

    // O_PATH identifies regular files/directories without opening devices,
    // FIFOs or other special nodes for I/O. /proc resolves our live descriptor,
    // not the caller's pathname; the successful I/O FD is checked anew.
    fn reopen(&self, path_fd: &File, original: &Metadata) -> io::Result<File> {
        self.permitted(original)
            .map_err(|_| io::ErrorKind::PermissionDenied)?;
        let flags = libc::O_CLOEXEC
            | libc::O_NONBLOCK
            | if original.is_dir() {
                libc::O_DIRECTORY
            } else {
                0
            };
        let io_fd = OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(format!("/proc/self/fd/{}", path_fd.as_raw_fd()))?;
        let found = io_fd.metadata()?;
        if self.permitted(&found).is_err()
            || !same_view(original, &found)
            || original.file_type() != found.file_type()
        {
            return Err(io::Error::other(OBJECT_UNAVAILABLE));
        }
        Ok(io_fd)
    }

    fn read_bytes(&self, io_fd: &File, before: &Metadata) -> Result<Vec<u8>, &'static str> {
        if !before.is_file() {
            return Err("scoped file read requires a regular file");
        }
        let mut bytes = vec![0; before.len() as usize];
        io_fd
            .read_exact_at(&mut bytes, 0)
            .map_err(|_| "scoped file read incomplete")?;
        let after = metadata(io_fd)?;
        self.permitted(&after)?;
        self.check_root()?;
        if !same_view(before, &after) {
            return Err("scoped file changed during read");
        }
        Ok(bytes)
    }

    fn list(&self, io_fd: File, before: &Metadata) -> Result<Value, &'static str> {
        if !before.is_dir() {
            return Err("scoped listing requires a directory");
        }
        let after_fd = io_fd
            .try_clone()
            .map_err(|_| "scoped directory descriptor unavailable")?;
        let mut directory = Directory::open(io_fd)?;
        let mut entries = Vec::new();
        let mut scanned = 0;
        while let Some(name) = directory.next_name()? {
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            scanned += 1;
            if scanned > MAX_ENTRIES {
                return Err("scoped directory exceeds the entry budget");
            }
            let Ok(name) = name.to_str() else { continue };
            if !visible_component(name) {
                continue;
            }
            // Directory entry type and spelling are not trusted. Re-resolve
            // each basename beneath this same checked directory descriptor.
            let fd = match openat2(
                after_fd.as_raw_fd(),
                Path::new(name),
                libc::O_PATH | libc::O_CLOEXEC,
                RESOLUTION,
            ) {
                Ok(fd) => fd,
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(libc::ENOENT | libc::ELOOP | libc::EXDEV)
                    ) =>
                {
                    continue
                }
                Err(_) => return Err("scoped directory entry could not be checked safely"),
            };
            let child = metadata(&fd)?;
            // Name and metadata require the same kernel read authorization as
            // content. Never I/O-open an object that failed O_PATH admission.
            match self.reopen(&fd, &child) {
                Ok(_) => entries.push((name.to_owned(), child.is_dir())),
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => continue,
                Err(_) => return Err("scoped directory entry could not be checked safely"),
            }
        }
        let after = metadata(&after_fd)?;
        self.permitted(&after)?;
        self.check_root()?;
        if !same_view(before, &after) {
            return Err("scoped directory changed during listing");
        }
        entries.sort_unstable();
        let data = json!({"entries":entries.into_iter().map(|(name, dir)| {
            json!({"fileName":name,"isDirectory":dir,"isFile":!dir})
        }).collect::<Vec<_>>()});
        if data.to_string().len() > MAX_BYTES as usize {
            return Err("scoped directory exceeds the response budget");
        }
        Ok(data)
    }
}

fn absolute_components(raw: &str) -> bool {
    raw.strip_prefix('/')
        .is_some_and(|p| !p.contains('\0') && p.split('/').all(|c| !matches!(c, "" | "." | "..")))
}

fn visible_component(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.chars().any(char::is_control)
}

fn relative_path(request: &str) -> Result<&Path, &'static str> {
    if request == REFERENCE {
        return Ok(Path::new("."));
    }
    let path = request
        .strip_prefix(REFERENCE)
        .filter(|p| {
            p.len() <= MAX_PATH_BYTES
                && p.strip_prefix('/')
                    .is_some_and(|tail| tail.split('/').all(visible_component))
        })
        .ok_or("only normalized paths inside the approved logical root can be read")?;
    Ok(Path::new(&path[1..]))
}

struct Directory(*mut libc::DIR);

impl Directory {
    fn open(fd: File) -> Result<Self, &'static str> {
        let raw = fd.into_raw_fd();
        let directory = unsafe { libc::fdopendir(raw) };
        if directory.is_null() {
            // fdopendir takes ownership only on success.
            drop(unsafe { File::from_raw_fd(raw) });
            Err("scoped directory cannot be opened for listing")
        } else {
            Ok(Self(directory))
        }
    }

    fn next_name(&mut self) -> Result<Option<&CStr>, &'static str> {
        // POSIX differentiates EOF from error through errno. The returned
        // name is borrowed only until the next call on this local stream.
        #[cfg(target_os = "android")]
        let errno = unsafe { libc::__errno() };
        #[cfg(target_os = "linux")]
        let errno = unsafe { libc::__errno_location() };
        unsafe {
            *errno = 0;
            let ent = libc::readdir(self.0);
            if ent.is_null() {
                return if *errno == 0 {
                    Ok(None)
                } else {
                    Err("scoped directory iteration failed")
                };
            }
            Ok(Some(CStr::from_ptr((*ent).d_name.as_ptr())))
        }
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        unsafe { libc::closedir(self.0) };
    }
}

impl Authority for ScopedRead {
    fn covers(&self, action: Action) -> bool {
        matches!(
            action,
            Action::ReadFile | Action::ReadDirectory | Action::GetMetadata
        )
    }

    fn backend(&self) -> Option<(&'static str, u64)> {
        Some(("local_scoped_read_root", MAX_BYTES))
    }

    fn catalog_reference(&self) -> Option<&str> {
        self.check_root().ok()?;
        Some(REFERENCE)
    }

    fn supports_expected_sha256(&self) -> bool {
        true
    }

    fn admit(
        &self,
        action: Action,
        params: &Map<String, Value>,
        caller: &Caller<'_>,
    ) -> Result<(), &'static str> {
        if !self.covers(action)
            || caller.scope != self.scope
            || caller.call_id.is_some()
            || caller.original_call_id.is_some()
        {
            return Err("scoped read requires the startup-approved profile and read-only action");
        }
        self.check_root()?;
        relative_path(params["path"].as_str().unwrap_or_default())?;
        Ok(())
    }

    fn invoke(
        &self,
        action: Action,
        params: Map<String, Value>,
        caller: &Caller<'_>,
    ) -> Result<Value, &'static str> {
        self.invoke_read(action, params, caller, ReadOptions::default())
    }

    fn invoke_read(
        &self,
        action: Action,
        params: Map<String, Value>,
        caller: &Caller<'_>,
        options: ReadOptions<'_>,
    ) -> Result<Value, &'static str> {
        self.admit(action, &params, caller)?;
        if action != Action::ReadFile && (options.text || options.expected_sha256.is_some()) {
            return Err("content options require a scoped file read");
        }
        let (io_fd, info) = self.object(params["path"].as_str().unwrap_or_default())?;
        match action {
            Action::ReadFile => {
                let bytes = self.read_bytes(&io_fd, &info)?;
                if options
                    .expected_sha256
                    .is_some_and(|expected| mcp_kit::sha256_hex(&bytes) != expected)
                {
                    return Err("scoped file does not match expected_sha256");
                }
                if options.text {
                    let text = std::str::from_utf8(&bytes)
                        .map_err(|_| "scoped file is not UTF-8; use base64")?;
                    Ok(json!({"text":text}))
                } else {
                    Ok(json!({"dataBase64":mcp_kit::base64_encode(&bytes)}))
                }
            }
            Action::ReadDirectory => self.list(io_fd, &info),
            Action::GetMetadata => {
                let millis = |time: io::Result<std::time::SystemTime>| {
                    time.ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .and_then(|d| u64::try_from(d.as_millis()).ok())
                        .unwrap_or(0)
                };
                // The native response reports byte size only for regular files.
                let size_bytes = info.is_file().then_some(info.len());
                Ok(json!({"createdAtMs":millis(info.created()),
                    "modifiedAtMs":millis(info.modified()),"sizeBytes":size_bytes,
                    "isDirectory":info.is_dir(),"isFile":info.is_file(),"isSymlink":false}))
            }
            _ => Err("no scoped mutation authority"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_reference_only_accepts_exact_namespace() {
        assert_eq!(relative_path(REFERENCE).unwrap(), Path::new("."));
        assert_eq!(
            relative_path(&format!("{REFERENCE}/a/b")).unwrap(),
            Path::new("a/b")
        );
        for path in [
            "/a".to_owned(),
            format!("{REFERENCE}/"),
            format!("{REFERENCE}-other/a"),
            format!("{REFERENCE}/a/../b"),
            format!("{REFERENCE}/a//b"),
            format!("{REFERENCE}/a/./b"),
            format!("{REFERENCE}/{}", "x".repeat(MAX_PATH_BYTES + 1)),
        ] {
            assert!(relative_path(&path).is_err(), "{path}");
        }
    }

    #[test]
    #[ignore = "requires an ordinary distinct /proc mount and openat2"]
    fn actual_root_resolver_rejects_cross_mount() {
        // Same syscall and flags as production, on existing kernel mount
        // metadata only. No new mount or elevated access for this diagnostic.
        let local = openat2(
            libc::AT_FDCWD,
            Path::new("/"),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
            NO_SYMLINKS | NO_MAGICLINKS,
        )
        .unwrap();
        assert_ne!(
            metadata(&local).unwrap().dev(),
            std::fs::metadata("/proc").unwrap().dev()
        );
        let error = openat2(
            local.as_raw_fd(),
            Path::new("proc"),
            libc::O_PATH | libc::O_CLOEXEC,
            RESOLUTION,
        )
        .expect_err("the kernel must reject a live mount transition");
        assert_eq!(error.raw_os_error(), Some(libc::EXDEV));
        println!("scoped native resolver returns EXDEV for existing mount transition");
    }
}
