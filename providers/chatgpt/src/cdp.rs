//! Single multiplexed Chrome DevTools Protocol (CDP) client over Chromium's
//! private `--remote-debugging-pipe` (NUL-delimited JSON-RPC on FD 3/4).
//!
//! Zero TCP debug listener, zero relay daemon.

use crate::error::{ProviderError, Result};
use crate::session::{
    NativeAdmission, NativePrepared, NativeRejection, NativeTemporaryCompletion, NativeTurnReceipt,
    NativeWireSelection, ResponseThreadMap,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, Notify};

const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_PENDING_REQUESTS: usize = 128;
const MAX_LANE_COMMITTED_EVENTS: usize = 4096;
const MAX_LANE_COMMITTED_BYTES: usize = 8 * 1024 * 1024;
const MAX_LANE_MUTABLE_IDS: usize = 256;
const MAX_LANE_MUTABLE_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);

pub const STREAM_BINDING: &str = "__termuxChatGptStream";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamItemKind {
    ReasoningSummary,
    Commentary,
    Answer,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamEvent {
    Activity,
    Overflow,
    ItemUpsert {
        item_id: String,
        item_kind: StreamItemKind,
        text: String,
        #[serde(default)]
        committed: bool,
        #[serde(default)]
        streamable: bool,
    },
    ItemRemove {
        item_id: String,
    },
    ToolCall {
        #[serde(rename = "call_id")]
        id: String,
        name: String,
        #[serde(default)]
        namespace: Option<String>,
        arguments: String,
        #[serde(default)]
        native_message_id: Option<String>,
        #[serde(default)]
        native_recipient: Option<String>,
    },
    TurnCompleted {
        #[serde(default)]
        chat_id: Option<String>,
        #[serde(default)]
        message_id: Option<String>,
    },
}

#[derive(Deserialize)]
struct BindingUpdate {
    lane_id: String,
    #[serde(flatten)]
    event: StreamEvent,
}

#[derive(Default)]
struct LaneQueue {
    committed: VecDeque<StreamEvent>,
    mutable_order: VecDeque<String>,
    mutable: HashMap<String, StreamEvent>,
    committed_bytes: usize,
    mutable_bytes: usize,
    overflowed: bool,
    activity: bool,
    closed: bool,
}

struct LaneShared {
    queue: Mutex<LaneQueue>,
    notify: Notify,
}

#[derive(Clone)]
pub struct LaneSender {
    shared: Arc<LaneShared>,
}

pub struct LaneReceiver {
    shared: Arc<LaneShared>,
}

pub fn lane_channel() -> (LaneSender, LaneReceiver) {
    let shared = Arc::new(LaneShared {
        queue: Mutex::new(LaneQueue::default()),
        notify: Notify::new(),
    });
    (
        LaneSender {
            shared: Arc::clone(&shared),
        },
        LaneReceiver { shared },
    )
}

impl LaneSender {
    /// Non-blocking enqueue so one stalled lane can never backpressure the shared CDP pipe.
    /// Mutable updates overwrite in-place by `item_id`; committed/terminal events queue losslessly.
    pub fn send_nonblocking(&self, event: StreamEvent) -> bool {
        let Ok(mut q) = self.shared.queue.lock() else {
            return false;
        };
        if q.closed {
            return false;
        }
        if q.overflowed {
            return false;
        }
        match event {
            StreamEvent::Activity => {
                q.activity = true;
            }
            StreamEvent::Overflow => {
                q.overflowed = true;
                q.closed = true;
            }
            StreamEvent::ItemUpsert {
                ref item_id,
                committed: false,
                streamable: false,
                ..
            } => {
                let event_bytes =
                    serde_json::to_vec(&event).map_or(usize::MAX, |bytes| bytes.len());
                let old_bytes = q
                    .mutable
                    .get(item_id)
                    .and_then(|old| serde_json::to_vec(old).ok())
                    .map_or(0, |bytes| bytes.len());
                let next_bytes = q
                    .mutable_bytes
                    .saturating_sub(old_bytes)
                    .saturating_add(event_bytes);
                if (!q.mutable.contains_key(item_id) && q.mutable.len() >= MAX_LANE_MUTABLE_IDS)
                    || next_bytes > MAX_LANE_MUTABLE_BYTES
                {
                    q.overflowed = true;
                    q.closed = true;
                    q.committed.push_back(StreamEvent::Overflow);
                    q.mutable.clear();
                    q.mutable_order.clear();
                    q.mutable_bytes = 0;
                    drop(q);
                    self.shared.notify.notify_one();
                    return false;
                }
                if !q.mutable.contains_key(item_id) {
                    q.mutable_order.push_back(item_id.clone());
                }
                q.mutable_bytes = next_bytes;
                q.mutable.insert(item_id.clone(), event);
            }
            StreamEvent::ItemUpsert { ref item_id, .. }
            | StreamEvent::ItemRemove { ref item_id } => {
                if let Some(old) = q.mutable.remove(item_id) {
                    q.mutable_bytes = q
                        .mutable_bytes
                        .saturating_sub(serde_json::to_vec(&old).map_or(0, |bytes| bytes.len()));
                }
                q.mutable_order.retain(|id| id != item_id);
                // Only adjacent, same-kind append-only snapshots may coalesce.
                // Never erase a revision, deletion, or ordering boundary.
                if let (
                    Some(StreamEvent::ItemUpsert {
                        item_id: old_id,
                        item_kind: old_kind,
                        text: old_text,
                        committed: false,
                        streamable: true,
                    }),
                    StreamEvent::ItemUpsert {
                        item_id,
                        item_kind,
                        text,
                        streamable: true,
                        ..
                    },
                ) = (q.committed.back(), &event)
                {
                    if old_id == item_id
                        && old_kind == item_kind
                        && text.starts_with(old_text.as_str())
                    {
                        let old = q.committed.pop_back().unwrap();
                        q.committed_bytes -= serde_json::to_vec(&old).map_or(0, |b| b.len());
                    }
                }
                let event_bytes =
                    serde_json::to_vec(&event).map_or(usize::MAX, |bytes| bytes.len());
                if q.committed.len() >= MAX_LANE_COMMITTED_EVENTS
                    || q.committed_bytes.saturating_add(event_bytes) > MAX_LANE_COMMITTED_BYTES
                {
                    q.overflowed = true;
                    q.closed = true;
                    q.committed.push_back(StreamEvent::Overflow);
                    drop(q);
                    self.shared.notify.notify_one();
                    return false;
                }
                q.committed_bytes += event_bytes;
                q.committed.push_back(event);
            }
            StreamEvent::ToolCall { .. } | StreamEvent::TurnCompleted { .. } => {
                let event_bytes =
                    serde_json::to_vec(&event).map_or(usize::MAX, |bytes| bytes.len());
                if q.committed.len() >= MAX_LANE_COMMITTED_EVENTS
                    || q.committed_bytes.saturating_add(event_bytes) > MAX_LANE_COMMITTED_BYTES
                {
                    q.overflowed = true;
                    q.closed = true;
                    q.committed.push_back(StreamEvent::Overflow);
                    drop(q);
                    self.shared.notify.notify_one();
                    return false;
                }
                q.committed_bytes += event_bytes;
                q.committed.push_back(event);
            }
        }
        drop(q);
        self.shared.notify.notify_one();
        true
    }

    pub fn close(&self) {
        if let Ok(mut q) = self.shared.queue.lock() {
            q.closed = true;
        }
        self.shared.notify.notify_one();
    }
}

impl LaneReceiver {
    fn pop_locked(q: &mut LaneQueue) -> Option<StreamEvent> {
        if let Some(ev) = q.committed.pop_front() {
            q.committed_bytes = q
                .committed_bytes
                .saturating_sub(serde_json::to_vec(&ev).map_or(0, |bytes| bytes.len()));
            return Some(ev);
        }
        while let Some(id) = q.mutable_order.pop_front() {
            if let Some(ev) = q.mutable.remove(&id) {
                q.mutable_bytes = q
                    .mutable_bytes
                    .saturating_sub(serde_json::to_vec(&ev).map_or(0, |bytes| bytes.len()));
                return Some(ev);
            }
        }
        if q.activity {
            q.activity = false;
            return Some(StreamEvent::Activity);
        }
        None
    }

    pub fn try_recv(&mut self) -> std::result::Result<StreamEvent, mpsc::error::TryRecvError> {
        let Ok(mut q) = self.shared.queue.lock() else {
            return Err(mpsc::error::TryRecvError::Disconnected);
        };
        if let Some(ev) = Self::pop_locked(&mut q) {
            return Ok(ev);
        }
        if q.closed {
            Err(mpsc::error::TryRecvError::Disconnected)
        } else {
            Err(mpsc::error::TryRecvError::Empty)
        }
    }

    pub async fn recv(&mut self) -> Option<StreamEvent> {
        loop {
            let notified = self.shared.notify.notified();
            {
                let Ok(mut q) = self.shared.queue.lock() else {
                    return None;
                };
                if let Some(ev) = Self::pop_locked(&mut q) {
                    return Some(ev);
                }
                if q.closed {
                    return None;
                }
            }
            notified.await;
        }
    }
}

impl Drop for LaneReceiver {
    fn drop(&mut self) {
        if let Ok(mut q) = self.shared.queue.lock() {
            q.closed = true;
        }
    }
}

type StreamRoutes = Arc<Mutex<BTreeMap<(String, String), LaneSender>>>;

pub struct StreamRoute {
    routes: StreamRoutes,
    key: (String, String),
}

impl Drop for StreamRoute {
    fn drop(&mut self) {
        if let Ok(mut routes) = self.routes.lock() {
            if let Some(sender) = routes.remove(&self.key) {
                sender.close();
            }
        }
    }
}

struct CdpCommand {
    method: String,
    params: Value,
    session_id: Option<String>,
    reply: oneshot::Sender<Result<Value>>,
}

// The original CDP request owns this bounded event route, not the model
// decision. It outlives a short control wait and is removed on completion.
#[derive(Clone)]
pub struct NativeLaneFence {
    admission: NativeAdmission,
    wake: bool,
    finishing: bool,
}
impl NativeLaneFence {
    pub fn new(arg: &Value) -> Result<Self> {
        let lane = arg["lane_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or_else(|| {
                ProviderError::bad_request("native_lane_required", "native send requires lane")
            })?;
        Ok(Self {
            admission: NativeAdmission {
                lane_id: lane.to_owned(),
                nonce: crate::config::random_hex(16)?,
                chat_id: arg["chat_id"].as_str().map(str::to_owned),
                source_chat: arg["selection_source_chat"].as_str().map(str::to_owned),
                expected_project_id: arg["project_id"].as_str().map(str::to_owned),
                strict_project: arg["strict_project"] == true || arg["is_continuation"] == true,
                expected_account_id: if arg["strict_project"] == true {
                    arg["expected_account_id"].as_str().map(str::to_owned)
                } else {
                    None
                },
                expected_user_id: arg["expected_user_id"].as_str().map(str::to_owned),
                response_key: arg["response_key"].as_str().map(str::to_owned),
                response_input: if arg["response_key"].is_string() {
                    Some(
                        serde_json::from_value(arg["response_input"].clone()).map_err(|_| {
                            ProviderError::bad_request(
                                "native_admission_invalid",
                                "missing original Responses input identity",
                            )
                        })?,
                    )
                } else {
                    None
                },
                temporary: arg["temporary"] == true,
                prepared: None,
                stop_confirmed: false,
            },
            wake: arg["orch_wake"] == true,
            finishing: false,
        })
    }
    pub fn nonce(&self) -> &str {
        &self.admission.nonce
    }
    pub fn admission(&self) -> &NativeAdmission {
        &self.admission
    }
    fn accepts_selection(&self, selection: &NativeWireSelection) -> bool {
        self.admission.accepts_selection(selection)
    }
    pub fn accepts(&self, receipt: &NativeTurnReceipt) -> bool {
        !self.admission.temporary
            && self.admission.lane_id == receipt.lane_id
            && self
                .admission
                .chat_id
                .as_ref()
                .is_none_or(|c| c == &receipt.chat_id)
            && self.accepts_selection(&receipt.selection)
    }
}
enum NativeEvent {
    Prepared {
        fence: NativeLaneFence,
        session: String,
        prepared: Option<NativePrepared>,
    },
    Observed {
        fence: NativeLaneFence,
        chat: Option<String>,
        stopped: bool,
    },
    Finished(NativeFinish),
    LateFinished(Value),
}
struct NativeFinish {
    fence: NativeLaneFence,
    disposition: NativeDisposition,
    wake: bool,
}
enum NativeDisposition {
    Accepted(NativeTurnReceipt),
    Rejected(NativeRejection),
    TemporaryCompleted(NativeTemporaryCompletion),
    Unresolved,
}
// Parse a live owner event against its original admitted nonce and scope.
// A retired route is not an authorization: the private store must still
// possess that exact attempt, and the same persistence path adjudicates it.
fn native_finish(fence: &NativeLaneFence, raw: &Value) -> Option<NativeFinish> {
    if raw["lane_id"] != fence.admission.lane_id || raw["nonce"] != fence.nonce() {
        return None;
    }
    let receipt = NativeTurnReceipt::from_value(&raw["receipt"]).filter(|r| fence.accepts(r));
    let rejection = (raw["dispatched"] == false)
        .then(|| NativeRejection::from_value(&fence.admission, &raw["rejection"]))
        .flatten();
    let temporary =
        NativeTemporaryCompletion::from_value(&raw["temporary_completion"]).filter(|p| {
            fence.admission.temporary
                && raw["completed"] == true
                && p.lane_id == fence.admission.lane_id
                && p.nonce == fence.nonce()
                && fence.accepts_selection(&p.prepared.selection)
        });
    if (!raw["receipt"].is_null() && receipt.is_none())
        || (!raw["temporary_completion"].is_null() && temporary.is_none())
        || (raw["dispatched"] == false
            && (rejection.is_none() || receipt.is_some() || temporary.is_some()))
        || (raw["dispatched"] != false && !raw["rejection"].is_null())
        || ((receipt.is_some() || temporary.is_some()) && raw["dispatched"] != true)
    {
        return None;
    }
    let wake = !fence.finishing && fence.wake && (raw["dispatched"] == true || rejection.is_some());
    let disposition = if let Some(r) = receipt {
        NativeDisposition::Accepted(r)
    } else if let Some(r) = rejection {
        NativeDisposition::Rejected(r)
    } else if let Some(p) = temporary {
        NativeDisposition::TemporaryCompleted(p)
    } else {
        NativeDisposition::Unresolved
    };
    Some(NativeFinish {
        fence: fence.clone(),
        disposition,
        wake,
    })
}
struct NativeOwnerRoute {
    session: String,
    pending: HashMap<String, NativeLaneFence>,
    events: mpsc::Sender<NativeEvent>,
}
type NativeOwner = Arc<Mutex<Option<NativeOwnerRoute>>>;

