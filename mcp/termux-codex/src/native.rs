//! Selected native RPCs verified on Codex 0.177.3. Selection is an operator startup choice,
//! not a caller entitlement.
mod daemon;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod pinned_read;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod scoped_read;
use serde_json::{json, Map, Value};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

pub(crate) const TOOL: &str = "codex_mutate";
pub(crate) const MAX_NATIVE_BYTES: usize = 256 * 1024;
pub(crate) const MAX_NATIVE_TIMEOUT: u64 = 45_000;
pub(crate) const MAX_EXEC_STREAM_BYTES: u64 = 32 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    ProdCurated,
    CandidateFull,
}

impl Mode {
    pub(crate) fn parse_explicit(value: &str) -> Result<Self, String> {
        match value {
            "prod-curated" => Ok(Self::ProdCurated),
            "candidate-full" => Ok(Self::CandidateFull),
            _ => Err("TERMUX_CODEX_NATIVE_MODE must be prod-curated or candidate-full".into()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    Exec,
    Terminate,
    ReadFile,
    ReadDirectory,
    GetMetadata,
    WriteFile,
    CreateDirectory,
    Copy,
    Remove,
}

pub(crate) const ACTIONS: [Action; 9] = [
    Action::Exec,
    Action::Terminate,
    Action::ReadFile,
    Action::ReadDirectory,
    Action::GetMetadata,
    Action::WriteFile,
    Action::CreateDirectory,
    Action::Copy,
    Action::Remove,
];

impl Action {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Exec => "command/exec",
            Self::Terminate => "command/exec/terminate",
            Self::ReadFile => "fs/readFile",
            Self::ReadDirectory => "fs/readDirectory",
            Self::GetMetadata => "fs/getMetadata",
            Self::WriteFile => "fs/writeFile",
            Self::CreateDirectory => "fs/createDirectory",
            Self::Copy => "fs/copy",
            Self::Remove => "fs/remove",
        }
    }

    pub(crate) fn find(name: &str) -> Option<Self> {
        ACTIONS.into_iter().find(|action| action.name() == name)
    }

    pub(crate) fn mutates(self) -> bool {
        !matches!(
            self,
            Self::ReadFile | Self::ReadDirectory | Self::GetMetadata
        )
    }

    pub(crate) fn route(self) -> &'static str {
        if self.mutates() {
            TOOL
        } else {
            "codex_call"
        }
    }

    fn properties(self) -> (Value, &'static [&'static str]) {
        let path = json!({"type":"string","pattern":"^/"});
        let process_id = json!({"type":"string","minLength":1,"maxLength":160});
        let no = json!({"type":"boolean","const":false,"default":false});
        match self {
            Self::Exec => (
                json!({
                    "command":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"string","maxLength":8192}},
                    "processId":process_id,"cwd":path,
                    "timeoutMs":{"type":"integer","minimum":1,"maximum":MAX_NATIVE_TIMEOUT},
                    "outputBytesCap":{"type":"integer","minimum":1,"maximum":MAX_EXEC_STREAM_BYTES}
                }),
                &["command", "processId", "cwd", "timeoutMs", "outputBytesCap"],
            ),
            Self::Terminate => (json!({"processId":process_id}), &["processId"]),
            Self::ReadFile | Self::ReadDirectory | Self::GetMetadata => {
                (json!({"path":path}), &["path"])
            }
            Self::WriteFile => (
                json!({"path":path,"dataBase64":{"type":"string","maxLength":MAX_NATIVE_BYTES.div_ceil(3)*4}}),
                &["path", "dataBase64"],
            ),
            Self::CreateDirectory => (json!({"path":path,"recursive":no}), &["path"]),
            Self::Copy => (
                json!({"sourcePath":path,"destinationPath":path,"recursive":no}),
                &["sourcePath", "destinationPath"],
            ),
            Self::Remove => (json!({"path":path,"recursive":no,"force":no}), &["path"]),
        }
    }

    fn schema(self) -> Value {
        let (properties, required) = self.properties();
        json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
    }

    pub(crate) fn check(self, value: &Value) -> Result<Map<String, Value>, &'static str> {
        let mut req = value
            .as_object()
            .ok_or("native arguments must be an object")?
            .clone();
        let (properties, required) = self.properties();
        let properties = properties.as_object().expect("static schema");
        if req.keys().any(|k| !properties.contains_key(k))
            || required.iter().any(|k| !req.contains_key(*k))
        {
            return Err("native arguments do not match the allowed official fields");
        }
        for key in ["path", "sourcePath", "destinationPath", "cwd"] {
            if let Some(value) = req.get(key) {
                let path = value
                    .as_str()
                    .filter(|s| s.len() <= 4096 && !s.contains('\0'))
                    .map(Path::new)
                    .ok_or("invalid path")?;
                if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
                    return Err("an absolute path without parent components is required");
                }
            }
        }
        for key in ["recursive", "force"] {
            if properties.contains_key(key) {
                if req.get(key).is_some_and(|v| v != false) {
                    return Err("recursive or forced effects are not in the initial authority");
                }
                req.insert(key.to_owned(), json!(false));
            }
        }
        if matches!(self, Self::Exec | Self::Terminate)
            && !req["processId"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 160 && !s.contains('\0'))
        {
            return Err("invalid processId");
        }
        if self == Self::Exec {
            let argv = req["command"]
                .as_array()
                .ok_or("command must be an argv array")?;
            if argv.is_empty()
                || argv.len() > 64
                || !argv[0].as_str().is_some_and(|s| !s.is_empty())
                || !argv.iter().all(|v| {
                    v.as_str()
                        .is_some_and(|s| s.len() <= 8192 && !s.contains('\0'))
                })
            {
                return Err("invalid argv");
            }
            for (key, cap) in [
                ("timeoutMs", MAX_NATIVE_TIMEOUT),
                ("outputBytesCap", MAX_EXEC_STREAM_BYTES),
            ] {
                if !req[key].as_u64().is_some_and(|n| (1..=cap).contains(&n)) {
                    return Err("explicit bounded timeoutMs and outputBytesCap required");
                }
            }
        }
        if self == Self::WriteFile {
            let s = req["dataBase64"]
                .as_str()
                .ok_or("dataBase64 must be a string")?;
            let unpadded = s.trim_end_matches('=');
            let padding = s.len() - unpadded.len();
            // Validate form and known raw size before forwarding. The actual I/O authority
            // separately owns path policy, outstanding resource use and the applied limit.
            if s.len() > MAX_NATIVE_BYTES.div_ceil(3) * 4
                || s.len() % 4 != 0
                || padding > 2
                || s.len() / 4 * 3 - padding > MAX_NATIVE_BYTES
                || !unpadded
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
            {
                return Err("invalid or oversized dataBase64");
            }
        }
        Ok(req)
    }

    fn as_catalog_entry(self) -> Value {
        json!({"action":self.name(),"tool":self.route(),"inputSchema":self.schema(),
            "idempotent":!self.mutates(),"requires_inference":false,"kind":"native"})
    }
}

