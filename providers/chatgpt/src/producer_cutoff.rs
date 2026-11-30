//! A bounded, offline Core writer/source census for the activation owner.
//!
//! The cohort is the only durable boundary. The existing Core coordination
//! lock is held from the writer-name scan through the caller's atomic state
//! commit; this module neither creates Core locks nor changes Core files.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, BufRead, BufReader, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_THREADS: usize = 65_536;
const MAX_ENTRIES: usize = 131_072;
const MAX_DEPTH: usize = 16;
const MAX_HEADER: usize = 1024 * 1024;
const MAX_COMPRESSED_INPUT: u64 = 4 * 1024 * 1024;
const MAX_WINDOW_LOG: u32 = 23;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerCutoff {
    pub activation_id: String,
    pub sessions: (u64, u64),
    pub archived: (u64, u64),
    pub coordination: (u64, u64),
    pub prior_threads: Vec<String>,
}

impl ProducerCutoff {
    pub fn valid(&self) -> bool {
        activation_id(&self.activation_id)
            && [self.sessions, self.archived, self.coordination]
                .iter()
                .all(|&(dev, ino)| dev != 0 && ino != 0)
            && self.sessions != self.archived
            && self.prior_threads.len() <= MAX_THREADS
            && self.prior_threads.iter().all(|id| thread_id(id))
            && self.prior_threads.windows(2).all(|ids| ids[0] < ids[1])
    }

    /// Recheck physical scope before every new first admission. Existing exact
    /// Originals remain the responsibility of the persistent Original owner.
    pub fn validate_scope(&self, sqlite_home: &Path, sessions_root: &Path) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid("invalid producer cutoff"));
        }
        let scope = Scope::open(sqlite_home, sessions_root)?;
        if self.sessions != identity(&scope.sessions.metadata()?)
            || self.archived != identity(&scope.archived.metadata()?)
            || self.coordination != identity(&scope.coordination.metadata()?)
        {
            return Err(invalid("producer cutoff physical scope changed"));
        }
        Ok(())
    }

    /// Only canonical sources below the registered Core active/archive roots
    /// may be considered fresh. A broader sessions_root grants no extra area.
    pub fn contains_source(&self, sqlite_home: &Path, path: &Path) -> bool {
        if !self.valid()
            || !canonical_absolute(path)
            || fs::canonicalize(path).ok().as_deref() != Some(path)
        {
            return false;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        if rollout_ids(name).is_none() {
            return false;
        }
        ["sessions", "archived_sessions"].iter().any(|area| {
            path.strip_prefix(sqlite_home.join(area))
                .is_ok_and(|relative| relative.components().count() > 0)
        })
    }

    /// Only canonical Core thread identities belong to this census. A
    /// synthetic utility key or arbitrary token is never fresh by absence.
    pub fn allows_first_thread(&self, id: &str) -> bool {
        thread_id(id)
            && self
                .prior_threads
                .binary_search_by(|known| known.as_str().cmp(id))
                .is_err()
    }
}

/// The caller holds the existing activation and response-state locks first.
/// It must commit and fsync its one cohort inside `commit`, not after return.
pub fn with_capture<T>(
    sqlite_home: &Path,
    sessions_root: &Path,
    id: &str,
    commit: impl FnOnce(ProducerCutoff) -> io::Result<T>,
) -> io::Result<T> {
    capture(sqlite_home, sessions_root, id, CAPTURE_TIMEOUT, commit)
}

