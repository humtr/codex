//! Offline migration on the existing response-state owner. The activation
//! adapter proves the supervisor/profile leases; this owner proves the exact
//! state transition. No historical Native effect is inferred or rewritten.
use super::*;
use crate::producer::{ProducerAuthority, ProducerCohort};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutoffAction {
    Prepare,
    Inspect,
    Restore,
}

fn refused(message: impl Into<String>) -> ProviderError {
    ProviderError::unavailable("provider_cutoff_unavailable", message)
}

fn digest(bytes: &[u8]) -> String {
    sha256_bytes(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// Serialization views of the known legacy writer, not a second decoder or
// stored backup. Exact byte equality is required before the first migration;
// the same digest then proves that every historical binding remains intact.
#[derive(Serialize)]
struct LegacyBinding<'a> {
    response_id: &'a str,
    remote_head: &'a Option<String>,
    request_input_len: usize,
    request_input_sha256: &'a [u8; 32],
    output_unavailable: bool,
}
#[derive(Serialize)]
struct LegacyEntry<'a> {
    chat_id: &'a str,
    account_id: &'a Option<String>,
    project_id: &'a Option<String>,
    input_len: usize,
    prefix_sha256: &'a [u8; 32],
    native: Option<LegacyBinding<'a>>,
}
#[derive(Serialize)]
struct LegacyFile<'a> {
    schema_version: u32,
    entries: Vec<(&'a str, LegacyEntry<'a>)>,
}

impl ThreadFile {
    fn legacy_projection(&self) -> Result<Vec<u8>> {
        let entries = self
            .entries
            .iter()
            .map(|(key, entry)| {
                (
                    key.as_str(),
                    LegacyEntry {
                        chat_id: &entry.chat_id,
                        account_id: &entry.account_id,
                        project_id: &entry.project_id,
                        input_len: entry.input_len,
                        prefix_sha256: &entry.prefix_sha256,
                        native: entry.native.as_ref().map(|binding| LegacyBinding {
                            response_id: &binding.response_id,
                            remote_head: &binding.remote_head,
                            request_input_len: binding.request_input_len,
                            request_input_sha256: &binding.request_input_sha256,
                            output_unavailable: binding.output_unavailable,
                        }),
                    },
                )
            })
            .collect();
        serde_json::to_vec(&LegacyFile {
            schema_version: 3,
            entries,
        })
        .map_err(|e| refused(e.to_string()))
    }

    fn has_only_legacy_facts(&self) -> bool {
        self.originals.is_empty()
            && self.project_creates.is_empty()
            && self.native_selections.is_empty()
            && self.native_conflicts.is_empty()
            && !self.conflict_write_pending
            && self.native_admissions.is_empty()
            && self.native_rejections.is_empty()
            && self.title_attempts.is_empty()
            && self.entries.iter().all(|(_, entry)| {
                entry
                    .native
                    .as_ref()
                    .is_none_or(|binding| binding.lane_id.is_none())
            })
    }
}

