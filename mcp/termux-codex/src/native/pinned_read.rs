//! One explicitly approved file, retained by the worker which actually reads it.
use super::{Action, Authority, Caller};
use serde_json::{json, Map, Value};
use std::ffi::{CString, OsStr};
use std::fs::{File, Metadata};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{FileExt, MetadataExt},
};
use std::path::{Component, Path, PathBuf};

pub(crate) const MAX_BYTES: u64 = 64 * 1024;

// Linux UAPI linux/openat2.h. Do not fall back to pathname validation followed
// by an unrestricted open if the kernel cannot enforce this resolution.
pub(super) const NO_XDEV: u64 = 0x01;
pub(super) const NO_MAGICLINKS: u64 = 0x02;
pub(super) const NO_SYMLINKS: u64 = 0x04;
pub(super) const BENEATH: u64 = 0x08;

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

pub(super) fn openat2(
    dir: RawFd,
    path: &Path,
    flags: libc::c_int,
    resolve: u64,
) -> io::Result<File> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let how = OpenHow {
        flags: flags as u64,
        mode: 0,
        resolve,
    };
    // SAFETY: CString is NUL-terminated; the C-layout arguments remain live
    // through the syscall; the successful returned descriptor is uniquely owned.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            dir,
            path.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd as RawFd) })
}

pub(crate) struct PinnedRead {
    scope: PathBuf,
    label: String,
    reference: Option<String>,
    file: File,
    uid: u32,
}

impl PinnedRead {
    pub(crate) fn open(
        scope: PathBuf,
        workspace: &Path,
        name: &Path,
        disclosure: Option<&OsStr>,
    ) -> Result<Self, String> {
        // Only an explicitly approved non-sensitive label, never the actual path.
        // The reserved absolute form keeps the official "path" argument schema.
        let reference = disclosure
            .map(|s| {
                s.to_str()
                    .filter(|name| {
                        !name.is_empty()
                            && name.len() <= 48
                            && name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    })
                    .map(|name| format!("/__termux_codex_pinned__/{name}"))
                    .ok_or("pinned read reference must be a non-sensitive alphanumeric label")
            })
            .transpose()?;

        if !scope.is_absolute()
            || !workspace.is_absolute()
            || !workspace
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
            || workspace.parent().is_none()
            || !matches!(
                (name.components().next(), name.components().nth(1)),
                (Some(Component::Normal(_)), None)
            )
            || name.file_name() != Some(name.as_os_str())
        {
            return Err(
                "pinned read requires absolute scope/private workspace and one basename".into(),
            );
        }
        let label = workspace
            .join(name)
            .into_os_string()
            .into_string()
            .map_err(|_| "pinned read path is not UTF-8")?;
        // Scope directory first: the operator's explicit workspace path is
        // resolved without symlinks/magic links; the approved member is then
        // opened beneath that exact directory descriptor on the same mount.
        let dir = openat2(
            libc::AT_FDCWD,
            workspace,
            libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
            NO_SYMLINKS | NO_MAGICLINKS,
        )
        .map_err(|e| format!("pinned read workspace openat2: {e}"))?;
        let uid = unsafe { libc::geteuid() };
        let dir_meta = dir
            .metadata()
            .map_err(|_| "pinned read workspace metadata unavailable")?;
        if dir_meta.uid() != uid || dir_meta.mode() & 0o077 != 0 {
            return Err("pinned read workspace must be private and owned by the worker".into());
        }
        let file = openat2(
            dir.as_raw_fd(),
            name,
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK,
            BENEATH | NO_SYMLINKS | NO_MAGICLINKS | NO_XDEV,
        )
        .map_err(|e| format!("pinned read file openat2: {e}"))?;
        let this = Self {
            scope,
            label,
            reference,
            file,
            uid,
        };
        this.metadata()?;
        Ok(this)
    }

    fn metadata(&self) -> Result<Metadata, &'static str> {
        let meta = self
            .file
            .metadata()
            .map_err(|_| "approved file metadata unavailable")?;
        if !meta.is_file() || meta.uid() != self.uid || meta.nlink() != 1 {
            return Err("approved object is not an owned single-link regular file");
        }
        if meta.len() > MAX_BYTES {
            return Err("approved file exceeds the 65536-byte read limit");
        }
        Ok(meta)
    }

    fn read(&self) -> Result<Vec<u8>, &'static str> {
        let before = self.metadata()?;
        // The exact kernel-pinned FD is both stat'ed and read. Even if it
        // grows after stat, the syscall buffer never includes extra bytes.
        let mut bytes = vec![0; before.len() as usize];
        self.file
            .read_exact_at(&mut bytes, 0)
            .map_err(|_| "approved file read incomplete")?;
        let after = self.metadata()?;
        if (
            before.len(),
            before.mtime(),
            before.mtime_nsec(),
            before.ctime(),
            before.ctime_nsec(),
        ) != (
            after.len(),
            after.mtime(),
            after.mtime_nsec(),
            after.ctime(),
            after.ctime_nsec(),
        ) {
            return Err("approved file changed while reading");
        }
        Ok(bytes)
    }
}

impl Authority for PinnedRead {
    fn covers(&self, action: Action) -> bool {
        action == Action::ReadFile
    }

    fn backend(&self) -> Option<(&'static str, u64)> {
        Some(("local_pinned_file", MAX_BYTES))
    }

    fn catalog_reference(&self) -> Option<&str> {
        let reference = self.reference.as_deref()?;
        self.metadata().ok()?;
        Some(reference)
    }

    fn invoke_text(
        &self,
        action: Action,
        params: Map<String, Value>,
        caller: &Caller<'_>,
    ) -> Result<Value, &'static str> {
        self.admit(action, &params, caller)?;
        let bytes = self.read()?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| "approved file is not UTF-8; omit format or use format=base64")?;
        Ok(json!({"text":text}))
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
            || !params["path"]
                .as_str()
                .is_some_and(|path| path == self.label || self.reference.as_deref() == Some(path))
        {
            return Err("only the startup-approved file and profile can be read");
        }
        Ok(())
    }

    fn invoke(
        &self,
        action: Action,
        params: Map<String, Value>,
        caller: &Caller<'_>,
    ) -> Result<Value, &'static str> {
        self.admit(action, &params, caller)?;
        let bytes = self.read()?;
        Ok(json!({"dataBase64":mcp_kit::base64_encode(&bytes)}))
    }
}