fn capture<T>(
    sqlite_home: &Path,
    sessions_root: &Path,
    id: &str,
    timeout: Duration,
    commit: impl FnOnce(ProducerCutoff) -> io::Result<T>,
) -> io::Result<T> {
    if !activation_id(id) {
        return Err(invalid("invalid activation identity"));
    }
    let deadline = Instant::now() + timeout;
    let scope = Scope::open(sqlite_home, sessions_root)?;
    exclusive(&scope.coordination, deadline)?;
    scope.check_paths(sqlite_home, sessions_root)?;
    let mut census = Census {
        deadline,
        entries: 0,
        threads: BTreeSet::new(),
    };
    // Already-owned writers may move/materialize files without taking a new
    // coordination lease. Their IDs therefore enter the boundary first. Core
    // Drop leaves a lock name in place while this exclusive lease is held.
    for name in names(&scope.writers, deadline)? {
        census.step()?;
        let text = name
            .to_str()
            .ok_or_else(|| invalid("unsupported writer name"))?;
        if text == ".coordination.lock" {
            continue;
        }
        let id = text
            .strip_suffix(".lock")
            .filter(|id| thread_id(id))
            .ok_or_else(|| invalid("unsupported writer name"))?;
        let file = open_at(&scope.writers, &name, 0)?;
        check_file(&file.metadata()?, false)?;
        census.insert(id)?;
    }
    census.scan(&scope.sessions, 0)?;
    census.scan(&scope.archived, 0)?;
    scope.check_paths(sqlite_home, sessions_root)?;
    census.check_time()?;
    let cutoff = ProducerCutoff {
        activation_id: id.to_owned(),
        sessions: identity(&scope.sessions.metadata()?),
        archived: identity(&scope.archived.metadata()?),
        coordination: identity(&scope.coordination.metadata()?),
        prior_threads: census.threads.into_iter().collect(),
    };
    if !cutoff.valid() {
        return Err(invalid("invalid producer cutoff"));
    }
    // `scope` (including the flock-bearing file) remains alive until after
    // the callback returns, even if the callback's state commit fails.
    let result = commit(cutoff);
    drop(scope);
    result
}

/// Prove the old AppHost cleanup owner released the exact existing profile
/// lease. Never manufacture a new lock file as evidence of old-owner exit.
pub fn lock_profile(profile: &Path) -> io::Result<File> {
    let (profile_dir, file) = profile_files(profile)?;
    exclusive(&file, Instant::now())?;
    let (current_dir, current) = profile_files(profile)?;
    if identity(&file.metadata()?) != identity(&current.metadata()?)
        || identity(&profile_dir.metadata()?) != identity(&current_dir.metadata()?)
    {
        return Err(invalid("profile lease identity changed"));
    }
    Ok(file)
}

