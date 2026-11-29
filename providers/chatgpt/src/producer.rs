//! Responses ingress: preserve producer identities before canonical input projection.
//! A route label is not authentication. Only explicitly configured credentials
//! authorize use of producer metadata; no prompt content confers authority.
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
                    (Some("auto"), Some("context_limit"))
                        | (Some("manual"), Some("user_requested"))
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

/// Positive operator enrollment of an unused corpus, not a property of
/// the request, rollout's first task, or a mutable config boolean.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerCohort {
    pub authority: ProducerAuthority,
    pub physical_root: Option<(u64, u64)>,
    #[serde(default)]
    pub physical_sqlite_home: Option<(u64, u64)>,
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
        })
    }
    pub fn valid(&self) -> bool {
        self.authority.can_provision()
            && self.physical_root.is_some() == self.authority.persistent.is_some()
            && self.physical_sqlite_home.is_some() == self.authority.persistent.is_some()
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
    ) -> Result<(Self, crate::config::ProducerRouteConfig)> {
        let route = header(headers, "x-codex-producer-route")?.ok_or_else(|| {
            ProviderError::unauthorized(
                "producer_route_required",
                "configured producer route required",
            )
        })?;
        let cfg = config.producer_routes.get(&route).ok_or_else(|| {
            ProviderError::unauthorized(
                "producer_route_unavailable",
                "configured producer route required",
            )
        })?;
        let supplied = header(headers, "x-codex-producer-token")?.unwrap_or_default();
        let secret = match (&cfg.credential_env, &cfg.credential_file) {
            (Some(env), None) => std::env::var(env).ok(),
            (None, Some(path)) => read_credential(path),
            _ => None,
        }
        .unwrap_or_default();
        if secret.len() < 32 || !constant_time_equal(secret.as_bytes(), supplied.as_bytes()) {
            return Err(ProviderError::unauthorized(
                "producer_route_unauthorized",
                "producer credential unavailable or invalid",
            ));
        }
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
                                    .map(|i| i["id"].as_str().filter(|s| token(s)))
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
                            None => return Err(invalid()),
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
}

/// A configured physical corpus and exact owner, not a path from the request.
/// The daemon is optional for the overall Provider: only this explicit route
/// uses the qualified official thread/read owner primitive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentRoute {
    pub owner: Option<codex_daemon_client::CodexBinding>,
    // Explicit non-daemon route. Shares exact contained rollout verification
    // with the daemon route; never falls back or scans a corpus.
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
#[derive(Debug)]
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
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut hidden: Vec<_> = self.hidden_indices.iter().copied().collect();
        hidden.sort_unstable();
        sha256_bytes(
            &serde_json::to_vec(&(
                &self.physical,
                &self.cwd,
                &self.window,
                &self.users,
                &self.turn_id,
                self.base,
                &self.adoption,
                hidden,
            ))
            .expect("typed producer evidence"),
        )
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

impl PersistentRoute {
    pub async fn evidence(&self, metadata: &Value, body: &Value) -> Result<ProducerEvidence> {
        let route = self.clone();
        let metadata = metadata.clone();
        let body = body.clone();
        tokio::task::spawn_blocking(move || route.read_evidence(&metadata, &body))
            .await
            .map_err(|_| provenance_unavailable())?
    }