impl ResponseThreadMap {
    /// The caller must hold the existing activation EX and profile EX leases.
    /// `open` already holds the one response-state EX lease. An exact retry
    /// reuses the persisted cohort; it never takes a second, later census.
    pub fn activation_cutoff(
        &self,
        action: CutoffAction,
        authority: ProducerAuthority,
        activation_id: &str,
        expected_state_digest: &str,
        bind: &str,
    ) -> Result<Value> {
        let hexadecimal = |value: &str, len| {
            value.len() == len
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        if !hexadecimal(activation_id, 32) || !hexadecimal(expected_state_digest, 64) {
            return Err(refused("invalid activation or legacy state digest"));
        }
        let candidate = ProducerCohort::capture(authority)?;
        let route = candidate
            .authority
            .persistent
            .as_ref()
            .ok_or_else(|| refused("offline cutoff requires a persistent Core route"))?;
        let home = route
            .sqlite_home
            .as_deref()
            .ok_or_else(|| refused("offline cutoff requires the registered Core home"))?;
        let (path, _) = self
            .store
            .as_ref()
            .ok_or_else(|| refused("offline cutoff requires persistent state"))?;
        let mut guard = self
            .data
            .lock()
            .map_err(|_| refused("response state lock poisoned"))?;
        let (disk, disk_schema, disk_digest) =
            Self::read_disk(path).map_err(|e| refused(e.to_string()))?;
        let encoded = serde_json::to_vec(&disk).map_err(|e| refused(e.to_string()))?;
        if encoded != serde_json::to_vec(&*guard).map_err(|e| refused(e.to_string()))? {
            return Err(refused("response state changed outside its owner"));
        }
        let projection = disk.legacy_projection()?;
        let historical_intact =
            disk.has_only_legacy_facts() && digest(&projection) == expected_state_digest;
        let raw_digest =
            disk_digest.map(|value| value.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let legacy = disk_schema == 3
            && disk.producer_cohorts.is_empty()
            && historical_intact
            && raw_digest.as_deref() == Some(expected_state_digest);

        if legacy {
            if action == CutoffAction::Prepare {
                crate::producer_cutoff::with_capture(
                    home,
                    &route.sessions_root,
                    activation_id,
                    |cutoff| {
                        // Bind the census to the same physical cohort that
                        // was authorized before acquiring Core's lease.
                        let current = ProducerCohort::capture(candidate.authority.clone())
                            .map_err(io::Error::other)?;
                        if !current.same_identity(&candidate) {
                            return Err(io::Error::other("producer cohort namespace changed"));
                        }
                        let mut cohort = candidate.clone();
                        cohort.cutoff = Some(cutoff);
                        let mut next = disk.clone();
                        next.producer_cohorts.push(cohort);
                        let bytes = serde_json::to_vec(&next).map_err(io::Error::other)?;
                        Self::write_store_bytes(path, &bytes).map_err(io::Error::other)?;
                        *guard = next;
                        self.sync_store_directory().map_err(io::Error::other)
                    },
                )
                .map_err(|e| refused(e.to_string()))?;
            } else {
                // A crash after restoration but before the supervisor's
                // terminal receipt may only finish that same restoration.
                self.sync_store_directory()?;
            }
        } else {
            let existing = disk
                .producer_cohorts
                .iter()
                .find(|cohort| {
                    cohort.same_identity(&candidate)
                        && cohort
                            .cutoff
                            .as_ref()
                            .is_some_and(|cutoff| cutoff.activation_id == activation_id)
                })
                .ok_or_else(|| refused("state is neither the exact legacy file nor this cutoff"))?;
            let metadata_only = historical_intact
                && disk_schema == THREAD_SCHEMA_VERSION
                && disk.producer_cohorts.len() == 1
                && !existing.context_only
                && existing.contexts.is_empty()
                && raw_digest.as_deref() == Some(digest(&encoded).as_str());
            if action != CutoffAction::Inspect && !metadata_only {
                return Err(refused(
                    "new facts or bindings prevent metadata-only restoration",
                ));
            }
            if action == CutoffAction::Restore {
                Self::write_store_bytes(path, &projection)?;
                let mut next = disk;
                next.producer_cohorts.clear();
                *guard = next;
            }
            self.sync_store_directory()?;
        }

        // Read through the ordinary compatibility probe after publication.
        // This is the only state shape the supervisor uses for R/C checks.
        let probe = Self::activation_check(path.parent().expect("state path parent"), bind)?;
        let cutoff = guard
            .producer_cohorts
            .iter()
            .find(|cohort| cohort.same_identity(&candidate))
            .and_then(|cohort| cohort.cutoff.as_ref());
        let metadata_only = if cutoff.is_some() {
            guard.has_only_legacy_facts()
                && guard.producer_cohorts.len() == 1
                && guard.producer_cohorts[0].contexts.is_empty()
                && !guard.producer_cohorts[0].context_only
                && digest(&guard.legacy_projection()?) == expected_state_digest
                && probe["state_digest"]
                    == digest(&serde_json::to_vec(&*guard).map_err(|e| refused(e.to_string()))?)
        } else {
            legacy || action == CutoffAction::Restore
        };
        Ok(json!({
            "activation_fence_version": ACTIVATION_FENCE_VERSION,
            "activation_id": activation_id,
            "producer_route": candidate.authority.route,
            "expected_state_digest": expected_state_digest,
            "state": if cutoff.is_some() { "prepared" } else { "legacy" },
            "cutoff_digest": cutoff.map(|c| serde_json::to_vec(c).map(|bytes| digest(&bytes)))
                .transpose().map_err(|e| refused(e.to_string()))?,
            "prior_thread_count": cutoff.map_or(0, |c| c.prior_threads.len()),
            "metadata_only": metadata_only,
            "probe": probe,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::producer::{
        OriginalRequest, PersistentRoute, PhysicalRollout, ProjectScope, Purpose,
    };
    use std::os::unix::fs::PermissionsExt;

    const ACTIVATION: &str = "0123456789abcdef0123456789abcdef";
    const OLD: &str = "019a0000-0000-7000-8000-000000000001";
    const NEW: &str = "019a0000-0000-7000-8000-000000000002";
    const NEXT: &str = "019a0000-0000-7000-8000-000000000003";

    struct Fixture {
        root: PathBuf,
        state: PathBuf,
        authority: ProducerAuthority,
        legacy: Vec<u8>,
    }
    impl Fixture {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("state-cutoff-{}", random_hex(8).unwrap()));
            crate::config::ensure_private_dir(&root).unwrap();
            let root = root.canonicalize().unwrap();
            for area in [
                "state",
                "sessions",
                "archived_sessions",
                "thread-writer-locks",
            ] {
                crate::config::ensure_private_dir(&root.join(area)).unwrap();
            }
            let coordination = root.join("thread-writer-locks/.coordination.lock");
            fs::write(&coordination, []).unwrap();
            fs::set_permissions(&coordination, fs::Permissions::from_mode(0o600)).unwrap();
            // Literal output of the legacy schema-3 writer, including its
            // native field order and null fields. It is not serialized by
            // the new projection under test.
            let legacy = br#"{"schema_version":3,"entries":[["session:legacy","{placeholder}"]]}"#;
            let entry = concat!(
                r#"{"chat_id":"chat-old","account_id":"account-old","project_id":null,"input_len":2,"prefix_sha256":["#,
                "7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7",
                r#"],"native":{"response_id":"response-old","remote_head":"head-old","request_input_len":1,"request_input_sha256":["#,
                "9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9,9",
                r#"],"output_unavailable":false}}"#
            );
            let legacy = String::from_utf8(legacy.to_vec())
                .unwrap()
                .replace("\"{placeholder}\"", entry)
                .into_bytes();
            let state = root.join("state");
            fs::write(state.join("response_threads.json"), &legacy).unwrap();
            fs::set_permissions(
                state.join("response_threads.json"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            let authority = ProducerAuthority {
                route: "stock-fixture".into(),
                scope: "stock-scope".into(),
                corpus_id: Some("fixture-corpus".into()),
                installation_id: Some("fixture-install".into()),
                wire_only: false,
                persistent: Some(PersistentRoute {
                    owner: None,
                    sqlite_index: Some(root.join("state_5.sqlite")),
                    sqlite_home: Some(root.clone()),
                    sessions_root: root.clone(),
                    model_provider: "chatgpt".into(),
                }),
            };
            Self {
                root,
                state,
                authority,
                legacy,
            }
        }
        fn open(&self) -> ResponseThreadMap {
            ResponseThreadMap::open(&self.state).unwrap()
        }
        fn call(&self, store: &ResponseThreadMap, action: CutoffAction) -> Result<Value> {
            store.activation_cutoff(
                action,
                self.authority.clone(),
                ACTIVATION,
                &digest(&self.legacy),
                "127.0.0.1:4319",
            )
        }
        fn source(&self, thread: &str, area: &str) -> PathBuf {
            let path = self
                .root
                .join(area)
                .join(format!("rollout-2026-11-30T10-11-12-{thread}.jsonl"));
            fs::write(
                &path,
                format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{thread}\"}}}}\n"),
            )
            .unwrap();
            path
        }
        fn original(
            &self,
            thread: &str,
            path: &Path,
        ) -> (
            OriginalRequest,
            crate::project::OwnerIdentity,
            OriginalIntent,
        ) {
            let meta = fs::metadata(path).unwrap();
            let root = fs::metadata(&self.root).unwrap();
            let request = OriginalRequest {
                key: format!("stock:{thread}"),
                thread_key: format!("session:{thread}"),
                turn_key: "turn-new".into(),
                purpose: Purpose::Ordinary,
                window: Some("window-new".into()),
                scope: self.authority.scope.clone(),
                fingerprint: [3; 32],
                authority: Some(self.authority.clone()),
            };
            let owner = crate::project::OwnerIdentity {
                account_id: "account-new".into(),
                user_id: "user-new".into(),
            };
            let intent = OriginalIntent {
                project_scope: ProjectScope::Unscoped,
                prior: None,
                input: Some(NativeResponseInput {
                    len: 1,
                    digest: [7; 32],
                }),
                parent: "parent-new".into(),
                candidate_digest: [1; 32],
                candidate_inputs: vec![NativeInputIdentity {
                    id: "user-new".into(),
                    role: "user".into(),
                }],
                evidence_digest: Some([5; 32]),
                physical_rollout: Some(PhysicalRollout {
                    path: path.to_owned(),
                    device: meta.dev(),
                    inode: meta.ino(),
                    root: (root.dev(), root.ino()),
                    sqlite_home: (root.dev(), root.ino()),
                }),
                cwd: None,
                model: None,
                effort: None,
                temporary: false,
            };
            (request, owner, intent)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[test]
    fn cutoff_reuses_one_boundary_and_restores_exact_legacy_bytes_across_restart() {
        let f = Fixture::new();
        f.source(OLD, "sessions");
        let store = f.open();
        let prepared = f.call(&store, CutoffAction::Prepare).unwrap();
        assert_eq!(prepared["state"], "prepared");
        assert_eq!(prepared["metadata_only"], true);
        assert_eq!(prepared["prior_thread_count"], 1);
        assert_eq!(prepared["probe"]["disk_schema"], THREAD_SCHEMA_VERSION);
        let bytes = fs::read(f.state.join("response_threads.json")).unwrap();
        f.source(NEW, "sessions");
        drop(store);
        let store = f.open();
        assert_eq!(f.call(&store, CutoffAction::Prepare).unwrap(), prepared);
        assert_eq!(
            fs::read(f.state.join("response_threads.json")).unwrap(),
            bytes
        );
        assert!(store
            .activation_cutoff(
                CutoffAction::Prepare,
                f.authority.clone(),
                &"f".repeat(32),
                &digest(&f.legacy),
                "127.0.0.1:4319"
            )
            .is_err());
        let restored = f.call(&store, CutoffAction::Restore).unwrap();
        assert_eq!(restored["state"], "legacy");
        assert_eq!(restored["metadata_only"], true);
        assert_eq!(restored["probe"]["disk_schema"], 3);
        assert_eq!(
            fs::read(f.state.join("response_threads.json")).unwrap(),
            f.legacy
        );
        // Owner crash after the state rename: only finish the same rollback.
        drop(store);
        let store = f.open();
        assert_eq!(f.call(&store, CutoffAction::Restore).unwrap(), restored);
        assert_eq!(
            fs::metadata(f.state.join("response_threads.json"))
                .unwrap()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn cutoff_first_admission_excludes_prior_ids_and_fences_scope_replacement() {
        let f = Fixture::new();
        let old = f.source(OLD, "sessions");
        let store = f.open();
        f.call(&store, CutoffAction::Prepare).unwrap();
        let (request, owner, intent) = f.original(OLD, &old);
        assert_eq!(
            store
                .reserve_original(
                    &request,
                    "old-response",
                    "old-lane",
                    true,
                    None,
                    &owner,
                    intent,
                    false,
                    None
                )
                .unwrap_err()
                .code,
            "producer_context_unavailable"
        );
        // Detached memory is a synthetic operation identity. Credentials
        // and a real source file cannot turn it into a new Core writer ID.
        let (mut request, owner, intent) = f.original(OLD, &old);
        request.thread_key = format!("session:memory:{}", "a".repeat(64));
        request.purpose = Purpose::Memory;
        request.window = None;
        assert!(request.detached_utility());
        assert!(store
            .reserve_original(
                &request,
                "detached-response",
                "detached-lane",
                true,
                None,
                &owner,
                intent,
                false,
                None
            )
            .is_err());
        assert!(store.data.lock().unwrap().originals.is_empty());
        // An ordinary enrollment call cannot erase the saved exclusion.
        store
            .provision_producer_cohort(f.authority.clone())
            .unwrap();
        // A broad .codex source root does not grant files outside the two
        // canonical Core source areas, even with a fresh thread identity.
        let outside = f.source(NEW, "");
        let (request, owner, intent) = f.original(NEW, &outside);
        assert!(store
            .reserve_original(
                &request,
                "outside-response",
                "outside-lane",
                true,
                None,
                &owner,
                intent,
                false,
                None
            )
            .is_err());
        let fresh = f.source(NEW, "sessions");
        let (request, owner, intent) = f.original(NEW, &fresh);
        store
            .reserve_original(
                &request,
                "new-response",
                "new-lane",
                true,
                None,
                &owner,
                intent.clone(),
                false,
                None,
            )
            .unwrap();
        assert_eq!(
            f.call(&store, CutoffAction::Inspect).unwrap()["metadata_only"],
            false
        );
        let before = fs::read(f.state.join("response_threads.json")).unwrap();
        assert!(f.call(&store, CutoffAction::Restore).is_err());
        assert_eq!(
            fs::read(f.state.join("response_threads.json")).unwrap(),
            before
        );
        // Existing Originals use their exact lifecycle, not a new census.
        store
            .reserve_original(
                &request,
                "new-response",
                "new-lane",
                false,
                None,
                &owner,
                intent,
                false,
                None,
            )
            .unwrap();
        fs::rename(f.root.join("archived_sessions"), f.root.join("archive-old")).unwrap();
        crate::config::ensure_private_dir(&f.root.join("archived_sessions")).unwrap();
        let fresh = f.source(NEXT, "sessions");
        let (request, owner, intent) = f.original(NEXT, &fresh);
        assert!(store
            .reserve_original(
                &request,
                "next-response",
                "next-lane",
                true,
                None,
                &owner,
                intent,
                false,
                None
            )
            .is_err());
    }

    #[test]
    fn cutoff_cannot_restore_after_any_binding_or_title_fact_changes() {
        for binding in [false, true] {
            let f = Fixture::new();
            let store = f.open();
            f.call(&store, CutoffAction::Prepare).unwrap();
            if binding {
                store
                    .update(|data| {
                        data.entries[0].1.input_len += 1;
                        Ok(true)
                    })
                    .unwrap();
            } else {
                store
                    .prepare_title(&TitleIntent {
                        title_attempt_id: "a".repeat(64),
                        chat_id: "chat-old".into(),
                        title: "New title".into(),
                        expected_account_id: Some("account-old".into()),
                        expected_user_id: Some("user-old".into()),
                        strict_project: true,
                        expected_project_id: None,
                    })
                    .unwrap();
            }
            let before = fs::read(f.state.join("response_threads.json")).unwrap();
            assert_eq!(
                f.call(&store, CutoffAction::Inspect).unwrap()["metadata_only"],
                false
            );
            assert!(f.call(&store, CutoffAction::Restore).is_err());
            assert!(f.call(&store, CutoffAction::Prepare).is_err());
            assert_eq!(
                fs::read(f.state.join("response_threads.json")).unwrap(),
                before
            );
        }
    }

    #[test]
    fn cutoff_rejects_nonexact_legacy_and_missing_snapshot_without_writing() {
        for suffix in [b" ".as_slice(), b"\n".as_slice()] {
            let f = Fixture::new();
            let mut nonexact = f.legacy.clone();
            nonexact.extend(suffix);
            fs::write(f.state.join("response_threads.json"), &nonexact).unwrap();
            let store = f.open();
            assert!(store
                .activation_cutoff(
                    CutoffAction::Prepare,
                    f.authority.clone(),
                    ACTIVATION,
                    &digest(&nonexact),
                    "127.0.0.1:4319"
                )
                .is_err());
            assert_eq!(
                fs::read(f.state.join("response_threads.json")).unwrap(),
                nonexact
            );
        }
        let f = Fixture::new();
        let store = f.open();
        assert!(store
            .activation_cutoff(
                CutoffAction::Prepare,
                f.authority.clone(),
                ACTIVATION,
                &"0".repeat(64),
                "127.0.0.1:4319"
            )
            .is_err());
        assert_eq!(
            fs::read(f.state.join("response_threads.json")).unwrap(),
            f.legacy
        );
    }

    #[test]
    fn cutoff_cannot_be_hidden_in_an_older_schema_or_extended_rollback_payload() {
        let f = Fixture::new();
        let store = f.open();
        f.call(&store, CutoffAction::Prepare).unwrap();
        drop(store);
        let path = f.state.join("response_threads.json");
        let raw = fs::read_to_string(&path).unwrap();
        let mut downgraded: Value = serde_json::from_str(&raw).unwrap();
        downgraded["schema_version"] = json!(8);
        fs::write(&path, serde_json::to_vec(&downgraded).unwrap()).unwrap();
        assert!(ResponseThreadMap::open(&f.state).is_err());
        let extra = raw.replacen(
            "\"chat_id\":\"chat-old\",",
            "\"chat_id\":\"chat-old\",\"future_owner_fact\":\"unknown\",",
            1,
        );
        assert_ne!(extra, raw);
        fs::write(&path, extra).unwrap();
        let store = f.open();
        assert_eq!(
            f.call(&store, CutoffAction::Inspect).unwrap()["metadata_only"],
            false
        );
        assert!(f.call(&store, CutoffAction::Restore).is_err());
    }
}