/// Read-only activation-check metadata. Only absence yields None; unsafe
/// existing paths remain errors. This does not acquire or create a lease.
pub fn profile_lock_identity(profile: &Path) -> io::Result<Option<[u64; 2]>> {
    match profile_files(profile) {
        Ok((_, file)) => {
            let (dev, ino) = identity(&file.metadata()?);
            Ok(Some([dev, ino]))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn profile_files(profile: &Path) -> io::Result<(File, File)> {
    if !canonical_absolute(profile) {
        return Err(invalid("noncanonical profile path"));
    }
    // Match the AppHost owner's canonical parent, including Android platform
    // aliases, while refusing an alias at the actual profile or lease itself.
    let parent = profile
        .parent()
        .ok_or_else(|| invalid("missing profile parent"))?;
    let name = profile
        .file_name()
        .ok_or_else(|| invalid("missing profile name"))?;
    let profile = fs::canonicalize(parent)?.join(name);
    let profile_dir = open_dir(&profile)?;
    check_directory(&profile_dir.metadata()?)?;
    let mut lock_path = profile.as_os_str().to_owned();
    lock_path.push(".lock");
    let lock_path = PathBuf::from(lock_path);
    let file = open_file(&lock_path)?;
    check_file(&file.metadata()?, true)?;
    Ok((profile_dir, file))
}

struct Scope {
    home: File,
    root: File,
    sessions: File,
    archived: File,
    writers: File,
    coordination: File,
}

impl Scope {
    fn open(sqlite_home: &Path, sessions_root: &Path) -> io::Result<Self> {
        if !canonical_absolute(sqlite_home) || !canonical_absolute(sessions_root) {
            return Err(invalid("noncanonical producer scope"));
        }
        let home = open_dir(sqlite_home)?;
        check_directory(&home.metadata()?)?;
        let root = open_dir(sessions_root)?;
        check_directory(&root.metadata()?)?;
        if !["sessions", "archived_sessions"]
            .iter()
            .all(|area| sqlite_home.join(area).starts_with(sessions_root))
        {
            return Err(invalid(
                "producer source roots are outside the enrolled scope",
            ));
        }
        let sessions = open_at(&home, "sessions".as_ref(), libc::O_DIRECTORY)?;
        let archived = open_at(&home, "archived_sessions".as_ref(), libc::O_DIRECTORY)?;
        let writers = open_at(&home, "thread-writer-locks".as_ref(), libc::O_DIRECTORY)?;
        for dir in [&sessions, &archived, &writers] {
            check_directory(&dir.metadata()?)?;
        }
        let coordination = open_at(&writers, ".coordination.lock".as_ref(), 0)?;
        check_file(&coordination.metadata()?, false)?;
        Ok(Self {
            home,
            root,
            sessions,
            archived,
            writers,
            coordination,
        })
    }

    fn check_paths(&self, home: &Path, root: &Path) -> io::Result<()> {
        let current = Self::open(home, root)?;
        for (before, after) in [
            (&self.home, &current.home),
            (&self.root, &current.root),
            (&self.sessions, &current.sessions),
            (&self.archived, &current.archived),
            (&self.writers, &current.writers),
            (&self.coordination, &current.coordination),
        ] {
            if identity(&before.metadata()?) != identity(&after.metadata()?) {
                return Err(invalid("producer cutoff physical scope changed"));
            }
        }
        Ok(())
    }
}

struct Census {
    deadline: Instant,
    entries: usize,
    threads: BTreeSet<String>,
}

impl Census {
    fn check_time(&self) -> io::Result<()> {
        check_time(self.deadline)
    }

    fn step(&mut self) -> io::Result<()> {
        self.check_time()?;
        self.entries += 1;
        if self.entries > MAX_ENTRIES {
            return Err(invalid("producer census entry bound exceeded"));
        }
        Ok(())
    }

    fn insert(&mut self, id: &str) -> io::Result<()> {
        if !thread_id(id) {
            return Err(invalid("unsupported producer thread identity"));
        }
        self.threads.insert(id.to_owned());
        if self.threads.len() > MAX_THREADS {
            return Err(invalid("producer census thread bound exceeded"));
        }
        Ok(())
    }

    fn scan(&mut self, dir: &File, depth: usize) -> io::Result<()> {
        if depth > MAX_DEPTH {
            return Err(invalid("producer census depth bound exceeded"));
        }
        for name in names(dir, self.deadline)? {
            self.step()?;
            let entry = open_at(dir, &name, 0)?;
            let meta = entry.metadata()?;
            if meta.is_dir() {
                check_directory(&meta)?;
                self.scan(&entry, depth + 1)?;
                continue;
            }
            check_file(&meta, false)?;
            let text = name
                .to_str()
                .ok_or_else(|| invalid("unsupported source name"))?;
            let Some((logical, physical, compressed)) = rollout_ids(text) else {
                // Core temporary files are not canonical resume sources and
                // can never pass contains_source. A rollout-looking malformed
                // name is an unsupported source, not evidence of absence.
                if text.starts_with("rollout-") && !text.ends_with(".tmp") {
                    return Err(invalid("unsupported canonical rollout name"));
                }
                continue;
            };
            self.insert(logical)?;
            self.insert(physical)?;
            let saved_id = header_id(entry, compressed, self.deadline)?;
            self.insert(&saved_id)?;
        }
        Ok(())
    }
}

fn header_id(file: File, compressed: bool, deadline: Instant) -> io::Result<String> {
    let source = TimedReader {
        inner: file,
        deadline,
    };
    let reader: Box<dyn Read> = if compressed {
        let mut decoder = zstd::stream::read::Decoder::new(source.take(MAX_COMPRESSED_INPUT))?;
        decoder.window_log_max(MAX_WINDOW_LOG)?;
        Box::new(decoder)
    } else {
        Box::new(source)
    };
    let mut reader = BufReader::with_capacity(4096, reader);
    let mut line = Vec::new();
    loop {
        check_time(deadline)?;
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Err(invalid("incomplete producer SessionMeta header"));
        }
        let end = chunk.iter().position(|&byte| byte == b'\n');
        let count = end.map_or(chunk.len(), |n| n + 1);
        if line.len() + count > MAX_HEADER {
            return Err(invalid("producer SessionMeta header exceeds bound"));
        }
        line.extend_from_slice(&chunk[..count]);
        reader.consume(count);
        if end.is_some() {
            break;
        }
    }
    #[derive(Deserialize)]
    struct Header {
        #[serde(rename = "type")]
        kind: String,
        payload: Payload,
    }
    #[derive(Deserialize)]
    struct Payload {
        id: String,
    }
    let header: Header = serde_json::from_slice(&line)
        .map_err(|_| invalid("unsupported producer SessionMeta header"))?;
    if header.kind != "session_meta" || !thread_id(&header.payload.id) {
        return Err(invalid("unsupported producer SessionMeta identity"));
    }
    check_time(deadline)?;
    Ok(header.payload.id)
}

struct TimedReader<R> {
    inner: R,
    deadline: Instant,
}

impl<R: Read> Read for TimedReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        check_time(self.deadline)?;
        let count = self.inner.read(bytes)?;
        check_time(self.deadline)?;
        Ok(count)
    }
}

