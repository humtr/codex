//! Responses ingress: preserve producer identities before canonical input projection.
//! A route label is not authentication. Explicit credentials or configured
//! local stock trust govern access; no prompt content confers effect authority.
use crate::error::{ProviderError, Result};
use crate::session::sha256_bytes;
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const META_LIMIT: usize = 32768;

fn invalid() -> ProviderError {
    ProviderError::bad_request(
        "producer_metadata_invalid",
        "malformed or conflicting producer metadata",
    )
}
pub fn token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}

fn header(headers: &HeaderMap, name: &str) -> Result<Option<String>> {
    let mut values = headers.get_all(name).iter();
    let Some(v) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(invalid());
    }
    let s = v.to_str().map_err(|_| invalid())?;
    if s.is_empty() || s.len() > META_LIMIT {
        return Err(invalid());
    }
    Ok(Some(s.to_owned()))
}

pub fn retry_requested(headers: &HeaderMap) -> Result<bool> {
    match header(headers, "x-codex-original-retry")?.as_deref() {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        _ => Err(invalid()),
    }
}

fn merge(m: &mut Map<String, Value>, key: &str, value: Value) -> Result<()> {
    if m.get(key).is_some_and(|old| old != &value) {
        return Err(invalid());
    }
    m.insert(key.to_owned(), value);
    Ok(())
}

/// serde_json::Value normally accepts duplicate object keys. Do not allow
/// a conflicting identity to disappear during ingress deserialization.
pub fn strict_json(bytes: &[u8]) -> Result<Value> {
    struct Unique(Value);
    impl<'de> Deserialize<'de> for Unique {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
            struct V;
            impl<'de> serde::de::Visitor<'de> for V {
                type Value = Unique;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("JSON without duplicate keys")
                }
                fn visit_bool<E: serde::de::Error>(
                    self,
                    v: bool,
                ) -> std::result::Result<Unique, E> {
                    Ok(Unique(Value::Bool(v)))
                }
                fn visit_i64<E: serde::de::Error>(self, v: i64) -> std::result::Result<Unique, E> {
                    Ok(Unique(Value::from(v)))
                }
                fn visit_u64<E: serde::de::Error>(self, v: u64) -> std::result::Result<Unique, E> {
                    Ok(Unique(Value::from(v)))
                }
                fn visit_f64<E: serde::de::Error>(self, v: f64) -> std::result::Result<Unique, E> {
                    Ok(Unique(Value::from(v)))
                }
                fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Unique, E> {
                    Ok(Unique(Value::from(v)))
                }
                fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Unique, E> {
                    Ok(Unique(Value::Null))
                }
                fn visit_none<E: serde::de::Error>(self) -> std::result::Result<Unique, E> {
                    self.visit_unit()
                }
                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut a: A,
                ) -> std::result::Result<Unique, A::Error> {
                    let mut list = Vec::new();
                    while let Some(Unique(v)) = a.next_element()? {
                        list.push(v);
                    }
                    Ok(Unique(Value::Array(list)))
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut a: A,
                ) -> std::result::Result<Unique, A::Error> {
                    let mut m = Map::new();
                    while let Some((k, Unique(v))) = a.next_entry::<String, Unique>()? {
                        if m.insert(k, v).is_some() {
                            return Err(serde::de::Error::custom("duplicate object key"));
                        }
                    }
                    Ok(Unique(Value::Object(m)))
                }
            }
            d.deserialize_any(V)
        }
    }
    serde_json::from_slice::<Unique>(bytes)
        .map(|v| v.0)
        .map_err(|_| invalid())
}

fn merge_blob(m: &mut Map<String, Value>, s: &str) -> Result<()> {
    if s.len() > META_LIMIT {
        return Err(invalid());
    }
    // Deserialize the object explicitly rather than accepting a malformed
    // body projection and falling back to a different header identity.
    let fields = strict_json(s.as_bytes())?
        .as_object()
        .ok_or_else(invalid)?
        .clone();
    for (k, v) in fields {
        merge(m, &k, v)?;
    }
    Ok(())
}

pub fn metadata(headers: &HeaderMap, body: &Value) -> Result<Map<String, Value>> {
    let mut m = Map::new();
    let empty = Map::new();
    let client = match body.get("client_metadata") {
        None => &empty,
        Some(v) => v.as_object().ok_or_else(invalid)?,
    };
    if let Some(v) = client.get("x-codex-turn-metadata") {
        merge_blob(&mut m, v.as_str().ok_or_else(invalid)?)?;
    }
    if let Some(s) = header(headers, "x-codex-turn-metadata")? {
        merge_blob(&mut m, &s)?;
    }
    for (key, flat, h) in [
        ("thread_id", "thread_id", "thread-id"),
        ("session_id", "session_id", "session-id"),
        ("turn_id", "turn_id", "x-codex-turn-id"),
        ("root_turn_id", "root_turn_id", "x-codex-root-turn-id"),
        ("parent_turn_id", "parent_turn_id", "x-codex-parent-turn-id"),
        (
            "parent_thread_id",
            "x-codex-parent-thread-id",
            "x-codex-parent-thread-id",
        ),
        ("window_id", "x-codex-window-id", "x-codex-window-id"),
        (
            "installation_id",
            "x-codex-installation-id",
            "x-codex-installation-id",
        ),
        (
            "x-openai-subagent",
            "x-openai-subagent",
            "x-openai-subagent",
        ),
    ] {
        if let Some(v) = client.get(flat) {
            merge(&mut m, key, v.clone())?;
        }
        if let Some(v) = header(headers, h)? {
            merge(&mut m, key, Value::String(v))?;
        }
    }
    if let Some(v) = header(headers, "x-openai-memgen-request")? {
        let v = match v.as_str() {
            "true" => true,
            "false" => false,
            _ => return Err(invalid()),
        };
        merge(&mut m, "x-openai-memgen-request", Value::Bool(v))?;
    }
    for key in [
        "thread_id",
        "session_id",
        "turn_id",
        "root_turn_id",
        "parent_turn_id",
        "parent_thread_id",
        "forked_from_thread_id",
        "window_id",
        "context_window_id",
        "installation_id",
        "request_kind",
        "thread_source",
        "subagent_kind",
        "turn_trigger",
        "x-openai-subagent",
    ] {
        if m.get(key).is_some_and(|v| !v.as_str().is_some_and(token)) {
            return Err(invalid());
        }
    }
    if m.get("x-openai-memgen-request")
        .is_some_and(|v| !v.is_boolean())
    {
        return Err(invalid());
    }
    // Session/controller, thread and parent identities are independent
    // producer declarations. Their causal relationship belongs to the
    // bound SessionMeta, not a transport-level equality heuristic.
    if let Some(parent) = m.get("parent_thread_id") {
        if m.get("thread_id") == Some(parent) {
            return Err(invalid());
        }
    }
    if serde_json::to_vec(&m).map_err(|_| invalid())?.len() > META_LIMIT {
        return Err(invalid());
    }
    Ok(m)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    Ordinary,
    Compaction,
    Title,
    Memory,
    Guardian,
    Review,
    Raw,
}

fn declared_subagent(m: &Map<String, Value>) -> Result<Option<&str>> {
    let typed = m.get("subagent_kind").and_then(Value::as_str);
    // Core's compatibility header is a projection of SessionSource. It
    // intentionally uses collab_spawn for the typed thread_spawn variant.
    let compatibility = m
        .get("x-openai-subagent")
        .and_then(Value::as_str)
        .map(|kind| match kind {
            "collab_spawn" => "thread_spawn",
            kind => kind,
        });
    if typed.zip(compatibility).is_some_and(|(a, b)| a != b) {
        return Err(invalid());
    }
    Ok(typed.or(compatibility))
}

impl Purpose {
    pub fn utility(self) -> bool {
        matches!(
            self,
            Self::Title | Self::Memory | Self::Guardian | Self::Review
        )
    }
    pub fn from_metadata(m: &Map<String, Value>) -> Result<Self> {
        let kind = m
            .get("request_kind")
            .and_then(Value::as_str)
            .unwrap_or("turn");
        let source = m.get("thread_source").and_then(Value::as_str);
        let memory = m.get("x-openai-memgen-request") == Some(&Value::Bool(true));
        let s = declared_subagent(m)?;
        let purpose = match (source, s, memory) {
            (Some("thread_title"), None, false) => Self::Title,
            (Some("guardian_review"), Some("guardian"), false) => Self::Guardian,
            (Some("subagent"), Some("review"), false) => Self::Review,
            (Some("subagent"), Some("thread_spawn"), false) => Self::Ordinary,
            (
                Some("memory_consolidation" | "memory_generation" | "memories"),
                None | Some("memory_consolidation" | "memory_generation"),
                _,
            )
            | (None, Some("memory_consolidation" | "memory_generation"), _)
            | (None, None, true) => Self::Memory,
            (None | Some("user"), None, false) => Self::Ordinary,
            _ => {
                return Err(ProviderError::unavailable(
                    "producer_purpose_unavailable",
                    "unsupported or contradictory declared producer purpose",
                ))
            }
        };
        if kind == "compaction" {
            let c = m
                .get("compaction")
                .and_then(Value::as_object)
                .ok_or_else(invalid)?;
            if purpose != Self::Ordinary
                || !["trigger", "reason", "implementation", "phase", "strategy"]
                    .iter()
                    .all(|k| c.get(*k).and_then(Value::as_str).is_some_and(token))
                || c["implementation"] != "responses"
                || c["strategy"] != "memento"
                || c.len() != 5
                || !matches!(
                    (c["trigger"].as_str(), c["reason"].as_str()),
                    (
                        Some("auto"),
                        Some("context_limit" | "comp_hash_changed" | "model_downshift")
                    ) | (Some("manual"), Some("user_requested"))
                )
                || !matches!(
                    c["phase"].as_str(),
                    Some("mid_turn" | "pre_turn" | "standalone_turn")
                )
            {
                return Err(invalid());
            }
            return Ok(Self::Compaction);
        }
        if m.contains_key("compaction") {
            return Err(invalid());
        }
        if kind == "memory" {
            // Detached memory has one independently allocated root turn and
            // no context window. Its compatibility projection still names
            // the source thread; it must not borrow that thread's lifecycle.
            if purpose != Self::Memory
                || m.get("root_turn_id") != m.get("turn_id")
                || !m.contains_key("turn_id")
                || m.contains_key("parent_thread_id")
                || m.contains_key("parent_turn_id")
            {
                return Err(invalid());
            }
        } else if kind != "turn" {
            return Err(invalid());
        }
        Ok(purpose)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalRequest {
    pub key: String,
    pub thread_key: String,
    pub turn_key: String,
    pub purpose: Purpose,
    pub window: Option<String>,
    pub scope: String,
    pub fingerprint: [u8; 32],
    #[serde(default)]
    pub authority: Option<ProducerAuthority>,
}

/// Request-local access, deliberately absent from durable operation identity.
/// Source proof bounds the effect; it does not authenticate a local caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IngressAccess {
    Credentialed,
    LocalStock,
}

/// Local trust permits access only to the explicitly enrolled named source.
/// This read-only check precedes history resolution, which may itself recover
/// an original. It neither grants a new batch nor asserts an absent effect.
pub async fn authorize_local_stock_access(
    threads: &crate::session::ResponseThreadMap,
    request: &OriginalRequest,
    configured: &crate::config::ProducerRouteConfig,
    metadata: &Value,
) -> Result<PhysicalRollout> {
    let context = threads.producer_context_frontier(request)?;
    if !threads.producer_cohort_admitted(request)? && context.is_none() {
        return Err(ProviderError::unavailable(
            "producer_local_stock_source_unavailable",
            "local stock access requires the explicitly admitted named source",
        ));
    }
    let route = configured
        .persistent
        .as_ref()
        .filter(|_| configured.allow_local_stock && !request.detached_utility())
        .ok_or_else(provenance_unavailable)?
        .clone();
    let metadata = metadata.clone();
    tokio::task::spawn_blocking(move || {
        route.read_source_access(&metadata, context.as_ref().map(|(frontier, _)| frontier))
    })
    .await
    .map_err(|_| provenance_unavailable())?
}

// The credential proves access to this configured route, not a new
// operation namespace. No credential bytes or credential locator are
// stored in the response map. A changed route needs explicit continuity
// admission; it never turns existing original IDs into new grants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerAuthority {
    pub route: String,
    pub scope: String,
    pub corpus_id: Option<String>,
    pub installation_id: Option<String>,
    pub wire_only: bool,
    pub persistent: Option<PersistentRoute>,
}
impl ProducerAuthority {
    pub fn from_route(route: &str, cfg: &crate::config::ProducerRouteConfig) -> Self {
        Self {
            route: route.to_owned(),
            scope: cfg.scope.clone(),
            corpus_id: cfg.corpus_id.clone(),
            installation_id: cfg.installation_id.clone(),
            wire_only: cfg.clean_wire_only,
            persistent: cfg.persistent.clone(),
        }
    }
    pub fn valid(&self) -> bool {
        token(&self.route)
            && token(&self.scope)
            && self.corpus_id.as_deref().is_none_or(token)
            && self.installation_id.as_deref().is_none_or(token)
            && !(self.wire_only && self.persistent.is_some())
            && self.persistent.as_ref().is_none_or(PersistentRoute::valid)
    }
    pub fn can_provision(&self) -> bool {
        self.valid()
            && self.corpus_id.is_some()
            && self.installation_id.is_some()
            && (self.wire_only
                || self
                    .persistent
                    .as_ref()
                    .is_some_and(|p| p.sqlite_home.is_some()))
    }
}

