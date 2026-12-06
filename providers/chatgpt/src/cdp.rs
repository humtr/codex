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
    pub fn send_nonblocking(&self, event: StreamEvent) -> bool {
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
                                .filter(|data| data.len() <= 512 * 1024);
                            if let (Some(sid), Some(payload)) = (sid, payload) {
                                if let Ok(update) = serde_json::from_str::<BindingUpdate>(payload) {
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
                },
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
}
