//! Linear 3-state Responses streaming (`Mutable` -> `Streaming` -> `Committed`),
//! DIL-to-GFM projection, SSE framing and usage accounting.

use crate::cdp::{StreamEvent, StreamItemKind};
use crate::error::{ProviderError, Result};
use axum::body::Bytes;
use futures_util::Stream;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::mpsc;

pub const RESPONSES_WAIT_MS: u64 = 240_000;
pub const SSE_IDLE: Duration = Duration::from_secs(660);
pub const SSE_IDLE_MIN_SECS: u64 = 30;
pub const SSE_IDLE_MAX_SECS: u64 = 2 * 60 * 60;
pub const SSE_LIMIT: Duration = Duration::from_secs(2 * 60 * 60);
pub const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(12);

pub struct MpscSseStream {
    pub rx: mpsc::Receiver<String>,
}

impl Stream for MpscSseStream {
    type Item = std::result::Result<Bytes, std::convert::Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(Bytes::from(chunk)))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

pub fn format_sse_frame(frame: &Value) -> String {
    let event = frame
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("message");
    format!("event: {event}\ndata: {frame}\n\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentState {
    Mutable,
    Streaming,
    Committed,
}

#[derive(Debug, Clone)]
pub enum AssembledContent {
    ReasoningSummary(String),
    Commentary(String),
    Answer(String),
}

#[derive(Debug, Clone)]
pub struct AssembledItem {
    pub id: String,
    pub state: ContentState,
    pub content: AssembledContent,
    pub emitted: bool,
}

const MAX_FINAL_ANSWER_BYTES: usize = 1024 * 1024;
const LIVE_ANSWER_ID: &str = "answer:live";

#[derive(Default)]
pub struct TurnAssembly {
    pub items: Vec<AssembledItem>,
    preserve_text: bool,
    lane_overflowed: bool,
}

impl TurnAssembly {
    pub fn new(preserve_text: bool) -> Self {
        Self {
            preserve_text,
            ..Self::default()
        }
    }

    pub fn upsert_text(
        &mut self,
        id: String,
        kind: StreamItemKind,
        text: String,
        mut state: ContentState,
    ) {
        if self.preserve_text && kind == StreamItemKind::Answer && state != ContentState::Committed
        {
            state = ContentState::Mutable;
        }
        let committed = state == ContentState::Committed;
        if text.is_empty() && !committed {
            self.remove_mutable(&id);
            return;
        }
        let next_content = match kind {
            StreamItemKind::ReasoningSummary => AssembledContent::ReasoningSummary(text),
            StreamItemKind::Commentary => AssembledContent::Commentary(text),
            StreamItemKind::Answer => AssembledContent::Answer(text),
        };
        if let Some(index) = self.items.iter().position(|item| item.id == id) {
            if self.items[index].state == ContentState::Committed {
                return;
            }
            if self.items[index].state == ContentState::Mutable && state != ContentState::Mutable {
                self.items.remove(index);
                self.items.push(AssembledItem {
                    id,
                    state,
                    content: next_content,
                    emitted: false,
                });
                return;
            }
            let existing = &mut self.items[index];
            if existing.state == ContentState::Streaming && kind != StreamItemKind::Answer {
                let extends = match (&existing.content, &next_content) {
                    (
                        AssembledContent::ReasoningSummary(old),
                        AssembledContent::ReasoningSummary(new),
                    ) => new.starts_with(old),
                    _ => false,
                };
                if !extends || state == ContentState::Mutable {
                    eprintln!("provider: append-only item revised; preserving published prefix");
                    existing.state = ContentState::Committed;
                    return;
                }
            }
            existing.content = next_content;
            existing.state = state;
            return;
        }
        self.items.push(AssembledItem {
            id,
            state,
            content: next_content,
            emitted: false,
        });
    }

    pub fn remove_mutable(&mut self, id: &str) {
        for item in &mut self.items {
            if item.id == id && item.state == ContentState::Streaming {
                if let AssembledContent::Answer(text) = &mut item.content {
                    text.clear();
                } else {
                    eprintln!("provider: append-only item removed; preserving published prefix");
                    item.state = ContentState::Committed;
                }
            }
        }
        self.items
            .retain(|item| item.id != id || item.state != ContentState::Mutable);
    }

    pub fn apply_event(&mut self, event: StreamEvent) {
        match event {
            StreamEvent::Activity => {}
            StreamEvent::Overflow => {
                self.lane_overflowed = true;
            }
            StreamEvent::ItemUpsert {
                item_id,
                item_kind,
                text,
                committed,
                streamable,
            } => {
                if item_kind == StreamItemKind::Answer {
                    if !self.preserve_text && streamable && !committed {
                        self.upsert_text(
                            LIVE_ANSWER_ID.to_owned(),
                            item_kind,
                            text,
                            ContentState::Streaming,
                        );
                    }
                    return;
                }
                let state = if committed {
                    ContentState::Committed
                } else if streamable && item_kind == StreamItemKind::ReasoningSummary {
                    ContentState::Streaming
                } else {
                    ContentState::Mutable
                };
                self.upsert_text(item_id, item_kind, text, state);
            }
            StreamEvent::ItemRemove { item_id } => self.remove_mutable(&item_id),
        }
    }

    pub fn reconcile_settled(&mut self, driver_res: &Value) -> Result<()> {
        if self.lane_overflowed {
            return Err(ProviderError::unavailable(
                "cdp_lane_overflow",
                "lane event queue exceeded its bounded capacity",
            ));
        }
        // Drop all uncommitted drafts; only settled authoritative items enter final output.
        self.items.retain(|item| {
            item.state != ContentState::Mutable
                && !(item.state == ContentState::Streaming
                    && item.emitted
                    && matches!(item.content, AssembledContent::Answer(_)))
        });
        let live_id = self
            .items
            .iter()
            .find(|item| {
                item.state == ContentState::Streaming
                    && matches!(item.content, AssembledContent::Answer(_))
            })
            .map(|item| item.id.clone());
        for item in &mut self.items {
            if item.state == ContentState::Streaming && Some(&item.id) != live_id.as_ref() {
                item.state = ContentState::Committed;
            }
        }
        let mut settled_answers: Vec<(String, String)> = Vec::new();
        if let Some(items) = driver_res.get("items").and_then(Value::as_array) {
            let mut source_ids: HashSet<_> =
                self.items.iter().map(|item| item.id.clone()).collect();
            for entry in items {
                let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("");
                let text = entry.get("text").and_then(Value::as_str).unwrap_or("");
                if text.is_empty() {
                    continue;
                }
                let item_id = entry
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("{kind}_{}", self.items.len()));
                if kind == "answer" {
                    settled_answers.push((item_id, text.to_owned()));
                    continue;
                }
                let content = match kind {
                    "reasoning_summary" => AssembledContent::ReasoningSummary,
                    "commentary" => AssembledContent::Commentary,
                    _ => continue,
                };
                if source_ids.insert(item_id.clone()) {
                    self.items.push(AssembledItem {
                        id: item_id,
                        state: ContentState::Committed,
                        content: content(text.to_owned()),
                        emitted: false,
                    });
                }
            }
        } else {
            let summary = driver_res
                .get("reasoning_summary")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !summary.is_empty()
                && !self
                    .items
                    .iter()
                    .any(|item| matches!(item.content, AssembledContent::ReasoningSummary(_)))
            {
                self.upsert_text(
                    "settled_summary".to_owned(),
                    StreamItemKind::ReasoningSummary,
                    summary.to_owned(),
                    ContentState::Committed,
                );
            }
            let assistant_text = driver_res
                .get("assistant_text")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !assistant_text.is_empty() {
                settled_answers.push(("settled_answer".to_owned(), assistant_text.to_owned()));
            }
        }

        // Finish the existing live item with the authoritative settled text.
        for (index, (item_id, text)) in settled_answers.into_iter().enumerate() {
            let item_id = if index == 0 {
                live_id.clone().unwrap_or(item_id)
            } else {
                item_id
            };
            if text.len() > MAX_FINAL_ANSWER_BYTES {
                return Err(ProviderError::bad_request(
                    "native_content_bound",
                    "final answer exceeds 1 MiB UTF-8 limit",
                ));
            }
            self.upsert_text(
                item_id,
                StreamItemKind::Answer,
                text,
                ContentState::Committed,
            );
        }

        let has_answer = self.items.iter().any(|item| {
            item.state == ContentState::Committed
                && matches!(&item.content, AssembledContent::Answer(t) if !t.is_empty())
        });
        if !has_answer || driver_res["output_unavailable"] == true {
            return Err(ProviderError::unavailable(
                "chatgpt_output_unavailable",
                "ChatGPT turn completed without a publishable final answer",
            ));
        }

        Ok(())
    }
}