/// Positive operator enrollment, never inferred from a request, first
/// task, missing row, or a mutable configuration flag. Context imports
/// extend this owner; they never certify the historical effects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerCohort {
    pub authority: ProducerAuthority,
    pub physical_root: Option<(u64, u64)>,
    #[serde(default)]
    pub physical_sqlite_home: Option<(u64, u64)>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub context_only: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contexts: Vec<ContextFrontier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff: Option<crate::producer_cutoff::ProducerCutoff>,
}
impl ProducerCohort {
    pub fn capture(authority: ProducerAuthority) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        if !authority.can_provision() {
            return Err(ProviderError::bad_request(
                "producer_cohort_invalid",
                "explicit corpus, installation and authorized route required",
            ));
        }
        let physical_root = if let Some(route) = &authority.persistent {
            let root = std::fs::canonicalize(&route.sessions_root)
                .map_err(|_| provenance_unavailable())?;
            let stat = std::fs::symlink_metadata(&root).map_err(|_| provenance_unavailable())?;
            if root != route.sessions_root
                || !stat.is_dir()
                || stat.uid() != unsafe { libc::geteuid() }
            {
                return Err(provenance_unavailable());
            }
            Some((stat.dev(), stat.ino()))
        } else {
            None
        };
        let physical_sqlite_home = authority
            .persistent
            .as_ref()
            .map(|route| {
                let path = route
                    .sqlite_home
                    .as_ref()
                    .ok_or_else(provenance_unavailable)?;
                let actual = std::fs::canonicalize(path).map_err(|_| provenance_unavailable())?;
                let stat =
                    std::fs::symlink_metadata(&actual).map_err(|_| provenance_unavailable())?;
                if &actual != path || !stat.is_dir() || stat.uid() != unsafe { libc::geteuid() } {
                    return Err(provenance_unavailable());
                }
                Ok((stat.dev(), stat.ino()))
            })
            .transpose()?;
        Ok(Self {
            authority,
            physical_root,
            physical_sqlite_home,
            context_only: false,
            contexts: Vec::new(),
            cutoff: None,
        })
    }
    pub fn valid(&self) -> bool {
        self.authority.can_provision()
            && self.physical_root.is_some() == self.authority.persistent.is_some()
            && self.physical_sqlite_home.is_some() == self.authority.persistent.is_some()
            && self.cutoff.as_ref().is_none_or(|cutoff| {
                cutoff.valid() && !self.context_only && self.authority.persistent.is_some()
            })
            && (!self.context_only || !self.contexts.is_empty())
            && self.contexts.len() <= 4096
            && self.contexts.iter().enumerate().all(|(i, context)| {
                context.valid()
                    && Some(context.physical.root) == self.physical_root
                    && Some(context.physical.sqlite_home) == self.physical_sqlite_home
                    && self.authority.persistent.as_ref().is_some_and(|route| {
                        context
                            .physical_sources()
                            .all(|source| source.path.starts_with(&route.sessions_root))
                    })
                    && !self.contexts[i + 1..]
                        .iter()
                        .any(|other| other.thread_id == context.thread_id)
            })
    }
    pub fn same_identity(&self, other: &Self) -> bool {
        self.authority == other.authority
            && self.physical_root == other.physical_root
            && self.physical_sqlite_home == other.physical_sqlite_home
    }
    pub fn overlaps(&self, other: &Self) -> bool {
        self.authority.route == other.authority.route
            || self.authority.scope == other.authority.scope
            || self.authority.corpus_id == other.authority.corpus_id
            || self.authority.installation_id == other.authority.installation_id
            || (self.physical_root.is_some() && self.physical_root == other.physical_root)
            || (self.physical_sqlite_home.is_some()
                && self.physical_sqlite_home == other.physical_sqlite_home)
            || (self.physical_root.is_some() && self.physical_root == other.physical_sqlite_home)
            || (self.physical_sqlite_home.is_some()
                && self.physical_sqlite_home == other.physical_root)
            || self
                .authority
                .persistent
                .as_ref()
                .zip(other.authority.persistent.as_ref())
                .is_some_and(|(a, b)| {
                    let overlap = |x: &std::path::Path, y: &std::path::Path| {
                        x.starts_with(y) || y.starts_with(x)
                    };
                    overlap(&a.sessions_root, &b.sessions_root)
                        || a.sqlite_home
                            .as_deref()
                            .zip(b.sqlite_home.as_deref())
                            .is_some_and(|(x, y)| overlap(x, y))
                        || a.sqlite_home
                            .as_deref()
                            .is_some_and(|x| overlap(x, &b.sessions_root))
                        || b.sqlite_home
                            .as_deref()
                            .is_some_and(|y| overlap(&a.sessions_root, y))
                })
    }
}

impl OriginalRequest {
    pub fn valid(&self) -> bool {
        !self.key.is_empty()
            && self.key.len() <= 1024
            && !self.thread_key.is_empty()
            && self.thread_key.len() <= 521
            && self.turn_key.len() <= 1024
            && self.window.as_deref().is_none_or(token)
            && token(&self.scope)
            && self.authority.as_ref().is_none_or(|a| {
                a.valid()
                    && a.scope == self.scope
                    && if self.purpose == Purpose::Raw {
                        Self::raw_id(&self.key).is_some()
                            && Self::raw_id(&self.thread_key).is_some()
                            && self.window.is_none()
                            && self.turn_key == self.key
                    } else {
                        self.key.starts_with("stock:")
                            && self.thread_key.starts_with("session:")
                            && (self.window.is_some() || self.detached_utility())
                    }
            })
    }

    // The prior v5 raw key was raw:[scope,id]. Preserve exact historical
    // lookup while adjudicating the raw ID globally across all scopes.
    pub(crate) fn raw_id(key: &str) -> Option<String> {
        let raw = key.strip_prefix("raw:")?;
        serde_json::from_str::<String>(raw)
            .ok()
            .or_else(|| {
                serde_json::from_str::<(String, String)>(raw)
                    .ok()
                    .map(|(_, id)| id)
            })
            .filter(|id| token(id))
    }
    pub fn same_operation(&self, other: &Self) -> bool {
        self.key == other.key
            || (self.purpose == Purpose::Raw
                && other.purpose == Purpose::Raw
                && Self::raw_id(&self.key)
                    .zip(Self::raw_id(&other.key))
                    .is_some_and(|(a, b)| a == b))
    }
    pub fn detached_utility(&self) -> bool {
        self.purpose == Purpose::Memory
            && self.window.is_none()
            && self.thread_key.starts_with("session:memory:")
    }
    pub fn matches_thread_key(&self, key: &str) -> bool {
        self.thread_key == key
            || (self.purpose == Purpose::Raw
                && Self::raw_id(&self.thread_key)
                    .zip(Self::raw_id(key))
                    .is_some_and(|(a, b)| a == b))
    }
    pub fn same_thread(&self, other: &Self) -> bool {
        self.thread_key == other.thread_key
            || (other.purpose == Purpose::Raw && self.matches_thread_key(&other.thread_key))
    }
    pub fn same_authority(&self, other: &Self) -> bool {
        self.scope == other.scope && self.authority == other.authority
    }
    pub fn matches_history(&self, other: &Self) -> bool {
        let thread_matches = self.thread_key == other.thread_key
            || (self.purpose == Purpose::Raw
                && self.authority.is_none()
                && self.scope == other.scope
                && Self::raw_id(&self.thread_key)
                    .zip(Self::raw_id(&other.thread_key))
                    .is_some_and(|(a, b)| a == b));
        thread_matches
            && self.scope == other.scope
            && (self.authority.is_none() || self.same_authority(other))
            && self.purpose == other.purpose
            && self.window == other.window
            && self.fingerprint == other.fingerprint
    }

    pub fn from_ingress(
        headers: &HeaderMap,
        body: &Value,
        m: &Map<String, Value>,
        config: &crate::config::HistoryConfig,
    ) -> Result<(Self, crate::config::ProducerRouteConfig, IngressAccess)> {
        let route_required = || {
            ProviderError::unauthorized(
                "producer_route_required",
                "configured producer route required",
            )
        };
        // Any explicit credential selects only credentialed admission. Missing,
        // malformed, duplicated or wrong values must never fall back to local trust.
        let route_header = header(headers, "x-codex-producer-route")?;
        let supplied = header(headers, "x-codex-producer-token")?;
        let (route, cfg, access) = match (route_header, supplied) {
            (Some(route), supplied) => {
                let cfg = config.producer_routes.get(&route).ok_or_else(|| {
                    ProviderError::unauthorized(
                        "producer_route_unavailable",
                        "configured producer route required",
                    )
                })?;
                let secret = match (&cfg.credential_env, &cfg.credential_file) {
                    (Some(env), None) => std::env::var(env).ok(),
                    (None, Some(path)) => read_credential(path),
                    _ => None,
                }
                .unwrap_or_default();
                if secret.len() < 32
                    || !constant_time_equal(
                        secret.as_bytes(),
                        supplied.unwrap_or_default().as_bytes(),
                    )
                {
                    return Err(ProviderError::unauthorized(
                        "producer_route_unauthorized",
                        "producer credential unavailable or invalid",
                    ));
                }
                (route, cfg, IngressAccess::Credentialed)
            }
            (None, Some(_)) => return Err(route_required()),
            (None, None) => {
                // Only a named, persistent stock request may use this explicit
                // operator opt-in. Detached utility and unknown/raw requests
                // still require credentials even when they carry source IDs.
                if ![
                    "thread_id",
                    "turn_id",
                    "session_id",
                    "installation_id",
                    "context_window_id",
                ]
                .iter()
                .all(|name| m.get(*name).and_then(Value::as_str).is_some_and(token))
                    || !matches!(
                        m.get("request_kind").and_then(Value::as_str),
                        Some("turn" | "compaction")
                    )
                    || Purpose::from_metadata(m).is_err()
                {
                    return Err(route_required());
                }
                let mut candidates = config.producer_routes.iter().filter(|(name, cfg)| {
                    cfg.allow_local_stock
                        && !cfg.clean_wire_only
                        && cfg.persistent.is_some()
                        && ProducerAuthority::from_route(name, cfg).can_provision()
                        && cfg.installation_id.as_deref()
                            == m.get("installation_id").and_then(Value::as_str)
                });
                let (route, cfg) = candidates.next().ok_or_else(route_required)?;
                if candidates.next().is_some() {
                    return Err(ProviderError::unavailable(
                        "producer_route_ambiguous",
                        "local stock source must resolve to one configured corpus",
                    ));
                }
                (route.clone(), cfg, IngressAccess::LocalStock)
            }
        };
        if !token(&cfg.scope) || !token(&route) {
            return Err(invalid());
        }
        let (thread_key, turn_key, key, purpose, window) =
            match (m.get("thread_id"), m.get("turn_id")) {
                (Some(t), Some(u)) => {
                    let t = t.as_str().ok_or_else(invalid)?;
                    let u = u.as_str().ok_or_else(invalid)?;
                    if !m.contains_key("request_kind")
                        || !m.contains_key("session_id")
                        || cfg.installation_id.as_deref().is_none_or(|id| {
                            m.get("installation_id").and_then(Value::as_str) != Some(id)
                        })
                    {
                        return Err(invalid());
                    }
                    let purpose = Purpose::from_metadata(m)?;
                    if matches!(
                        m.get("thread_source").and_then(Value::as_str),
                        Some("subagent" | "guardian_review")
                    ) && !m.contains_key("parent_thread_id")
                    {
                        return Err(invalid());
                    }
                    let detached = m.get("request_kind").and_then(Value::as_str) == Some("memory");
                    let window = if detached {
                        if m.contains_key("context_window_id") {
                            return Err(invalid());
                        }
                        None
                    } else {
                        Some(
                            m.get("context_window_id")
                                .and_then(Value::as_str)
                                .filter(|s| token(s))
                                .ok_or_else(invalid)?
                                .to_owned(),
                        )
                    };
                    let turn_key = serde_json::to_string(&(t, u)).map_err(|_| invalid())?;
                    let sub = if purpose == Purpose::Compaction {
                        window.clone().ok_or_else(invalid)?
                    } else if purpose == Purpose::Ordinary {
                        // This is a candidate batch locator, NOT evidence of
                        // permission. It does not depend on current route.
                        let ids = body["input"]
                            .as_array()
                            .and_then(|items| {
                                items
                                    .iter()
                                    .filter(|i| i["role"] == "user")
                                    .map(|i| i["id"].as_str().filter(|id| token(id)))
                                    .collect::<Option<Vec<_>>>()
                            })
                            .filter(|ids| !ids.is_empty());
                        match ids {
                            Some(ids) => {
                                sha256_bytes(&serde_json::to_vec(&ids).map_err(|_| invalid())?)
                                    .iter()
                                    .map(|b| format!("{b:02x}"))
                                    .collect()
                            }
                            None if cfg.persistent.is_none() => "initial".to_owned(),
                            None => {
                                // Previously rejected persistent mixed-ID
                                // history can now be context-only imported.
                                // Preserve every formerly admitted key,
                                // including wire-only mixed-ID `initial`.
                                let ids = body["input"]
                                    .as_array()
                                    .ok_or_else(invalid)?
                                    .iter()
                                    .filter(|item| item["role"] == "user")
                                    .map(|item| item["id"].as_str().filter(|id| token(id)))
                                    .collect::<Vec<_>>();
                                if !ids.iter().any(Option::is_some) {
                                    return Err(invalid());
                                }
                                sha256_bytes(&serde_json::to_vec(&ids).map_err(|_| invalid())?)
                                    .iter()
                                    .map(|b| format!("{b:02x}"))
                                    .collect()
                            }
                        }
                    } else {
                        "initial".to_owned()
                    };
                    let key = format!(
                        "stock:{}",
                        serde_json::to_string(&(t, u, purpose, sub)).map_err(|_| invalid())?
                    );
                    let thread_key = if detached {
                        let identity: String = sha256_bytes(turn_key.as_bytes())
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect();
                        format!("session:memory:{identity}")
                    } else {
                        format!("session:{t}")
                    };
                    (thread_key, turn_key, key, purpose, window)
                }
                (None, None) => {
                    let id = header(headers, "x-codex-operation-id")?
                        .filter(|s| token(s))
                        .ok_or_else(|| {
                            ProviderError::bad_request(
                                "producer_operation_required",
                                "raw Responses requires a stable operation identity",
                            )
                        })?;
                    if !m.is_empty() {
                        return Err(invalid());
                    }
                    let session = match body.get("prompt_cache_key") {
                        None => &id,
                        Some(v) => v.as_str().filter(|s| token(s)).ok_or_else(invalid)?,
                    };
                    let key = format!("raw:{}", serde_json::to_string(&id).map_err(|_| invalid())?);
                    let thread_key = format!(
                        "raw:{}",
                        serde_json::to_string(session).map_err(|_| invalid())?
                    );
                    if thread_key.len() > 521 {
                        return Err(invalid());
                    }
                    (thread_key, key.clone(), key, Purpose::Raw, None)
                }
                _ => return Err(invalid()),
            };
        // Keep source item IDs and the full request semantics. Streaming is
        // delivery preference, not an operation identity.
        let mut effect = body.as_object().ok_or_else(invalid)?.clone();
        effect.remove("stream");
        effect.remove("client_metadata");
        let encoded = serde_json::to_vec(&(effect, m)).map_err(|_| invalid())?;
        Ok((
            Self {
                key,
                thread_key,
                turn_key,
                purpose,
                window,
                scope: cfg.scope.clone(),
                fingerprint: sha256_bytes(&encoded),
                authority: Some(ProducerAuthority::from_route(&route, cfg)),
            },
            cfg.clone(),
            access,
        ))
    }
}