#[derive(Clone)]
pub struct CdpClient {
    tx: mpsc::Sender<CdpCommand>,
    pub generation: Arc<str>,
    streams: StreamRoutes,
    native_owner: NativeOwner,
}

impl CdpClient {
    pub fn from_pipe<R, W>(reader: R, mut writer: W, generation: String) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, mut rx) = mpsc::channel::<CdpCommand>(MAX_PENDING_REQUESTS);
        let (in_tx, mut in_rx) = mpsc::channel::<Value>(MAX_PENDING_REQUESTS);

        let streams = StreamRoutes::default();
        let routes = Arc::clone(&streams);
        let native_owner = NativeOwner::default();
        let owner_route = Arc::clone(&native_owner);
        let reader_task = tokio::spawn(async move {
            let mut br = BufReader::new(reader);
            loop {
                let mut frame = Vec::new();
                let read_res = (&mut br)
                    .take((MAX_FRAME_BYTES + 1) as u64)
                    .read_until(0, &mut frame)
                    .await;
                match read_res {
                    Ok(0) => break,
                    Ok(_) if frame.len() > MAX_FRAME_BYTES => break,
                    Ok(_) => {
                        if frame.last() == Some(&0) {
                            frame.pop();
                        }
                        if frame.is_empty() {
                            continue;
                        }
                        let Ok(val) = serde_json::from_slice::<Value>(&frame) else {
                            break;
                        };
                        if in_tx.send(val).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        tokio::spawn(async move {
            let mut seq = 0u64;
            let mut pending: BTreeMap<u64, oneshot::Sender<Result<Value>>> = BTreeMap::new();
            loop {
                tokio::select! {
                    cmd = rx.recv() => {
                        let Some(cmd) = cmd else { break };
                        pending.retain(|_, s| !s.is_closed());
                        if pending.len() >= MAX_PENDING_REQUESTS {
                            let _ = cmd.reply.send(Err(ProviderError::unavailable("cdp_queue_full", "too many in-flight CDP requests")));
                            continue;
                        }
                        seq += 1;
                        let mut body = json!({
                            "id": seq,
                            "method": cmd.method,
                            "params": cmd.params
                        });
                        if let Some(sid) = cmd.session_id {
                            body["sessionId"] = json!(sid);
                        }
                        let mut raw = body.to_string().into_bytes();
                        if raw.len() > MAX_FRAME_BYTES {
                            let _ = cmd.reply.send(Err(ProviderError::bad_request("cdp_request_too_large", "CDP frame exceeds 16 MiB")));
                            continue;
                        }
                        raw.push(0);
                        pending.insert(seq, cmd.reply);
                        if writer.write_all(&raw).await.is_err() || writer.flush().await.is_err() {
                            break;
                        }
                    }
                    msg = in_rx.recv() => {
                        let Some(msg) = msg else { break };
                        if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                            if let Some(reply) = pending.remove(&id) {
                                if let Some(err) = msg.get("error") {
                                    let detail = err.get("message").and_then(Value::as_str).unwrap_or("CDP error").to_owned();
                                    let _ = reply.send(Err(ProviderError::unavailable("cdp_operation_rejected", detail)));
                                } else {
                                    let _ = reply.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
                                }
                            }
                        } else if msg["method"] == "Runtime.bindingCalled"
                            && msg["params"]["name"] == STREAM_BINDING
                        {
                            let sid = msg["sessionId"].as_str();
                            let payload = msg["params"]["payload"].as_str()
                                .filter(|data| data.len() <= 512 * 1024);
                            if let (Some(sid), Some(payload)) = (sid, payload) {
                                if let Ok(raw)=serde_json::from_str::<Value>(payload) {
                                    if raw["kind"]=="native_prepared" {
                                        if let Ok(owner)=owner_route.lock() {
                                            if let Some(route)=owner.as_ref().filter(|r|r.session==sid) {
                                                if let Some(fence)=raw["lane_id"].as_str().and_then(|lane|route.pending.get(lane))
                                                    .filter(|f|!f.finishing && raw["nonce"].as_str()==Some(f.nonce())) {
                                                    let prepared=NativePrepared::from_value(&raw["prepared"])
                                                        .filter(|p|fence.accepts_selection(&p.selection));
                                                    if route.events.try_send(NativeEvent::Prepared{
                                                        fence:fence.clone(),session:sid.to_owned(),prepared}).is_err() {
                                                        eprintln!("chatgpt-provider: native preparation owner queue unavailable");
                                                    }
                                                }
                                            }
                                        }
                                    } else if raw["kind"]=="native_observed" {
                                        if let Ok(owner)=owner_route.lock() {
                                            if let Some(route)=owner.as_ref().filter(|r|r.session==sid) {
                                                if let Some(fence)=raw["lane_id"].as_str().and_then(|lane|route.pending.get(lane))
                                                    .filter(|f|!f.finishing && raw["nonce"].as_str()==Some(f.nonce())) {
                                                    let chat=raw["chat_id"].as_str().filter(|c|
                                                        fence.admission.chat_id.as_deref().is_none_or(|expected|expected==*c)).map(str::to_owned);
                                                    if (chat.is_some() || raw["stop_confirmed"]==true)
                                                        && route.events.try_send(NativeEvent::Observed{fence:fence.clone(),chat,
                                                            stopped:raw["stop_confirmed"]==true}).is_err() {
                                                        eprintln!("chatgpt-provider: native observation owner queue unavailable");
                                                    }
                                                }
                                            }
                                        }
                                    } else if raw["kind"]=="native_finished" {
                                        if let Ok(mut owner)=owner_route.lock() {
                                            if let Some(route)=owner.as_mut().filter(|r|r.session==sid) {
                                                if let Some(lane)=raw["lane_id"].as_str() {
                                                    if let Some(fence)=route.pending.get_mut(lane) {
                                                        if let Some(finish)=native_finish(fence,&raw) {
                                                            if route.events.try_send(NativeEvent::Finished(finish)).is_err() {
                                                                eprintln!("chatgpt-provider: native settlement owner queue unavailable");
                                                            } else { fence.finishing=true; }
                                                        }
                                                    } else if raw["nonce"].as_str().is_some_and(|n| n.len()==32) {
                                                        // Still-attached session only; no remote reattachment.
                                                        // The durable original nonce is checked by the writer.
                                                        let _=route.events.try_send(NativeEvent::LateFinished(raw));
                                                    }
                                                }
                                            }
                                        }
                                    } else if let Ok(update)=serde_json::from_value::<BindingUpdate>(raw) {
                                        if let Ok(routes)=routes.lock() {
                                            if let Some(sender)=routes.get(&(sid.to_owned(),update.lane_id)) {
                                                sender.send_nonblocking(update.event);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Ok(mut owner) = owner_route.lock() {
                owner.take();
            }
            reader_task.abort();
            if let Ok(mut active_routes) = routes.lock() {
                for sender in active_routes.values() {
                    sender.close();
                }
                active_routes.clear();
            }
            for (_, reply) in pending {
                let _ = reply.send(Err(ProviderError::unavailable(
                    "cdp_disconnected",
                    "CDP pipe closed before response arrived",
                )));
            }
        });

        Self {
            tx,
            generation: generation.into(),
            streams,
            native_owner,
        }
    }

    pub fn route_native_owner(
        &self,
        session: &str,
        store: Arc<ResponseThreadMap>,
        wake: mpsc::Sender<()>,
    ) -> Result<()> {
        let (tx, mut rx) = mpsc::channel::<NativeEvent>(MAX_PENDING_REQUESTS);
        let mut owner = self.native_owner.lock().map_err(|_| {
            ProviderError::internal("native_owner_route", "native owner route poisoned")
        })?;
        // Reattaching the same host is not evidence that an unsettled
        // original request vanished. Keep its fence until reconciliation.
        let pending = owner.take().map(|r| r.pending).unwrap_or_default();
        *owner = Some(NativeOwnerRoute {
            session: session.to_owned(),
            pending,
            events: tx,
        });
        let owner_route = Arc::clone(&self.native_owner);
        let client = self.clone();
        let attached_session = session.to_owned();
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let finish = match event {
                    NativeEvent::Prepared {
                        fence,
                        session,
                        prepared,
                    } => {
                        let mut ok = false;
                        if let Some(prepared) = prepared {
                            let store = Arc::clone(&store);
                            let admission = fence.admission.clone();
                            ok = matches!(
                                tokio::task::spawn_blocking(move || {
                                    store.prepare_native(
                                        &admission.lane_id,
                                        &admission.nonce,
                                        prepared,
                                    )?;
                                    store.confirm_native_preparation(
                                        &admission.lane_id,
                                        &admission.nonce,
                                    )
                                })
                                .await,
                                Ok(Ok(()))
                            );
                        }
                        // Acknowledge only after the same private writer has
                        // established durability. Never call sendMessage here.
                        let ack = json!({"lane_id":fence.admission.lane_id,"nonce":fence.admission.nonce,"ok":ok});
                        let expr = format!(
                            "globalThis.__termuxChatGptDriver?.ackNativePreparation({ack})"
                        );
                        if client
                            .evaluate_json(&session, &expr, DEFAULT_RPC_TIMEOUT)
                            .await
                            .is_err()
                        {
                            eprintln!(
                                "chatgpt-provider: native preparation acknowledgement unavailable"
                            );
                        }
                        continue;
                    }
                    NativeEvent::Observed {
                        fence,
                        chat,
                        stopped,
                    } => {
                        let store = Arc::clone(&store);
                        let admission = fence.admission;
                        if !matches!(
                            tokio::task::spawn_blocking(move || store.observe_native_identity(
                                &admission.lane_id,
                                &admission.nonce,
                                chat.as_deref(),
                                stopped
                            ))
                            .await,
                            Ok(Ok(()))
                        ) {
                            eprintln!("chatgpt-provider: original native conversation observation unavailable");
                        }
                        continue;
                    }
                    NativeEvent::Finished(finish) => finish,
                    NativeEvent::LateFinished(raw) => {
                        let (Some(lane), Some(nonce)) =
                            (raw["lane_id"].as_str(), raw["nonce"].as_str())
                        else {
                            continue;
                        };
                        let (lane, nonce) = (lane.to_owned(), nonce.to_owned());
                        let lookup = Arc::clone(&store);
                        let Ok(Ok(Some(admission))) = tokio::task::spawn_blocking(move || {
                            lookup.native_attempt_for_event(&lane, &nonce)
                        })
                        .await
                        else {
                            continue;
                        };
                        let fence = NativeLaneFence {
                            admission,
                            wake: false,
                            finishing: true,
                        };
                        let Some(finish) = native_finish(&fence, &raw) else {
                            continue;
                        };
                        finish
                    }
                };
                let durable = if !matches!(finish.disposition, NativeDisposition::Unresolved) {
                    let store = Arc::clone(&store);
                    let admission = finish.fence.admission.clone();
                    let disposition = finish.disposition;
                    match tokio::task::spawn_blocking(move || match disposition {
                        NativeDisposition::Accepted(r) => {
                            store.record_native(r, Some(&admission.nonce))
                        }
                        NativeDisposition::Rejected(r) => store.reject_native(r).map(|_| ()),
                        NativeDisposition::TemporaryCompleted(proof) => {
                            store.release_temporary(proof)
                        }
                        NativeDisposition::Unresolved => {
                            unreachable!("unresolved disposition does not release admission")
                        }
                    })
                    .await
                    {
                        Ok(Ok(())) => true,
                        Ok(Err(e)) => {
                            eprintln!(
                                "chatgpt-provider: native settlement persistence failed: {}",
                                e.code
                            );
                            false
                        }
                        Err(_) => {
                            eprintln!("chatgpt-provider: native settlement writer failed");
                            false
                        }
                    }
                } else {
                    // A post-attempt error/stopped turn may be terminal in
                    // the live route, but its durable admission is unresolved.
                    true
                };
                if !durable {
                    // If the writer saw a qualified contradiction, fence the
                    // already-active retry's synchronous guard in this same
                    // attached page. A queued/late invalidation is not stop
                    // proof and never replays or reattaches a remote effect.
                    client
                        .fence_conflicted_attempts(&attached_session, Arc::clone(&store))
                        .await;
                }
                // Failed persistence keeps the admission in the durable owner;
                // retained page proof and exact late events may reconcile it.
                if durable {
                    if let Ok(mut owner) = owner_route.lock() {
                        if let Some(route) = owner.as_mut() {
                            if route
                                .pending
                                .get(&finish.fence.admission.lane_id)
                                .is_some_and(|f| f.nonce() == finish.fence.nonce())
                            {
                                route.pending.remove(&finish.fence.admission.lane_id);
                            }
                        }
                    }
                }
                // A lifecycle wake never stands in for a receipt. It
                // follows persistence, including failure (fail closed).
                if finish.wake {
                    let _ = wake.try_send(());
                }
            }
        });
        Ok(())
    }

    pub async fn fence_conflicted_attempts(&self, session: &str, store: Arc<ResponseThreadMap>) {
        let attached = self
            .native_owner
            .lock()
            .ok()
            .is_some_and(|o| o.as_ref().is_some_and(|r| r.session == session));
        if !attached {
            return;
        }
        if let Ok(Ok(attempts)) =
            tokio::task::spawn_blocking(move || store.conflicted_native_attempts()).await
        {
            if !attempts.is_empty() {
                let expr = format!(
                    "globalThis.__termuxChatGptDriver?.fenceNativeAttempts({})",
                    json!(attempts)
                );
                if self
                    .evaluate_json(session, &expr, DEFAULT_RPC_TIMEOUT)
                    .await
                    .is_err()
                {
                    eprintln!(
                        "chatgpt-provider: original native conflict invalidation unavailable"
                    );
                }
            }
        }
    }

    pub fn register_native_lane(&self, session: &str, fence: NativeLaneFence) -> Result<()> {
        let mut owner = self.native_owner.lock().map_err(|_| {
            ProviderError::internal("native_owner_route", "native owner route poisoned")
        })?;
        let route = owner
            .as_mut()
            .filter(|r| r.session == session)
            .ok_or_else(|| {
                ProviderError::unavailable("native_owner_route", "native owner session unavailable")
            })?;
        if route.pending.contains_key(&fence.admission.lane_id) {
            return Err(ProviderError::unavailable(
                "native_lane_reconciliation_required",
                "original lane is still registered",
            ));
        }
        if route.pending.len() >= MAX_PENDING_REQUESTS {
            return Err(ProviderError::unavailable(
                "native_owner_route_full",
                "unsettled native owner routes at bound",
            ));
        }
        route.pending.insert(fence.admission.lane_id.clone(), fence);
        Ok(())
    }

    pub fn finish_native_lane(&self, session: &str, fence: &NativeLaneFence) {
        self.finish_native_lane_identity(session, &fence.admission.lane_id, fence.nonce());
    }
    pub fn finish_native_lane_identity(&self, session: &str, lane: &str, nonce: &str) {
        if let Ok(mut owner) = self.native_owner.lock() {
            if let Some(route) = owner.as_mut().filter(|r| r.session == session) {
                if route.pending.get(lane).is_some_and(|f| f.nonce() == nonce) {
                    route.pending.remove(lane);
                }
            }
        }
    }

    pub fn route_stream(
        &self,
        session: &str,
        lane: &str,
        sender: LaneSender,
    ) -> Result<StreamRoute> {
        let key = (session.to_owned(), lane.to_owned());
        let mut routes = self.streams.lock().map_err(|_| {
            ProviderError::internal("cdp_stream_routes", "CDP stream route lock poisoned")
        })?;
        if routes.contains_key(&key) {
            return Err(ProviderError::internal(
                "cdp_stream_duplicate",
                "duplicate CDP stream route",
            ));
        }
        routes.insert(key.clone(), sender);
        Ok(StreamRoute {
            routes: Arc::clone(&self.streams),
            key,
        })
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        session_id: Option<String>,
    ) -> Result<Value> {
        self.request_with_timeout(method, params, session_id, DEFAULT_RPC_TIMEOUT)
            .await
    }

    pub async fn request_with_timeout(
        &self,
        method: &str,
        params: Value,
        session_id: Option<String>,
        timeout: Duration,
    ) -> Result<Value> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(CdpCommand {
                method: method.to_owned(),
                params,
                session_id,
                reply: tx,
            })
            .await
            .map_err(|_| ProviderError::unavailable("cdp_disconnected", "CDP channel closed"))?;
        tokio::time::timeout(timeout, rx)
            .await
            .map_err(|_| ProviderError::unavailable("cdp_timeout", format!("{method} timed out")))?
            .map_err(|_| {
                ProviderError::unavailable("cdp_disconnected", "CDP reply channel dropped")
            })?
    }

    /// Find the primary ChatGPT page target and attach a flattened CDP session.
    pub async fn attach_chatgpt_page(&self) -> Result<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        let target_id = loop {
            let res = self.request("Target.getTargets", json!({}), None).await?;
            let infos = res
                .get("targetInfos")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ProviderError::unavailable(
                        "cdp_targets_invalid",
                        "Target.getTargets missing array",
                    )
                })?;
            let target = infos.iter().find(|t| {
                t.get("type").and_then(Value::as_str) == Some("page")
                    && t.get("url").and_then(Value::as_str).is_some_and(|u| {
                        u.starts_with("app://")
                            || u.contains("chatgpt.com")
                            || u.starts_with("https://")
                    })
            });
            if let Some(tid) = target
                .and_then(|t| t.get("targetId"))
                .and_then(Value::as_str)
            {
                break tid.to_owned();
            }
            if tokio::time::Instant::now() >= deadline {
                if let Some(fallback_tid) = infos
                    .iter()
                    .find(|t| t.get("type").and_then(Value::as_str) == Some("page"))
                    .and_then(|t| t.get("targetId"))
                    .and_then(Value::as_str)
                {
                    break fallback_tid.to_owned();
                }
                return Err(ProviderError::unavailable(
                    "cdp_page_not_found",
                    "no ChatGPT renderer page target",
                ));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        let attached = self
            .request(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                None,
            )
            .await?;
        attached
            .get("sessionId")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .ok_or_else(|| {
                ProviderError::unavailable(
                    "cdp_session_missing",
                    "attachToTarget missing sessionId",
                )
            })
    }

    /// Evaluate a JS expression (supporting Promises) inside a page session and return JSON.
    pub async fn evaluate_json(
        &self,
        session_id: &str,
        expression: &str,
        timeout: Duration,
    ) -> Result<Value> {
        let res = self
            .request_with_timeout(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "awaitPromise": true,
                    "returnByValue": true
                }),
                Some(session_id.to_owned()),
                timeout,
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            let desc = exc
                .get("exception")
                .and_then(|e| e.get("description"))
                .and_then(Value::as_str)
                .or_else(|| exc.get("text").and_then(Value::as_str))
                .unwrap_or("JS evaluation exception");
            return Err(ProviderError::unavailable("page_driver_exception", desc));
        }
        Ok(res
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn lane_coalesces_streamable_prefixes_without_erasing_revisions() {
        let (tx, mut rx) = lane_channel();
        for text in ["a", "abc", "different"] {
            assert!(tx.send_nonblocking(StreamEvent::ItemUpsert {
                item_id: "r".into(),
                item_kind: StreamItemKind::ReasoningSummary,
                text: text.into(),
                committed: false,
                streamable: true,
            }));
        }
        assert!(
            matches!(rx.try_recv(), Ok(StreamEvent::ItemUpsert {text, streamable: true, ..}) if text == "abc")
        );
        assert!(
            matches!(rx.try_recv(), Ok(StreamEvent::ItemUpsert {text, streamable: true, ..}) if text == "different")
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn lane_mailbox_bounds_mutable_ids_and_signals_overflow() {
        let (tx, mut rx) = lane_channel();
        for index in 0..MAX_LANE_MUTABLE_IDS {
            assert!(tx.send_nonblocking(StreamEvent::ItemUpsert {
                item_id: format!("mutable-{index}"),
                item_kind: StreamItemKind::Commentary,
                text: "x".to_owned(),
                committed: false,
                streamable: false,
            }));
        }
        assert!(!tx.send_nonblocking(StreamEvent::ItemUpsert {
            item_id: "overflow".to_owned(),
            item_kind: StreamItemKind::Commentary,
            text: "x".to_owned(),
            committed: false,
            streamable: false,
        }));
        assert!(matches!(rx.try_recv(), Ok(StreamEvent::Overflow)));
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
    }

    #[tokio::test]
    async fn cdp_binding_routes_only_matching_session_and_lane() {
        let (pipe, mut peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(pipe);
        let client = CdpClient::from_pipe(reader, writer, "test".to_owned());
        let (tx, mut rx) = lane_channel();
        let _route = client.route_stream("session", "lane", tx).unwrap();
        for (session, lane, text) in [
            ("wrong", "lane", "wrong session"),
            ("session", "wrong", "wrong lane"),
            ("session", "lane", "visible"),
        ] {
            let msg = json!({
                "method":"Runtime.bindingCalled", "sessionId":session, "params":{
                    "name":STREAM_BINDING, "payload":json!({
                        "kind":"item_upsert",
                        "lane_id":lane,
                        "item_id":"thought:1",
                        "item_kind":"reasoning_summary",
                        "text":text,
                        "committed":true
                    }).to_string()
                }
            });
            peer.write_all(format!("{msg}\0").as_bytes()).await.unwrap();
        }
        let update = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap();
        assert!(matches!(
            update,
            Some(StreamEvent::ItemUpsert {
                item_kind: StreamItemKind::ReasoningSummary,
                committed: true,
                ref text,
                ..
            }) if text == "visible"
        ));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn cdp_native_finish_persists_exact_original_lane_before_wake_without_stream_subscriber()
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "native-cdp-{}",
            crate::config::random_hex(8).unwrap()
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let store = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        let (pipe, mut peer) = tokio::io::duplex(16384);
        let (reader, writer) = tokio::io::split(pipe);
        let client = CdpClient::from_pipe(reader, writer, "fixture-generation".into());
        let (wake_tx, mut wake_rx) = mpsc::channel(8);
        client
            .route_native_owner("session", Arc::clone(&store), wake_tx)
            .unwrap();
        let arg = json!({"lane_id":"lane","chat_id":"chat","project_id":"g-p-fixture",
            "strict_project":true,"expected_account_id":"account","expected_user_id":"user-fixture","orch_wake":true});
        let fence = NativeLaneFence::new(&arg).unwrap();
        store.reserve_native(fence.admission().clone()).unwrap();
        client
            .register_native_lane("session", fence.clone())
            .unwrap();
        assert!(client
            .register_native_lane("session", NativeLaneFence::new(&arg).unwrap())
            .is_err());
        let valid = json!({"state":"settled","generating":false,"selection_settled":true,
            "lane_id":"lane","chat_id":"chat","remote_head":"head","message_id":"head",
            "selection":{"scope":"wire_only","picker_verified":false,"account_id":"account","user_id":"user-fixture",
                "project_id":"g-p-fixture","catalog_scope":"gizmo","model":"future-reasoner","thinking_effort":"future-power"}});
        let prepared = json!({"parent_id":"parent","user_id":"user-fixture",
            "inputs":[{"id":"original-user","role":"user"}],"selection":valid["selection"]});
        let prep_frame = |session: &str, nonce: &str, p: Value| {
            json!({"method":"Runtime.bindingCalled",
            "sessionId":session,"params":{"name":STREAM_BINDING,"payload":json!({
                "kind":"native_prepared","lane_id":"lane","nonce":nonce,"prepared":p}).to_string()}})
        };
        let mut wrong = prepared.clone();
        wrong["selection"]["account_id"] = json!("other");
        let mut wrong_user = prepared.clone();
        wrong_user["selection"]["user_id"] = json!("other-user");
        for msg in [
            prep_frame("wrong", fence.nonce(), prepared.clone()),
            prep_frame("session", "wrong", prepared.clone()),
            prep_frame("session", fence.nonce(), wrong),
            prep_frame("session", fence.nonce(), wrong_user),
            prep_frame("session", fence.nonce(), prepared.clone()),
        ] {
            peer.write_all(format!("{msg}\0").as_bytes()).await.unwrap();
        }
        // The CDP writer emits an exact nonce acknowledgement only after
        // the durable write. Reject wrong-account evidence before success.
        for expected in [false, false, true] {
            let mut raw = Vec::new();
            tokio::time::timeout(
                Duration::from_secs(2),
                BufReader::new(&mut peer).read_until(0, &mut raw),
            )
            .await
            .unwrap()
            .unwrap();
            let ack: Value = serde_json::from_slice(&raw[..raw.len() - 1]).unwrap();
            assert_eq!(ack["method"], "Runtime.evaluate");
            assert_eq!(ack["sessionId"], "session");
            let expr = ack["params"]["expression"].as_str().unwrap();
            assert!(
                expr.contains(fence.nonce()) && expr.contains(&format!("\"ok\":{expected}")),
                "{expr}"
            );
            let disk: Value =
                serde_json::from_slice(&std::fs::read(dir.join("response_threads.json")).unwrap())
                    .unwrap();
            assert_eq!(
                !disk["native_admissions"][0]["prepared"].is_null(),
                expected
            );
            peer.write_all(
                format!(
                    "{}\0",
                    json!({"id":ack["id"],"result":{"result":{"value":true}}})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        }
        let frame = |session: &str, lane: &str, nonce: &str, receipt: Value| {
            json!({"method":"Runtime.bindingCalled","sessionId":session,"params":{
                "name":STREAM_BINDING,"payload":json!({"kind":"native_finished","lane_id":lane,
                    "nonce":nonce,"dispatched":true,"receipt":receipt}).to_string()}})
        };
        let mut wrong_chat = valid.clone();
        wrong_chat["chat_id"] = json!("wrong-chat");
        let mut wrong_account = valid.clone();
        wrong_account["selection"]["account_id"] = json!("wrong-account");
        for msg in [
            frame("wrong", "lane", fence.nonce(), valid.clone()),
            frame("session", "wrong", fence.nonce(), valid.clone()),
            frame("session", "lane", "wrong-nonce", valid.clone()),
            frame("session", "lane", fence.nonce(), wrong_chat),
            frame("session", "lane", fence.nonce(), wrong_account),
            frame("session", "lane", fence.nonce(), valid.clone()),
            frame("session", "lane", fence.nonce(), valid.clone()),
        ] {
            peer.write_all(format!("{msg}\0").as_bytes()).await.unwrap();
        }
        tokio::time::timeout(Duration::from_secs(2), wake_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store.native_receipt("lane"),
            NativeTurnReceipt::from_value(&valid)
        );
        let disk: Value =
            serde_json::from_slice(&std::fs::read(dir.join("response_threads.json")).unwrap())
                .unwrap();
        assert_eq!(disk["native_selections"].as_array().unwrap().len(), 1);
        assert!(disk["native_admissions"].as_array().unwrap().is_empty());
        assert!(
            tokio::time::timeout(Duration::from_millis(40), wake_rx.recv())
                .await
                .is_err()
        );
        let mut uncertain_arg = arg.clone();
        uncertain_arg["lane_id"] = json!("uncertain-lane");
        let uncertain = NativeLaneFence::new(&uncertain_arg).unwrap();
        store.reserve_native(uncertain.admission().clone()).unwrap();
        client
            .register_native_lane("session", uncertain.clone())
            .unwrap();
        peer.write_all(
            format!(
                "{}\0",
                frame("session", "uncertain-lane", uncertain.nonce(), Value::Null)
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(2), wake_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store.native_admission("uncertain-lane"),
            Some(uncertain.admission().clone())
        );
        assert!(store.native_receipt("uncertain-lane").is_none());
        let mut reject_arg = arg.clone();
        reject_arg["lane_id"] = json!("rejected-lane");
        reject_arg["chat_id"] = json!("other-chat");
        let rejected = NativeLaneFence::new(&reject_arg).unwrap();
        store.reserve_native(rejected.admission().clone()).unwrap();
        client
            .register_native_lane("session", rejected.clone())
            .unwrap();
        let reject_frame = |nonce: &str, proof: Value| {
            json!({
                "method":"Runtime.bindingCalled","sessionId":"session","params":{
                    "name":STREAM_BINDING,"payload":json!({"kind":"native_finished","lane_id":"rejected-lane",
                        "nonce":nonce,"dispatched":false,"receipt":null,"rejection":proof}).to_string()
                }
            })
        };
        let proof = json!({"state":"stopped","pre_dispatch":true,"lane_id":"rejected-lane","chat_id":"other-chat"});
        for msg in [
            reject_frame("wrong", proof.clone()),
            reject_frame(rejected.nonce(), Value::Null),
        ] {
            peer.write_all(format!("{msg}\0").as_bytes()).await.unwrap();
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(40), wake_rx.recv())
                .await
                .is_err()
        );
        assert!(store.native_admission("rejected-lane").is_some());
        assert!(store.native_rejection("rejected-lane").unwrap().is_none());
        let msg = reject_frame(rejected.nonce(), proof);
        peer.write_all(format!("{msg}\0").as_bytes()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), wake_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let receipt = store
            .native_rejection("rejected-lane")
            .unwrap()
            .unwrap()
            .value();
        assert_eq!(receipt["state"], "stopped");
        assert_eq!(receipt["native_pre_dispatch_durable"], true);
        assert_eq!(receipt["expected_account_id"], "account");
        assert_eq!(receipt["expected_user_id"], "user-fixture");
        assert_eq!(receipt["project_id"], "g-p-fixture");
        assert!(store.native_admission("rejected-lane").is_none());
        assert!(store.reserve_native(rejected.admission().clone()).is_err());
        drop(peer);
        drop(client);
        drop(store);
        // The owner task holds the existing file lock until CDP disconnect.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            match ResponseThreadMap::open(&dir) {
                Ok(reopened) => {
                    assert!(reopened.native_receipt("lane").is_some());
                    assert!(reopened.native_admission("uncertain-lane").is_some());
                    assert_eq!(
                        reopened
                            .native_rejection("rejected-lane")
                            .unwrap()
                            .unwrap()
                            .value(),
                        receipt
                    );
                    assert!(reopened.native_admission("rejected-lane").is_none());
                    break;
                }
                Err(e) if tokio::time::Instant::now() < deadline => {
                    assert_eq!(e.code, "response_thread_map_open");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(e) => panic!("{e}"),
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn lane_mailbox_coalesces_mutable_preserves_committed_and_isolates_lanes() {
        let (tx_a, mut rx_a) = lane_channel();
        let (tx_b, mut rx_b) = lane_channel();

        for i in 0..1000 {
            assert!(tx_a.send_nonblocking(StreamEvent::ItemUpsert {
                item_id: "answer:1".to_owned(),
                item_kind: StreamItemKind::Answer,
                text: format!("draft-{i}"),
                committed: false,
                streamable: false,
            }));
        }
        assert!(tx_a.send_nonblocking(StreamEvent::ItemUpsert {
            item_id: "thought:1".to_owned(),
            item_kind: StreamItemKind::ReasoningSummary,
            text: "committed thought".to_owned(),
            committed: true,
            streamable: false,
        }));
        assert!(tx_a.send_nonblocking(StreamEvent::ItemUpsert {
            item_id: "answer:1".to_owned(),
            item_kind: StreamItemKind::Answer,
            text: "final".to_owned(),
            committed: true,
            streamable: false,
        }));
        assert!(tx_a.send_nonblocking(StreamEvent::TurnCompleted {
            chat_id: Some("c1".to_owned()),
            message_id: Some("m1".to_owned()),
        }));
        assert!(tx_b.send_nonblocking(StreamEvent::ItemUpsert {
            item_id: "answer:b".to_owned(),
            item_kind: StreamItemKind::Answer,
            text: "sibling lane ok".to_owned(),
            committed: true,
            streamable: false,
        }));
        tx_a.close();
        tx_b.close();

        // Lane B receives immediately without waiting on Lane A.
        assert_eq!(
            rx_b.recv().await,
            Some(StreamEvent::ItemUpsert {
                item_id: "answer:b".to_owned(),
                item_kind: StreamItemKind::Answer,
                text: "sibling lane ok".to_owned(),
                committed: true,
                streamable: false,
            })
        );
        assert_eq!(rx_b.recv().await, None);

        // Lane A delivers committed events losslessly and drops stale mutable drafts.
        let mut drained = Vec::new();
        while let Some(ev) = rx_a.recv().await {
            drained.push(ev);
        }
        assert_eq!(
            drained,
            vec![
                StreamEvent::ItemUpsert {
                    item_id: "thought:1".to_owned(),
                    item_kind: StreamItemKind::ReasoningSummary,
                    text: "committed thought".to_owned(),
                    committed: true,
                    streamable: false,
                },
                StreamEvent::ItemUpsert {
                    item_id: "answer:1".to_owned(),
                    item_kind: StreamItemKind::Answer,
                    text: "final".to_owned(),
                    committed: true,
                    streamable: false,
                },
                StreamEvent::TurnCompleted {
                    chat_id: Some("c1".to_owned()),
                    message_id: Some("m1".to_owned()),
                },
            ]
        );
    }

    #[tokio::test]
    async fn cdp_pipe_roundtrip_and_page_evaluate() {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(client_io);
        let (sr, mut sw) = tokio::io::split(server_io);

        let srv = tokio::spawn(async move {
            let mut br = BufReader::new(sr);
            for _ in 0..3 {
                let mut frame = Vec::new();
                if br.read_until(0, &mut frame).await.unwrap() == 0 {
                    break;
                }
                frame.pop();
                let req: Value = serde_json::from_slice(&frame).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap();
                let resp = match method {
                    "Target.getTargets" => json!({
                        "id": id,
                        "result": {
                            "targetInfos": [{"targetId": "T1", "type": "page", "url": "https://chatgpt.com/"}]
                        }
                    }),
                    "Target.attachToTarget" => json!({"id": id, "result": {"sessionId": "S1"}}),
                    "Runtime.evaluate" => {
                        json!({"id": id, "result": {"result": {"value": {"state": "ok", "n": 42}}}})
                    }
                    _ => json!({"id": id, "result": {}}),
                };
                let mut out = resp.to_string().into_bytes();
                out.push(0);
                sw.write_all(&out).await.unwrap();
                sw.flush().await.unwrap();
            }
        });

        let client = CdpClient::from_pipe(cr, cw, "gen-test".to_owned());
        let sid = client.attach_chatgpt_page().await.unwrap();
        assert_eq!(sid, "S1");
        let val = client
            .evaluate_json(&sid, "({state:'ok', n:42})", Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(val["n"], 42);
        srv.await.unwrap();
    }
}