struct OpenTextItem {
    item: Value,
    part_id: Option<String>,
    text: String,
    raw_answer: String,
}

impl OpenTextItem {
    fn reasoning(&self) -> bool {
        self.item["type"] == "reasoning"
    }
    fn part_key(&self) -> &'static str {
        if self.reasoning() {
            "summary"
        } else {
            "content"
        }
    }
    fn part(&self, text: &str) -> Value {
        if self.reasoning() {
            json!({"type":"summary_text","text":text})
        } else {
            json!({"type":"output_text","text":text,"annotations":[]})
        }
    }
    fn frame(&self, index: usize, event: &str, field: &str, value: Value) -> Value {
        let (part_event, text_event, part_index) = if self.reasoning() {
            (
                "reasoning_summary_part",
                "reasoning_summary_text",
                "summary_index",
            )
        } else {
            ("content_part", "output_text", "content_index")
        };
        let prefix = if field == "part" {
            part_event
        } else {
            text_event
        };
        let mut frame = json!({
            "type": format!("response.{prefix}.{event}"),
            "item_id": self.item["id"],
            "output_index": index
        });
        frame[part_index] = json!(self.item[self.part_key()].as_array().unwrap().len());
        frame[field] = value;
        frame
    }
}

pub fn estimate_tokens(value: &Value) -> u64 {
    (value.to_string().len() as u64).div_ceil(4)
}