#[derive(Default)]
pub(crate) struct ReadOptions<'a> {
    pub(crate) text: bool,
    pub(crate) expected_sha256: Option<&'a str>,
}

/// This is the execution authority, not an annotation or filesystem preflight.
/// A qualified implementation must bind the actual I/O boundary and session,
/// including both copy endpoints and origin-scoped process control.
pub(crate) trait Authority: Send + Sync {
    fn covers(&self, action: Action) -> bool;
    fn backend(&self) -> Option<(&'static str, u64)> {
        None
    }
    fn catalog_reference(&self) -> Option<&str> {
        None
    }
    fn supports_expected_sha256(&self) -> bool {
        false
    }
    fn invoke_read(
        &self,
        action: Action,
        params: Map<String, Value>,
        caller: &Caller<'_>,
        options: ReadOptions<'_>,
    ) -> Result<Value, &'static str> {
        if options.expected_sha256.is_some() {
            return Err("this authority does not support expected_sha256");
        }
        if options.text {
            self.invoke_text(action, params, caller)
        } else {
            self.invoke(action, params, caller)
        }
    }
    fn invoke_text(
        &self,
        _: Action,
        _: Map<String, Value>,
        _: &Caller<'_>,
    ) -> Result<Value, &'static str> {
        Err("UTF-8 presentation is not supported by this authority; omit format for Base64")
    }
    fn admit(
        &self,
        action: Action,
        params: &Map<String, Value>,
        caller: &Caller<'_>,
    ) -> Result<(), &'static str>;
    fn invoke(
        &self,
        action: Action,
        params: Map<String, Value>,
        caller: &Caller<'_>,
    ) -> Result<Value, &'static str>;
}

pub(crate) struct Caller<'a> {
    pub(crate) scope: &'a Path,
    pub(crate) call_id: Option<&'a str>,
    pub(crate) original_call_id: Option<&'a str>,
}

#[derive(Clone)]
pub(crate) struct Candidate {
    mode: Mode,
    authority: Option<Arc<dyn Authority>>,
}

impl Candidate {
    pub(crate) fn closed(mode: Mode) -> Self {
        Self {
            mode,
            authority: None,
        }
    }