    fn read_evidence(&self, metadata: &Value, body: &Value) -> Result<ProducerEvidence> {
        use std::fs;
        use std::io::Read;
        use std::os::unix::fs::MetadataExt;
        use std::time::{Duration, Instant};
        let thread = metadata["thread_id"]
            .as_str()
            .filter(|s| token(s))
            .ok_or_else(provenance_unavailable)?;
        let path = if let Some(owner) = &self.owner {
            let mut client = owner
                .connect(
                    Duration::from_secs(3),
                    "chatgpt-provider",
                    env!("CARGO_PKG_VERSION"),
                )
                .map_err(|_| provenance_unavailable())?;
            let raw = client
                .read_thread_raw(thread, false)
                .map_err(|_| provenance_unavailable())?;
            client.close();
            let snapshot = codex_daemon_client::exact_thread(&raw, thread)
                .map_err(|_| provenance_unavailable())?;
            if snapshot["modelProvider"] != self.model_provider {
                return Err(contradiction());
            }
            std::path::PathBuf::from(
                snapshot["path"]
                    .as_str()
                    .ok_or_else(provenance_unavailable)?,
            )
        } else {
            crate::producer_index::lookup_thread(
                self.sqlite_index
                    .as_deref()
                    .ok_or_else(provenance_unavailable)?,
                self.sqlite_home
                    .as_deref()
                    .ok_or_else(provenance_unavailable)?,
                thread,
                &self.model_provider,
            )?
        };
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
        {
            return Err(provenance_unavailable());
        }
        // Require the configured root to be its actual physical target;
        // the owner path may be a shared-home link into that explicit root.
        if !root.is_absolute() || root != self.sessions_root {
            return Err(provenance_unavailable());
        }
        let actual = fs::canonicalize(&path).map_err(|_| provenance_unavailable())?;
        if !actual.starts_with(&root)
            || actual == root
            || actual.extension().and_then(|s| s.to_str()) != Some("jsonl")
        {
            return Err(contradiction());
        }
        const MAX_ROLLOUT: u64 = 64 * 1024 * 1024;
        let deadline = Instant::now() + Duration::from_millis(750);
        loop {
            let file = open_under_root(&root, &actual).map_err(|_| provenance_unavailable())?;
            let stat = file.metadata().map_err(|_| provenance_unavailable())?;
            let now = fs::symlink_metadata(&actual).map_err(|_| provenance_unavailable())?;
            if !stat.is_file()
                || stat.uid() != unsafe { libc::geteuid() }
                || stat.dev() != now.dev()
                || stat.ino() != now.ino()
                || stat.len() > MAX_ROLLOUT
            {
                return Err(provenance_unavailable());
            }
            let mut bytes = Vec::new();
            file.take(MAX_ROLLOUT + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| provenance_unavailable())?;
            if bytes.len() as u64 > MAX_ROLLOUT {
                return Err(provenance_unavailable());
            }
            // The writer may be appending its last line. Never parse the
            // incomplete suffix or regard missing records as a new user.
            let complete = bytes
                .iter()
                .rposition(|b| *b == b'\n')
                .map(|i| i + 1)
                .unwrap_or(0);
            match join_rollout(&bytes[..complete], metadata, body, &self.model_provider) {
                Ok(mut e) if complete == bytes.len() => {
                    e.physical = Some(PhysicalRollout {
                        path: actual.clone(),
                        device: stat.dev(),
                        inode: stat.ino(),
                        root: (root_stat.dev(), root_stat.ino()),
                        sqlite_home: (sqlite_stat.dev(), sqlite_stat.ino()),
                    });
                    return Ok(e);
                }
                Ok(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                Ok(_) => return Err(provenance_unavailable()),
                Err(e)
                    if e.code == "producer_provenance_unavailable" && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(20))
                }
                Err(e) => return Err(e),
            }
        }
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

fn join_rollout(
    bytes: &[u8],
    meta: &Value,
    body: &Value,
    provider: &str,
) -> Result<ProducerEvidence> {
    use std::collections::{HashMap, HashSet};
    type UserFact = (Value, CoveredItem, bool, usize);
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
    let declared = meta.as_object().ok_or_else(provenance_unavailable)?;
    let utility = Purpose::from_metadata(declared)?.utility();
    let mut identity = false;
    let mut cwd: Option<String> = None;
    let mut current_window = None;
    let mut prior_turns = false;
    let mut started = false;
    let mut items: HashMap<String, UserFact> = HashMap::new();
    let mut active_ids: Option<HashSet<String>> = None;
    let mut seq = 0usize;
    let mut replacement: Option<(Vec<Value>, AdoptionProof)> = None;
    for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let row = strict_json(line).map_err(|_| contradiction())?;
        let p = &row["payload"];
        match row["type"].as_str() {
            Some("session_meta") => {
                if identity
                    || p["id"] != thread
                    || p["session_id"] != meta["session_id"]
                    || p["model_provider"] != provider
                    || p["parent_thread_id"] != meta["parent_thread_id"]
                    || (p["forked_from_id"] != meta["forked_from_thread_id"]
                        && (meta["parent_thread_id"].is_null()
                            || !meta["forked_from_thread_id"].is_null()))
                {
                    return Err(contradiction());
                }
                if !meta["parent_thread_id"].is_null() {
                    if p["thread_source"] != meta["thread_source"] {
                        return Err(contradiction());
                    }
                    let source_matches = match declared_subagent(declared)? {
                        Some("thread_spawn") => {
                            p["source"]["subagent"]["thread_spawn"]["parent_thread_id"]
                                == meta["parent_thread_id"]
                        }
                        Some("review") => p["source"]["subagent"] == "review",
                        Some("guardian") => {
                            p["source"]["internal"] == "guardian"
                                || p["source"]["subagent"]["other"] == "guardian"
                        }
                        _ => false,
                    };
                    if !source_matches {
                        return Err(contradiction());
                    }
                } else if p.get("thread_source").is_some()
                    && p["thread_source"] != meta["thread_source"]
                {
                    return Err(contradiction());
                }
                identity = true;
                // A newly allocated child can carry inherited history. Its
                // origin must be adopted from positive lineage, never from
                // a fresh UUID or a first local task event. Core omits the
                // wire fork projection for children; the saved fork remains
                // authoritative even when the request does not repeat it.
                prior_turns |= !p["forked_from_id"].is_null() || !p["history_base"].is_null();
                current_window = p["context_window"]["window_id"]
                    .as_str()
                    .filter(|s| token(s))
                    .map(str::to_owned);
            }
            Some("turn_context") if p["turn_id"] == turn => {
                if !meta["root_turn_id"].is_null() && p["root_turn_id"] != meta["root_turn_id"] {
                    return Err(contradiction());
                }
                let c = p["cwd"]
                    .as_str()
                    .filter(|s| {
                        s.starts_with('/') && s.len() <= 4096 && !s.chars().any(char::is_control)
                    })
                    .ok_or_else(provenance_unavailable)?;
                if cwd.as_deref().is_some_and(|old| old != c) {
                    return Err(contradiction());
                }
                cwd = Some(c.to_owned());
            }
            Some("event_msg") if p["type"] == "task_started" => {
                if p["turn_id"] == turn {
                    started = true;
                } else {
                    prior_turns = true;
                }
            }
            // A first task_started is not proof of unused history. The
            // first turn may itself already have completed or sent output.
            Some("event_msg") if p["type"] == "task_complete" => prior_turns = true,
            Some("response_item") => {
                if p["role"] == "assistant" {
                    prior_turns = true;
                }
                add_user(&mut items, &mut seq, p, false)?;
                if let (Some(ids), Some(id)) = (&mut active_ids, p["id"].as_str()) {
                    ids.insert(id.to_owned());
                }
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
                                || !items.contains_key(id)
                            {
                                return Err(contradiction());
                            }
                        }
                    }
                    add_user(&mut items, &mut seq, item, true)?;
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
    if !identity || !started || current_window.as_deref() != Some(window) {
        return Err(provenance_unavailable());
    }
    let wire = body["input"]
        .as_array()
        .ok_or_else(provenance_unavailable)?;
    let source = if compacting {
        let (checkpoint, source) = wire.split_last().ok_or_else(provenance_unavailable)?;
        if checkpoint["role"] != "user" || checkpoint.get("id").is_some() {
            return Err(provenance_unavailable());
        }
        source
    } else {
        wire.as_slice()
    };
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
        if canonical["role"] == "user" {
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
        cwd: cwd.ok_or_else(provenance_unavailable)?,
        window: window.to_owned(),
        first_turn: !prior_turns,
        users,
        turn_id: turn.to_owned(),
        base,
        adoption,
        hidden_indices,
    })
}