pub struct ResponsesEncoder {
    id: String,
    model: String,
    sequence: u64,
    completed_output: Vec<Value>,
    open: Option<OpenTextItem>,
    pub input_tokens: u64,
    usage: Value,
}

impl ResponsesEncoder {
    pub fn new(id: String, model: String) -> Self {
        Self {
            id,
            model,
            sequence: 0,
            completed_output: vec![],
            open: None,
            input_tokens: 0,
            usage: Value::Null,
        }
    }

    fn stamp(&mut self, mut frame: Value) -> Value {
        frame["sequence_number"] = json!(self.sequence);
        self.sequence += 1;
        frame
    }

    fn response(&self, status: &str, output: &[Value]) -> Value {
        json!({
            "id": self.id,
            "object": "response",
            "created_at": 0,
            "status": status,
            "model": self.model,
            "output": output,
            "parallel_tool_calls": false,
            "error": null,
            "usage": self.usage
        })
    }

    pub fn start(&mut self) -> Vec<Value> {
        let response = self.response("in_progress", &[]);
        vec![
            self.stamp(json!({"type": "response.created", "response": response})),
            self.keepalive(),
        ]
    }

    pub fn keepalive(&mut self) -> Value {
        // Codex applies its idle limit after the SSE parser discards comments.
        let response = self.response("in_progress", &[]);
        self.stamp(json!({"type": "response.in_progress", "response": response}))
    }

    fn close_open(&mut self, frames: &mut Vec<Value>) {
        if let Some(mut open) = self.open.take() {
            debug_assert!(open.part_id.is_none());
            open.item["status"] = json!("completed");
            frames.push(json!({
                "type": "response.output_item.done",
                "output_index": self.completed_output.len(),
                "item": open.item
            }));
            self.completed_output.push(open.item);
        }
    }

    fn complete_part(&mut self, frames: &mut Vec<Value>) {
        let index = self.completed_output.len();
        let open = self.open.as_mut().unwrap();
        let part = open.part(&open.text);
        frames.push(open.frame(index, "done", "text", json!(open.text)));
        frames.push(open.frame(index, "done", "part", part.clone()));
        let key = open.part_key();
        open.item[key].as_array_mut().unwrap().push(part);
        open.part_id = None;
        open.text.clear();
        open.raw_answer.clear();
        if !open.reasoning() {
            self.close_open(frames);
        }
    }

    fn complete_provisional_answer(&mut self, frames: &mut Vec<Value>) {
        // Deltas are append-only. Close the draft as progress in the final
        // item and transcript so it cannot stand in for a settled answer.
        self.open.as_mut().unwrap().item["phase"] = json!("commentary");
        self.complete_part(frames);
    }

