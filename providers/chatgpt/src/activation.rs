//! Offline CLI adapter for the existing supervisor transaction and response
//! state owner. This module owns no journal, census, service or Native work.
use crate::config::ProviderConfig;
use crate::error::{ProviderError, Result};
use crate::session::{CutoffAction, ResponseThreadMap, ACTIVATION_FENCE_VERSION};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

fn arguments_invalid() -> ProviderError {
    ProviderError::bad_request(
        "provider_arguments_invalid",
        "invalid or repeated activation-cutoff argument",
    )
}
fn refused(message: impl Into<String>) -> ProviderError {
    ProviderError::unavailable("provider_activation_cutoff_unavailable", message)
}
fn hexadecimal(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Default)]
pub(crate) struct Arguments {
    mode: Option<CutoffAction>,
    fd: Option<i32>,
    id: Option<String>,
    route: Option<String>,
    digest: Option<String>,
}
impl Arguments {
    pub(crate) fn consume(&mut self, args: &[String]) -> Result<usize> {
        let value = args.get(1).ok_or_else(arguments_invalid)?;
        match args.first().map(String::as_str) {
            Some("--mode") if self.mode.is_none() => {
                self.mode = Some(match value.as_str() {
                    "prepare" => CutoffAction::Prepare,
                    "inspect" => CutoffAction::Inspect,
                    "restore" => CutoffAction::Restore,
                    _ => return Err(arguments_invalid()),
                });
            }
            Some("--activation-fd") if self.fd.is_none() => {
                self.fd = Some(
                    value
                        .parse::<i32>()
                        .ok()
                        .filter(|fd| *fd >= 0)
                        .ok_or_else(arguments_invalid)?,
                );
            }
            Some("--activation-id") if self.id.is_none() && hexadecimal(value, 32) => {
                self.id = Some(value.clone())
            }
            Some("--producer-route") if self.route.is_none() && crate::producer::token(value) => {
                self.route = Some(value.clone())
            }
            Some("--expected-state-digest") if self.digest.is_none() && hexadecimal(value, 64) => {
                self.digest = Some(value.clone())
            }
            _ => return Err(arguments_invalid()),
        }
        Ok(2)
    }

    fn finish(self) -> Result<Request> {
        Ok(Request {
            action: self.mode.ok_or_else(arguments_invalid)?,
            fd: self.fd.ok_or_else(arguments_invalid)?,
            id: self.id.ok_or_else(arguments_invalid)?,
            route: self.route.ok_or_else(arguments_invalid)?,
            digest: self.digest.ok_or_else(arguments_invalid)?,
        })
    }
}
struct Request {
    action: CutoffAction,
    fd: i32,
    id: String,
    route: String,
    digest: String,
}

pub(crate) struct InstalledImage {
    pub executable: PathBuf,
    pub version: String,
    pub image_digest: String,
}

/// Both normal installed admission and the offline CLI use the running
/// executable's immutable generation path and actual image bytes.
pub(crate) fn installed_image(home: &Path) -> Result<InstalledImage> {
    let failure = |error: io::Error| {
        ProviderError::unavailable("provider_activation_fence_unavailable", error.to_string())
    };
    let generations = home.join(".local/lib/codex/providers/chatgpt/generations");
    let directory = fs::symlink_metadata(&generations).map_err(failure)?;
    if !directory.is_dir() || directory.uid() != unsafe { libc::geteuid() } {
        return Err(failure(io::Error::other(
            "unsafe installed generations directory",
        )));
    }
    let generations = generations.canonicalize().map_err(failure)?;
    let executable = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(failure)?;
    let version = executable
        .strip_prefix(&generations)
        .ok()
        .and_then(|path| {
            let mut parts = path.components();
            let version = parts.next()?.as_os_str().to_str()?;
            (parts.next()?.as_os_str() == "chatgpt-provider"
                && parts.next().is_none()
                && !version.is_empty()
                && version.len() <= 64
                && version.as_bytes()[0].is_ascii_alphanumeric()
                && version
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte)))
            .then_some(version.to_owned())
        })
        .ok_or_else(|| {
            failure(io::Error::other(
                "offline activation requires an immutable installed Provider generation",
            ))
        })?;
    let named = fs::symlink_metadata(&executable).map_err(failure)?;
    let image = File::open("/proc/self/exe").map_err(failure)?;
    let actual = image.metadata().map_err(failure)?;
    if !named.is_file()
        || named.uid() != unsafe { libc::geteuid() }
        || named.mode() & 0o111 == 0
        || named.mode() & 0o022 != 0
        || identity(&named) != identity(&actual)
    {
        return Err(failure(io::Error::other(
            "running Provider image identity changed",
        )));
    }
    let mut bytes = Vec::new();
    image
        .take(134_217_729)
        .read_to_end(&mut bytes)
        .map_err(failure)?;
    if bytes.len() > 134_217_728 {
        return Err(failure(io::Error::other(
            "Provider executable exceeds bound",
        )));
    }
    let image_digest = crate::session::sha256_bytes(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(InstalledImage {
        executable,
        version,
        image_digest,
    })
}