fn canonical_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
}

fn open_dir(path: &Path) -> io::Result<File> {
    open_path(path, true)
}

fn open_file(path: &Path) -> io::Result<File> {
    open_path(path, false)
}

fn open_path(path: &Path, directory: bool) -> io::Result<File> {
    if !canonical_absolute(path) {
        return Err(invalid("noncanonical producer path"));
    }
    let parts: Vec<_> = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    // Ancestors need search permission, not directory enumeration. Android
    // deliberately denies reading `/` even when our private descendant is
    // readable. O_PATH retains the no-symlink walk without requiring that
    // extra permission; the actual target still opens for reading/locking.
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(
            libc::O_DIRECTORY
                | libc::O_NOFOLLOW
                | libc::O_CLOEXEC
                | if parts.is_empty() { 0 } else { libc::O_PATH },
        )
        .open("/")?;
    for (index, name) in parts.iter().enumerate() {
        let flags = if index + 1 < parts.len() {
            libc::O_PATH | libc::O_DIRECTORY
        } else if directory {
            libc::O_DIRECTORY
        } else {
            0
        };
        file = open_at(&file, name, flags)?;
    }
    Ok(file)
}

fn open_at(dir: &File, name: &std::ffi::OsStr, access_flags: libc::c_int) -> io::Result<File> {
    let name = CString::new(name.as_bytes()).map_err(|_| invalid("invalid source name"))?;
    let flags =
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK | access_flags;
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn names(dir: &File, deadline: Instant) -> io::Result<Vec<std::ffi::OsString>> {
    // Linux and Android expose the pinned directory through this descriptor;
    // entry opens still use openat(O_NOFOLLOW), never the mutable public path.
    let entries = fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))?;
    let mut names = Vec::new();
    for entry in entries {
        check_time(deadline)?;
        if names.len() >= MAX_ENTRIES {
            return Err(invalid("producer census directory bound exceeded"));
        }
        names.push(entry?.file_name());
    }
    names.sort();
    Ok(names)
}

fn check_directory(meta: &Metadata) -> io::Result<()> {
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return Err(invalid("unsafe producer directory"));
    }
    Ok(())
}

fn check_file(meta: &Metadata, private: bool) -> io::Result<()> {
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & if private { 0o077 } else { 0o022 } != 0
    {
        return Err(invalid("unsafe producer file"));
    }
    Ok(())
}

fn identity(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

fn exclusive(file: &File, deadline: Instant) -> io::Result<()> {
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::WouldBlock && error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
        check_time(deadline)?;
        std::thread::sleep(
            Duration::from_millis(10).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

fn check_time(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "producer cutoff deadline exceeded",
        ))
    } else {
        Ok(())
    }
}

fn activation_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn thread_id(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
}

fn rollout_ids(name: &str) -> Option<(&str, &str, bool)> {
    let compressed = name.ends_with(".zst");
    let plain = name.strip_suffix(".zst").unwrap_or(name);
    let value = plain.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let stamp = value.get(..19)?;
    if !timestamp(stamp) || value.get(19..20)? != "-" {
        return None;
    }
    let ids = value.get(20..)?;
    let (logical, physical) = ids.split_once('_').unwrap_or((ids, ids));
    (thread_id(logical) && thread_id(physical)).then_some((logical, physical, compressed))
}