    pub fn flush_ready(&mut self, assembly: &mut TurnAssembly) -> Vec<Value> {
        let mut frames = vec![];
        let active = self
            .open
            .as_ref()
            .filter(|open| open.item["phase"] != "final_answer")
            .and_then(|open| open.part_id.as_ref())
            .cloned();
        assembly.items.sort_by_key(|item| {
            if Some(&item.id) == active.as_ref() {
                0
            } else if matches!(item.content, AssembledContent::Answer(_)) {
                2
            } else {
                1
            }
        });
        let mut interrupted = None;
        for item in &mut assembly.items {
            if item.emitted || item.state == ContentState::Mutable {
                continue;
            }
            let (reasoning, phase, text) = match &item.content {
                AssembledContent::ReasoningSummary(t) => (true, "", t),
                AssembledContent::Commentary(t) => (false, "commentary", t),
                AssembledContent::Answer(t) => (false, "final_answer", t),
            };
            let committed = item.state == ContentState::Committed;
            if !committed && interrupted.as_ref() == Some(&item.id) {
                continue;
            }
            let mut preempt = None;
            if let Some((open, id)) = self
                .open
                .as_ref()
                .and_then(|o| Some((o, o.part_id.as_ref()?)))
            {
                if id != &item.id {
                    if open.item["phase"] != "final_answer" || phase == "final_answer" {
                        continue;
                    }
                    preempt = Some(id);
                }
            }
            let rendered = if reasoning || assembly.preserve_text {
                text.clone()
            } else if committed {
                crate::presentation::render_for_codex_tui(text)
            } else {
                crate::presentation::render_stream_prefix(text)
            };
            if let Some(id) = preempt {
                if rendered.is_empty() {
                    item.emitted = committed;
                    continue;
                }
                // Late visible progress closes the draft. Buffer subsequent
                // snapshots so the settled answer is the final native item.
                interrupted = Some(id.clone());
                self.complete_provisional_answer(&mut frames);
            }
            const CORRECTION: &str = "\n\nRemote reply was revised. Corrected answer follows.\n\n";
            let mut revised = false;
            if let Some(open) = self.open.as_ref().filter(|o| o.part_id.is_some()) {
                let answer = open.item["phase"] == "final_answer";
                let same_phase =
                    open.reasoning() == reasoning && (reasoning || open.item["phase"] == phase);
                if committed && answer && (!same_phase || !rendered.starts_with(&open.text)) {
                    revised = same_phase
                        && !rendered.is_empty()
                        && !text.starts_with(&open.raw_answer)
                        && open.text.len() + CORRECTION.len() + rendered.len()
                            <= MAX_FINAL_ANSWER_BYTES;
                    if !revised {
                        self.complete_provisional_answer(&mut frames);
                    }
                } else if !same_phase {
                    self.complete_part(&mut frames);
                }
            }
            if rendered.is_empty() {
                if !committed {
                    // An empty projected snapshot has no open item and should
                    // not delay later source progress.
                    continue;
                }
                if self.open.as_ref().and_then(|open| open.part_id.as_ref()) != Some(&item.id) {
                    item.emitted = true;
                    continue;
                }
            }
            if self
                .open
                .as_ref()
                .is_some_and(|o| o.part_id.is_none() && (!reasoning || !o.reasoning()))
            {
                self.close_open(&mut frames);
            }
            let index = self.completed_output.len();
            if self.open.is_none() {
                let id = format!(
                    "{}_{}_{index}",
                    if reasoning { "rs" } else { "msg" },
                    self.id
                );
                let output = if reasoning {
                    json!({"id":id,"type":"reasoning","summary":[],"status":"in_progress"})
                } else {
                    json!({"id":id,"type":"message","role":"assistant","phase":phase,"content":[],"status":"in_progress"})
                };
                let open = OpenTextItem {
                    item: output,
                    part_id: None,
                    text: String::new(),
                    raw_answer: String::new(),
                };
                let mut initial = open.item.clone();
                if !reasoning {
                    initial["content"] = json!([open.part("")]);
                }
                frames.push(json!({"type":"response.output_item.added","output_index":index,"item":initial}));
                self.open = Some(open);
            }
            let open = self.open.as_mut().unwrap();
            if open.part_id.is_none() {
                open.part_id = Some(item.id.clone());
                frames.push(open.frame(index, "added", "part", open.part("")));
            }
            if let Some(suffix) = rendered.strip_prefix(&open.text) {
                if !suffix.is_empty() {
                    frames.push(open.frame(index, "delta", "delta", json!(suffix)));
                    open.text = rendered;
                    if !committed && phase == "final_answer" {
                        open.raw_answer.clone_from(text);
                    }
                }
            } else if revised {
                let correction = format!("{CORRECTION}{rendered}");
                frames.push(open.frame(index, "delta", "delta", json!(correction)));
                open.text.push_str(&correction);
            }
            if !committed {
                break;
            }
            item.emitted = true;
            self.complete_part(&mut frames);
        }
        if let Some(id) = interrupted {
            if let Some(draft) = assembly
                .items
                .iter_mut()
                .find(|item| item.id == id && item.state == ContentState::Streaming)
            {
                draft.emitted = true;
            }
        }
        frames.into_iter().map(|v| self.stamp(v)).collect()
    }