fn identity(metadata: &fs::Metadata) -> [u64; 2] {
    [metadata.dev(), metadata.ino()]
}
fn private_file(file: &File) -> io::Result<fs::Metadata> {
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::other("unsafe activation owner file"));
    }
    Ok(metadata)
}
fn open_private(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    private_file(&file)?;
    Ok(file)
}

/// fdinfo describes the lock held by this open file description, including
/// an inherited description after its parent exits. Acquiring a new flock
/// here would turn an unlocked descriptor into fabricated handoff evidence.
fn owns_exclusive(file: &File) -> io::Result<bool> {
    let inode = file.metadata()?.ino().to_string();
    let mut info = String::new();
    File::open(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?
        .take(8193)
        .read_to_string(&mut info)?;
    if info.len() > 8192 {
        return Err(io::Error::other(
            "activation descriptor information exceeds bound",
        ));
    }
    Ok(info.lines().any(|line| {
        let parts: Vec<_> = line.split_whitespace().collect();
        parts.len() == 9
            && parts[0] == "lock:"
            && parts[2] == "FLOCK"
            && parts[3] == "ADVISORY"
            && parts[4] == "WRITE"
            && parts[6].rsplit(':').next() == Some(inode.as_str())
            && parts[7] == "0"
            && parts[8] == "EOF"
    }))
}

struct Handoff {
    activation: File,
    path: PathBuf,
    marker: Value,
}
impl Handoff {
    fn acquire(home: &Path, request: &Request, image: &InstalledImage) -> Result<Self> {
        let root = home
            .join(".local/lib/codex/providers/chatgpt")
            .canonicalize()
            .map_err(|error| refused(error.to_string()))?;
        let path = root.join(".activation.lock");
        let raw = unsafe { libc::fcntl(request.fd, libc::F_DUPFD_CLOEXEC, 3) };
        if raw < 0 {
            return Err(refused("activation descriptor is unavailable"));
        }
        let activation = unsafe { File::from_raw_fd(raw) };
        let metadata = private_file(&activation).map_err(|error| refused(error.to_string()))?;
        let independent = open_private(&path).map_err(|error| refused(error.to_string()))?;
        if identity(&metadata)
            != identity(
                &independent
                    .metadata()
                    .map_err(|error| refused(error.to_string()))?,
            )
            || !owns_exclusive(&activation).map_err(|error| refused(error.to_string()))?
        {
            return Err(refused(
                "passed descriptor does not own the canonical activation lease",
            ));
        }
        let locked = unsafe { libc::flock(independent.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
        if locked == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::EWOULDBLOCK) {
            return Err(refused("exclusive activation handoff is unconfirmed"));
        }
        drop(independent);
        let marker_path =
            home.join(".local/state/codex/services/chatgpt-provider/active-generation.json");
        let mut bytes = Vec::new();
        open_private(&marker_path)
            .map_err(|error| refused(error.to_string()))?
            .take(8193)
            .read_to_end(&mut bytes)
            .map_err(|error| refused(error.to_string()))?;
        if bytes.len() > 8192 {
            return Err(refused("activation receipt exceeds bound"));
        }
        let marker = crate::producer::strict_json(&bytes)
            .map_err(|_| refused("invalid activation receipt"))?;
        if std::env::current_exe()
            .and_then(|path| path.canonicalize())
            .ok()
            .as_ref()
            != Some(&image.executable)
        {
            return Err(refused("running Provider generation path changed"));
        }
        let stage = marker["stage"].as_str();
        let stage_allowed = match request.action {
            CutoffAction::Prepare => stage == Some("cohort_preparing"),
            CutoffAction::Inspect => matches!(
                stage,
                Some("cohort_preparing" | "prepared" | "rollback_verified" | "restoring")
            ),
            CutoffAction::Restore => stage == Some("restoring"),
        };
        let cutover = &marker["cutover"];
        let after = &cutover["after"];
        if marker["component"] != "providers/chatgpt"
            || marker["activation_fence_version"] != ACTIVATION_FENCE_VERSION
            || marker["activation_id"] != request.id
            || marker["phase"] != "pending"
            || marker["legacy"] != true
            || !stage_allowed
            || cutover["producer_route"] != request.route
            || !cutover.as_object().is_some_and(|value| {
                value.len() == 4
                    && ["producer_route", "profile_lock", "cutoff_digest", "after"]
                        .iter()
                        .all(|key| value.contains_key(*key))
            })
            || (!cutover["cutoff_digest"].is_null()
                && !cutover["cutoff_digest"]
                    .as_str()
                    .is_some_and(|value| hexadecimal(value, 64)))
            || (cutover["cutoff_digest"].is_null() != after.is_null())
            || (!after.is_null() && !after.is_object())
            || marker["snapshot"]["state_digest"] != request.digest
            || marker["snapshot"]["disk_schema"] != 3
            || !["target", "rollback"].iter().any(|key| {
                marker[*key]["version"] == image.version
                    && marker[*key]["sha256"] == image.image_digest
            })
        {
            return Err(refused(
                "pending activation does not authorize this cutoff operation",
            ));
        }
        Ok(Self {
            activation,
            path,
            marker,
        })
    }

    fn recheck(&self) -> Result<()> {
        let current = open_private(&self.path).map_err(|error| refused(error.to_string()))?;
        if identity(
            &current
                .metadata()
                .map_err(|error| refused(error.to_string()))?,
        ) != identity(
            &private_file(&self.activation).map_err(|error| refused(error.to_string()))?,
        ) || !owns_exclusive(&self.activation).map_err(|error| refused(error.to_string()))?
        {
            return Err(refused("activation handoff changed"));
        }
        Ok(())
    }
}

pub(crate) fn probe(cfg: &ProviderConfig, home: &Path) -> Result<Value> {
    let mut probe =
        ResponseThreadMap::activation_check(&cfg.response_state_dir(home), &cfg.server.bind)?;
    probe["profile_lock"] = json!(crate::producer_cutoff::profile_lock_identity(
        &cfg.profile_dir(home)
    )
    .map_err(|error| refused(error.to_string()))?);
    Ok(probe)
}

pub(crate) fn cutoff(cfg: &ProviderConfig, home: &Path, arguments: Arguments) -> Result<Value> {
    let request = arguments.finish()?;
    let image = installed_image(home)?;
    let handoff = Handoff::acquire(home, &request, &image)?;
    let profile = crate::producer_cutoff::lock_profile(&cfg.profile_dir(home))
        .map_err(|error| refused(error.to_string()))?;
    let profile_id = json!(identity(
        &profile
            .metadata()
            .map_err(|error| refused(error.to_string()))?
    ));
    let snapshot = &handoff.marker["snapshot"];
    let after = &handoff.marker["cutover"]["after"];
    let current =
        ResponseThreadMap::activation_check(&cfg.response_state_dir(home), &cfg.server.bind)?;
    if handoff.marker["cutover"]["profile_lock"] != profile_id
        || snapshot["profile_lock"] != profile_id
        || snapshot["activation_fence_version"] != ACTIVATION_FENCE_VERSION
        || snapshot["writer_schema"] != current["writer_schema"]
        || snapshot["state_identity"] != current["state_identity"]
        || snapshot["bind"] != current["bind"]
        || snapshot["native_pending"] != 0
        || !current["state_digest"]
            .as_str()
            .is_some_and(|value| hexadecimal(value, 64))
        || (!after.is_null()
            && (after["profile_lock"] != profile_id
                || after["state_identity"] != snapshot["state_identity"]
                || after["bind"] != snapshot["bind"]
                || after["activation_fence_version"] != ACTIVATION_FENCE_VERSION
                || after["writer_schema"] != current["writer_schema"]))
    {
        return Err(refused(
            "cutoff profile or response-state identity differs from the activation snapshot",
        ));
    }
    let route = cfg
        .history
        .producer_routes
        .get(&request.route)
        .ok_or_else(|| refused("configured producer route unavailable"))?;
    let authority = crate::producer::ProducerAuthority::from_route(&request.route, route);
    handoff.recheck()?;
    let store = ResponseThreadMap::open(&cfg.response_state_dir(home))?;
    // Keep this one state EX lease across inspection and any write. A
    // controller's earlier inspection cannot authorize a later, different
    // census that reuses the same activation ID and untouched legacy facts.
    let inspected = store.activation_cutoff(
        CutoffAction::Inspect,
        authority.clone(),
        &request.id,
        &request.digest,
        &cfg.server.bind,
    )?;
    let prepared = inspected["state"] == "prepared";
    let known = &handoff.marker["cutover"]["cutoff_digest"];
    if prepared && !known.is_null() && &inspected["cutoff_digest"] != known {
        return Err(refused("stored cutoff differs from the activation receipt"));
    }
    let mut result = match request.action {
        CutoffAction::Inspect => inspected,
        CutoffAction::Prepare if prepared => {
            if inspected["metadata_only"] != true {
                return Err(refused("new facts prevent metadata-only preparation"));
            }
            inspected
        }
        CutoffAction::Restore if !prepared => inspected,
        action => {
            if action == CutoffAction::Restore && known.is_null() {
                return Err(refused("restoration requires a recorded cutoff boundary"));
            }
            if action == CutoffAction::Prepare && !known.is_null() {
                return Err(refused(
                    "recorded cutoff is absent; a new census is not authorized",
                ));
            }
            store.activation_cutoff(
                action,
                authority,
                &request.id,
                &request.digest,
                &cfg.server.bind,
            )?
        }
    };
    result["probe"]["profile_lock"] = profile_id;
    handoff.recheck()?;
    drop(store);
    drop(profile);
    drop(handoff);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Fixture {
        home: PathBuf,
        lock: PathBuf,
        marker: PathBuf,
        image: InstalledImage,
    }
    impl Fixture {
        fn new() -> Self {
            let home = std::env::temp_dir().join(format!(
                "activation-cli-{}",
                crate::config::random_hex(8).unwrap()
            ));
            crate::config::ensure_private_dir(&home).unwrap();
            let home = home.canonicalize().unwrap();
            let root = home.join(".local/lib/codex/providers/chatgpt");
            crate::config::ensure_private_dir(&root).unwrap();
            let lock = root.join(".activation.lock");
            fs::write(&lock, b"").unwrap();
            fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
            let marker =
                home.join(".local/state/codex/services/chatgpt-provider/active-generation.json");
            crate::config::ensure_private_dir(marker.parent().unwrap()).unwrap();
            // Only these direct handoff fixtures bypass installed_image. The
            // product cutoff entry always verifies the running installed file.
            let image = InstalledImage {
                executable: std::env::current_exe().unwrap().canonicalize().unwrap(),
                version: "fixture".into(),
                image_digest: "b".repeat(64),
            };
            let fixture = Self {
                home,
                lock,
                marker,
                image,
            };
            fixture.write_marker(fixture.receipt());
            fixture
        }
        fn request(&self) -> Request {
            Request {
                action: CutoffAction::Prepare,
                fd: -1,
                id: "a".repeat(32),
                route: "fixture".into(),
                digest: "c".repeat(64),
            }
        }
        fn receipt(&self) -> Value {
            json!({"component":"providers/chatgpt","activation_fence_version":3,
                "activation_id":"a".repeat(32),"phase":"pending","stage":"cohort_preparing","legacy":true,
                "target":{"version":self.image.version,"sha256":self.image.image_digest},"rollback":null,
                "snapshot":{"disk_schema":3,"state_digest":"c".repeat(64)},
                "cutover":{"producer_route":"fixture","profile_lock":[1,2],"cutoff_digest":null,"after":null}})
        }
        fn write_marker(&self, value: Value) {
            fs::write(&self.marker, value.to_string()).unwrap();
            fs::set_permissions(&self.marker, fs::Permissions::from_mode(0o600)).unwrap();
        }
        fn file(&self, lock: i32) -> File {
            let file = open_private(&self.lock).unwrap();
            if lock != 0 {
                assert_eq!(
                    unsafe { libc::flock(file.as_raw_fd(), lock | libc::LOCK_NB) },
                    0
                );
            }
            file
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.home);
        }
    }

    #[test]
    fn handoff_requires_the_existing_exact_exclusive_description_and_retains_it() {
        let fixture = Fixture::new();
        let before = fs::read(&fixture.marker).unwrap();
        for held in [0, libc::LOCK_SH] {
            let file = fixture.file(held);
            let mut request = fixture.request();
            request.fd = file.as_raw_fd();
            assert!(Handoff::acquire(&fixture.home, &request, &fixture.image).is_err());
        }
        let file = fixture.file(libc::LOCK_EX);
        let mut request = fixture.request();
        request.fd = file.as_raw_fd();
        let guard = Handoff::acquire(&fixture.home, &request, &fixture.image).unwrap();
        drop(file);
        guard.recheck().unwrap();
        let independent = fixture.file(0);
        assert_eq!(
            unsafe { libc::flock(independent.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::EWOULDBLOCK)
        );
        drop(guard);
        assert_eq!(
            unsafe { libc::flock(independent.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) },
            0
        );
        assert_eq!(fs::read(&fixture.marker).unwrap(), before);
    }

    #[test]
    fn wrong_lock_replaced_lock_and_changed_pending_authority_are_refused() {
        let fixture = Fixture::new();
        let file = fixture.file(libc::LOCK_EX);
        let mut request = fixture.request();
        request.fd = file.as_raw_fd();
        for defect in [
            "component",
            "protocol",
            "id",
            "phase",
            "stage",
            "route",
            "digest",
            "image",
        ] {
            let mut marker = fixture.receipt();
            match defect {
                "component" => marker["component"] = json!("mcp/termux-shell"),
                "protocol" => marker["activation_fence_version"] = json!(2),
                "id" => marker["activation_id"] = json!("d".repeat(32)),
                "phase" => marker["phase"] = json!("committed"),
                "stage" => marker["stage"] = json!("prepared"),
                "route" => marker["cutover"]["producer_route"] = json!("other"),
                "digest" => marker["snapshot"]["state_digest"] = json!("d".repeat(64)),
                "image" => marker["target"]["sha256"] = json!("d".repeat(64)),
                _ => unreachable!(),
            }
            fixture.write_marker(marker);
            let before = fs::read(&fixture.marker).unwrap();
            assert!(
                Handoff::acquire(&fixture.home, &request, &fixture.image).is_err(),
                "{defect}"
            );
            assert_eq!(fs::read(&fixture.marker).unwrap(), before);
        }
        fixture.write_marker(fixture.receipt());
        let old = fixture.home.join("old.lock");
        fs::rename(&fixture.lock, &old).unwrap();
        fs::write(&fixture.lock, b"").unwrap();
        fs::set_permissions(&fixture.lock, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(Handoff::acquire(&fixture.home, &request, &fixture.image).is_err());
        fs::remove_file(&fixture.lock).unwrap();
        std::os::unix::fs::symlink(&old, &fixture.lock).unwrap();
        assert!(Handoff::acquire(&fixture.home, &request, &fixture.image).is_err());
    }

    #[test]
    fn serve_configuration_and_cutoff_authority_share_one_argument_parser() {
        let fixture = Fixture::new();
        let serve: Vec<String> = [
            "--bind",
            "127.0.0.1:4345",
            "--state",
            "/tmp/explicit-state",
            "--rootfs",
            "--mode",
            "--eager-host",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let normal = crate::load_serve_config(&serve, &fixture.home, None).unwrap();
        let mut args = serve.clone();
        args.extend([
            "--mode".into(),
            "inspect".into(),
            "--activation-fd".into(),
            "3".into(),
            "--activation-id".into(),
            "a".repeat(32),
            "--producer-route".into(),
            "fixture".into(),
            "--expected-state-digest".into(),
            "b".repeat(64),
        ]);
        let mut authority = Arguments::default();
        let cutoff = crate::load_serve_config(&args, &fixture.home, Some(&mut authority)).unwrap();
        assert_eq!(
            serde_json::to_value(&normal).unwrap(),
            serde_json::to_value(&cutoff).unwrap()
        );
        assert_eq!(cutoff.host.rootfs, Some(PathBuf::from("--mode")));
        assert_eq!(authority.finish().unwrap().action, CutoffAction::Inspect);
        args.extend(["--mode".into(), "prepare".into()]);
        assert!(
            crate::load_serve_config(&args, &fixture.home, Some(&mut Arguments::default()))
                .is_err()
        );
        assert!(crate::load_serve_config(
            &["--activation-fd".into(), "3".into()],
            &fixture.home,
            None
        )
        .is_err());
    }

    #[test]
    fn normal_probe_reports_existing_profile_identity_without_creating_or_locking_it() {
        let fixture = Fixture::new();
        let cfg = ProviderConfig::default();
        let profile = cfg.profile_dir(&fixture.home);
        let mut lock = profile.as_os_str().to_os_string();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        assert!(probe(&cfg, &fixture.home).unwrap()["profile_lock"].is_null());
        assert!(!profile.exists() && !lock.exists());
        crate::config::ensure_private_dir(&profile).unwrap();
        fs::write(&lock, b"").unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
        let held = open_private(&lock).unwrap();
        assert_eq!(
            unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        let current = probe(&cfg, &fixture.home).unwrap();
        assert_eq!(current["activation_fence_version"], 3);
        assert_eq!(
            current["profile_lock"],
            json!(identity(&held.metadata().unwrap()))
        );
        assert_eq!(fs::read(&lock).unwrap(), b"");
        assert!(!cfg.response_state_dir(&fixture.home).exists());
        drop(held);
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(probe(&cfg, &fixture.home).is_err());
    }
}
