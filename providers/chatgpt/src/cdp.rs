//! Single multiplexed Chrome DevTools Protocol (CDP) client over Chromium's
//! private `--remote-debugging-pipe` (NUL-delimited JSON-RPC on FD 3/4).
//!
//! Zero TCP debug listener, zero relay daemon.

use crate::error::{ProviderError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::future::poll_fn;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::time::Instant;

const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_PENDING_REQUESTS: usize = 128;
const MAX_LANE_COMMITTED_EVENTS: usize = 4096;
const MAX_LANE_COMMITTED_BYTES: usize = 8 * 1024 * 1024;
const MAX_LANE_MUTABLE_EVENTS: usize = 256;
const MAX_LANE_MUTABLE_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);

pub const STREAM_BINDING: &str = "__termuxChatGptStream";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamItemKind {
    ReasoningSummary,
    Commentary,
    PartialAnswer,
    Answer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemOrder {
    Keep,
    Tail,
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
        order: ItemOrder,
    },
    ItemRemove {
        item_id: String,
    },
}

/// Non-presentation identity events at the original dispatch boundary.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IdentityEvent {
    Reserved {
        token: String,
    },
    Admission {
        token: String,
        identity: crate::session::DispatchIdentity,
    },
    ConversationIdentity {
        token: String,
        chat_id: String,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum BindingEvent {
    Identity(IdentityEvent),
    Stream(StreamEvent),
}

#[derive(Deserialize)]
struct BindingUpdate {
    lane_id: String,
    #[serde(flatten)]
    event: BindingEvent,
}

impl BindingUpdate {
    fn admissible(&self, payload_bytes: usize) -> bool {
        fn bounded_id(id: &str, max: usize) -> bool {
            !id.is_empty()
                && id.len() <= max
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        }
        match &self.event {
            BindingEvent::Stream(StreamEvent::ItemUpsert {
                item_kind: StreamItemKind::Answer | StreamItemKind::PartialAnswer,
                item_id,
                text,
                ..
            }) => {
                !text.is_empty()
                    && text.len() <= crate::stream::MAX_FINAL_ANSWER_BYTES
                    && bounded_id(&self.lane_id, 128)
                    && item_id
                        .strip_prefix("answer:")
                        .is_some_and(|id| bounded_id(id, 256))
            }
            _ => payload_bytes <= 512 * 1024,
        }
    }
}

// One FIFO owns the order of all meaningful observations. Unpublished
// mutable drafts have their own existing resource budget, not priority.
struct QueuedEvent {
    event: StreamEvent,
    bytes: usize,
    mutable: bool,
}

#[derive(Default)]
struct LaneQueue {
    events: VecDeque<QueuedEvent>,
    committed_bytes: usize,
    mutable_bytes: usize,
    mutable_count: usize,
    activity: bool,
    closed: bool,
}

impl LaneQueue {
    fn remove_charge(&mut self, entry: &QueuedEvent) {
        if entry.mutable {
            self.mutable_count -= 1;
            self.mutable_bytes -= entry.bytes;
        } else {
            self.committed_bytes -= entry.bytes;
        }
    }

    fn overflow(&mut self) {
        self.closed = true;
        // A local overflow invalidates delivery. Preserve already queued
        // meaningful observations, not unpublished mutable drafts.
        self.events.retain(|entry| !entry.mutable);
        self.mutable_count = 0;
        self.mutable_bytes = 0;
        self.events.push_back(QueuedEvent {
            event: StreamEvent::Overflow,
            bytes: 0,
            mutable: false,
        });
    }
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
    /// Non-blocking enqueue: a stalled lane never backpressures the shared pipe.
    /// Coalesce only adjacent superseded snapshots, never across another source.
    pub fn send_nonblocking(&self, mut event: StreamEvent) -> bool {
        let Ok(mut q) = self.shared.queue.lock() else {
            return false;
        };
        if q.closed {
            return false;
        }
        match event {
            StreamEvent::Activity => q.activity = true,
            StreamEvent::Overflow => q.overflow(),
            _ => {
                let mutable = matches!(
                    event,
                    StreamEvent::ItemUpsert {
                        committed: false,
                        streamable: false,
                        ..
                    }
                );
                let supersedes = q
                    .events
                    .back()
                    .is_some_and(|old| match (&old.event, &event) {
                        (
                            StreamEvent::ItemUpsert {
                                item_id: old_id,
                                item_kind: old_kind,
                                text: old_text,
                                committed: false,
                                streamable: old_streamable,
                                ..
                            },
                            StreamEvent::ItemUpsert {
                                item_id,
                                item_kind,
                                text,
                                streamable,
                                ..
                            },
                        ) => {
                            old_id == item_id
                                && old_kind == item_kind
                                && (!old_streamable
                                    || (*streamable && text.starts_with(old_text.as_str())))
                        }
                        (
                            StreamEvent::ItemUpsert {
                                item_id: old_id,
                                committed: false,
                                ..
                            },
                            StreamEvent::ItemRemove { item_id },
                        ) => old_id == item_id,
                        _ => false,
                    });
                if supersedes {
                    let old = q.events.pop_back().unwrap();
                    q.remove_charge(&old);
                    if let (
                        StreamEvent::ItemUpsert {
                            order: ItemOrder::Tail,
                            ..
                        },
                        StreamEvent::ItemUpsert { order, .. },
                    ) = (old.event, &mut event)
                    {
                        *order = ItemOrder::Tail;
                    }
                }
                let bytes = serde_json::to_vec(&event).map_or(usize::MAX, |b| b.len());
                let exceeded = if mutable {
                    q.mutable_count >= MAX_LANE_MUTABLE_EVENTS
                        || q.mutable_bytes.saturating_add(bytes) > MAX_LANE_MUTABLE_BYTES
                } else {
                    q.events.len() - q.mutable_count >= MAX_LANE_COMMITTED_EVENTS
                        || q.committed_bytes.saturating_add(bytes) > MAX_LANE_COMMITTED_BYTES
                };
                if exceeded {
                    q.overflow();
                    drop(q);
                    self.shared.notify.notify_one();
                    return false;
                }
                if mutable {
                    q.mutable_count += 1;
                    q.mutable_bytes += bytes;
                } else {
                    q.committed_bytes += bytes;
                }
                q.events.push_back(QueuedEvent {
                    event,
                    bytes,
                    mutable,
                });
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
        if let Some(entry) = q.events.pop_front() {
            q.remove_charge(&entry);
            return Some(entry.event);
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

struct RouteTarget {
    progress: Option<LaneSender>,
    identity: Option<mpsc::Sender<IdentityEvent>>,
}

impl RouteTarget {
    fn close(&self) {
        if let Some(progress) = &self.progress {
            progress.close();
        }
    }
}

type StreamRoutes = Arc<Mutex<BTreeMap<(String, String), RouteTarget>>>;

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

#[derive(PartialEq, Eq)]
enum PipeDispatch {
    Queued,
    Writing,
    Expired,
}

struct CdpCommand {
    method: String,
    params: Value,
    session_id: Option<String>,
    dispatch_deadline: Instant,
    dispatch: Arc<Mutex<PipeDispatch>>,
    reply: oneshot::Sender<Result<Value>>,
}

fn queue_timeout(method: &str) -> ProviderError {
    ProviderError::unavailable(
        "cdp_queue_timeout",
        format!("{method} expired before pipe dispatch"),
    )
}

fn queue_closed() -> ProviderError {
    ProviderError::unavailable(
        "cdp_queue_closed",
        "CDP command channel closed before pipe dispatch",
    )
}

fn read_timeout(method: &str) -> ProviderError {
    ProviderError::unavailable("cdp_read_timeout", format!("{method} reply timed out"))
}

fn disconnected(dispatch: &Mutex<PipeDispatch>) -> ProviderError {
    if *dispatch.lock().unwrap() == PipeDispatch::Writing {
        ProviderError::unavailable("cdp_disconnected", "CDP reply channel dropped")
    } else {
        queue_closed()
    }
}

#[derive(Clone)]
pub struct CdpClient {
    tx: mpsc::Sender<CdpCommand>,
    pub generation: Arc<str>,
    streams: StreamRoutes,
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
                        let dispatch_deadline = cmd.dispatch_deadline;
                        if cmd.reply.is_closed() || Instant::now() >= dispatch_deadline {
                            let _ = cmd.reply.send(Err(queue_timeout(&cmd.method)));
                            continue;
                        }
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
                        let write_deadline = dispatch_deadline.min(Instant::now() + Duration::from_secs(10));
                        let mut unwritten = raw.as_slice();
                        let written = tokio::time::timeout_at(write_deadline, async {
                            let first = poll_fn(|cx| {
                                // Serialize expiry with the first successful byte write.
                                let mut dispatch = cmd.dispatch.lock().unwrap();
                                if Instant::now() >= write_deadline || cmd.reply.is_closed()
                                    || *dispatch == PipeDispatch::Expired
                                {
                                    return Poll::Ready(Ok::<_, std::io::Error>(0));
                                }
                                Pin::new(&mut writer).poll_write(cx, unwritten).map(|result| {
                                    let count = result?;
                                    if count == 0 {
                                        return Err(std::io::ErrorKind::WriteZero.into());
                                    }
                                    *dispatch = PipeDispatch::Writing;
                                    Ok(count)
                                })
                            }).await?;
                            if first == 0 {
                                return Ok(false);
                            }
                            unwritten = &unwritten[first..];
                            writer.write_all_buf(&mut unwritten).await?;
                            writer.flush().await?;
                            Ok::<_, std::io::Error>(true)
                        }).await;
                        match written {
                            Ok(Ok(true)) => { pending.insert(seq, cmd.reply); }
                            Ok(Ok(false)) => {
                                let _ = cmd.reply.send(Err(queue_timeout(&cmd.method)));
                            }
                            Err(_) if *cmd.dispatch.lock().unwrap() != PipeDispatch::Writing => {
                                let _ = cmd.reply.send(Err(queue_timeout(&cmd.method)));
                            }
                            _ => {
                                // A broken writer or partial frame invalidates this pipe.
                                let _ = cmd.reply.send(Err(disconnected(&cmd.dispatch)));
                                break;
                            }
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
                                .filter(|data| data.len() <= MAX_LANE_COMMITTED_BYTES);
                            if let (Some(sid), Some(payload)) = (sid, payload) {
                                if let Ok(update) = serde_json::from_str::<BindingUpdate>(payload) {
                                    if !update.admissible(payload.len()) { continue; }
                                    if let Ok(routes) = routes.lock() {
                                        if let Some(route) = routes.get(&(sid.to_owned(), update.lane_id)) {
                                            match update.event {
                                                BindingEvent::Identity(event) => {
                                                    if let Some(tx) = &route.identity {
                                                        let _ = tx.try_send(event);
                                                    }
                                                }
                                                BindingEvent::Stream(event) => {
                                                    if let Some(tx) = &route.progress {
                                                        tx.send_nonblocking(event);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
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
        }
    }

    pub fn route_stream(
        &self,
        session: &str,
        lane: &str,
        progress: Option<LaneSender>,
        identity: Option<mpsc::Sender<IdentityEvent>>,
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
        routes.insert(key.clone(), RouteTarget { progress, identity });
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
        self.request_until(
            method,
            params,
            session_id,
            Instant::now() + timeout,
            Duration::ZERO,
        )
        .await
    }

    async fn request_until(
        &self,
        method: &str,
        params: Value,
        session_id: Option<String>,
        dispatch_deadline: Instant,
        reply_headroom: Duration,
    ) -> Result<Value> {
        let (tx, mut rx) = oneshot::channel();
        let dispatch = Arc::new(Mutex::new(PipeDispatch::Queued));
        let deadline = dispatch_deadline + reply_headroom;
        tokio::time::timeout_at(
            dispatch_deadline,
            self.tx.send(CdpCommand {
                method: method.to_owned(),
                params,
                session_id,
                dispatch_deadline,
                dispatch: Arc::clone(&dispatch),
                reply: tx,
            }),
        )
        .await
        .map_err(|_| queue_timeout(method))?
        .map_err(|_| queue_closed())?;
        let result = tokio::select! {
            biased;
            result = &mut rx => result.map_err(|_| disconnected(&dispatch))?,
            _ = tokio::time::sleep_until(dispatch_deadline) => {
                {
                    let mut state = dispatch.lock().unwrap();
                    if *state == PipeDispatch::Queued {
                        *state = PipeDispatch::Expired;
                        return Err(queue_timeout(method));
                    }
                }
                tokio::time::timeout_at(deadline, rx).await
                    .map_err(|_| read_timeout(method))?
                    .map_err(|_| disconnected(&dispatch))?
            }
        };
        if result.is_ok() && Instant::now() >= deadline {
            return Err(read_timeout(method));
        }
        result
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
        self.evaluate_json_until(
            session_id,
            expression,
            Instant::now() + timeout,
            Duration::ZERO,
        )
        .await
    }

    pub async fn evaluate_json_until(
        &self,
        session_id: &str,
        expression: &str,
        deadline: Instant,
        reply_headroom: Duration,
    ) -> Result<Value> {
        let res = self
            .request_until(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "awaitPromise": true,
                    "returnByValue": true
                }),
                Some(session_id.to_owned()),
                deadline,
                reply_headroom,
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

    #[tokio::test(start_paused = true)]
    async fn cdp_queue_registration_and_reply_deadlines_are_distinct() {
        let (tx, mut queue) = mpsc::channel(1);
        let client = CdpClient {
            tx,
            generation: "full-queue".into(),
            streams: StreamRoutes::default(),
        };
        let (reply, _reply_rx) = oneshot::channel();
        client
            .tx
            .try_send(CdpCommand {
                method: "occupied".into(),
                params: Value::Null,
                session_id: None,
                dispatch_deadline: Instant::now() + Duration::from_secs(30),
                dispatch: Arc::new(Mutex::new(PipeDispatch::Queued)),
                reply,
            })
            .unwrap();
        let timeout = Duration::from_secs(1);
        let error = client
            .evaluate_json("page", "listProjects()", timeout)
            .await
            .unwrap_err();
        assert_eq!(error.code, "cdp_queue_timeout");
        assert_eq!(queue.try_recv().unwrap().method, "occupied");
        assert!(queue.try_recv().is_err());

        let (pipe, peer) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(pipe);
        let client = CdpClient::from_pipe(reader, writer, "lost-reply".into());
        let mut peer = BufReader::new(peer);
        let mut frame = Vec::new();
        let (result, ()) = tokio::join!(
            client.evaluate_json("page", "createProject()", timeout),
            async {
                peer.read_until(0, &mut frame).await.unwrap();
                let request: Value = serde_json::from_slice(&frame[..frame.len() - 1]).unwrap();
                assert_eq!(request["method"], "Runtime.evaluate");
                assert_eq!(request["params"]["expression"], "createProject()");
            }
        );
        assert_eq!(result.unwrap_err().code, "cdp_read_timeout");
        assert!(
            tokio::time::timeout(timeout, peer.read_until(0, &mut Vec::new()))
                .await
                .is_err()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn queued_and_unwritten_expiry_preserve_other_pipe_requests() {
        let (pipe, peer) = tokio::io::duplex(256);
        let (reader, writer) = tokio::io::split(pipe);
        let client = CdpClient::from_pipe(reader, writer, "pipe-dispatch".into());
        let mut peer = BufReader::new(peer);
        let active = tokio::spawn({
            let client = client.clone();
            async move {
                client
                    .evaluate_json("page", &"x".repeat(4096), Duration::from_secs(9))
                    .await
            }
        });
        assert!(!peer.fill_buf().await.unwrap().is_empty());
        let error = client
            .evaluate_json_until(
                "page",
                "createProject()",
                Instant::now() + Duration::from_secs(3),
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, "cdp_queue_timeout");
        let mut frame = Vec::new();
        peer.read_until(0, &mut frame).await.unwrap();
        peer.write_all(b"{\"id\":1,\"result\":{\"result\":{\"value\":true}}}\0")
            .await
            .unwrap();
        assert_eq!(active.await.unwrap().unwrap(), true);

        let deadline = Instant::now() + Duration::from_secs(1);
        let (observed, ()) = tokio::join!(
            client.evaluate_json_until(
                "page",
                "listProjects({}, 1760000000000)",
                deadline,
                Duration::from_secs(2)
            ),
            async {
                frame.clear();
                peer.read_until(0, &mut frame).await.unwrap();
                let request: Value = serde_json::from_slice(&frame[..frame.len() - 1]).unwrap();
                assert_eq!(
                    request["params"]["expression"],
                    "listProjects({}, 1760000000000)"
                );
                let id = request["id"].as_u64().unwrap();
                let reply = json!({"id":id,"result":{"result":{"value":true}}});
                peer.write_all(format!("{reply}\0").as_bytes())
                    .await
                    .unwrap();
            },
        );
        assert_eq!(observed.unwrap(), true);

        let (mut pipe, mut peer) = tokio::io::duplex(64);
        pipe.write_all(&[b'x'; 64]).await.unwrap();
        let (reader, writer) = tokio::io::split(pipe);
        let client = CdpClient::from_pipe(reader, writer, "unwritten".into());
        let error = client
            .evaluate_json("page", "createProject()", Duration::from_secs(1))
            .await
            .unwrap_err();
        assert_eq!(error.code, "cdp_queue_timeout");
        let mut occupied = [0; 64];
        peer.read_exact(&mut occupied).await.unwrap();
        assert_eq!(occupied, [b'x'; 64]);
        let (result, ()) = tokio::join!(
            client.evaluate_json("page", "true", Duration::from_secs(1)),
            async {
                let mut peer = BufReader::new(peer);
                frame.clear();
                peer.read_until(0, &mut frame).await.unwrap();
                let request: Value = serde_json::from_slice(&frame[..frame.len() - 1]).unwrap();
                assert_eq!(request["params"]["expression"], "true");
                let reply = json!({"id":request["id"],"result":{"result":{"value":true}}});
                peer.write_all(format!("{reply}\0").as_bytes())
                    .await
                    .unwrap();
            }
        );
        assert_eq!(result.unwrap(), true);
    }

    #[tokio::test]
    async fn broken_writer_reports_whether_a_frame_started() {
        use std::pin::Pin;

        struct BreakAfter(usize);
        impl AsyncWrite for BreakAfter {
            fn poll_write(
                mut self: Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                bytes: &[u8],
            ) -> Poll<std::io::Result<usize>> {
                let written = self.0.min(bytes.len());
                self.0 -= written;
                Poll::Ready(if written == 0 {
                    Err(std::io::ErrorKind::BrokenPipe.into())
                } else {
                    Ok(written)
                })
            }

            fn poll_flush(
                self: Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                Poll::Ready(Ok(()))
            }

            fn poll_shutdown(
                self: Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }

        for (written, expected) in [(0, "cdp_queue_closed"), (1, "cdp_disconnected")] {
            let (reader, _peer) = tokio::io::duplex(128);
            let client = CdpClient::from_pipe(reader, BreakAfter(written), "broken".into());
            let error = client
                .evaluate_json("page", "createProject()", Duration::from_secs(1))
                .await
                .unwrap_err();
            assert_eq!(error.code, expected);
        }
    }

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
                order: ItemOrder::Tail,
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
    fn lane_coalesces_unseen_same_kind_answer_closure_without_crossing_progress() {
        for kind in [StreamItemKind::Answer, StreamItemKind::PartialAnswer] {
            let (tx, mut rx) = lane_channel();
            let upsert = |text: &str, committed| StreamEvent::ItemUpsert {
                item_id: "answer:a".into(),
                item_kind: kind,
                text: text.into(),
                committed,
                streamable: true,
                order: ItemOrder::Tail,
            };
            let draft = upsert("Draft", false);
            let final_item = upsert("Draft continues", true);
            assert!(tx.send_nonblocking(draft.clone()));
            assert!(tx.send_nonblocking(final_item.clone()));
            assert_eq!(rx.try_recv().unwrap(), final_item);
            assert!(rx.try_recv().is_err());
            let progress = StreamEvent::ItemUpsert {
                item_id: "commentary:t".into(),
                item_kind: StreamItemKind::Commentary,
                text: "Working".into(),
                committed: true,
                streamable: false,
                order: ItemOrder::Tail,
            };
            for event in [&draft, &progress, &final_item] {
                assert!(tx.send_nonblocking(event.clone()));
            }
            for event in [draft, progress, final_item] {
                assert_eq!(rx.try_recv().unwrap(), event);
            }
        }
    }

    #[test]
    fn lane_preserves_adjacent_nonprefix_live_revisions_and_withdrawal() {
        let (tx, mut rx) = lane_channel();
        for text in ["a", "abc", "revised"] {
            assert!(tx.send_nonblocking(StreamEvent::ItemUpsert {
                item_id: "answer:source".into(),
                item_kind: StreamItemKind::Answer,
                text: text.into(),
                committed: false,
                streamable: true,
                order: ItemOrder::Tail,
            }));
        }
        assert!(matches!(rx.try_recv(), Ok(StreamEvent::ItemUpsert {text, ..}) if text == "abc"));
        assert!(
            matches!(rx.try_recv(), Ok(StreamEvent::ItemUpsert {text, ..}) if text == "revised")
        );
        assert!(rx.try_recv().is_err());
        assert!(tx.send_nonblocking(StreamEvent::ItemUpsert {
            item_id: "answer:source".into(),
            item_kind: StreamItemKind::Answer,
            text: "withdrawn".into(),
            committed: false,
            streamable: true,
            order: ItemOrder::Tail,
        }));
        assert!(tx.send_nonblocking(StreamEvent::ItemRemove {
            item_id: "answer:source".into()
        }));
        assert!(matches!(rx.try_recv(), Ok(StreamEvent::ItemRemove { .. })));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn lane_mailbox_bounds_mutable_events_and_signals_overflow() {
        let (tx, mut rx) = lane_channel();
        for index in 0..MAX_LANE_MUTABLE_EVENTS {
            assert!(tx.send_nonblocking(StreamEvent::ItemUpsert {
                item_id: format!("mutable-{index}"),
                item_kind: StreamItemKind::Commentary,
                text: "x".to_owned(),
                committed: false,
                streamable: false,
                order: ItemOrder::Tail,
            }));
        }
        assert!(!tx.send_nonblocking(StreamEvent::ItemUpsert {
            item_id: "overflow".to_owned(),
            item_kind: StreamItemKind::Commentary,
            text: "x".to_owned(),
            committed: false,
            streamable: false,
            order: ItemOrder::Tail,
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
        let _route = client
            .route_stream("session", "lane", Some(tx), None)
            .unwrap();
        for (session, lane, text) in [
            ("wrong", "lane", "wrong session"),
            ("session", "wrong", "wrong lane"),
            ("session", "lane", "visible"),
        ] {
            let msg = json!({
                "method":"Runtime.bindingCalled", "sessionId":session, "params":{
                    "name":STREAM_BINDING, "payload":json!({
                        "kind":"item_upsert","order":"tail",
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
                order: ItemOrder::Tail,
            }));
        }
        assert!(tx_a.send_nonblocking(StreamEvent::ItemUpsert {
            item_id: "thought:1".to_owned(),
            item_kind: StreamItemKind::ReasoningSummary,
            text: "committed thought".to_owned(),
            committed: true,
            streamable: false,
            order: ItemOrder::Tail,
        }));
        assert!(tx_a.send_nonblocking(StreamEvent::ItemUpsert {
            item_id: "answer:1".to_owned(),
            item_kind: StreamItemKind::Answer,
            text: "final".to_owned(),
            committed: true,
            streamable: false,
            order: ItemOrder::Tail,
        }));
        assert!(tx_b.send_nonblocking(StreamEvent::ItemUpsert {
            item_id: "answer:b".to_owned(),
            item_kind: StreamItemKind::Answer,
            text: "sibling lane ok".to_owned(),
            committed: true,
            streamable: false,
            order: ItemOrder::Tail,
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
                order: ItemOrder::Tail,
            })
        );
        assert_eq!(rx_b.recv().await, None);

        // Lane A retains the last adjacent draft before the next meaningful source.
        let mut drained = Vec::new();
        while let Some(ev) = rx_a.recv().await {
            drained.push(ev);
        }
        assert_eq!(
            drained,
            vec![
                StreamEvent::ItemUpsert {
                    item_id: "answer:1".to_owned(),
                    item_kind: StreamItemKind::Answer,
                    text: "draft-999".to_owned(),
                    committed: false,
                    streamable: false,
                    order: ItemOrder::Tail,
                },
                StreamEvent::ItemUpsert {
                    item_id: "thought:1".to_owned(),
                    item_kind: StreamItemKind::ReasoningSummary,
                    text: "committed thought".to_owned(),
                    committed: true,
                    streamable: false,
                    order: ItemOrder::Tail,
                },
                StreamEvent::ItemUpsert {
                    item_id: "answer:1".to_owned(),
                    item_kind: StreamItemKind::Answer,
                    text: "final".to_owned(),
                    committed: true,
                    streamable: false,
                    order: ItemOrder::Tail,
                },
            ]
        );
    }

    #[test]
    fn lane_burst_preserves_source_order_across_progress_and_terminal_drain() {
        let (tx, mut rx) = lane_channel();
        let upsert = |id: &str, kind, text: &str, committed| StreamEvent::ItemUpsert {
            item_id: id.into(),
            item_kind: kind,
            text: text.into(),
            committed,
            streamable: true,
            order: ItemOrder::Tail,
        };
        let p = upsert("p", StreamItemKind::Answer, "part", false);
        let t = upsert("t", StreamItemKind::Commentary, "working", true);
        let p2 = upsert("p", StreamItemKind::Answer, "part extended", false);
        let equal = upsert("other", StreamItemKind::Answer, "part extended", false);
        let f = upsert("p", StreamItemKind::Answer, "final", true);
        let expected = vec![p, t, p2, equal, f];
        for event in &expected {
            assert!(tx.send_nonblocking(event.clone()));
        }
        tx.close();
        for event in expected {
            assert_eq!(rx.try_recv().unwrap(), event);
        }
        assert_eq!(rx.try_recv(), Err(mpsc::error::TryRecvError::Disconnected));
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

    fn snapshot(
        id: &str,
        kind: StreamItemKind,
        text: &str,
        committed: bool,
        streamable: bool,
        order: ItemOrder,
    ) -> StreamEvent {
        StreamEvent::ItemUpsert {
            item_id: id.into(),
            item_kind: kind,
            text: text.into(),
            committed,
            streamable,
            order,
        }
    }

    #[test]
    fn actual_mailbox_and_reducer_order_algebra_all_four_event_partitions() {
        use crate::stream::{AssembledContent, ContentState, TurnAssembly};
        use ItemOrder::{Keep, Tail};
        use StreamItemKind::{Answer, Commentary, PartialAnswer};
        type Row = (String, StreamItemKind, String, ContentState);
        // Independent list oracle: no mailbox, no representation state and no renderer.
        fn apply(rows: &mut Vec<Row>, event: &StreamEvent) {
            match event {
                StreamEvent::ItemUpsert {
                    item_id,
                    item_kind,
                    text,
                    committed,
                    streamable,
                    order,
                } => {
                    let state = match (*committed, *streamable) {
                        (true, _) => ContentState::Committed,
                        (false, true) => ContentState::Streaming,
                        _ => ContentState::Mutable,
                    };
                    let row = (item_id.clone(), *item_kind, text.clone(), state);
                    match rows.iter().position(|r| r.0 == *item_id) {
                        Some(i) if *order == Keep => rows[i] = row,
                        Some(i) => {
                            rows.remove(i);
                            rows.push(row);
                        }
                        None => rows.push(row),
                    }
                }
                StreamEvent::ItemRemove { item_id } => rows.retain(|r| r.0 != *item_id),
                _ => panic!("unexpected observation: {event:?}"),
            }
        }
        fn actual(assembly: &TurnAssembly) -> Vec<Row> {
            assembly
                .items
                .iter()
                .map(|i| {
                    let (kind, text) = match &i.content {
                        AssembledContent::Answer(t) => (Answer, t),
                        AssembledContent::PartialAnswer(t) => (PartialAnswer, t),
                        AssembledContent::Commentary(t) => (Commentary, t),
                        AssembledContent::ReasoningSummary(t) => {
                            (StreamItemKind::ReasoningSummary, t)
                        }
                    };
                    (i.id.clone(), kind, text.clone(), i.state)
                })
                .collect()
        }
        let cases = [
            snapshot("a", Answer, "a", false, false, Keep),
            snapshot("a", Answer, "z", false, false, Tail),
            snapshot("a", Answer, "a", false, true, Tail),
            snapshot("a", Answer, "ab", false, true, Keep),
            snapshot("a", Answer, "z", false, true, Tail),
            snapshot("a", Answer, "ab", true, true, Keep),
            snapshot("a", Answer, "ab", true, true, Tail),
            snapshot("a", PartialAnswer, "a", false, true, Tail),
            snapshot("a", PartialAnswer, "a", true, true, Keep),
            snapshot("b", Commentary, "a", false, true, Tail),
            snapshot("b", Commentary, "a", true, true, Keep),
            StreamEvent::ItemRemove {
                item_id: "a".into(),
            },
        ];
        let seeds = [
            snapshot("b", Commentary, "before", true, true, Tail),
            snapshot("a", Answer, "prior", true, true, Tail),
            snapshot("c", Commentary, "after", true, true, Tail),
        ];
        let mut schedules = 0;
        for a in 0..cases.len() {
            for b in 0..cases.len() {
                for c in 0..cases.len() {
                    for d in 0..cases.len() {
                        let indices = [a, b, c, d];
                        // Alternate prior slot/absence; the separate pair matrix covers every prior slot.
                        let start = if (a + b + c + d) % 2 == 0 {
                            &seeds[..]
                        } else {
                            &seeds[2..]
                        };
                        let mut initial = vec![];
                        for seed in start {
                            apply(&mut initial, seed);
                        }
                        let mut expected = initial.clone();
                        for i in indices {
                            apply(&mut expected, &cases[i]);
                        }
                        for partition in 0..8 {
                            let mut assembly = TurnAssembly::default();
                            for seed in start {
                                assembly.apply_event(seed.clone());
                            }
                            assert_eq!(actual(&assembly), initial);
                            let (tx, mut rx) = lane_channel();
                            for (j, i) in indices.into_iter().enumerate() {
                                assert!(tx.send_nonblocking(cases[i].clone()));
                                if j == 3 || partition & (1 << j) != 0 {
                                    while let Ok(event) = rx.try_recv() {
                                        assembly.apply_event(event);
                                    }
                                }
                            }
                            assert_eq!(
                                actual(&assembly),
                                expected,
                                "events {indices:?}, partition {partition}"
                            );
                            schedules += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(schedules, 165888);
        // All pair combinations, explicit independent predicate and order truth table.
        for first in [Keep, Tail] {
            for second in [Keep, Tail] {
                for old_committed in [false, true] {
                    for old_ready in [false, true] {
                        for new_ready in [false, true] {
                            for new_committed in [false, true] {
                                for (id, kind, text, same_id, same_kind, prefix) in [
                                    ("a", Answer, "abc", true, true, true),
                                    ("a", Answer, "z", true, true, false),
                                    ("a", PartialAnswer, "abc", true, false, true),
                                    ("b", Answer, "abc", false, true, true),
                                ] {
                                    let old = snapshot(
                                        "a",
                                        Answer,
                                        "ab",
                                        old_committed,
                                        old_ready,
                                        first,
                                    );
                                    let new =
                                        snapshot(id, kind, text, new_committed, new_ready, second);
                                    let merge = !old_committed
                                        && same_id
                                        && same_kind
                                        && (!old_ready || (new_ready && prefix));
                                    let expected_events = if merge {
                                        vec![snapshot(
                                            id,
                                            kind,
                                            text,
                                            new_committed,
                                            new_ready,
                                            match (first, second) {
                                                (Keep, Keep) => Keep,
                                                _ => Tail,
                                            },
                                        )]
                                    } else {
                                        vec![old.clone(), new.clone()]
                                    };
                                    let (tx, mut rx) = lane_channel();
                                    assert!(tx.send_nonblocking(old.clone()));
                                    assert!(tx.send_nonblocking(StreamEvent::Activity));
                                    assert!(tx.send_nonblocking(new.clone()));
                                    let drained = expected_events
                                        .iter()
                                        .map(|e| {
                                            let got = rx.try_recv().unwrap();
                                            assert_eq!(&got, e);
                                            got
                                        })
                                        .collect::<Vec<_>>();
                                    assert_eq!(rx.try_recv().unwrap(), StreamEvent::Activity);
                                    assert!(rx.try_recv().is_err());
                                    for prior in [
                                        vec![],
                                        vec![0],
                                        vec![1, 0, 2],
                                        vec![0, 2, 1],
                                        vec![2, 0, 1],
                                        vec![0, 2],
                                    ] {
                                        let mut asm = TurnAssembly::default();
                                        let mut oracle = vec![];
                                        for k in prior {
                                            asm.apply_event(seeds[k].clone());
                                            apply(&mut oracle, &seeds[k]);
                                        }
                                        apply(&mut oracle, &old);
                                        apply(&mut oracle, &new);
                                        for event in &drained {
                                            asm.apply_event(event.clone());
                                        }
                                        assert_eq!(actual(&asm), oracle);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        // Explicit withdrawal/reappearance, including committed boundary.
        for committed in [false, true] {
            let (tx, mut rx) = lane_channel();
            let first = snapshot("a", Answer, "draft", committed, true, Tail);
            let remove = StreamEvent::ItemRemove {
                item_id: "a".into(),
            };
            let next = snapshot("a", Answer, "new", false, true, Tail);
            for e in [&first, &remove, &next] {
                assert!(tx.send_nonblocking(e.clone()));
            }
            if committed {
                assert_eq!(rx.try_recv().unwrap(), first);
            }
            assert_eq!(rx.try_recv().unwrap(), remove);
            assert_eq!(rx.try_recv().unwrap(), next);
            assert!(rx.try_recv().is_err());
        }
    }

    fn assert_queue_charge(tx: &LaneSender) -> (usize, usize, usize, usize, bool) {
        let q = tx.shared.queue.lock().unwrap();
        let (mut mutable_count, mut mutable_bytes, mut meaningful_count, mut meaningful_bytes) =
            (0, 0, 0, 0);
        for item in &q.events {
            let charge = if item.event == StreamEvent::Overflow {
                0
            } else {
                serde_json::to_vec(&item.event).unwrap().len()
            };
            assert_eq!(item.bytes, charge);
            if item.mutable {
                mutable_count += 1;
                mutable_bytes += charge;
            } else {
                meaningful_count += 1;
                meaningful_bytes += charge;
            }
        }
        assert_eq!(
            (q.mutable_count, q.mutable_bytes, q.committed_bytes),
            (mutable_count, mutable_bytes, meaningful_bytes)
        );
        (
            mutable_count,
            mutable_bytes,
            meaningful_count,
            meaningful_bytes,
            q.closed,
        )
    }

    #[test]
    fn actual_mailbox_exact_count_byte_boundaries_and_replacement_charges() {
        use ItemOrder::{Keep, Tail};
        use StreamItemKind::Answer;
        let (tx, mut rx) = lane_channel();
        let old = snapshot("answer:a", Answer, "a", false, false, Tail);
        let replacement = snapshot("answer:a", Answer, "abcdef", false, false, Keep);
        let composed = snapshot("answer:a", Answer, "abcdef", false, false, Tail);
        assert!(tx.send_nonblocking(old));
        assert!(tx.send_nonblocking(replacement));
        let bytes = serde_json::to_vec(&composed).unwrap().len();
        assert_eq!(assert_queue_charge(&tx), (1, bytes, 0, 0, false));
        assert_eq!(rx.try_recv().unwrap(), composed);
        assert_eq!(assert_queue_charge(&tx), (0, 0, 0, 0, false));
        assert!(tx.send_nonblocking(snapshot("answer:a", Answer, "a", false, false, Tail)));
        let final_event = snapshot("answer:a", Answer, "final", true, true, Tail);
        assert!(tx.send_nonblocking(snapshot("answer:a", Answer, "final", true, true, Keep)));
        let bytes = serde_json::to_vec(&final_event).unwrap().len();
        assert_eq!(assert_queue_charge(&tx), (0, 0, 1, bytes, false));
        assert_eq!(rx.try_recv().unwrap(), final_event);
        assert!(tx.send_nonblocking(snapshot("answer:a", Answer, "a", false, false, Tail)));
        let remove = StreamEvent::ItemRemove {
            item_id: "answer:a".into(),
        };
        assert!(tx.send_nonblocking(remove.clone()));
        assert_eq!(
            assert_queue_charge(&tx),
            (0, 0, 1, serde_json::to_vec(&remove).unwrap().len(), false)
        );
        assert_eq!(rx.try_recv().unwrap(), remove);
        assert_eq!(assert_queue_charge(&tx), (0, 0, 0, 0, false));
        for mutable in [false, true] {
            let limit = if mutable {
                MAX_LANE_MUTABLE_EVENTS
            } else {
                MAX_LANE_COMMITTED_EVENTS
            };
            let (tx, mut rx) = lane_channel();
            let (sibling, mut sr) = lane_channel();
            for i in 0..limit {
                assert!(tx.send_nonblocking(snapshot(
                    &format!("answer:{i}"),
                    Answer,
                    "x",
                    !mutable,
                    !mutable,
                    Tail
                )));
                if i + 1 >= limit - 1 {
                    let charge = assert_queue_charge(&tx);
                    assert_eq!(if mutable { charge.0 } else { charge.2 }, i + 1);
                    assert!(!charge.4);
                }
            }
            assert!(!tx.send_nonblocking(snapshot(
                "answer:overflow",
                Answer,
                "x",
                !mutable,
                !mutable,
                Tail
            )));
            let charge = assert_queue_charge(&tx);
            assert_eq!(charge.0, 0);
            assert_eq!(charge.2, if mutable { 1 } else { limit + 1 });
            assert!(charge.4);
            if !mutable {
                for i in 0..limit {
                    assert_eq!(
                        rx.try_recv().unwrap(),
                        snapshot(&format!("answer:{i}"), Answer, "x", true, true, Tail)
                    );
                }
            }
            assert_eq!(rx.try_recv().unwrap(), StreamEvent::Overflow);
            assert_eq!(rx.try_recv(), Err(mpsc::error::TryRecvError::Disconnected));
            assert!(!tx.send_nonblocking(StreamEvent::Activity));
            assert!(sibling.send_nonblocking(StreamEvent::Activity));
            assert_eq!(sr.try_recv().unwrap(), StreamEvent::Activity);
            assert_eq!(assert_queue_charge(&tx), (0, 0, 0, 0, true));

            for offset in [-1isize, 0, 1] {
                let (tx, mut rx) = lane_channel();
                let cap = if mutable {
                    MAX_LANE_MUTABLE_BYTES
                } else {
                    MAX_LANE_COMMITTED_BYTES
                };
                let wanted = (cap as isize + offset) as usize;
                let mut last = None;
                for i in 0..8 {
                    let id = format!("answer:{i}");
                    let blank = snapshot(&id, Answer, "", !mutable, !mutable, Tail);
                    let overhead = serde_json::to_vec(&blank).unwrap().len();
                    let charge = if i == 7 {
                        wanted - 7 * (cap / 8)
                    } else {
                        cap / 8
                    };
                    let text = "x".repeat(charge - overhead);
                    assert!(text.len() <= crate::stream::MAX_FINAL_ANSWER_BYTES);
                    let event = snapshot(&id, Answer, &text, !mutable, !mutable, Tail);
                    assert_eq!(serde_json::to_vec(&event).unwrap().len(), charge);
                    if i == 7 {
                        last = Some(event.clone());
                    }
                    assert_eq!(tx.send_nonblocking(event), i != 7 || offset <= 0);
                }
                let totals = assert_queue_charge(&tx);
                if offset <= 0 {
                    assert_eq!(if mutable { totals.1 } else { totals.3 }, wanted);
                    for i in 0..8 {
                        let event = rx.try_recv().unwrap();
                        if i == 7 {
                            assert_eq!(Some(event), last.clone());
                        }
                    }
                    assert_eq!(assert_queue_charge(&tx), (0, 0, 0, 0, false));
                } else {
                    assert!(totals.4);
                    if !mutable {
                        assert_eq!(totals.3, 7 * (cap / 8));
                        for _ in 0..7 {
                            assert!(matches!(
                                rx.try_recv().unwrap(),
                                StreamEvent::ItemUpsert { .. }
                            ));
                        }
                    }
                    assert_eq!(rx.try_recv().unwrap(), StreamEvent::Overflow);
                    assert_eq!(assert_queue_charge(&tx), (0, 0, 0, 0, true));
                }
            }
        }
        // Mutable byte/count overflow must preserve prior meaningful observations.
        let (tx, mut rx) = lane_channel();
        let committed = snapshot("answer:done", Answer, "done", true, true, Tail);
        assert!(tx.send_nonblocking(committed.clone()));
        for i in 0..MAX_LANE_MUTABLE_EVENTS {
            assert!(tx.send_nonblocking(snapshot(
                &format!("answer:m{i}"),
                Answer,
                "draft",
                false,
                false,
                Tail
            )));
        }
        assert!(!tx.send_nonblocking(snapshot(
            "answer:overflow",
            Answer,
            "draft",
            false,
            false,
            Tail
        )));
        assert_eq!(rx.try_recv().unwrap(), committed);
        assert_eq!(rx.try_recv().unwrap(), StreamEvent::Overflow);
        assert!(rx.try_recv().is_err());
    }

    async fn node_binding_frame(spec: &Value) -> (Value, Vec<u8>) {
        let output = tokio::process::Command::new("node")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["tests/a62_ingress_fixture.mjs", &spec.to_string()])
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let line = output.stdout.iter().position(|b| *b == b'\n').unwrap();
        let meta: Value = serde_json::from_slice(&output.stdout[..line]).unwrap();
        let frame = output.stdout[line + 1..].to_vec();
        assert_eq!(meta["frame"], frame.len());
        assert_eq!(frame.last(), Some(&0));
        (meta, frame)
    }

    async fn binding_barrier(
        client: &CdpClient,
        peer: &mut BufReader<tokio::io::DuplexStream>,
        frames: &[&[u8]],
        disconnected: bool,
    ) {
        let (result, ()) = tokio::join!(
            client.evaluate_json("session", "fixture barrier", Duration::from_secs(30)),
            async {
                let mut request = vec![];
                peer.read_until(0, &mut request).await.unwrap();
                let request: Value = serde_json::from_slice(&request[..request.len() - 1]).unwrap();
                for frame in frames {
                    peer.write_all(frame).await.unwrap();
                }
                if !disconnected {
                    let reply = json!({"id":request["id"],"result":{"result":{"value":true}}});
                    peer.write_all(format!("{reply}\0").as_bytes())
                        .await
                        .unwrap();
                }
            }
        );
        if disconnected {
            assert_eq!(result.unwrap_err().code, "cdp_disconnected");
        } else {
            assert_eq!(result.unwrap(), true);
        }
    }

    // The expected classification comes from the test case, not a Rust copy
    // of the gate. All notifications are real Node-stringified inner/outer
    // JSON frames consumed by the production NUL-delimited CDP reader.
    #[tokio::test]
    #[ignore = "requires Node.js for real JSON.stringify binding/frame boundaries"]
    async fn a62_actual_cdp_scoped_binding_admission_boundaries() {
        use crate::stream::TurnAssembly;
        let normal = format!("resp_{}", "a".repeat(16));
        let handoff = format!("resp_handoff_{}", "b".repeat(64));
        let max_source = format!("answer:{}", "m".repeat(256));
        let old_cap = 512 * 1024;
        let raw_cap = crate::stream::MAX_FINAL_ANSWER_BYTES;
        let hard_cap = MAX_LANE_COMMITTED_BYTES;
        let answer = |lane: &str, source: &str, kind: &str, order: &str| {
            json!({
                "kind":"item_upsert","lane_id":lane,"item_id":source,"item_kind":kind,
                "text":"fixture","committed":order=="keep","streamable":true,"order":order
            })
        };
        let mut cases: Vec<(String, Value, bool)> = vec![];
        let mut add =
            |label: &str, spec: Value, accepted: bool| cases.push((label.into(), spec, accepted));
        for lane in [&normal, &handoff] {
            for (kind, order) in [("answer", "tail"), ("partial_answer", "keep")] {
                for offset in [-1isize, 0, 1] {
                    add(
                        &format!("old threshold {lane} {kind} {order} {offset}"),
                        json!({
                            "event":answer(lane,&max_source,kind,order),
                            "text_to_payload":(old_cap as isize+offset) as usize
                        }),
                        true,
                    );
                }
            }
        }
        // V1's concrete same-raw-size transition: Tail crosses old ingress
        // while Keep is exactly at its old ceiling.
        for order in ["tail", "keep"] {
            add(
                &format!("V1 concrete {order}"),
                json!({
                    "event":answer(&normal,&max_source,"answer",order),
                    "raw_bytes":523875,
                    "expect_payload": if order=="tail" {524289} else {524288}
                }),
                true,
            );
        }
        for (kind, order) in [("answer", "tail"), ("partial_answer", "keep")] {
            for (unit, name) in [("x", "ascii"), ("😀", "multibyte"), ("\u{1}", "escaped")] {
                for offset in [-1isize, 0, 1] {
                    add(
                        &format!("raw {kind} {name} {offset}"),
                        json!({
                            "event":answer(&normal,&max_source,kind,order),
                            "raw_bytes":(raw_cap as isize+offset) as usize,"unit":unit
                        }),
                        offset <= 0,
                    );
                }
            }
        }
        for lane in [
            "a".to_owned(),
            "a_-Z9".repeat(25) + "abc",
            "a".repeat(129),
            "".to_owned(),
            "a b".to_owned(),
            "a.b".to_owned(),
            "한".to_owned(),
        ] {
            let accepted = matches!(lane.len(), 1 | 128) && lane.is_ascii();
            add(
                &format!("lane length {} valid {accepted}", lane.len()),
                json!({
                    "event":answer(&lane,"answer:m","answer","tail"),"route":lane
                }),
                accepted,
            );
        }
        for (source, accepted) in [
            ("answer:a".to_owned(), true),
            (max_source.clone(), true),
            (format!("answer:{}", "m".repeat(257)), false),
            ("answer:".to_owned(), false),
            ("partial_answer:a".to_owned(), false),
            ("answer:a.b".to_owned(), false),
            ("answer:한".to_owned(), false),
            ("answer:a b".to_owned(), false),
            ("a".to_owned(), false),
        ] {
            add(
                &format!("source {:?} valid {accepted}", source),
                json!({
                    "event":answer(&normal,&source,"partial_answer","keep")
                }),
                accepted,
            );
        }
        for padded in [false, true] {
            let mut spec = json!({"event":answer(&normal,"answer:seed","answer","tail"),"raw_bytes":0,"seed_mutable":true});
            if padded {
                spec["payload_bytes"] = json!(old_cap + 1);
            }
            add(
                if padded {
                    "zero padded"
                } else {
                    "zero ordinary"
                },
                spec,
                false,
            );
        }
        // All legacy categories keep their inclusive ORIGINAL envelope bound,
        // even when the route and the identity/token itself are valid.
        let legacy = [
            json!({"kind":"reserved","lane_id":normal,"token":"token"}),
            json!({"kind":"admission","lane_id":normal,"token":"token","identity":{
                "account_id":"account","project_id":null,"chat_id":null,
                "user_message_id":"user","parent_message_id":"parent"}}),
            json!({"kind":"conversation_identity","lane_id":normal,"token":"token","chat_id":"chat"}),
            json!({"kind":"activity","lane_id":normal}),
            json!({"kind":"item_remove","lane_id":normal,"item_id":"answer:seed"}),
            json!({"kind":"overflow","lane_id":normal}),
            json!({"kind":"item_upsert","lane_id":normal,"item_id":"commentary:a","item_kind":"commentary",
                "text":"public","committed":false,"streamable":true,"order":"tail"}),
            json!({"kind":"item_upsert","lane_id":normal,"item_id":"thought:a","item_kind":"reasoning_summary",
                "text":"public","committed":true,"streamable":false,"order":"keep"}),
        ];
        for event in &legacy {
            for offset in [-1isize, 0, 1] {
                add(
                    &format!("legacy {} {:?} {offset}", event["kind"], event["item_kind"]),
                    json!({
                        "event":event,"payload_bytes":(old_cap as isize+offset) as usize
                    }),
                    offset <= 0,
                );
            }
        }
        // The answer-only lane grammar must not change unrelated identity/progress IDs.
        for event in &legacy {
            let mut event = event.clone();
            event["lane_id"] = json!("legacy route. with spaces");
            add(
                "legacy lane unchanged",
                json!({"event":event,"route":"legacy route. with spaces"}),
                true,
            );
        }
        for offset in [-1isize, 0, 1] {
            add(
                &format!("hard payload {offset}"),
                json!({
                    "event":answer(&normal,&max_source,"answer","tail"),"payload_bytes":(hard_cap as isize+offset) as usize
                }),
                offset <= 0,
            );
            add(
                &format!("frame including NUL {offset}"),
                json!({
                    "event":answer(&normal,&max_source,"answer","tail"),
                    "frame_bytes":(MAX_FRAME_BYTES as isize+offset) as usize
                }),
                offset <= 0,
            );
        }
        let valid = answer(&normal, "answer:a", "answer", "tail");
        for order in [
            Value::Null,
            json!("unknown"),
            json!(true),
            json!("Tail"),
            json!(3),
        ] {
            let mut event = valid.clone();
            if order.is_null() {
                event.as_object_mut().unwrap().remove("order");
            } else {
                event["order"] = order;
            }
            add("invalid mandatory order", json!({"event":event}), false);
        }
        for (field, value) in [
            ("text", json!(7)),
            ("item_kind", json!("unknown")),
            ("committed", json!("yes")),
        ] {
            let mut event = valid.clone();
            event[field] = value;
            add("malformed typed event", json!({"event":event}), false);
        }
        let mut missing_lane = valid.clone();
        missing_lane.as_object_mut().unwrap().remove("lane_id");
        add(
            "missing lane",
            json!({"event":missing_lane,"route":normal}),
            false,
        );
        add(
            "malformed JSON",
            json!({"event":valid,"malformed":"{not-json"}),
            false,
        );
        add(
            "foreign session",
            json!({"event":valid,"session":"foreign"}),
            false,
        );
        add(
            "absent session",
            json!({"event":valid,"session":null}),
            false,
        );
        add(
            "foreign binding",
            json!({"event":valid,"binding":"foreign"}),
            false,
        );
        add(
            "foreign lane",
            json!({"event":valid,"route":"foreign"}),
            false,
        );
        // A valid 6 MiB escaped event is admitted; the second such meaningful
        // observation exceeds remaining lane bytes and must signal Overflow.
        let overflow = answer(&normal, "answer:big", "answer", "keep");
        add(
            "admitted capacity overflow",
            json!({"event":overflow,"raw_bytes":raw_cap,"unit":"\u{1}","twice":true}),
            true,
        );

        let count = cases.len();
        for (label, spec, accepted) in cases {
            let event = &spec["event"];
            let lane = spec["route"]
                .as_str()
                .or_else(|| event["lane_id"].as_str())
                .unwrap();
            let (meta, frame) = node_binding_frame(&spec).await;
            if let Some(wanted) = spec["text_to_payload"]
                .as_u64()
                .or(spec["payload_bytes"].as_u64())
                .or(spec["expect_payload"].as_u64())
            {
                assert_eq!(meta["payload"], wanted, "{label}");
            }
            if let Some(wanted) = spec["raw_bytes"].as_u64() {
                assert_eq!(meta["raw"], wanted, "{label}");
            }
            let (pipe, peer) = tokio::io::duplex(65536);
            let (reader, writer) = tokio::io::split(pipe);
            let client = CdpClient::from_pipe(reader, writer, "a62-real-boundary".into());
            let mut peer = BufReader::new(peer);
            let (tx, mut rx) = lane_channel();
            let (itx, mut irx) = mpsc::channel(3);
            let _route = client
                .route_stream("session", lane, Some(tx.clone()), Some(itx))
                .unwrap();
            let (sibling, mut sr) = lane_channel();
            let _other = client
                .route_stream("session", "sibling", Some(sibling.clone()), None)
                .unwrap();
            let mutable = spec["seed_mutable"] == true;
            let seed = snapshot(
                "answer:seed",
                StreamItemKind::Answer,
                "prior",
                !mutable,
                !mutable,
                ItemOrder::Tail,
            );
            assert!(tx.send_nonblocking(seed.clone()));
            let before = assert_queue_charge(&tx);
            let disconnected = frame.len() > MAX_FRAME_BYTES;
            let twice = spec["twice"] == true;
            let frames = if twice {
                vec![frame.as_slice(), frame.as_slice()]
            } else {
                vec![frame.as_slice()]
            };
            binding_barrier(&client, &mut peer, &frames, disconnected).await;
            eprintln!(
                "ingress {label}: payload={} raw={} frame={} admitted={accepted}",
                meta["payload"], meta["raw"], meta["frame"]
            );
            if !accepted {
                let after = assert_queue_charge(&tx);
                assert_eq!(
                    (after.0, after.1, after.2, after.3),
                    (before.0, before.1, before.2, before.3),
                    "{label}"
                );
                assert_eq!(after.4, disconnected, "{label}");
            }
            assert_eq!(rx.try_recv().unwrap(), seed, "{label}");
            let identity_kind = matches!(
                event["kind"].as_str(),
                Some("reserved" | "admission" | "conversation_identity")
            );
            if accepted && identity_kind {
                let actual = irx.try_recv().unwrap();
                match (event["kind"].as_str().unwrap(), actual) {
                    ("reserved", IdentityEvent::Reserved { token }) => assert_eq!(token, "token"),
                    ("admission", IdentityEvent::Admission { token, identity }) => {
                        assert_eq!(token, "token");
                        assert_eq!(serde_json::to_value(identity).unwrap(), event["identity"]);
                    }
                    (
                        "conversation_identity",
                        IdentityEvent::ConversationIdentity { token, chat_id },
                    ) => {
                        assert_eq!(token, "token");
                        assert_eq!(chat_id, "chat");
                    }
                    (_, other) => panic!("{label}: {other:?}"),
                }
            } else if accepted {
                let mut expected = event.clone();
                if spec["raw_bytes"].is_number() || spec["text_to_payload"].is_number() {
                    let n = meta["raw"].as_u64().unwrap() as usize;
                    let unit = spec["unit"].as_str().unwrap_or("x");
                    expected["text"] =
                        json!(unit.repeat(n / unit.len()) + &"x".repeat(n % unit.len()));
                }
                let expected: StreamEvent = serde_json::from_value(expected).unwrap();
                assert_eq!(rx.try_recv().unwrap(), expected, "{label}");
                if twice {
                    assert_eq!(rx.try_recv().unwrap(), StreamEvent::Overflow);
                    assert_eq!(rx.try_recv(), Err(mpsc::error::TryRecvError::Disconnected));
                }
            } else if mutable {
                // The invalid empty upsert could otherwise be reflected as
                // withdrawal. Feed actual drained history into the reducer.
                let mut assembly = TurnAssembly::default();
                assembly.apply_event(seed);
                assert_eq!(assembly.items.len(), 1);
                assert_eq!(assembly.items[0].id, "answer:seed");
            }
            assert!(rx.try_recv().is_err(), "{label}: extra routed stream event");
            assert!(
                irx.try_recv().is_err(),
                "{label}: extra routed identity event"
            );
            assert!(sr.try_recv().is_err(), "{label}: wrong lane effect");
            if !disconnected {
                let (_, sibling_frame) =
                    node_binding_frame(&json!({"event":{"kind":"activity","lane_id":"sibling"}}))
                        .await;
                binding_barrier(&client, &mut peer, &[&sibling_frame], false).await;
                assert_eq!(sr.try_recv().unwrap(), StreamEvent::Activity, "{label}");
            }
        }

        // A real partial-hint Tail followed by same-kind explicit closure Keep:
        // equal raw text, original envelopes on opposite sides of 512 KiB.
        let tail = answer(&normal, &max_source, "partial_answer", "tail");
        let keep = answer(&normal, &max_source, "partial_answer", "keep");
        let (meta_t, frame_t) = node_binding_frame(&json!({"event":tail,"raw_bytes":523867})).await;
        let (meta_k, frame_k) = node_binding_frame(&json!({"event":keep,"raw_bytes":523867})).await;
        assert_eq!(meta_t["payload"], 524289);
        assert_eq!(meta_k["payload"], 524288);
        for burst in [false, true] {
            let (pipe, peer) = tokio::io::duplex(65536);
            let (reader, writer) = tokio::io::split(pipe);
            let client = CdpClient::from_pipe(reader, writer, "a62-threshold-order".into());
            let mut peer = BufReader::new(peer);
            let (tx, mut rx) = lane_channel();
            let _route = client
                .route_stream("session", &normal, Some(tx.clone()), None)
                .unwrap();
            let mut assembly = TurnAssembly::default();
            assembly.apply_event(snapshot(
                &max_source,
                StreamItemKind::Answer,
                "prior",
                false,
                true,
                ItemOrder::Tail,
            ));
            assembly.apply_event(snapshot(
                "answer:b",
                StreamItemKind::Answer,
                "later",
                false,
                true,
                ItemOrder::Tail,
            ));
            if burst {
                binding_barrier(&client, &mut peer, &[&frame_t, &frame_k], false).await;
            } else {
                binding_barrier(&client, &mut peer, &[&frame_t], false).await;
                let expected = snapshot(
                    &max_source,
                    StreamItemKind::PartialAnswer,
                    &"x".repeat(523867),
                    false,
                    true,
                    ItemOrder::Tail,
                );
                let actual = rx.try_recv().unwrap();
                assert_eq!(actual, expected);
                assembly.apply_event(actual);
                binding_barrier(&client, &mut peer, &[&frame_k], false).await;
            }
            let expected = snapshot(
                &max_source,
                StreamItemKind::PartialAnswer,
                &"x".repeat(523867),
                true,
                true,
                if burst {
                    ItemOrder::Tail
                } else {
                    ItemOrder::Keep
                },
            );
            assert_eq!(
                assert_queue_charge(&tx),
                (0, 0, 1, serde_json::to_vec(&expected).unwrap().len(), false)
            );
            let actual = rx.try_recv().unwrap();
            assert_eq!(actual, expected);
            assembly.apply_event(actual);
            assert!(rx.try_recv().is_err());
            assert_eq!(
                assembly
                    .items
                    .iter()
                    .map(|i| i.id.as_str())
                    .collect::<Vec<_>>(),
                ["answer:b", &max_source]
            );
            assert_eq!(
                assembly.items[1].state,
                crate::stream::ContentState::Committed
            );
        }
        eprintln!("actual V1 threshold Tail/Keep pair: payload 524289/524288, both direct and burst order B,A");
        eprintln!("{count} actual Node/CDP envelope cases (plus sibling barriers)");
    }
}