    /// Operator-only provisioning. Defaults to the Codex 0.177.3 daemon-backed
    /// 9-RPC native authority when no curated read-only setting or explicit
    /// `TERMUX_CODEX_NATIVE_MODE=prod-curated` override is present.
    pub(crate) fn from_operator_env(
        explicit_mode: Option<Mode>,
        scope: PathBuf,
        tmpdir: PathBuf,
    ) -> Result<Self, String> {
        let scoped = std::env::var_os("TERMUX_CODEX_SCOPED_READ_ROOT");
        let pinned_root = std::env::var_os("TERMUX_CODEX_PINNED_READ_ROOT");
        let pinned_name = std::env::var_os("TERMUX_CODEX_PINNED_READ_NAME");
        let pinned_ref = std::env::var_os("TERMUX_CODEX_PINNED_READ_REFERENCE");
        let has_curated_env = scoped.is_some()
            || pinned_root.is_some()
            || pinned_name.is_some()
            || pinned_ref.is_some();
        let mode = match explicit_mode {
            Some(m) => m,
            None if has_curated_env => Mode::ProdCurated,
            None => Mode::CandidateFull,
        };
        match (scoped, pinned_root, pinned_name, pinned_ref) {
            (None, None, None, None) if mode == Mode::CandidateFull => Ok(Self {
                mode,
                authority: Some(Arc::new(daemon::DaemonNative::new(tmpdir))),
            }),
            (None, None, None, None) => Ok(Self::closed(mode)),
            (Some(root), None, None, None) if mode == Mode::ProdCurated => {
                Self::scoped(mode, scope, Path::new(&root))
            }
            (None, Some(root), Some(name), reference) if mode == Mode::ProdCurated => {
                Self::pinned(mode, scope, Path::new(&root), Path::new(&name), reference.as_deref())
            }
            _ => Err("configure both pinned-read settings in prod-curated mode, or neither; a reference alone never approves a file; scoped-read root is a separate prod-curated option".into()),
        }
    }

    fn scoped(mode: Mode, scope: PathBuf, root: &Path) -> Result<Self, String> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            Ok(Self {
                mode,
                authority: Some(Arc::new(scoped_read::ScopedRead::open(scope, root)?)),
            })
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = (mode, scope, root);
            Err("scoped read requires Linux or Android openat2".into())
        }
    }

    fn pinned(
        mode: Mode,
        scope: PathBuf,
        root: &Path,
        name: &Path,
        reference: Option<&OsStr>,
    ) -> Result<Self, String> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            Ok(Self {
                mode,
                authority: Some(Arc::new(pinned_read::PinnedRead::open(
                    scope, root, name, reference,
                )?)),
            })
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = (mode, scope, root, name, reference);
            Err("pinned read requires Linux or Android openat2".into())
        }
    }

    pub(crate) fn authority(&self, action: Action) -> Option<&dyn Authority> {
        if self.mode == Mode::ProdCurated && action.mutates() {
            return None;
        }
        self.authority
            .as_deref()
            .filter(|authority| authority.covers(action))
    }

    pub(crate) fn catalog_entries(&self) -> impl Iterator<Item = Value> + '_ {
        ACTIONS.into_iter().filter_map(|action| {
            let authority = self.authority(action)?;
            let mut entry = action.as_catalog_entry();
            if let Some((backend, max_bytes)) = authority.backend() {
                entry["backend"] = json!(backend);
                entry["maxBytes"] = json!(max_bytes);
            }
            if let Some(reference) = authority.catalog_reference() {
                entry["reference"] = json!({"path":reference});
            }
            if action == Action::ReadFile && authority.supports_expected_sha256() {
                entry["inputSchema"]["properties"]["expected_sha256"] = json!({
                    "type": "string",
                    "pattern": "^[0-9a-f]{64}$",
                    "description": "Optional lowercase SHA-256 of the exact returned bytes. Without it, approved file content may change between requests."
                });
            }
            Some(entry)
        })
    }

    pub(crate) fn has_effects(&self) -> bool {
        ACTIONS
            .into_iter()
            .any(|a| a.mutates() && self.authority(a).is_some())
    }

    #[cfg(test)]
    pub(crate) fn fixture(authority: Arc<dyn Authority>) -> Self {
        Self {
            mode: Mode::CandidateFull,
            authority: Some(authority),
        }
    }
}

pub(crate) fn tool(eligible: impl Fn(Action) -> bool) -> mcp_kit::ToolDef {
    let actions: Vec<_> = ACTIONS
        .into_iter()
        .filter(|a| a.mutates() && eligible(*a))
        .map(Action::name)
        .collect();
    mcp_kit::ToolDef::new(
        TOOL,
        "Invoke a qualified Codex 0.177.3 native mutation RPC (command/exec, command/exec/terminate, fs/writeFile, fs/createDirectory, fs/copy, fs/remove). Requires call_id and intent=fresh or recovery; recovery never dispatches. command/exec/terminate also requires original_call_id.",
        json!({"type":"object","properties":{"action":{"type":"string","enum":actions},"arguments":{"type":"object"},"profile":{"type":"string"},
            "call_id":{"type":"string","minLength":1,"maxLength":160},
            "original_call_id":{"type":"string","minLength":1,"maxLength":160},
            "intent":{"type":"string","enum":["fresh","recovery"]}},
            "required":["action","arguments","call_id","intent"],"additionalProperties":false}),
        false,
    )
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;
