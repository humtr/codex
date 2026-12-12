//! Bounded owner of one initialized app-server WebSocket for standalone commands.
//! No reconnect or resend: the daemon keys processId to this connection.
use super::{DaemonClient, DaemonError, Result};
use serde_json::{json, Value};
use std::io;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const TICK_MS: i32 = 10;
const NORMAL_PENDING: usize = 2;

struct Request {
    params: Value,
    expires: Instant,
    reply: SyncSender<Result<Value>>,
}

#[derive(Default)]
struct OwnerState {
    stop: AtomicBool,
    notifications: AtomicUsize,
    reverse_requests: AtomicUsize,
}

/// No OS permissions are implied by owning a connection. The caller must supply
/// the bound, qualified local authority separately.
pub struct OwnedCommandChannel {
    jobs: Mutex<SyncSender<Request>>,
    controls: Mutex<SyncSender<Request>>,
    state: Arc<OwnerState>,
    runner: Option<JoinHandle<()>>,
}

impl OwnedCommandChannel {
    /// Start an owner for an already initialized WebSocket. Dropping this owner
    /// closes the original connection; it never silently opens a replacement.
    pub fn start(client: DaemonClient) -> Result<Self> {
        let (jobs, jobs_rx) = mpsc::sync_channel(NORMAL_PENDING);
        let (controls, controls_rx) = mpsc::sync_channel(1);
        let state = Arc::new(OwnerState::default());
        let worker = Arc::clone(&state);
        let runner = thread::Builder::new()
            .name("codex-command-owner".into())
            .spawn(move || drive(client, jobs_rx, controls_rx, &worker))?;
        Ok(Self {
            jobs: Mutex::new(jobs),
            controls: Mutex::new(controls),
            state,
            runner: Some(runner),
        })
    }

    pub fn exec(&self, params: Value, patience: Duration) -> Result<Value> {
        submit(&self.jobs, params, patience)
    }

    pub fn terminate(&self, params: Value, patience: Duration) -> Result<Value> {
        submit(&self.controls, params, patience)
    }

    /// This command-only owner never answers unsolicited server requests.
    pub fn unsolicited_counts(&self) -> (usize, usize) {
        (
            self.state.notifications.load(Ordering::Relaxed),
            self.state.reverse_requests.load(Ordering::Relaxed),
        )
    }
}

impl Drop for OwnedCommandChannel {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        if let Some(runner) = self.runner.take() {
            let _ = runner.join();
        }
    }
}

fn submit(tx: &Mutex<SyncSender<Request>>, params: Value, patience: Duration) -> Result<Value> {
    let expires = Instant::now()
        .checked_add(patience)
        .ok_or_else(|| DaemonError::Protocol("invalid command observation deadline".into()))?;
    let (reply, result) = mpsc::sync_channel(1);
    let send_res = tx
        .lock()
        .map_err(|_| DaemonError::Protocol("command owner lock poisoned; not dispatched".into()))?
        .try_send(Request {
            params,
            expires,
            reply,
        });
    send_res.map_err(|err| match err {
        TrySendError::Full(_) => {
            DaemonError::Protocol("command owner queue is full; not dispatched".into())
        }
        TrySendError::Disconnected(_) => {
            DaemonError::Protocol("command owner closed; not dispatched".into())
        }
    })?;
    result
        .recv_timeout(expires.saturating_duration_since(Instant::now()))
        .map_err(|_| {
            DaemonError::Protocol("command observation ended; original result unknown".into())
        })?
}

fn drive(
    mut client: DaemonClient,
    jobs: Receiver<Request>,
    controls: Receiver<Request>,
    state: &OwnerState,
) {
    let mut job = None;
    let mut control = None;
    let mut failed = false;
    while !state.stop.load(Ordering::Acquire) {
        // One dedicated control position, independent of normal queue capacity.
        for (slot, queue, method) in [
            (&mut control, &controls, "command/exec/terminate"),
            (&mut job, &jobs, "command/exec"),
        ] {
            if slot.is_some() {
                continue;
            }
            if let Ok(request) = queue.try_recv() {
                if Instant::now() >= request.expires {
                    let _ = request.reply.try_send(Err(DaemonError::Protocol(
                        "command request expired before dispatch".into(),
                    )));
                    continue;
                }
                let id = client.next_id;
                let Some(next_id) = id.checked_add(1) else {
                    failed = true;
                    break;
                };
                client.next_id = next_id;
                let frame =
                    json!({"jsonrpc":"2.0","id":id,"method":method,"params":request.params});
                if client
                    .write_ws_frame(1, frame.to_string().as_bytes())
                    .is_err()
                {
                    let _ = request.reply.try_send(Err(DaemonError::Protocol(
                        "original command write uncertain".into(),
                    )));
                    failed = true;
                    break;
                }
                *slot = Some((id, request.reply));
            }
        }
        if failed {
            break;
        }
        match socket_ready(&client) {
            Ok(false) => continue,
            Err(_) => break,
            Ok(true) => {}
        }
        let msg: Value = match client
            .read_ws_text()
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
        {
            Some(msg) => msg,
            None => break,
        };
        if msg.get("method").is_some() {
            if msg.get("id").is_some() {
                state.reverse_requests.fetch_add(1, Ordering::Relaxed);
            } else {
                state.notifications.fetch_add(1, Ordering::Relaxed);
            }
            continue;
        }
        let Some(id) = msg["id"].as_u64() else {
            continue;
        };
        let result = match (msg.get("result"), msg.get("error")) {
            (Some(value), None) => Ok(value.clone()),
            (None, Some(err)) => Err(DaemonError::Rpc {
                code: err["code"].as_i64().unwrap_or(-1),
                message: err["message"]
                    .as_str()
                    .unwrap_or("unknown RPC error")
                    .to_owned(),
            }),
            _ => Err(DaemonError::Protocol(
                "invalid original command response".into(),
            )),
        };
        for slot in [&mut control, &mut job] {
            if slot.as_ref().is_some_and(|(pending, _)| *pending == id) {
                let (_, reply) = slot.take().expect("matching inflight request");
                let _ = reply.try_send(result);
                break;
            }
        }
    }
    // No reconnection and no effect replay. A still-active response is unknown.
    for (_, reply) in [job, control].into_iter().flatten() {
        let _ = reply.try_send(Err(DaemonError::Protocol(
            "original command connection closed; result unknown".into(),
        )));
    }
    client.close();
}

fn socket_ready(client: &DaemonClient) -> io::Result<bool> {
    if !client.reader.buffer().is_empty() {
        return Ok(true);
    }
    let mut fd = libc::pollfd {
        fd: client.reader.get_ref().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: fd points to one live pollfd; poll never outlives the borrow.
    let ready = unsafe { libc::poll(&mut fd, 1, TICK_MS) };
    if ready >= 0 {
        Ok(ready > 0)
    } else {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            Ok(false)
        } else {
            Err(err)
        }
    }
}