fn read_credential(path: &std::path::Path) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
        || meta.len() > 4096
    {
        return None;
    }
    let mut secret = String::new();
    file.take(4097).read_to_string(&mut secret).ok()?;
    if secret.len() > 4096 {
        return None;
    }
    Some(secret.trim_end_matches(['\r', '\n']).to_owned())
}

fn constant_time_equal(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |v, (x, y)| v | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn overlap_and_child_identity_are_exact() {
        let mut h = HeaderMap::new();
        h.insert("thread-id", "child".parse().unwrap());
        h.insert("session-id", "parent".parse().unwrap());
        let b = json!({"client_metadata":{"x-codex-turn-metadata":"{\"thread_id\":\"child\",\"parent_thread_id\":\"parent\",\"turn_id\":\"t\"}"}});
        assert_eq!(metadata(&h, &b).unwrap()["thread_id"], "child");
        h.insert("thread-id", "other".parse().unwrap());
        assert!(metadata(&h, &b).is_err());
        assert!(metadata(&h, &json!({"client_metadata":{"x-codex-turn-metadata":7}})).is_err());
    }

    #[test]
    fn existing_evidence_fingerprint_keeps_the_version_six_bytes() {
        let evidence = ProducerEvidence {
            physical: None,
            cwd: "/fixture".into(),
            window: "window".into(),
            first_turn: true,
            users: Vec::new(),
            turn_id: "turn".into(),
            base: None,
            adoption: None,
            hidden_indices: Default::default(),
            context_import: None,
            context_indices: Default::default(),
            hydration_windows: None,
        };
        assert_eq!(
            evidence.fingerprint(),
            sha256_bytes(br#"[null,"/fixture","window",[],"turn",null,null,[]]"#)
        );
        let mut with_hydration = evidence.clone();
        with_hydration.hydration_windows = Some(("window".into(), "fork-window".into()));
        assert_eq!(with_hydration.fingerprint(), evidence.fingerprint());
    }

    #[test]
    fn non_inherited_context_keeps_the_version_seven_source_frame() {
        let record = HistoryRecord {
            row: Value::Null,
            leaf_end: Some(10),
            inherited: false,
            owner: "saved-thread".into(),
            rollout_id: Some("physical-file".into()),
        };
        // Version seven did not project envelope defaults into an admitted
        // root context. Keep that evidence identity across the new writer.
        assert_eq!(
            record.quoted_source("window", &json!({"inherited_user_message":false})),
            json!({"thread_id":"saved-thread","context_window_id":"window"})
        );
    }

    #[test]
    fn moved_frontier_keeps_object_prefix_and_containment_without_rewriting_its_pin() {
        use std::fs;
        let id = "00000000-0000-4000-8000-000000000001";
        let other = "00000000-0000-4000-8000-000000000002";
        let root = std::env::temp_dir().join(format!(
            "mobility-proof-{}",
            crate::config::random_hex(6).unwrap()
        ));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let active = root.join("sessions");
        let archive = root.join("archived_sessions");
        fs::create_dir(&active).unwrap();
        fs::create_dir(&archive).unwrap();
        let route = PersistentRoute {
            owner: Some(codex_daemon_client::CodexBinding {
                route: codex_daemon_client::CodexRoute::Socket {
                    path: root.join("unused.sock"),
                },
                reported_home: root.clone(),
                auth: codex_daemon_client::CodexAuthEvidence {
                    requires_openai_auth: true,
                    account_type: None,
                    user_id: None,
                },
            }),
            sqlite_index: None,
            sqlite_home: Some(root.clone()),
            sessions_root: root.clone(),
            model_provider: "fixture-provider".into(),
        };
        let name = format!("rollout-2026-11-30T00-00-00-{id}.jsonl");
        let path = active.join(&name);
        let bytes =
            format!("{}\n", json!({"type":"session_meta","payload":{"id":id}})).into_bytes();
        fs::write(&path, &bytes).unwrap();
        let source = route.read_physical(&path, None).unwrap();
        let frontier = ContextFrontier {
            thread_id: id.into(),
            window: "window".into(),
            physical: source.physical,
            end_byte: bytes.len() as u64,
            prefix_digest: sha256_bytes(&bytes),
            fragments: Vec::new(),
        };
        let frozen = serde_json::to_vec(&frontier).unwrap();
        let moved = archive.join(&name);
        fs::rename(&path, &moved).unwrap();
        let source = route.read_physical(&moved, None).unwrap();
        assert_ne!(frontier.physical.path, source.physical.path);
        assert_eq!(frontier.physical.inode, source.physical.inode);
        validate_context_frontier(&source, id, &frontier).unwrap();

        fs::copy(&moved, &path).unwrap();
        let replacement = route.read_physical(&path, None).unwrap();
        assert_ne!(replacement.physical.inode, frontier.physical.inode);
        assert!(validate_context_frontier(&replacement, id, &frontier).is_err());
        fs::remove_file(&path).unwrap();
        fs::write(&moved, b"changed history\n").unwrap();
        assert!(validate_context_frontier(
            &route.read_physical(&moved, None).unwrap(),
            id,
            &frontier
        )
        .is_err());
        fs::write(&moved, &bytes).unwrap();
        let compressed = archive.join(format!("{name}.zst"));
        fs::rename(&moved, &compressed).unwrap();
        assert!(route.read_physical(&compressed, None).is_err());
        fs::rename(&compressed, &moved).unwrap();
        let reverted = archive.join(format!("rollout-2026-11-30T00-00-00-{id}_{other}.jsonl"));
        fs::rename(&moved, &reverted).unwrap();
        assert!(validate_context_frontier(
            &route.read_physical(&reverted, None).unwrap(),
            id,
            &frontier
        )
        .is_err());
        fs::rename(&reverted, &moved).unwrap();

        let outside =
            root.with_file_name(format!("outside-{}", crate::config::random_hex(6).unwrap()));
        fs::create_dir(&outside).unwrap();
        let outside_path = outside.join(&name);
        fs::rename(&moved, &outside_path).unwrap();
        assert!(route.read_physical(&outside_path, None).is_err());
        fs::rename(&outside_path, &path).unwrap();
        fs::remove_dir(outside).unwrap();
        validate_context_frontier(&route.read_physical(&path, None).unwrap(), id, &frontier)
            .unwrap();
        assert_eq!(serde_json::to_vec(&frontier).unwrap(), frozen);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn relocated_evidence_comparison_keeps_frozen_fingerprint_and_current_bytes() {
        let name = "rollout-2026-11-30T00-00-00-00000000-0000-4000-8000-000000000001.jsonl";
        let physical = PhysicalRollout {
            path: std::path::Path::new("/owner/sessions").join(name),
            device: 1,
            inode: 2,
            root: (1, 3),
            sqlite_home: (1, 4),
        };
        for captured in [false, true] {
            let mut frontier_physical = physical.clone();
            if captured {
                frontier_physical.path = std::path::Path::new("/owner/earlier").join(name);
            }
            let original = ProducerEvidence {
                physical: Some(physical.clone()),
                cwd: "/project".into(),
                window: "window".into(),
                first_turn: false,
                users: Vec::new(),
                turn_id: "turn".into(),
                base: None,
                adoption: None,
                hidden_indices: Default::default(),
                context_indices: Default::default(),
                hydration_windows: None,
                context_import: Some(ContextImportProof {
                    frontier: ContextFrontier {
                        thread_id: "thread".into(),
                        window: "window".into(),
                        physical: frontier_physical,
                        end_byte: 10,
                        prefix_digest: [7; 32],
                        fragments: Vec::new(),
                    },
                    prefix_len: 1,
                    leading_developer: false,
                    history: vec![json!({"role":"user","content":"old"})],
                }),
            };
            let frozen_digest = original.fingerprint();
            let mut current = original.clone();
            current.physical.as_mut().unwrap().path =
                std::path::Path::new("/owner/archived_sessions").join(name);
            if !captured {
                current.context_import.as_mut().unwrap().frontier.physical =
                    current.physical.clone().unwrap();
            }
            let observed_digest = current.fingerprint();
            assert_ne!(observed_digest, frozen_digest);
            assert_eq!(
                current.fingerprint_at_frozen_source(&physical, captured),
                Some(frozen_digest)
            );
            assert_eq!(current.fingerprint(), observed_digest);
            current.cwd = "/changed-project".into();
            assert_ne!(
                current.fingerprint_at_frozen_source(&physical, captured),
                Some(frozen_digest)
            );
            for field in ["inode", "device", "root", "home"] {
                let mut changed = physical.clone();
                match field {
                    "inode" => changed.inode += 1,
                    "device" => changed.device += 1,
                    "root" => changed.root.1 += 1,
                    "home" => changed.sqlite_home.1 += 1,
                    _ => unreachable!(),
                }
                assert!(current
                    .fingerprint_at_frozen_source(&changed, captured)
                    .is_none());
            }
        }
    }
}

/// A configured physical corpus and exact owner, not a path from the request.
/// The daemon is optional for the overall Provider: only this explicit route
/// uses the qualified official thread/read owner primitive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentRoute {
    pub owner: Option<codex_daemon_client::CodexBinding>,
    // Historical authority evidence only. Keep it decodable and comparable;
    // current configuration and execution reject direct SQLite access.
    pub sqlite_index: Option<std::path::PathBuf>,
    #[serde(default)]
    pub sqlite_home: Option<std::path::PathBuf>,
    pub sessions_root: std::path::PathBuf,
    pub model_provider: String,
}
impl PersistentRoute {
    pub fn valid(&self) -> bool {
        self.sessions_root.is_absolute()
            && token(&self.model_provider)
            && self.owner.is_some() != self.sqlite_index.is_some()
            && self.sqlite_home.as_ref().is_none_or(|p| p.is_absolute())
            && self.sqlite_index.as_ref().is_none_or(|p| {
                p.is_absolute()
                    && self
                        .sqlite_home
                        .as_ref()
                        .is_some_and(|h| p.parent() == Some(h.as_path()))
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
pub enum ProjectScope {
    Unscoped,
    Existing { project_id: String },
    AuthorizedCreate { name: String },
}
impl ProjectScope {
    pub fn valid(&self) -> bool {
        match self {
            Self::Unscoped => true,
            Self::Existing { project_id } => token(project_id),
            Self::AuthorizedCreate { name } => {
                !name.is_empty()
                    && name.len() <= 120
                    && name.trim() == name
                    && !name.chars().any(char::is_control)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoveredItem {
    pub id: String,
    pub digest: [u8; 32],
    pub turn_id: String,
    pub genuine: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhysicalRollout {
    pub path: std::path::PathBuf,
    pub device: u64,
    pub inode: u64,
    pub root: (u64, u64),
    pub sqlite_home: (u64, u64),
}
impl PhysicalRollout {
    /// A path locates an owned file; moving that same rollout object
    /// within the configured corpus does not create a different source.
    pub fn same_object(&self, other: &Self) -> bool {
        self.device == other.device
            && self.inode == other.inode
            && self.root == other.root
            && self.sqlite_home == other.sqlite_home
            && (self.path == other.path
                || (self.path.file_name() == other.path.file_name()
                    && rollout_ids(&self.path).is_some()))
    }
}

/// The exact source prefix explicitly admitted as historical context.
/// This contains no conversation payload, native head, or success claim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextFrontier {
    pub thread_id: String,
    pub window: String,
    pub physical: PhysicalRollout,
    pub end_byte: u64,
    pub prefix_digest: [u8; 32],
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fragments: Vec<ContextFragment>,
}
impl ContextFrontier {
    pub fn valid(&self) -> bool {
        token(&self.thread_id)
            && token(&self.window)
            && self.physical.path.is_absolute()
            && self.end_byte > 0
            && self.end_byte <= MAX_ROLLOUT
            && self.fragments.len() <= 64
            && self.fragments.iter().enumerate().all(|(index, fragment)| {
                fragment.valid()
                    && fragment.physical.path != self.physical.path
                    && fragment.physical.root == self.physical.root
                    && fragment.physical.sqlite_home == self.physical.sqlite_home
                    && !self.fragments[index + 1..].iter().any(|other| {
                        other.position.rollout_id == fragment.position.rollout_id
                            || other.physical.path == fragment.physical.path
                    })
            })
            && self
                .fragments
                .iter()
                .try_fold(self.end_byte, |size, fragment| {
                    size.checked_add(fragment.position.end_byte_offset)
                })
                .is_some_and(|size| size <= MAX_ROLLOUT)
    }

    fn physical_sources(&self) -> impl Iterator<Item = &PhysicalRollout> {
        std::iter::once(&self.physical)
            .chain(self.fragments.iter().map(|fragment| &fragment.physical))
    }
}

/// The upstream bookmark names an immutable rollout, including after revert.
/// Its JSON field predates the distinction between thread and rollout IDs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryPosition {
    #[serde(rename = "thread_id")]
    pub rollout_id: String,
    pub end_ordinal_exclusive: u64,
    pub end_byte_offset: u64,
}
impl HistoryPosition {
    fn valid(&self) -> bool {
        uuid_id(&self.rollout_id)
            && self.end_ordinal_exclusive > 0
            && self.end_byte_offset > 0
            && self.end_byte_offset <= MAX_ROLLOUT
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextFragment {
    pub position: HistoryPosition,
    pub physical: PhysicalRollout,
    pub prefix_digest: [u8; 32],
}
impl ContextFragment {
    fn valid(&self) -> bool {
        self.position.valid()
            && self.physical.path.is_absolute()
            && rollout_ids(&self.physical.path)
                .is_some_and(|(_, rollout)| rollout == self.position.rollout_id)
    }
}

fn uuid_id(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

/// Read the upstream filename's two explicit identity slots. The timestamp
/// is never used to choose or infer a source file.
fn rollout_ids(path: &std::path::Path) -> Option<(&str, &str)> {
    let name = path
        .file_name()?
        .to_str()?
        .strip_prefix("rollout-")?
        .strip_suffix(".jsonl")?;
    let timestamp = name.get(..19)?;
    if !timestamp
        .bytes()
        .enumerate()
        .all(|(index, byte)| match index {
            4 | 7 | 13 | 16 => byte == b'-',
            10 => byte == b'T',
            _ => byte.is_ascii_digit(),
        })
        || name.get(19..20)? != "-"
    {
        return None;
    }
    let names = name.get(20..)?;
    let (thread, rollout) = names.split_once('_').unwrap_or((names, names));
    (uuid_id(thread) && uuid_id(rollout)).then_some((thread, rollout))
}

#[derive(Clone, Debug, Serialize)]
pub struct ContextImportProof {
    pub frontier: ContextFrontier,
    /// Canonical input preceding the genuinely new current-turn input.
    pub prefix_len: usize,
    /// A leading stock developer item is a current instruction, not a
    /// historical assistant/tool record. It retains its existing role.
    pub leading_developer: bool,
    /// Existing canonical item representation with its proven source IDs.
    /// This is request-local projection data, never a second state file.
    pub history: Vec<Value>,
}

#[derive(Clone, Debug)]
pub struct ProducerEvidence {
    pub physical: Option<PhysicalRollout>,
    pub cwd: String,
    pub window: String,
    pub first_turn: bool,
    pub users: Vec<(usize, CoveredItem)>,
    pub turn_id: String,
    /// Fingerprint of the stock leading developer item, when not part of
    /// rollout history. Used only with typed replacement lineage.
    pub base: Option<[u8; 32]>,
    pub adoption: Option<AdoptionProof>,
    pub hidden_indices: std::collections::HashSet<usize>,
    pub context_import: Option<ContextImportProof>,
    pub context_indices: std::collections::HashSet<usize>,
    // Recomputed source authority, not another stored frontier or intent field.
    hydration_windows: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AdoptionProof {
    pub previous_window: String,
    pub window: String,
    pub response_id: String,
    pub summary_digest: [u8; 32],
    pub prefix_len: usize,
}
impl ProducerEvidence {
    /// Hydration changes a source-proven window label, never the completed
    /// input prefix or Native head. A checkpoint removes these alternatives.
    pub fn permits_hydration(&self, previous: &str, physical: &PhysicalRollout) -> bool {
        self.physical
            .as_ref()
            .is_some_and(|current| current.same_object(physical))
            && self.hydration_windows.as_ref().is_some_and(|(cold, fork)| {
                previous != self.window
                    && [cold.as_str(), fork.as_str()].contains(&previous)
                    && [cold.as_str(), fork.as_str()].contains(&self.window.as_str())
            })
    }

    /// Compare a relocated source in the existing Original's frozen
    /// representation. This never changes the durable intent or frontier.
    pub fn fingerprint_at_frozen_source(
        &self,
        physical: &PhysicalRollout,
        captured_context: bool,
    ) -> Option<[u8; 32]> {
        if !self.physical.as_ref()?.same_object(physical) {
            return None;
        }
        let mut evidence = self.clone();
        evidence.physical = Some(physical.clone());
        if !captured_context {
            if let Some(context) = &mut evidence.context_import {
                if !context.frontier.physical.same_object(physical) {
                    return None;
                }
                // Only the inherited frontier is request-local. An explicit
                // captured frontier retains its own independent frozen path.
                context.frontier.physical = physical.clone();
            }
        }
        Some(evidence.fingerprint())
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        let mut hidden: Vec<_> = self.hidden_indices.iter().copied().collect();
        hidden.sort_unstable();
        let mut context: Vec<_> = self.context_indices.iter().copied().collect();
        context.sort_unstable();
        let core = (
            &self.physical,
            &self.cwd,
            &self.window,
            &self.users,
            &self.turn_id,
            self.base,
            &self.adoption,
            hidden,
        );
        // Preserve frozen v6 intent hashes when no context is imported.
        // Adding a capability must not rewrite an earlier original's proof.
        let bytes = if self.context_import.is_none() && context.is_empty() {
            serde_json::to_vec(&core)
        } else {
            serde_json::to_vec(&(core, &self.context_import, context))
        };
        sha256_bytes(&bytes.expect("typed producer evidence"))
    }
}
const MEMENTO_PREFIX: &str = "Another language model started to solve this problem and produced a summary of its thinking process. You also have access to the state of the tools that were used by that language model. Use this to build on the work that has already been done and avoid duplicating work. Here is the summary produced by the other language model, use the information in this summary to assist with your own analysis:\n";

/// Content verification is secondary to exact producer lineage. It cannot
/// establish compaction intent or provenance by itself.
fn summary_digest(text: &str) -> Result<[u8; 32]> {
    let summary = text
        .strip_prefix(MEMENTO_PREFIX)
        .filter(|s| !s.is_empty())
        .ok_or_else(provenance_unavailable)?;
    Ok(sha256_bytes(summary.as_bytes()))
}
fn provenance_unavailable() -> ProviderError {
    ProviderError::unavailable(
        "producer_provenance_unavailable",
        "exact authorized producer rollout evidence is unavailable",
    )
}
fn contradiction() -> ProviderError {
    ProviderError::bad_request(
        "producer_provenance_conflict",
        "producer rollout evidence contradicts the request",
    )
}

const MAX_ROLLOUT: u64 = 64 * 1024 * 1024;

struct RolloutSource {
    physical: PhysicalRollout,
    bytes: Vec<u8>,
}

fn validate_context_frontier(
    source: &RolloutSource,
    thread: &str,
    frontier: &ContextFrontier,
) -> Result<()> {
    let end = usize::try_from(frontier.end_byte).map_err(|_| contradiction())?;
    if frontier.thread_id != thread
        || !frontier.physical.same_object(&source.physical)
        || !source.bytes.get(..end).is_some_and(|prefix| {
            prefix.ends_with(b"\n") && sha256_bytes(prefix) == frontier.prefix_digest
        })
    {
        return Err(contradiction());
    }
    Ok(())
}

struct ParsedRollout {
    physical: PhysicalRollout,
    rows: Vec<(Value, u64)>,
    owner: String,
    base: Option<HistoryPosition>,
    paginated: bool,
}
impl ParsedRollout {
    fn parse(source: &RolloutSource) -> Result<Self> {
        let mut rows = Vec::new();
        let mut end = 0;
        for line in source.bytes.split_inclusive(|byte| *byte == b'\n') {
            end += line.len() as u64;
            if !line.iter().all(u8::is_ascii_whitespace) {
                rows.push((strict_json(line).map_err(|_| contradiction())?, end));
            }
        }
        let first = &rows.first().ok_or_else(provenance_unavailable)?.0;
        if first["type"] != "session_meta" {
            return Err(contradiction());
        }
        let meta = &first["payload"];
        let owner = meta["id"]
            .as_str()
            .filter(|id| token(id))
            .ok_or_else(provenance_unavailable)?
            .to_owned();
        let paginated = match meta.get("history_mode") {
            None => false,
            Some(Value::String(mode)) if mode == "legacy" => false,
            Some(Value::String(mode)) if mode == "paginated" => true,
            _ => return Err(provenance_unavailable()),
        };
        let base = meta
            .get("history_base")
            .filter(|base| !base.is_null())
            .map(|base| {
                serde_json::from_value::<HistoryPosition>(base.clone()).map_err(|_| contradiction())
            })
            .transpose()?;
        if base
            .as_ref()
            .is_some_and(|base| !paginated || !base.valid())
        {
            return Err(contradiction());
        }
        if paginated {
            let (named_owner, _) =
                rollout_ids(&source.physical.path).ok_or_else(provenance_unavailable)?;
            if named_owner != owner {
                return Err(contradiction());
            }
            let mut previous = None;
            for (index, (row, _)) in rows.iter().enumerate() {
                let ordinal = row["ordinal"].as_u64().ok_or_else(provenance_unavailable)?;
                if (index == 0
                    && ordinal != base.as_ref().map_or(0, |base| base.end_ordinal_exclusive))
                    || previous.is_some_and(|old| ordinal <= old)
                {
                    return Err(contradiction());
                }
                previous = Some(ordinal);
            }
        }
        Ok(Self {
            physical: source.physical.clone(),
            rows,
            owner,
            base,
            paginated,
        })
    }

    fn bound(&self, position: &HistoryPosition) -> Result<()> {
        let last = self.rows.last().ok_or_else(provenance_unavailable)?;
        if !self.paginated
            || rollout_ids(&self.physical.path).is_none_or(|(_, id)| id != position.rollout_id)
            || last.1 != position.end_byte_offset
            || last.0["ordinal"]
                .as_u64()
                .and_then(|ordinal| ordinal.checked_add(1))
                != Some(position.end_ordinal_exclusive)
        {
            return Err(contradiction());
        }
        Ok(())
    }

    /// Core persists the interrupted fork snapshot after the referenced
    /// child's startup settings. These records close the inherited snapshot,
    /// not a task started by the new child.
    fn inherited_startup(&self, parents: &[Self]) -> Option<std::ops::Range<usize>> {
        if self.base.is_none()
            || self.rows[0].0["payload"]["forked_from_id"]
                .as_str()
                .is_none_or(|id| !token(id))
        {
            return None;
        }
        let settings = &self.rows.get(1)?.0;
        if settings["type"] != "event_msg"
            || settings["payload"]["type"] != "thread_settings_applied"
            || settings["payload"]["thread_id"] != self.owner
        {
            return None;
        }
        let mut end = 2;
        let row = &self.rows.get(end)?.0;
        if row["type"] == "response_item" {
            let item = &row["payload"];
            let metadata = &item["internal_chat_message_metadata_passthrough"];
            if !matches!(item["role"].as_str(), Some("user" | "developer"))
                || metadata["content_item_kinds"] != serde_json::json!(["generic.turn_aborted"])
                || metadata["content_item_metadata"][0]["provenance"]["type"] != "harness"
                || metadata["content_item_metadata"].as_array()?.len() != 1
            {
                return None;
            }
            end += 1;
        }
        let row = &self.rows.get(end)?.0;
        let abort = &row["payload"];
        if row["type"] != "event_msg"
            || abort["type"] != "turn_aborted"
            || abort["reason"] != "interrupted"
            || ["error", "completed_at", "duration_ms"]
                .iter()
                .any(|field| !abort[*field].is_null())
        {
            return None;
        }

        let mut active = None;
        let mut unclosed_user = false;
        let mut uncertain = false;
        for (row, _) in parents.iter().rev().flat_map(|parent| &parent.rows) {
            let payload = &row["payload"];
            match source_event(row) {
                Some("started") => {
                    active = Some(payload);
                    uncertain = false;
                }
                Some("terminal") => {
                    if active.is_some_and(|start: &Value| {
                        !payload["turn_id"].is_null() && payload["turn_id"] != start["turn_id"]
                    }) {
                        // An interleaved terminal needs a richer upstream
                        // projection; it cannot prove this startup envelope.
                        uncertain = true;
                    } else {
                        active = None;
                    }
                    unclosed_user = false;
                }
                _ => {}
            }
            if row["type"] == "event_msg"
                && matches!(
                    payload["type"].as_str(),
                    Some("thread_rolled_back" | "error")
                )
            {
                uncertain = true;
            }
            if row["type"] == "response_item"
                && payload["role"] == "user"
                && (payload["internal_chat_message_metadata_passthrough"].is_null()
                    || payload["internal_chat_message_metadata_passthrough"]
                        ["content_item_metadata"]
                        .as_array()
                        .is_some_and(|parts| {
                            !parts.is_empty()
                                && parts
                                    .iter()
                                    .all(|part| part["provenance"]["type"] == "user")
                        }))
            {
                unclosed_user = true;
            }
        }
        if uncertain
            || match active {
                Some(start) => ["turn_id", "root_turn_id", "started_at"]
                    .iter()
                    .any(|field| abort[*field] != start[*field]),
                None => {
                    !unclosed_user
                        || ["turn_id", "root_turn_id", "started_at"]
                            .iter()
                            .any(|field| !abort[*field].is_null())
                }
            }
        {
            return None;
        }
        Some(2..end + 1)
    }
}

/// Physical source and causal ownership travel together. Inherited records
/// may reconstruct model context but never advance the leaf's lifecycle.
struct HistoryRecord {
    row: Value,
    leaf_end: Option<u64>,
    inherited: bool,
    owner: String,
    rollout_id: Option<String>,
}
impl HistoryRecord {
    fn captured(&self, frontier: &ContextFrontier) -> bool {
        self.inherited || self.leaf_end.is_some_and(|end| end <= frontier.end_byte)
    }

    fn quoted_source(&self, window: &str, metadata: &Value) -> Value {
        let mut source = serde_json::json!({"thread_id":self.owner,"context_window_id":window});
        if self.inherited {
            source["inherited"] = Value::Bool(true);
            if let Some(id) = &self.rollout_id {
                source["rollout_id"] = Value::String(id.clone());
            }
            if let Some(inherited) = metadata
                .get("inherited_user_message")
                .and_then(Value::as_bool)
            {
                source["inherited_user_message"] = Value::Bool(inherited);
            }
        }
        source
    }
}

struct SourceHistory<'a> {
    leaf: &'a RolloutSource,
    rows: Vec<HistoryRecord>,
    fragments: Vec<ContextFragment>,
    inherited_end: Option<u64>,
    // Only an ordinary full fork with its exact immediate source header.
    // Other child/reset shapes retain their existing single-window contract.
    fork_window: Option<String>,
}

struct SourceWindows {
    initial: Option<String>,
    current: String,
    hydration: Option<(String, String)>,
}

enum ContextSource<'a> {
    Captured(&'a ContextFrontier, bool),
    Inherited(&'a ContextFrontier),
}
impl ContextSource<'_> {
    fn frontier(&self) -> &ContextFrontier {
        match self {
            Self::Captured(frontier, _) | Self::Inherited(frontier) => frontier,
        }
    }
}
impl<'a> SourceHistory<'a> {
    fn assemble(
        source: &'a RolloutSource,
        leaf: ParsedRollout,
        parents: Vec<ParsedRollout>,
        fragments: Vec<ContextFragment>,
    ) -> Result<Self> {
        let header = &leaf.rows[0].0["payload"];
        let fork = header["forked_from_id"].as_str().filter(|id| token(id));
        let owned_ordinal = header["subagent_history_start_ordinal"].as_u64();
        let copied = fork.is_some() && leaf.base.is_none();
        let boundary = if let Some(ordinal) = owned_ordinal {
            if !leaf.paginated {
                return Err(contradiction());
            }
            leaf.rows
                .iter()
                .enumerate()
                .skip(1)
                .find_map(|(index, (row, _))| {
                    row["ordinal"]
                        .as_u64()
                        .is_some_and(|at| at >= ordinal)
                        .then_some(index)
                })
                .ok_or_else(provenance_unavailable)?
        } else if copied {
            leaf.rows
                .iter()
                .position(|(row, _)| {
                    row["type"] == "event_msg"
                        && row["payload"]["type"] == "thread_settings_applied"
                        && row["payload"]["thread_id"] == leaf.owner
                })
                .ok_or_else(provenance_unavailable)?
        } else {
            1
        };
        if boundary == 0 {
            return Err(contradiction());
        }
        if copied {
            let inherited_header = leaf.rows[1..boundary]
                .iter()
                .find(|(row, _)| row["type"] == "session_meta")
                .ok_or_else(provenance_unavailable)?;
            if inherited_header.0["payload"]["id"].as_str() != fork {
                return Err(contradiction());
            }
        }
        let fork_window = if header["thread_source"] == "user"
            && header["parent_thread_id"].is_null()
            && owned_ordinal.is_none()
        {
            let source_header = if copied {
                leaf.rows[1..boundary]
                    .iter()
                    .find(|(row, _)| row["type"] == "session_meta")
                    .map(|(row, _)| &row["payload"])
            } else {
                parents
                    .first()
                    .filter(|parent| {
                        Some(parent.owner.as_str()) == fork
                        // After physical revert the bookmark alone is not the
                        // logical source's canonical initialization header.
                        && rollout_ids(&parent.physical.path)
                            .is_some_and(|(_, rollout)| Some(rollout) == fork)
                    })
                    .map(|parent| &parent.rows[0].0["payload"])
            };
            source_header
                .filter(|source| source["id"].as_str() == fork)
                .and_then(|source| source["context_window"]["window_id"].as_str())
                .filter(|window| token(window))
                .map(str::to_owned)
        } else {
            None
        };
        let inherited_startup = leaf.inherited_startup(&parents);
        let mut inherited_end =
            (boundary > 1 || !parents.is_empty()).then_some(leaf.rows[boundary - 1].1);
        if let Some(startup) = &inherited_startup {
            inherited_end = Some(leaf.rows[startup.end - 1].1);
        }
        let has_parent = header["parent_thread_id"].as_str().is_some_and(token)
            || fork.is_some()
            || leaf.base.is_some();
        let header_end = leaf.rows[0].1;
        let leaf_id = rollout_ids(&leaf.physical.path).map(|(_, id)| id.to_owned());
        let mut rows = Vec::new();
        rows.push(HistoryRecord {
            row: leaf.rows[0].0.clone(),
            leaf_end: Some(leaf.rows[0].1),
            inherited: false,
            owner: leaf.owner.clone(),
            rollout_id: leaf_id.clone(),
        });
        for parent in parents.into_iter().rev() {
            let id = rollout_ids(&parent.physical.path).map(|(_, id)| id.to_owned());
            rows.extend(parent.rows.into_iter().map(|(row, _)| HistoryRecord {
                row,
                leaf_end: None,
                inherited: true,
                owner: parent.owner.clone(),
                rollout_id: id.clone(),
            }));
        }
        for (index, (row, end)) in leaf.rows.into_iter().enumerate().skip(1) {
            // Fresh children can inherit retained items without a full fork.
            // Only the bound source envelope supplies this classification;
            // the Responses wire and old item text never confer it.
            let retained = if row["type"] == "response_item" {
                match row["metadata"].get("inherited_user_message") {
                    None | Some(Value::Bool(false)) => false,
                    Some(Value::Bool(true)) if has_parent => true,
                    _ => return Err(contradiction()),
                }
            } else {
                false
            };
            if retained {
                inherited_end.get_or_insert(header_end);
            }
            rows.push(HistoryRecord {
                row,
                leaf_end: Some(end),
                inherited: index < boundary
                    || retained
                    || inherited_startup
                        .as_ref()
                        .is_some_and(|range| range.contains(&index)),
                owner: leaf.owner.clone(),
                rollout_id: leaf_id.clone(),
            });
        }
        Ok(Self {
            leaf: source,
            rows,
            fragments,
            inherited_end,
            fork_window,
        })
    }

    /// Core persists the leaf's initial window, but a new ordinary fork
    /// hydrates its immediate source's window. A later cold resume hydrates
    /// the leaf's header. There is no durable runtime-mode discriminator:
    /// request-only history_initialization cannot create a candidate here.
    fn windows(
        &self,
        requested: Option<&str>,
        captured: Option<&ContextFrontier>,
    ) -> Result<SourceWindows> {
        let cold = self.rows[0].row["payload"]["context_window"]["window_id"]
            .as_str()
            .filter(|window| token(window))
            .map(str::to_owned);
        let mut candidates = vec![cold];
        // Rollback and incomplete inherited checkpoints need upstream's full
        // surviving-segment replay. Disable only the new hydration authority;
        // an existing cold/one-window path retains its original checks.
        let modeled = self.fork_window.is_some()
            && candidates[0].is_some()
            && !self.rows.iter().any(|record| {
                record.row["type"] == "event_msg"
                    && record.row["payload"]["type"] == "thread_rolled_back"
            })
            && self
                .rows
                .iter()
                .filter(|record| record.inherited)
                .all(|record| {
                    record.row["type"] != "compacted"
                        || (record.row["payload"]["window_number"].as_u64().is_some()
                            && record.row["payload"]["window_id"]
                                .as_str()
                                .is_some_and(token)
                            && record.row["payload"]["replacement_history"].is_array())
                });
        if modeled {
            if let Some(fork) = self
                .fork_window
                .as_ref()
                .filter(|fork| Some(fork.as_str()) != candidates[0].as_deref())
            {
                candidates.push(Some(fork.clone()));
            }
            for record in self.rows.iter().filter(|record| record.inherited) {
                if record.row["type"] == "compacted" {
                    // The checkpoint's current ID replaces both seeds. Its
                    // first/previous IDs are never alternative current IDs.
                    candidates = vec![record.row["payload"]["window_id"]
                        .as_str()
                        .map(str::to_owned)];
                }
            }
        }
        let mut initial = None;
        let mut checkpoint = false;
        for record in self.rows.iter().filter(|record| !record.inherited) {
            if record.row["type"] != "compacted" {
                continue;
            }
            let payload = &record.row["payload"];
            let previous = payload["previous_window_id"]
                .as_str()
                .filter(|window| token(window));
            let next = payload["window_id"]
                .as_str()
                .filter(|window| token(window))
                .ok_or_else(provenance_unavailable)?;
            let old = captured.is_some_and(|frontier| record.captured(frontier));
            if !old
                && (previous == Some(next)
                    || !candidates
                        .iter()
                        .any(|window| window.as_deref() == previous))
            {
                return Err(contradiction());
            }
            // A named captured checkpoint keeps its existing exact frontier;
            // don't impose a new predecessor rule on its pre-capture history.
            initial.get_or_insert_with(|| {
                if old {
                    candidates[0].clone()
                } else {
                    previous.map(str::to_owned)
                }
            });
            candidates = vec![Some(next.to_owned())];
            checkpoint = true;
        }
        let current = match requested {
            Some(window)
                if candidates
                    .iter()
                    .any(|candidate| candidate.as_deref() == Some(window)) =>
            {
                window.to_owned()
            }
            Some(_) => return Err(provenance_unavailable()),
            None => candidates[0].clone().ok_or_else(provenance_unavailable)?,
        };
        let hydration = if checkpoint {
            None
        } else {
            candidates
                .get(1)
                .and_then(|fork| candidates[0].as_ref().zip(fork.as_ref()))
                .map(|(cold, fork)| (cold.clone(), fork.clone()))
        };
        Ok(SourceWindows {
            initial: initial.unwrap_or_else(|| Some(current.clone())),
            current,
            hydration,
        })
    }

    fn inherited_frontier(
        &self,
        thread: &str,
        window: Option<&str>,
    ) -> Result<Option<ContextFrontier>> {
        self.inherited_end
            .map(|end| {
                let window = window.ok_or_else(provenance_unavailable)?;
                Ok(ContextFrontier {
                    thread_id: thread.to_owned(),
                    window: window.to_owned(),
                    physical: self.leaf.physical.clone(),
                    end_byte: end,
                    prefix_digest: sha256_bytes(&self.leaf.bytes[..end as usize]),
                    fragments: self.fragments.clone(),
                })
            })
            .transpose()
    }
}

impl PersistentRoute {
    pub async fn evidence(
        &self,
        metadata: &Value,
        body: &Value,
        context: Option<(ContextFrontier, bool)>,
    ) -> Result<ProducerEvidence> {
        let route = self.clone();
        let metadata = metadata.clone();
        let body = body.clone();
        tokio::task::spawn_blocking(move || {
            route.read_evidence(
                &metadata,
                &body,
                context
                    .as_ref()
                    .map(|(frontier, initial)| (frontier, *initial)),
            )
        })
        .await
        .map_err(|_| provenance_unavailable())?
    }

    /// Capture before future work. An operator imports this exact prefix,
    /// without manufacturing an original execution or a native receipt.
    pub fn capture_context(
        &self,
        thread: &str,
        ancestor_paths: &[std::path::PathBuf],
    ) -> Result<ContextFrontier> {
        let source = self.read_rollout(thread)?;
        let history = self.source_history(&source, None, ancestor_paths)?;
        let windows = history.windows(None, None)?;
        let mut identity = false;
        let mut window = windows.initial;
        let mut active_turn: Option<String> = None;
        let mut terminal = false;
        let mut idle_tail_input = false;
        for record in &history.rows {
            if record.inherited {
                continue;
            }
            let row = &record.row;
            let payload = &row["payload"];
            match row["type"].as_str() {
                Some("session_meta") => {
                    if identity
                        || payload["id"] != thread
                        || payload["model_provider"] != self.model_provider
                    {
                        return Err(contradiction());
                    }
                    identity = true;
                }
                Some("compacted") => {
                    if payload["previous_window_id"].as_str() != window.as_deref() {
                        return Err(contradiction());
                    }
                    window = payload["window_id"].as_str().map(str::to_owned);
                    idle_tail_input |= terminal && active_turn.is_none();
                }
                Some("event_msg") if source_event(row) == Some("started") => {
                    let turn = payload["turn_id"]
                        .as_str()
                        .filter(|value| token(value))
                        .ok_or_else(provenance_unavailable)?;
                    if active_turn.is_some() {
                        return Err(provenance_unavailable());
                    }
                    active_turn = Some(turn.to_owned());
                    idle_tail_input = false;
                }
                Some("event_msg") if source_event(row) == Some("terminal") => {
                    let turn = payload["turn_id"]
                        .as_str()
                        .filter(|value| token(value))
                        .ok_or_else(provenance_unavailable)?;
                    if active_turn.as_deref() != Some(turn) {
                        return Err(provenance_unavailable());
                    }
                    active_turn = None;
                    terminal = true;
                    idle_tail_input = false;
                }
                Some("response_item" | "turn_context") => {
                    idle_tail_input |= terminal && active_turn.is_none();
                }
                _ => {}
            }
        }
        let frontier = ContextFrontier {
            thread_id: thread.to_owned(),
            window: window
                .filter(|value| token(value))
                .ok_or_else(provenance_unavailable)?,
            physical: history.leaf.physical.clone(),
            end_byte: history.leaf.bytes.len() as u64,
            prefix_digest: sha256_bytes(&history.leaf.bytes),
            fragments: history.fragments,
        };
        if !identity || !frontier.valid() || active_turn.is_some() || !terminal || idle_tail_input {
            return Err(provenance_unavailable());
        }
        Ok(frontier)
    }

    fn indexed_thread(&self, thread: &str) -> Result<codex_daemon_client::ThreadMetadata> {
        use std::time::Duration;
        if !token(thread) {
            return Err(provenance_unavailable());
        }
        if self.sqlite_index.is_some() {
            return Err(ProviderError::bad_request(
                "producer_route_unsupported",
                "direct SQLite source access is unsupported; configure the exact Core owner",
            ));
        }
        self.owner
            .as_ref()
            .ok_or_else(provenance_unavailable)?
            .read_thread_metadata(
                thread,
                Duration::from_secs(3),
                "chatgpt-provider",
                env!("CARGO_PKG_VERSION"),
            )
            .map_err(|_| provenance_unavailable())
    }

    fn rollout_path(&self, thread: &str) -> Result<std::path::PathBuf> {
        let row = self.indexed_thread(thread)?;
        if row.model_provider != self.model_provider {
            return Err(contradiction());
        }
        Ok(row.path)
    }

    fn ancestor_path(
        &self,
        position: &HistoryPosition,
        logical_parent: Option<&str>,
    ) -> Result<std::path::PathBuf> {
        let mut failure = None;
        for candidate in std::iter::once(position.rollout_id.as_str())
            .chain(logical_parent.filter(|parent| token(parent) && *parent != position.rollout_id))
        {
            match self.indexed_thread(candidate) {
                Ok(row)
                    if rollout_ids(&row.path).is_some_and(|(owner, rollout)| {
                        rollout == position.rollout_id
                            && (candidate == position.rollout_id || owner == candidate)
                    }) =>
                {
                    return Ok(row.path);
                }
                Ok(_) => {}
                Err(error) => failure = Some(error),
            }
        }
        Err(failure.unwrap_or_else(provenance_unavailable))
    }

    /// All consumers use the same exact-index and physically contained
    /// file read. No missing owner result selects another corpus or route.
    fn read_rollout(&self, thread: &str) -> Result<RolloutSource> {
        self.read_physical(&self.rollout_path(thread)?, None)
    }

    /// An immutable ancestor bookmark grants only its named complete prefix.
    /// The same contained reader pins both leaf snapshots and parent ranges.
    fn read_physical(&self, path: &std::path::Path, end: Option<u64>) -> Result<RolloutSource> {
        use std::fs;
        use std::io::Read;
        use std::os::unix::fs::MetadataExt;
        let root = fs::canonicalize(&self.sessions_root).map_err(|_| provenance_unavailable())?;
        let root_stat = fs::symlink_metadata(&root).map_err(|_| provenance_unavailable())?;
        let sqlite_home = self
            .sqlite_home
            .as_ref()
            .ok_or_else(provenance_unavailable)?;
        let sqlite_stat =
            fs::symlink_metadata(sqlite_home).map_err(|_| provenance_unavailable())?;
        if fs::canonicalize(sqlite_home).map_err(|_| provenance_unavailable())? != *sqlite_home
            || !sqlite_stat.is_dir()
            || sqlite_stat.uid() != unsafe { libc::geteuid() }
            || !root_stat.is_dir()
            || root_stat.uid() != unsafe { libc::geteuid() }
            || root != self.sessions_root
        {
            return Err(provenance_unavailable());
        }
        let actual = fs::canonicalize(path).map_err(|_| provenance_unavailable())?;
        if !actual.starts_with(&root)
            || actual == root
            || actual.extension().and_then(|s| s.to_str()) != Some("jsonl")
        {
            return Err(contradiction());
        }
        let file = open_under_root(&root, &actual).map_err(|_| provenance_unavailable())?;
        let before = file.metadata().map_err(|_| provenance_unavailable())?;
        let mut bytes = Vec::new();
        if end.is_some_and(|end| end == 0 || end > MAX_ROLLOUT) {
            return Err(provenance_unavailable());
        }
        file.take(end.unwrap_or(MAX_ROLLOUT + 1))
            .read_to_end(&mut bytes)
            .map_err(|_| provenance_unavailable())?;
        let after = fs::symlink_metadata(&actual).map_err(|_| provenance_unavailable())?;
        if !before.is_file()
            || before.uid() != unsafe { libc::geteuid() }
            || before.dev() != after.dev()
            || before.ino() != after.ino()
            || match end {
                Some(end) => before.len() < end || after.len() < end || bytes.len() as u64 != end,
                None => before.len() != after.len() || before.len() != bytes.len() as u64,
            }
            || bytes.len() as u64 > MAX_ROLLOUT
            || !bytes.ends_with(b"\n")
        {
            return Err(provenance_unavailable());
        }
        Ok(RolloutSource {
            physical: PhysicalRollout {
                path: actual,
                device: before.dev(),
                inode: before.ino(),
                root: (root_stat.dev(), root_stat.ino()),
                sqlite_home: (sqlite_stat.dev(), sqlite_stat.ino()),
            },
            bytes,
        })
    }

    fn source_history<'a>(
        &self,
        source: &'a RolloutSource,
        captured: Option<&ContextFrontier>,
        ancestor_paths: &[std::path::PathBuf],
    ) -> Result<SourceHistory<'a>> {
        use std::collections::{HashMap, HashSet};
        if ancestor_paths.len() > 64 {
            return Err(provenance_unavailable());
        }
        let mut locators = HashMap::new();
        for path in ancestor_paths {
            let (_, id) = rollout_ids(path)
                .filter(|_| path.is_absolute())
                .ok_or_else(provenance_unavailable)?;
            if locators.insert(id.to_owned(), path).is_some() {
                return Err(contradiction());
            }
        }
        let leaf = ParsedRollout::parse(source)?;
        let mut seen = HashSet::new();
        if let Some((_, id)) = rollout_ids(&leaf.physical.path) {
            seen.insert(id.to_owned());
        }
        let mut next = leaf.base.clone();
        let mut size = source.bytes.len() as u64;
        let mut parents = Vec::new();
        let mut fragments = Vec::new();
        while let Some(position) = next {
            if fragments.len() >= 64 || !seen.insert(position.rollout_id.clone()) {
                return Err(contradiction());
            }
            size = size
                .checked_add(position.end_byte_offset)
                .filter(|size| *size <= MAX_ROLLOUT)
                .ok_or_else(provenance_unavailable)?;
            let pinned = captured.and_then(|frontier| {
                frontier
                    .fragments
                    .iter()
                    .find(|fragment| fragment.position.rollout_id == position.rollout_id)
            });
            let current = parents.last().unwrap_or(&leaf);
            let logical_parent = current.rows[0].0["payload"]["forked_from_id"].as_str();
            let path = if let Some(pinned) = pinned {
                if pinned.position != position {
                    return Err(contradiction());
                }
                pinned.physical.path.clone()
            } else if captured.is_some() {
                return Err(contradiction());
            } else if let Some(path) = locators.remove(&position.rollout_id) {
                path.clone()
            } else {
                // The thread index is a locator only when its selected file
                // is the exact immutable rollout named by the bookmark. A
                // reverted parent's logical ID comes from the saved source,
                // never from the wire or a search for a similarly named file.
                self.ancestor_path(&position, logical_parent)?
            };
            if rollout_ids(&path).is_none_or(|(_, id)| id != position.rollout_id) {
                return Err(provenance_unavailable());
            }
            let source = self.read_physical(&path, Some(position.end_byte_offset));
            let source = if let Some(pinned) = pinned.filter(|pinned| {
                !source
                    .as_ref()
                    .is_ok_and(|source| pinned.physical.same_object(&source.physical))
            }) {
                // A removed or replaced locator can only be recovered through
                // the same exact source-derived Core metadata candidate. It
                // must still name the frozen object and immutable prefix.
                let relocated = self.read_physical(
                    &self.ancestor_path(&position, logical_parent)?,
                    Some(position.end_byte_offset),
                )?;
                if !pinned.physical.same_object(&relocated.physical) {
                    return Err(contradiction());
                }
                relocated
            } else {
                source?
            };
            let fragment = ContextFragment {
                position: position.clone(),
                physical: source.physical.clone(),
                prefix_digest: sha256_bytes(&source.bytes),
            };
            if pinned.is_some_and(|pinned| {
                pinned.position != fragment.position
                    || !pinned.physical.same_object(&fragment.physical)
                    || pinned.prefix_digest != fragment.prefix_digest
            }) {
                return Err(contradiction());
            }
            let fragment = pinned.cloned().unwrap_or(fragment);
            let parent = ParsedRollout::parse(&source)?;
            parent.bound(&position)?;
            next = parent.base.clone();
            parents.push(parent);
            fragments.push(fragment);
        }
        if !locators.is_empty() || captured.is_some_and(|frontier| frontier.fragments != fragments)
        {
            return Err(contradiction());
        }
        SourceHistory::assemble(source, leaf, parents, fragments)
    }

    /// Shared bounded observation of a producer that may still be flushing.
    /// Both access and execution use the same exact index and physical reader.
    fn read_verified<T>(
        &self,
        thread: &str,
        verify: impl Fn(RolloutSource) -> Result<T>,
    ) -> Result<T> {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_millis(750);
        loop {
            match self.read_rollout(thread).and_then(&verify) {
                Err(error)
                    if error.code == "producer_provenance_unavailable"
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                result => return result,
            }
        }
    }

    fn read_source_access(
        &self,
        metadata: &Value,
        frontier: Option<&ContextFrontier>,
    ) -> Result<PhysicalRollout> {
        let thread = metadata["thread_id"]
            .as_str()
            .filter(|s| token(s))
            .ok_or_else(provenance_unavailable)?;
        self.read_verified(thread, |source| {
            if let Some(frontier) = frontier {
                validate_context_frontier(&source, thread, frontier)?;
            }
            let history = self.source_history(&source, frontier, &[])?;
            // The first canonical leaf header owns this named source. Copied
            // ancestor headers are historical data, not replacement identity.
            validate_session_meta(
                &history.rows[0].row["payload"],
                metadata,
                &self.model_provider,
            )?;
            Ok(source.physical)
        })
    }

    fn read_evidence(
        &self,
        metadata: &Value,
        body: &Value,
        context: Option<(&ContextFrontier, bool)>,
    ) -> Result<ProducerEvidence> {
        let thread = metadata["thread_id"]
            .as_str()
            .filter(|s| token(s))
            .ok_or_else(provenance_unavailable)?;
        self.read_verified(thread, |source| {
            if let Some((frontier, initial)) = context {
                if initial && frontier.window != metadata["context_window_id"] {
                    return Err(contradiction());
                }
                validate_context_frontier(&source, thread, frontier)?;
            }
            let history =
                self.source_history(&source, context.map(|(frontier, _)| frontier), &[])?;
            let windows = history.windows(
                metadata["context_window_id"].as_str(),
                context.map(|(frontier, _)| frontier),
            )?;
            let inherited = if context.is_none() {
                history.inherited_frontier(thread, windows.initial.as_deref())?
            } else {
                None
            };
            let source_context = context
                .map(|(frontier, initial)| ContextSource::Captured(frontier, initial))
                .or_else(|| inherited.as_ref().map(ContextSource::Inherited));
            let mut evidence = join_rollout(
                &history,
                &windows,
                metadata,
                body,
                &self.model_provider,
                source_context,
            )?;
            evidence.physical = Some(source.physical);
            Ok(evidence)
        })
    }
}

fn open_under_root(
    root: &std::path::Path,
    actual: &std::path::Path,
) -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open("/")?;
    let uid = unsafe { libc::geteuid() };
    let relative = actual.strip_prefix(root).map_err(std::io::Error::other)?;
    let path = root.join(relative);
    let components: Vec<_> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => Some(n),
            _ => None,
        })
        .collect();
    for (i, component) in components.iter().enumerate() {
        let last = i + 1 == components.len();
        let name = std::ffi::CString::new(component.as_bytes()).map_err(std::io::Error::other)?;
        let flags = libc::O_RDONLY
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | if last {
                0
            } else {
                libc::O_PATH | libc::O_DIRECTORY
            };
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        dir = unsafe { std::fs::File::from_raw_fd(fd) };
    }
    let metadata = dir.metadata()?;
    if !metadata.is_file() || metadata.uid() != uid {
        return Err(std::io::Error::other("producer file owner unavailable"));
    }
    Ok(dir)
}

/// Official v1 serialized names and v2 aliases share one event contract.
/// A terminal event proves cessation only, never a successful old effect.
fn source_event(row: &Value) -> Option<&'static str> {
    if row["type"] != "event_msg" {
        return None;
    }
    match row["payload"]["type"].as_str() {
        Some("task_started" | "turn_started") => Some("started"),
        Some("task_complete" | "turn_complete" | "turn_aborted") => Some("terminal"),
        _ => None,
    }
}

/// Project only the submitted historical records, in their saved order.
/// Older records omitted by Codex are not reconstructed or executed here.
struct ImportedContext {
    captured: Vec<(Value, Value)>,
    active: Vec<(Value, Value, bool, Value)>,
    inherited_sources: bool,
}
struct ContextAlignment {
    historical_users: std::collections::HashSet<usize>,
    proof: Option<ContextImportProof>,
}
impl ImportedContext {
    fn read(
        history: &SourceHistory<'_>,
        meta: &Value,
        frontier: &ContextFrontier,
        initial: bool,
    ) -> Result<Self> {
        let mut captured: Vec<(Value, Value)> = Vec::new();
        let mut active = Vec::new();
        let mut started = false;
        let mut turn_context = false;
        let checkpoint = meta["request_kind"] == "compaction";
        for record in &history.rows {
            let row = &record.row;
            let p = &row["payload"];
            let old = record.captured(frontier);
            if initial && !record.inherited {
                match row["type"].as_str() {
                    Some("event_msg") if source_event(row) == Some("started") => {
                        if old && p["turn_id"] == meta["turn_id"] {
                            return Err(contradiction());
                        }
                        if !old {
                            if started || p["turn_id"] != meta["turn_id"] {
                                return Err(provenance_unavailable());
                            }
                            started = true;
                        }
                    }
                    Some("turn_context") if p["turn_id"] == meta["turn_id"] => {
                        if old {
                            return Err(contradiction());
                        }
                        turn_context = true;
                    }
                    Some("event_msg") if !old && source_event(row) == Some("terminal") => {
                        return Err(provenance_unavailable());
                    }
                    Some("compacted") if !old => return Err(provenance_unavailable()),
                    _ => {}
                }
            }
            let source = if row["type"] == "response_item" {
                vec![(p.clone(), row["metadata"].clone())]
            } else if row["type"] == "compacted" {
                active.clear();
                if old {
                    captured.clear();
                }
                let items = p["replacement_history"]
                    .as_array()
                    .cloned()
                    .ok_or_else(provenance_unavailable)?;
                let metadata = p["replacement_history_metadata"].as_array();
                if metadata.is_some_and(|metadata| metadata.len() != items.len()) {
                    return Err(contradiction());
                }
                items
                    .into_iter()
                    .enumerate()
                    .map(|(index, raw)| {
                        (
                            raw,
                            metadata
                                .and_then(|metadata| metadata.get(index))
                                .cloned()
                                .unwrap_or(Value::Null),
                        )
                    })
                    .collect()
            } else {
                continue;
            };
            for (raw, metadata) in source {
                if initial
                    && !old
                    && (checkpoint
                        || !started
                        || !matches!(raw["role"].as_str(), Some("user" | "developer")))
                {
                    // A task that already sampled or published output is
                    // not a new grant, even when that output is omitted.
                    return Err(provenance_unavailable());
                }
                // Unsubmitted source kinds stay covered by the exact byte
                // frontier; they are never silently converted into input.
                // align() strictly canonicalizes every submitted wire item.
                let canonical = match crate::turn::canonical_item(&raw) {
                    Ok(Some(value)) => value,
                    Ok(None) => continue,
                    Err(error) if !old => return Err(error),
                    Err(_) => continue,
                };
                let retained = old
                    || captured.iter().any(|(saved, value)| {
                        saved.get("id").is_some()
                            && saved.get("id") == raw.get("id")
                            && value == &canonical
                    });
                if old {
                    captured.push((raw.clone(), canonical.clone()));
                }
                active.push((
                    raw,
                    canonical,
                    retained,
                    record.quoted_source(&frontier.window, &metadata),
                ));
            }
        }
        if initial && (!started || (!checkpoint && !turn_context)) {
            return Err(provenance_unavailable());
        }
        Ok(Self {
            captured,
            active,
            inherited_sources: history.rows.iter().any(|record| record.inherited),
        })
    }

    /// Internal replacement records retain their actual source IDs. This
    /// is lineage classification, not a second wire-input matcher.
    fn captured_user(&self, item: &Value, canonical: &Value) -> bool {
        canonical["role"] == "user"
            && item.get("id").is_some()
            && self
                .captured
                .iter()
                .any(|(saved, value)| saved.get("id") == item.get("id") && value == canonical)
    }

    /// Decide each submitted item's origin once from its complete ordered
    /// source alignment. Text membership and missing wire IDs confer no
    /// independent authority to promote context into current input.
    fn align(
        &self,
        source: &[Value],
        frontier: &ContextFrontier,
        initial: bool,
        checkpoint: bool,
    ) -> Result<ContextAlignment> {
        use std::collections::{HashMap, HashSet};
        #[derive(Default)]
        struct Matches {
            positions: Vec<usize>,
            captured: Vec<usize>,
        }
        impl Matches {
            fn push(&mut self, index: usize, old: bool) {
                self.positions.push(index);
                self.captured
                    .push(self.captured.last().copied().unwrap_or(0) + usize::from(old));
            }
            fn origin(&self, first: usize, last: usize) -> Result<bool> {
                let old =
                    self.captured[last] - first.checked_sub(1).map_or(0, |i| self.captured[i]);
                if old == 0 {
                    Ok(false)
                } else if old == last - first + 1 {
                    Ok(true)
                } else {
                    Err(provenance_unavailable())
                }
            }
        }
        let mut all: HashMap<Vec<u8>, Matches> = HashMap::new();
        let mut anonymous: HashMap<Vec<u8>, Matches> = HashMap::new();
        let mut named: HashMap<(&str, Vec<u8>), Matches> = HashMap::new();
        let mut ids = HashSet::new();
        for (index, (raw, value, old, _)) in self.active.iter().enumerate() {
            let key = serde_json::to_vec(value).expect("canonical source item");
            all.entry(key.clone()).or_default().push(index, *old);
            if let Some(id) = raw["id"].as_str() {
                ids.insert(id);
                named.entry((id, key)).or_default().push(index, *old);
            } else {
                anonymous.entry(key).or_default().push(index, *old);
            }
        }
        let wire = source
            .iter()
            .filter_map(|raw| match crate::turn::canonical_item(raw) {
                Ok(Some(canonical)) => Some(Ok((raw, canonical))),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            })
            .collect::<Result<Vec<_>>>()?;
        let mut groups = Vec::new();
        let mut leading_developer = false;
        for (index, (raw, canonical)) in wire.iter().enumerate() {
            let key = serde_json::to_vec(canonical).expect("canonical wire item");
            let group = match raw["id"].as_str() {
                Some(id) if ids.contains(id) => named.get(&(id, key)),
                Some(_) => anonymous.get(&key),
                None => all.get(&key),
            };
            if index == 0
                && raw.get("id").is_none()
                && canonical["role"] == "developer"
                && group.is_none()
            {
                leading_developer = true;
            } else {
                groups.push(group.ok_or_else(provenance_unavailable)?);
            }
        }
        let start = usize::from(leading_developer);
        let mut earliest = Vec::new();
        let mut cursor = 0;
        for group in &groups {
            let at = group.positions.partition_point(|index| *index < cursor);
            let index = *group.positions.get(at).ok_or_else(provenance_unavailable)?;
            earliest.push(at);
            cursor = index + 1;
        }
        let mut latest = Vec::new();
        cursor = self.active.len();
        for group in groups.iter().rev() {
            let at = group
                .positions
                .partition_point(|index| *index < cursor)
                .checked_sub(1)
                .ok_or_else(provenance_unavailable)?;
            latest.push(at);
            cursor = group.positions[at];
        }
        latest.reverse();
        let mut historical_users = HashSet::new();
        let mut history = Vec::new();
        let mut prefix_len = start;
        let mut current = false;
        for (offset, (((raw, canonical), group), (first, last))) in wire[start..]
            .iter()
            .zip(groups)
            .zip(earliest.into_iter().zip(latest))
            .enumerate()
        {
            // Every eligible position between the extreme alignments can
            // occur in an ordered match. Require their origins to agree.
            let old = group.origin(first, last)?;
            let (saved, value, _, provenance) = &self.active[group.positions[first]];
            if initial && start == 0 && offset == 0 && !old && canonical["role"] == "developer" {
                // A saved current base instruction can precede inherited
                // child context. It participates in the same ordered match,
                // but remains the one active leading developer item.
                leading_developer = true;
                prefix_len += 1;
                continue;
            }
            if old {
                if initial && current {
                    return Err(contradiction());
                }
                if canonical["role"] == "user" {
                    historical_users.insert(start + offset);
                }
                if initial {
                    let mut quoted = value.clone();
                    if let Some(id) = raw
                        .get("id")
                        .or_else(|| (first == last).then(|| saved.get("id")).flatten())
                    {
                        quoted["id"] = id.clone();
                    }
                    quoted["source"] = if first == last {
                        provenance.clone()
                    } else if self.inherited_sources {
                        // The ordered origin is historical, but an anonymous
                        // item can match several copied source records.
                        // Do not invent one ancestor or source turn identity.
                        serde_json::json!({"capture_thread_id":frontier.thread_id,"context_window_id":frontier.window})
                    } else {
                        serde_json::json!({"thread_id":frontier.thread_id,"context_window_id":frontier.window})
                    };
                    if first == last {
                        if let Some(turn) =
                            saved["internal_chat_message_metadata_passthrough"].get("turn_id")
                        {
                            quoted["source"]["turn_id"] = turn.clone();
                        }
                    }
                    history.push(quoted);
                    prefix_len += 1;
                }
            } else {
                current = true;
                if initial
                    && (checkpoint
                        || !matches!(canonical["role"].as_str(), Some("user" | "developer")))
                {
                    return Err(contradiction());
                }
            }
        }
        if initial && !checkpoint && !current {
            return Err(provenance_unavailable());
        }
        Ok(ContextAlignment {
            historical_users,
            proof: initial.then(|| ContextImportProof {
                frontier: frontier.clone(),
                prefix_len,
                leading_developer,
                history,
            }),
        })
    }
}

/// Canonical leaf execution identity, shared by source access and batch proof.
/// The caller decides which first header owns the leaf; ancestors never do.
fn validate_session_meta(payload: &Value, metadata: &Value, provider: &str) -> Result<()> {
    if payload["id"] != metadata["thread_id"]
        || payload["session_id"] != metadata["session_id"]
        || payload["model_provider"] != provider
        || payload["parent_thread_id"] != metadata["parent_thread_id"]
        || (payload["forked_from_id"] != metadata["forked_from_thread_id"]
            && (metadata["parent_thread_id"].is_null()
                || !metadata["forked_from_thread_id"].is_null()))
    {
        return Err(contradiction());
    }
    if !metadata["parent_thread_id"].is_null() {
        if payload["thread_source"] != metadata["thread_source"] {
            return Err(contradiction());
        }
        let declared = metadata.as_object().ok_or_else(provenance_unavailable)?;
        let source_matches = match declared_subagent(declared)? {
            Some("thread_spawn") => {
                payload["source"]["subagent"]["thread_spawn"]["parent_thread_id"]
                    == metadata["parent_thread_id"]
            }
            Some("review") => payload["source"]["subagent"] == "review",
            Some("guardian") => {
                payload["source"]["internal"] == "guardian"
                    || payload["source"]["subagent"]["other"] == "guardian"
            }
            _ => false,
        };
        if !source_matches {
            return Err(contradiction());
        }
    } else if payload.get("thread_source").is_some()
        && payload["thread_source"] != metadata["thread_source"]
    {
        return Err(contradiction());
    }
    Ok(())
}

fn join_rollout(
    history: &SourceHistory<'_>,
    windows: &SourceWindows,
    meta: &Value,
    body: &Value,
    provider: &str,
    context: Option<ContextSource<'_>>,
) -> Result<ProducerEvidence> {
    use std::collections::{HashMap, HashSet};
    type UserFact = (Value, CoveredItem, bool, usize);
    fn source_cwd(value: &Value) -> Result<String> {
        value
            .as_str()
            .filter(|s| s.starts_with('/') && s.len() <= 4096 && !s.chars().any(char::is_control))
            .map(str::to_owned)
            .ok_or_else(provenance_unavailable)
    }
    fn add_user(
        items: &mut HashMap<String, UserFact>,
        seq: &mut usize,
        item: &Value,
        replacement: bool,
    ) -> Result<()> {
        if item["role"] != "user" {
            return Ok(());
        }
        let id = item["id"]
            .as_str()
            .filter(|s| token(s))
            .ok_or_else(provenance_unavailable)?;
        let canonical = crate::turn::canonical_item(item)?.ok_or_else(provenance_unavailable)?;
        let raw = &item["internal_chat_message_metadata_passthrough"];
        let item_turn = raw["turn_id"]
            .as_str()
            .filter(|s| token(s))
            .ok_or_else(provenance_unavailable)?;
        let kinds = raw["content_item_kinds"]
            .as_array()
            .ok_or_else(provenance_unavailable)?;
        let provenance = raw["content_item_metadata"]
            .as_array()
            .ok_or_else(provenance_unavailable)?;
        let parts = canonical["parts"]
            .as_array()
            .ok_or_else(provenance_unavailable)?;
        if kinds.len() != parts.len() || provenance.len() != parts.len() || parts.is_empty() {
            return Err(contradiction());
        }
        let genuine = kinds
            .iter()
            .zip(provenance)
            .all(|(k, p)| k == "user.text" && p["provenance"]["type"] == "user");
        let hidden = provenance
            .iter()
            .all(|p| p["provenance"]["type"] == "harness");
        let digest = sha256_bytes(
            &serde_json::to_vec(&(&canonical, kinds, provenance)).map_err(|_| contradiction())?,
        );
        let fact = CoveredItem {
            id: id.to_owned(),
            digest,
            turn_id: item_turn.to_owned(),
            genuine,
        };
        if let Some((old, old_fact, old_hidden, _)) = items.get(id) {
            if old != &canonical || old_fact != &fact || old_hidden != &hidden {
                return Err(contradiction());
            }
            if !replacement {
                return Ok(());
            }
        }
        items.insert(id.to_owned(), (canonical, fact, hidden, *seq));
        *seq += 1;
        Ok(())
    }
    let thread = meta["thread_id"]
        .as_str()
        .ok_or_else(provenance_unavailable)?;
    let turn = meta["turn_id"]
        .as_str()
        .ok_or_else(provenance_unavailable)?;
    let window = meta["context_window_id"]
        .as_str()
        .filter(|s| token(s))
        .ok_or_else(provenance_unavailable)?;
    let compacting = meta["request_kind"] == "compaction";
    let wire = body["input"]
        .as_array()
        .ok_or_else(provenance_unavailable)?;
    // Core adds the compaction directive to its request-local history clone;
    // it is not a recorded genuine user input. The remaining source history
    // shares the same ordered provenance projection as ordinary requests.
    let source = if compacting {
        let (checkpoint, source) = wire.split_last().ok_or_else(provenance_unavailable)?;
        if checkpoint["role"] != "user" || checkpoint.get("id").is_some() {
            return Err(provenance_unavailable());
        }
        source
    } else {
        wire.as_slice()
    };
    let declared = meta.as_object().ok_or_else(provenance_unavailable)?;
    let utility = Purpose::from_metadata(declared)?.utility();
    let imported = context
        .as_ref()
        .map(|context| {
            ImportedContext::read(
                history,
                meta,
                context.frontier(),
                matches!(context, ContextSource::Captured(_, true)),
            )
        })
        .transpose()?;
    let mut identity = false;
    let mut cwd: Option<String> = None;
    let mut current_window = windows.initial.clone();
    let mut prior_turns = false;
    let mut started = false;
    let mut settings_cwd = None;
    let mut started_cwd = None;
    let mut items: HashMap<String, UserFact> = HashMap::new();
    let mut active_ids: Option<HashSet<String>> = None;
    let mut seq = 0usize;
    let mut replacement: Option<(Vec<Value>, AdoptionProof)> = None;
    for record in &history.rows {
        if record.inherited {
            continue;
        }
        let old_context = context
            .as_ref()
            .is_some_and(|context| record.captured(context.frontier()));
        let row = &record.row;
        let p = &row["payload"];
        match row["type"].as_str() {
            Some("session_meta") => {
                if identity {
                    return Err(contradiction());
                }
                validate_session_meta(p, meta, provider)?;
                identity = true;
            }
            Some("turn_context") if p["turn_id"] == turn => {
                if !meta["root_turn_id"].is_null() && p["root_turn_id"] != meta["root_turn_id"] {
                    return Err(contradiction());
                }
                let c = source_cwd(&p["cwd"])?;
                if cwd.as_ref().is_some_and(|old| old != &c) {
                    return Err(contradiction());
                }
                cwd = Some(c);
            }
            Some("event_msg")
                if p["type"] == "thread_settings_applied" && p["thread_id"] == thread =>
            {
                settings_cwd = Some(source_cwd(&p["thread_settings"]["cwd"])?);
            }
            Some("event_msg") if source_event(row) == Some("started") => {
                if p["turn_id"] == turn {
                    started = true;
                    started_cwd = settings_cwd.clone();
                } else {
                    prior_turns = true;
                }
            }
            // A first task_started is not proof of unused history. The
            // first turn may itself already have completed or sent output.
            Some("event_msg") if source_event(row) == Some("terminal") => prior_turns = true,
            Some("response_item") => {
                if p["role"] == "assistant" {
                    prior_turns = true;
                }
                if !old_context {
                    add_user(&mut items, &mut seq, p, false)?;
                }
                if let (Some(ids), Some(id)) = (&mut active_ids, p["id"].as_str()) {
                    ids.insert(id.to_owned());
                }
            }
            Some("compacted") if old_context => {
                current_window = p["window_id"]
                    .as_str()
                    .filter(|value| token(value))
                    .map(str::to_owned);
                prior_turns = true;
            }
            Some("compacted") => {
                let prev = p["previous_window_id"]
                    .as_str()
                    .filter(|s| token(s))
                    .ok_or_else(provenance_unavailable)?;
                let next = p["window_id"]
                    .as_str()
                    .filter(|s| token(s))
                    .ok_or_else(provenance_unavailable)?;
                let response = p["compaction_response_id"]
                    .as_str()
                    .filter(|s| token(s))
                    .ok_or_else(provenance_unavailable)?;
                if current_window.as_deref() != Some(prev) || prev == next {
                    return Err(contradiction());
                }
                let rows = p["replacement_history"]
                    .as_array()
                    .filter(|r| !r.is_empty() && r.len() <= 4096)
                    .ok_or_else(provenance_unavailable)?;
                let facts = p["replacement_history_metadata"]
                    .as_array()
                    .filter(|r| r.len() == rows.len())
                    .ok_or_else(provenance_unavailable)?;
                let mut ids = HashSet::new();
                let mut summaries = 0;
                for (item, fact) in rows.iter().zip(facts) {
                    let id = item["id"]
                        .as_str()
                        .filter(|s| token(s))
                        .ok_or_else(provenance_unavailable)?;
                    if !ids.insert(id.to_owned()) || fact["client_authored"] != false {
                        return Err(contradiction());
                    }
                    if item["role"] == "user" {
                        let raw = &item["internal_chat_message_metadata_passthrough"];
                        if raw["content_item_kinds"] == serde_json::json!(["compaction.summary"]) {
                            let text = crate::turn::canonical_item(item)?
                                .ok_or_else(provenance_unavailable)?;
                            if raw["content_item_metadata"][0]["provenance"]["type"] != "harness"
                                || text["parts"] != serde_json::json!([p["message"]])
                            {
                                return Err(contradiction());
                            }
                            summaries += 1;
                        } else if raw["content_item_metadata"]
                            .as_array()
                            .is_some_and(|m| m.iter().any(|v| v["provenance"]["type"] == "user"))
                        {
                            let retained = &fact["retained_source"];
                            if retained["complete"] != true
                                || retained["id"]["message_id"] != id
                                || retained["id"]["turn_id"] != raw["turn_id"]
                                || retained["id"]["role"] != "user"
                                || !(items.contains_key(id)
                                    || imported.as_ref().is_some_and(|source| {
                                        crate::turn::canonical_item(item)
                                            .ok()
                                            .flatten()
                                            .is_some_and(|canonical| {
                                                source.captured_user(item, &canonical)
                                            })
                                    }))
                            {
                                return Err(contradiction());
                            }
                        }
                    }
                    let old_context_item = imported.as_ref().is_some_and(|source| {
                        crate::turn::canonical_item(item)
                            .ok()
                            .flatten()
                            .is_some_and(|canonical| source.captured_user(item, &canonical))
                    });
                    if !old_context_item {
                        add_user(&mut items, &mut seq, item, true)?;
                    }
                }
                if summaries != 1 {
                    return Err(provenance_unavailable());
                }
                let summary_digest =
                    summary_digest(p["message"].as_str().ok_or_else(provenance_unavailable)?)?;
                active_ids = Some(ids);
                current_window = Some(next.to_owned());
                replacement = Some((
                    rows.clone(),
                    AdoptionProof {
                        previous_window: prev.to_owned(),
                        window: next.to_owned(),
                        response_id: response.to_owned(),
                        summary_digest,
                        prefix_len: 0,
                    },
                ));
                prior_turns = true;
            }
            _ => {}
        }
    }
    if !identity
        || !started
        || current_window.as_deref() != Some(window)
        || windows.current != window
    {
        return Err(provenance_unavailable());
    }
    let alignment = context
        .as_ref()
        .map(|context| {
            let initial = match context {
                ContextSource::Captured(_, initial) => *initial,
                ContextSource::Inherited(_) => !prior_turns,
            };
            imported.as_ref().expect("context source").align(
                source,
                context.frontier(),
                initial,
                compacting,
            )
        })
        .transpose()?;
    let context_indices = alignment
        .as_ref()
        .map(|alignment| alignment.historical_users.clone())
        .unwrap_or_default();
    let context_import = alignment.and_then(|alignment| alignment.proof);
    // Only a producer base developer item outside rollout history may
    // precede exact replacement history. Its immutable fingerprint is
    // compared with the admitted source window in the store.
    let base = source
        .first()
        .filter(|i| i["role"] == "developer")
        .map(|i| {
            serde_json::to_vec(i)
                .map(|b| sha256_bytes(&b))
                .map_err(|_| contradiction())
        })
        .transpose()?;
    let adoption = if let Some((rows, mut proof)) = replacement {
        let start =
            if source.first().and_then(|v| v.get("id")) == rows.first().and_then(|v| v.get("id")) {
                0
            } else if base.is_some() {
                1
            } else {
                return Err(provenance_unavailable());
            };
        let end = start + rows.len();
        let actual = source.get(start..end).ok_or_else(provenance_unavailable)?;
        for (raw, wire) in rows.iter().zip(actual) {
            if raw["id"] != wire["id"]
                || crate::turn::canonical_item(raw)? != crate::turn::canonical_item(wire)?
            {
                return Err(contradiction());
            }
        }
        proof.prefix_len = source[..end]
            .iter()
            .map(crate::turn::canonical_item)
            .collect::<Result<Vec<_>>>()?
            .iter()
            .filter(|v| v.is_some())
            .count();
        Some(proof)
    } else {
        None
    };
    let mut users = Vec::new();
    let mut hidden_indices = HashSet::new();
    let mut seen = HashSet::new();
    let mut index = 0;
    let mut last_seq = None;
    for item in source {
        let Some(canonical) = crate::turn::canonical_item(item)? else {
            continue;
        };
        if canonical["role"] == "user" && !context_indices.contains(&index) {
            let id = item["id"]
                .as_str()
                .filter(|s| token(s))
                .ok_or_else(provenance_unavailable)?;
            if !seen.insert(id) || active_ids.as_ref().is_some_and(|ids| !ids.contains(id)) {
                return Err(contradiction());
            }
            let (raw, fact, hidden, raw_seq) = items.get(id).ok_or_else(provenance_unavailable)?;
            if raw != &canonical || last_seq.is_some_and(|previous| previous >= *raw_seq) {
                return Err(contradiction());
            }
            last_seq = Some(*raw_seq);
            users.push((index, fact.clone()));
            if *hidden {
                hidden_indices.insert(index);
            }
        }
        index += 1;
    }
    if !compacting
        && !users.iter().any(|(i, f)| {
            f.turn_id == turn && (f.genuine || (utility && hidden_indices.contains(i)))
        })
    {
        return Err(provenance_unavailable());
    }
    // A later already-recorded genuine user item may be a concurrent
    // steer outside the wire snapshot, or an incomplete submitted batch.
    // Without a positive producer snapshot boundary we cannot distinguish
    // them. Reject the affected new operation before effect; do not drop
    // the item or infer that later means unadmitted.
    if items.values().any(|(_, f, _, _)| {
        f.genuine
            && f.turn_id == turn
            && active_ids.as_ref().is_none_or(|ids| ids.contains(&f.id))
            && !seen.contains(f.id.as_str())
    }) {
        return Err(provenance_unavailable());
    }
    Ok(ProducerEvidence {
        physical: None,
        // Pre-turn compaction precedes the current TurnContext and user
        // records. The latest leaf-owned settings observed before its task
        // start owns cwd; its model is deliberately not a selection signal.
        cwd: cwd
            .or_else(|| {
                (compacting && meta["compaction"]["phase"] == "pre_turn")
                    .then_some(started_cwd)
                    .flatten()
            })
            .ok_or_else(provenance_unavailable)?,
        window: window.to_owned(),
        first_turn: !prior_turns,
        users,
        turn_id: turn.to_owned(),
        base,
        adoption,
        hidden_indices,
        context_import,
        context_indices,
        hydration_windows: windows.hydration.clone(),
    })
}