    pub fn finish(&mut self, assembly: &mut TurnAssembly, settled: &Value) -> (Vec<Value>, Value) {
        let mut frames = self.flush_ready(assembly);
        let mut closing = vec![];
        self.close_open(&mut closing);
        let usage = &settled["usage"];
        self.usage = match (
            usage["input_tokens"].as_u64(),
            usage["output_tokens"].as_u64(),
        ) {
            (Some(input), Some(output)) if input.checked_add(output).is_some() => {
                json!({"input_tokens":input,"output_tokens":output,"total_tokens":input+output})
            }
            _ => {
                let output = self
                    .completed_output
                    .iter()
                    .map(|item| {
                        let mut item = item.clone();
                        if let Some(obj) = item.as_object_mut() {
                            obj.remove("id");
                        }
                        estimate_tokens(&item)
                    })
                    .sum::<u64>();
                json!({
                    "input_tokens": self.input_tokens,
                    "output_tokens": output,
                    "total_tokens": self.input_tokens.saturating_add(output),
                    "estimated": true
                })
            }
        };
        let response = self.response("completed", &self.completed_output);
        closing.push(json!({"type": "response.completed", "response": response}));
        frames.extend(closing.into_iter().map(|v| self.stamp(v)));
        (frames, response)
    }

    pub fn failed(&mut self, err: ProviderError) -> Value {
        let mut response = self.response("failed", &[]);
        let mut error_obj = json!({"code": err.code, "message": err.detail});
        if let Some(ra) = err.retry_after {
            error_obj["headers"] = json!({"retry-after": ra});
        }
        response["error"] = error_obj;
        self.stamp(json!({"type": "response.failed", "response": response}))
    }
}

pub fn classify_driver_error(
    code: &str,
    detail: &str,
    retry_after: Option<String>,
) -> ProviderError {
    let code_lc = code.to_ascii_lowercase();
    let detail_lc = detail.to_ascii_lowercase();
    let message = format!("{code}: {detail}");
    let error = if code_lc == "backend_http_429"
        || code_lc.contains("too_many_requests")
        || code_lc.contains("rate_limit")
        || detail_lc.contains("too many requests")
        || detail_lc.contains("rate limit")
    {
        ProviderError::rate_limited("rate_limit_exceeded", message)
    } else if matches!(
        code_lc.as_str(),
        "backend_http_502"
            | "backend_http_503"
            | "backend_http_529"
            | "server_is_overloaded"
            | "policy_capacity_unavailable"
            | "too_many_active_generations"
    ) {
        ProviderError::unavailable("server_is_overloaded", message)
    } else if code_lc.contains("insufficient_quota")
        || code_lc.contains("credit_balance_exhausted")
        || code_lc.contains("usage_limit")
    {
        ProviderError::unavailable("insufficient_quota", message)
    } else if matches!(
        code_lc.as_str(),
        "invalid_prompt" | "backend_http_400" | "backend_http_422"
    ) {
        ProviderError::bad_request("invalid_prompt", message)
    } else {
        ProviderError::unavailable("chatgpt_driver_failed", message)
    };
    error.with_retry_after(retry_after)
}