fn timestamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 19
        || !bytes.iter().enumerate().all(|(i, byte)| match i {
            4 | 7 | 13 | 16 => *byte == b'-',
            10 => *byte == b'T',
            _ => byte.is_ascii_digit(),
        })
    {
        return false;
    }
    let number = |start, end| value[start..end].parse::<u32>().unwrap_or(u32::MAX);
    let year = number(0, 4);
    let month = number(5, 7);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&number(8, 10))
        && number(11, 13) < 24
        && number(14, 16) < 60
        && number(17, 19) < 60
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};

    const ACTIVATION: &str = "0123456789abcdef0123456789abcdef";
    const FIRST: &str = "019a0000-0000-7000-8000-000000000001";
    const SECOND: &str = "019a0000-0000-7000-8000-000000000002";
    const THIRD: &str = "019a0000-0000-7000-8000-000000000003";
    const FOURTH: &str = "019a0000-0000-7000-8000-000000000004";
    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "provider-cutoff-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            for area in [
                "sessions",
                "archived_sessions",
                "thread-writer-locks",
                "profile",
            ] {
                fs::create_dir(path.join(area)).unwrap();
                fs::set_permissions(path.join(area), fs::Permissions::from_mode(0o700)).unwrap();
            }
            for lock in ["thread-writer-locks/.coordination.lock", "profile.lock"] {
                fs::write(path.join(lock), []).unwrap();
                fs::set_permissions(path.join(lock), fs::Permissions::from_mode(0o600)).unwrap();
            }
            Self(path)
        }
        fn capture(&self) -> ProducerCutoff {
            with_capture(&self.0, &self.0, ACTIVATION, Ok).unwrap()
        }
        fn rollout(
            &self,
            area: &str,
            logical: &str,
            physical: Option<&str>,
            saved: &str,
            compressed: bool,
        ) -> PathBuf {
            let ids = physical.map_or_else(|| logical.to_owned(), |id| format!("{logical}_{id}"));
            let path = self.0.join(area).join(format!(
                "rollout-2026-11-30T10-11-12-{ids}.jsonl{}",
                if compressed { ".zst" } else { "" }
            ));
            let header = format!(
                "{{\"timestamp\":\"2026-11-30T10:11:12Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{saved}\",\"private_content\":\"never emitted\"}}}}\n"
            );
            let bytes = if compressed {
                zstd::stream::encode_all(header.as_bytes(), 3).unwrap()
            } else {
                header.into_bytes()
            };
            fs::write(&path, bytes).unwrap();
            path
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn search_only_ancestors_allow_census_and_profile_but_never_symlink_traversal() {
        let parent = Fixture::new();
        let mut f = Fixture::new();
        let nested = parent.0.join("core");
        fs::rename(&f.0, &nested).unwrap();
        f.0 = nested;
        f.rollout("sessions", FIRST, None, FIRST, false);
        let alias = parent.0.join("alias");
        symlink(&f.0, &alias).unwrap();
        fs::set_permissions(&parent.0, fs::Permissions::from_mode(0o100)).unwrap();
        let parent_read = fs::read_dir(&parent.0);
        let cutoff = with_capture(&f.0, &f.0, ACTIVATION, Ok);
        let profile = lock_profile(&f.0.join("profile"));
        let alias_read = open_dir(&alias.join("sessions"));
        // Restore the disposable ancestor before assertions or fixture Drop.
        fs::set_permissions(&parent.0, fs::Permissions::from_mode(0o700)).unwrap();
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(
                parent_read.unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        assert_eq!(cutoff.unwrap().prior_threads, [FIRST]);
        assert!(profile.is_ok());
        assert!(alias_read.is_err());
    }

    #[test]
    fn census_includes_writer_logical_physical_and_saved_ids() {
        let f = Fixture::new();
        fs::write(f.0.join(format!("thread-writer-locks/{FOURTH}.lock")), []).unwrap();
        f.rollout("sessions", FIRST, Some(SECOND), THIRD, false);
        f.rollout("archived_sessions", SECOND, None, SECOND, true);
        let cutoff = f.capture();
        assert_eq!(cutoff.prior_threads, [FIRST, SECOND, THIRD, FOURTH]);
        assert!(cutoff.valid());
        assert!(!cutoff.allows_first_thread(SECOND));
        assert!(!cutoff.allows_first_thread("unregistered"));
        assert!(!cutoff.allows_first_thread(&format!("memory:{}", "a".repeat(64))));
        assert!(!cutoff.allows_first_thread(&THIRD.to_ascii_uppercase()));
        assert!(cutoff.allows_first_thread("019a0000-0000-7000-8000-000000000005"));
        cutoff.validate_scope(&f.0, &f.0).unwrap();
    }

    #[test]
    fn coordination_is_held_through_commit_and_released_on_error() {
        let f = Fixture::new();
        let other = open_file(&f.0.join("thread-writer-locks/.coordination.lock")).unwrap();
        let error = with_capture(&f.0, &f.0, ACTIVATION, |_| {
            assert!(exclusive(&other, Instant::now()).is_err());
            Err::<(), _>(io::Error::other("simulated state commit failure"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "simulated state commit failure");
        exclusive(&other, Instant::now()).unwrap();
    }

    #[test]
    fn an_existing_writer_move_is_covered_by_lease_first_boundary() {
        let f = Fixture::new();
        let source = f.rollout("sessions", FIRST, None, FIRST, false);
        fs::write(f.0.join(format!("thread-writer-locks/{FIRST}.lock")), []).unwrap();
        with_capture(&f.0, &f.0, ACTIVATION, |cutoff| {
            // Core already owns this writer and can move it while coordination
            // is held. The captured writer ID survives either source position.
            fs::rename(
                &source,
                f.0.join("archived_sessions")
                    .join(source.file_name().unwrap()),
            )?;
            assert!(!cutoff.allows_first_thread(FIRST));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn capture_timeout_never_calls_commit() {
        let f = Fixture::new();
        let lock = open_file(&f.0.join("thread-writer-locks/.coordination.lock")).unwrap();
        exclusive(&lock, Instant::now()).unwrap();
        let started = Instant::now();
        let result: io::Result<()> =
            capture(&f.0, &f.0, ACTIVATION, Duration::from_millis(20), |_| {
                panic!("contended census must not commit")
            });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn invalid_headers_and_symlinks_never_call_commit() {
        for bytes in [
            b"".as_slice(),
            b"{}\n",
            b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"invalid\"}}\n",
            b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\",\"id\":\"y\"}}\n",
        ] {
            let f = Fixture::new();
            let source = f.rollout("sessions", FIRST, None, FIRST, false);
            fs::write(source, bytes).unwrap();
            assert!(
                with_capture::<()>(&f.0, &f.0, ACTIVATION, |_| panic!("bad source committed"))
                    .is_err()
            );
        }
        let f = Fixture::new();
        symlink(&f.0, f.0.join("sessions/alias")).unwrap();
        assert!(with_capture::<()>(&f.0, &f.0, ACTIVATION, |_| panic!(
            "symlink source committed"
        ))
        .is_err());
    }

    #[test]
    fn bounded_header_and_compressed_input_fail_closed() {
        let f = Fixture::new();
        let source = f.rollout("sessions", FIRST, None, FIRST, false);
        fs::write(&source, vec![b' '; MAX_HEADER + 1]).unwrap();
        assert!(with_capture::<()>(&f.0, &f.0, ACTIVATION, |_| panic!(
            "oversize header committed"
        ))
        .is_err());
        fs::remove_file(source).unwrap();
        let compressed = f.rollout("sessions", FIRST, None, FIRST, true);
        let valid = fs::read(&compressed).unwrap();
        let mut bytes = 0x184d_2a50u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&(MAX_COMPRESSED_INPUT as u32).to_le_bytes());
        bytes.resize(8 + MAX_COMPRESSED_INPUT as usize, 0);
        bytes.extend(valid);
        fs::write(compressed, bytes).unwrap();
        assert!(with_capture::<()>(&f.0, &f.0, ACTIVATION, |_| panic!(
            "oversize compressed input committed"
        ))
        .is_err());
    }

    #[test]
    fn zstd_window_limit_is_enforced() {
        let f = Fixture::new();
        let source = f.rollout("sessions", FIRST, None, FIRST, true);
        let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
        encoder.window_log(MAX_WINDOW_LOG + 1).unwrap();
        encoder
            .write_all(
                format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{FIRST}\"}}}}\n")
                    .as_bytes(),
            )
            .unwrap();
        fs::write(source, encoder.finish().unwrap()).unwrap();
        assert!(with_capture::<()>(&f.0, &f.0, ACTIVATION, |_| panic!(
            "oversize zstd window committed"
        ))
        .is_err());
    }

    #[test]
    fn scope_replacement_and_outside_sources_cannot_gain_admission() {
        let f = Fixture::new();
        let source = f.rollout("sessions", FIRST, None, FIRST, false);
        let cutoff = f.capture();
        assert!(cutoff.contains_source(&f.0, &source));
        let outside = f.0.join(source.file_name().unwrap());
        fs::copy(&source, &outside).unwrap();
        assert!(!cutoff.contains_source(&f.0, &outside));
        let alias =
            f.0.join("archived_sessions")
                .join(source.file_name().unwrap());
        symlink(&source, &alias).unwrap();
        assert!(!cutoff.contains_source(&f.0, &alias));
        fs::remove_file(alias).unwrap();
        let lock = f.0.join("thread-writer-locks/.coordination.lock");
        fs::rename(&lock, lock.with_extension("retained")).unwrap();
        fs::write(&lock, []).unwrap();
        assert!(cutoff.validate_scope(&f.0, &f.0).is_err());
    }

    #[test]
    fn retained_scope_fds_detect_directory_or_coordinator_replacement() {
        for area in ["sessions", "archived_sessions", "thread-writer-locks"] {
            let f = Fixture::new();
            let scope = Scope::open(&f.0, &f.0).unwrap();
            fs::rename(f.0.join(area), f.0.join(format!("retained-{area}"))).unwrap();
            fs::create_dir(f.0.join(area)).unwrap();
            if area == "thread-writer-locks" {
                fs::write(f.0.join(area).join(".coordination.lock"), []).unwrap();
            }
            assert!(scope.check_paths(&f.0, &f.0).is_err());
        }
        let f = Fixture::new();
        let root = Fixture::new();
        let nested = root.0.join("home");
        fs::create_dir(&nested).unwrap();
        for area in ["sessions", "archived_sessions", "thread-writer-locks"] {
            fs::rename(f.0.join(area), nested.join(area)).unwrap();
        }
        let scope = Scope::open(&nested, &nested).unwrap();
        fs::rename(&nested, root.0.join("retained-home")).unwrap();
        fs::create_dir(&nested).unwrap();
        for area in ["sessions", "archived_sessions", "thread-writer-locks"] {
            fs::rename(root.0.join("retained-home").join(area), nested.join(area)).unwrap();
        }
        // Child inodes stayed the same, but their registered home was replaced.
        assert!(scope.check_paths(&nested, &nested).is_err());
    }

    #[test]
    fn profile_proof_requires_existing_exact_private_lock_and_releases_ownership() {
        let f = Fixture::new();
        let profile = f.0.join("profile");
        let lock_path = f.0.join("profile.lock");
        let original = identity(&fs::metadata(&lock_path).unwrap());
        assert_eq!(
            profile_lock_identity(&profile).unwrap(),
            Some([original.0, original.1])
        );
        let lease = lock_profile(&profile).unwrap();
        assert_eq!(identity(&lease.metadata().unwrap()), original);
        assert!(lock_profile(&profile).is_err());
        drop(lease);
        assert!(lock_profile(&profile).is_ok());
        fs::remove_file(&lock_path).unwrap();
        assert!(lock_profile(&profile).is_err());
        assert_eq!(profile_lock_identity(&profile).unwrap(), None);
        assert!(!lock_path.exists());
        fs::write(&lock_path, []).unwrap();
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(lock_profile(&profile).is_err());
        assert!(profile_lock_identity(&profile).is_err());
    }

    #[test]
    fn profile_parent_alias_preserves_identity_but_profile_or_lease_alias_does_not() {
        let f = Fixture::new();
        let holder = Fixture::new();
        let alias = holder.0.join("platform-parent");
        symlink(&f.0, &alias).unwrap();
        let expected = profile_lock_identity(&f.0.join("profile")).unwrap();
        assert_eq!(
            profile_lock_identity(&alias.join("profile")).unwrap(),
            expected
        );
        assert!(lock_profile(&alias.join("profile")).is_ok());
        let profile_alias = f.0.join("profile-alias");
        symlink(f.0.join("profile"), &profile_alias).unwrap();
        assert!(profile_lock_identity(&profile_alias).is_err());
        fs::rename(f.0.join("profile.lock"), f.0.join("retained.lock")).unwrap();
        symlink(f.0.join("retained.lock"), f.0.join("profile.lock")).unwrap();
        assert!(profile_lock_identity(&f.0.join("profile")).is_err());
    }

    #[test]
    fn serialized_cutoff_rejects_unsorted_duplicate_or_unbounded_identity() {
        let f = Fixture::new();
        let mut cutoff = f.capture();
        cutoff.prior_threads = vec![SECOND.to_owned(), FIRST.to_owned()];
        assert!(!cutoff.valid());
        cutoff.prior_threads = vec![FIRST.to_owned(), FIRST.to_owned()];
        assert!(!cutoff.valid());
        cutoff.prior_threads = vec!["arbitrary_old_id".to_owned()];
        assert!(!cutoff.valid());
        cutoff.prior_threads.clear();
        cutoff.activation_id.push('0');
        assert!(!cutoff.valid());
        assert!(rollout_ids(&format!("rollout-2026-02-30T10-11-12-{FIRST}.jsonl")).is_none());
    }
}
