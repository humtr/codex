//! Ordered public-item projection and sequential Responses streaming,
//! DIL-to-GFM projection, SSE framing and usage accounting.

use crate::cdp::{ItemOrder, StreamEvent, StreamItemKind};
use crate::error::{ProviderError, Result};
use axum::body::Bytes;
use futures_util::Stream;
use serde_json::{json, Value};
use std::collections::HashMap;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssembledContent {
    ReasoningSummary(String),
    Commentary(String),
    PartialAnswer(String),
    Answer(String),
}

impl AssembledContent {
    fn from_kind(kind: StreamItemKind, text: String) -> Self {
        match kind {
            StreamItemKind::ReasoningSummary => Self::ReasoningSummary(text),
            StreamItemKind::Commentary => Self::Commentary(text),
            StreamItemKind::PartialAnswer => Self::PartialAnswer(text),
            StreamItemKind::Answer => Self::Answer(text),
        }
    }
    fn phase(&self, state: ContentState) -> Option<&'static str> {
        match self {
            Self::ReasoningSummary(_) => None,
            Self::Commentary(_) => Some("commentary"),
            Self::PartialAnswer(_) if state == ContentState::Committed => Some("partial_answer"),
            Self::Answer(_) if state == ContentState::Committed => Some("final_answer"),
            Self::PartialAnswer(_) | Self::Answer(_) => None,
        }
    }
    fn text(&self) -> &str {
        match self {
            Self::ReasoningSummary(text)
            | Self::Commentary(text)
            | Self::PartialAnswer(text)
            | Self::Answer(text) => text,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AssembledItem {
    pub id: String,
    pub state: ContentState,
    pub content: AssembledContent,
    // Last closed wire part for this source; its text and phase live only
    // in the encoder. Active parts are identified by OpenTextItem.part_id.
    represented: Option<(usize, usize)>,
}

pub(crate) const MAX_FINAL_ANSWER_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy)]
pub enum Change {
    Upsert(usize),
    Remove,
    None,
}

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
        state: ContentState,
        order: ItemOrder,
    ) -> Change {
        if id.is_empty() || text.is_empty() {
            return self.remove(&id);
        }
        let content = AssembledContent::from_kind(kind, text);
        let index = if let Some(index) = self.items.iter().position(|item| item.id == id) {
            let item = &mut self.items[index];
            item.state = state;
            item.content = content;
            if order == ItemOrder::Tail {
                self.items[index..].rotate_left(1);
                self.items.len() - 1
            } else {
                index
            }
        } else {
            let index = self.items.len();
            self.items.push(AssembledItem {
                id,
                state,
                content,
                represented: None,
            });
            index
        };
        Change::Upsert(index)
    }

    fn remove(&mut self, id: &str) -> Change {
        self.items.retain(|item| item.id != id);
        Change::Remove
    }

    pub fn apply_event(&mut self, event: StreamEvent) -> Change {
        match event {
            StreamEvent::Activity => Change::None,
            StreamEvent::Overflow => {
                self.lane_overflowed = true;
                Change::None
            }
            StreamEvent::ItemUpsert {
                item_id,
                item_kind,
                text,
                committed,
                streamable,
                order,
            } => {
                let state = if committed {
                    ContentState::Committed
                } else if streamable {
                    ContentState::Streaming
                } else {
                    ContentState::Mutable
                };
                self.upsert_text(item_id, item_kind, text, state, order)
            }
            StreamEvent::ItemRemove { item_id } => self.remove(&item_id),
        }
    }

    pub fn reconcile_settled(&mut self, driver_res: &Value) -> Result<()> {
        if self.lane_overflowed {
            return Err(ProviderError::unavailable(
                "cdp_lane_overflow",
                "lane event queue exceeded its bounded capacity",
            ));
        }
        // The Page Driver already normalized the latest public snapshots.
        // Keep their supplied order and the last represented position of
        // each surviving source. Closed wire parts belong to the encoder.
        let mut prior: HashMap<_, _> = self
            .items
            .drain(..)
            .map(|item| (item.id, (item.represented, None::<usize>)))
            .collect();
        if let Some(items) = driver_res["items"].as_array() {
            for entry in items {
                let (Some(id), Some(text), Ok(kind)) = (
                    entry["id"].as_str(),
                    entry["text"].as_str(),
                    serde_json::from_value::<StreamItemKind>(entry["kind"].clone()),
                ) else {
                    continue;
                };
                if id.is_empty()
                    || text.is_empty()
                    || (self.preserve_text && kind == StreamItemKind::PartialAnswer)
                {
                    continue;
                }
                if matches!(kind, StreamItemKind::Answer | StreamItemKind::PartialAnswer)
                    && text.len() > MAX_FINAL_ANSWER_BYTES
                {
                    return Err(ProviderError::bad_request(
                        "native_content_bound",
                        "answer exceeds 1 MiB UTF-8 limit",
                    ));
                }
                let (represented, slot) = prior.entry(id.to_owned()).or_default();
                let content = AssembledContent::from_kind(kind, text.to_owned());
                if let Some(index) = *slot {
                    self.items[index].content = content;
                } else {
                    *slot = Some(self.items.len());
                    self.items.push(AssembledItem {
                        id: id.to_owned(),
                        state: ContentState::Committed,
                        content,
                        represented: *represented,
                    });
                }
            }
        }
        let mut answers = self.items.iter().filter_map(|item| match &item.content {
            AssembledContent::Answer(text) => Some(text.len()),
            _ => None,
        });
        let first = answers.next();
        let bytes = answers.fold(first.unwrap_or(0), |n, len| {
            n.saturating_add(2).saturating_add(len)
        });
        if bytes > MAX_FINAL_ANSWER_BYTES {
            return Err(ProviderError::bad_request(
                "native_content_bound",
                "final answer exceeds 1 MiB UTF-8 limit",
            ));
        }
        if self.preserve_text && (first.is_none() || driver_res["output_unavailable"] == true) {
            return Err(ProviderError::unavailable(
                "chatgpt_output_unavailable",
                "ChatGPT turn completed without the required exact output",
            ));
        }
        Ok(())
    }
}

struct OpenTextItem {
    item: Value,
    part_id: Option<String>,
    text: String,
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

// Per-visit presentation, never retained as a second source/history.
struct Projection {
    reasoning: bool,
    phase: Option<&'static str>,
    full: String,
    prefix: Option<String>,
}

impl Projection {
    fn new(item: &AssembledItem, preserve_text: bool, closed: bool) -> Self {
        let reasoning = matches!(item.content, AssembledContent::ReasoningSummary(_));
        let text = item.content.text();
        let raw = reasoning || preserve_text;
        let full = if raw {
            text.to_owned()
        } else {
            crate::presentation::render_for_codex_tui(text)
        };
        let prefix = (!raw && !closed && item.state != ContentState::Committed)
            .then(|| crate::presentation::render_stream_prefix(text));
        Self {
            reasoning,
            phase: item.content.phase(item.state),
            full,
            prefix,
        }
    }

    fn selected(&self) -> &str {
        self.prefix.as_deref().unwrap_or(&self.full)
    }

    fn compatible(&self, open: &OpenTextItem) -> bool {
        let old_phase = open.item["phase"].as_str();
        ResponsesEncoder::same_family(&open.item, self.reasoning, self.phase)
            && (old_phase.is_none() || self.phase.is_none() || old_phase == self.phase)
            && self.full.starts_with(&open.text)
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

    fn same_family(item: &Value, reasoning: bool, phase: Option<&str>) -> bool {
        (item["type"] == "reasoning") == reasoning
            && (reasoning || (item["phase"] == "commentary") == (phase == Some("commentary")))
    }

    fn matches_representation(
        &self,
        (index, part): (usize, usize),
        reasoning: bool,
        phase: Option<&str>,
        text: &str,
    ) -> bool {
        let item = self.completed_output.get(index).or_else(|| {
            (index == self.completed_output.len())
                .then(|| self.open.as_ref().map(|open| &open.item))
                .flatten()
        });
        item.is_some_and(|item| {
            Self::same_family(item, reasoning, phase)
                && (reasoning || phase.is_none() || item["phase"].as_str() == phase)
                && item[if reasoning { "summary" } else { "content" }][part]["text"] == text
        })
    }

    fn complete_part(
        &mut self,
        assembly: &mut TurnAssembly,
        active: &mut Option<usize>,
        frames: &mut Vec<Value>,
        qualified_phase: Option<&str>,
    ) {
        let index = self.completed_output.len();
        let open = self.open.as_mut().unwrap();
        let part = open.part(&open.text);
        frames.push(open.frame(index, "done", "text", json!(open.text)));
        frames.push(open.frame(index, "done", "part", part.clone()));
        let key = open.part_key();
        let parts = open.item[key].as_array_mut().unwrap();
        let position = (index, parts.len());
        parts.push(part);
        let source = open.part_id.take().unwrap();
        if let Some(index) = active.take() {
            debug_assert_eq!(assembly.items[index].id, source);
            assembly.items[index].represented = Some(position);
        }
        open.text.clear();
        if !open.reasoning() {
            if open.item.get("phase").is_none() {
                open.item["phase"] = json!(qualified_phase.unwrap_or("partial_answer"));
            }
            self.close_open(frames);
        }
    }

    fn active_index(&self, assembly: &TurnAssembly) -> Option<usize> {
        let id = self.open.as_ref()?.part_id.as_ref()?;
        assembly.items.iter().position(|item| &item.id == id)
    }

    fn eligible_live(assembly: &TurnAssembly, index: usize) -> bool {
        let item = &assembly.items[index];
        item.state != ContentState::Mutable
            && !(assembly.preserve_text
                && matches!(
                    item.content,
                    AssembledContent::Answer(_) | AssembledContent::PartialAnswer(_)
                ))
    }

    fn represented(&self, item: &AssembledItem, p: &Projection) -> bool {
        item.represented.is_some_and(|position| {
            self.matches_representation(position, p.reasoning, p.phase, &p.full)
        })
    }

    fn close_actual(
        &mut self,
        assembly: &mut TurnAssembly,
        active: &mut Option<usize>,
        frames: &mut Vec<Value>,
    ) {
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.part_id.is_some())
        {
            self.complete_part(assembly, active, frames, None);
        }
    }

    // Shared visit: a later emission closes only the actually emitted bytes
    // of another active source. Only visiting that source may add its suffix.
    fn visit(
        &mut self,
        assembly: &mut TurnAssembly,
        active: &mut Option<usize>,
        frames: &mut Vec<Value>,
        item_index: usize,
        p: Projection,
        closed: bool,
    ) {
        let complete = closed || assembly.items[item_index].state == ContentState::Committed;
        let rendered = p.selected();
        if *active == Some(item_index) && !p.compatible(self.open.as_ref().unwrap()) {
            self.close_actual(assembly, active, frames);
        }
        if *active != Some(item_index) {
            if rendered.is_empty() || self.represented(&assembly.items[item_index], &p) {
                return;
            }
            self.close_actual(assembly, active, frames);
            if self
                .open
                .as_ref()
                .is_some_and(|open| !p.reasoning || !open.reasoning())
            {
                self.close_open(frames);
            }
            let index = self.completed_output.len();
            if self.open.is_none() {
                let id = format!(
                    "{}_{}_{index}",
                    if p.reasoning { "rs" } else { "msg" },
                    self.id
                );
                let mut output = if p.reasoning {
                    json!({"id":id,"type":"reasoning","summary":[],"status":"in_progress"})
                } else {
                    json!({"id":id,"type":"message","role":"assistant","content":[],"status":"in_progress"})
                };
                if let Some(phase) = p.phase {
                    output["phase"] = json!(phase);
                }
                let open = OpenTextItem {
                    item: output,
                    part_id: None,
                    text: String::new(),
                };
                let mut initial = open.item.clone();
                if !p.reasoning {
                    initial["content"] = json!([open.part("")]);
                }
                frames.push(
                    json!({"type":"response.output_item.added","output_index":index,"item":initial}),
                );
                self.open = Some(open);
            }
            let open = self.open.as_mut().unwrap();
            open.part_id = Some(assembly.items[item_index].id.clone());
            *active = Some(item_index);
            frames.push(open.frame(index, "added", "part", open.part("")));
        }
        let open = self.open.as_mut().unwrap();
        if let Some(suffix) = rendered.strip_prefix(&open.text).filter(|s| !s.is_empty()) {
            frames.push(open.frame(self.completed_output.len(), "delta", "delta", json!(suffix)));
            open.text.push_str(suffix);
        }
        if complete {
            self.complete_part(assembly, active, frames, p.phase);
        }
    }

    pub fn flush_update(&mut self, assembly: &mut TurnAssembly, change: Change) -> Vec<Value> {
        if matches!(change, Change::None) {
            return vec![];
        }
        let mut frames = vec![];
        let mut active = self.active_index(assembly);
        if active.is_none_or(|index| !Self::eligible_live(assembly, index)) {
            self.close_actual(assembly, &mut active, &mut frames);
        }
        if let Change::Upsert(index) = change {
            if Self::eligible_live(assembly, index) {
                let p = Projection::new(&assembly.items[index], assembly.preserve_text, false);
                if active == Some(index) && !p.compatible(self.open.as_ref().unwrap()) {
                    self.close_actual(assembly, &mut active, &mut frames);
                }
                let trigger = if active == Some(index) {
                    let open = self.open.as_ref().unwrap();
                    p.selected()
                        .strip_prefix(&open.text)
                        .is_some_and(|s| !s.is_empty())
                        || p.phase == Some("final_answer")
                } else {
                    !p.selected().is_empty() && !self.represented(&assembly.items[index], &p)
                };
                if trigger {
                    for earlier in 0..index {
                        if Self::eligible_live(assembly, earlier) {
                            let p = Projection::new(
                                &assembly.items[earlier],
                                assembly.preserve_text,
                                true,
                            );
                            self.visit(assembly, &mut active, &mut frames, earlier, p, true);
                        }
                    }
                }
                self.visit(assembly, &mut active, &mut frames, index, p, false);
            }
        }
        frames.into_iter().map(|frame| self.stamp(frame)).collect()
    }

    pub fn finish(&mut self, assembly: &mut TurnAssembly, settled: &Value) -> (Vec<Value>, Value) {
        let mut closing = vec![];
        let mut active = self.active_index(assembly);
        if active.is_none_or(|index| {
            !Projection::new(&assembly.items[index], assembly.preserve_text, true)
                .compatible(self.open.as_ref().unwrap())
        }) {
            self.close_actual(assembly, &mut active, &mut closing);
        }
        for index in 0..assembly.items.len() {
            let p = Projection::new(&assembly.items[index], assembly.preserve_text, true);
            self.visit(assembly, &mut active, &mut closing, index, p, true);
        }
        self.close_actual(assembly, &mut active, &mut closing);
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
        let mut response = self.response("completed", &self.completed_output);
        response["end_turn"] = json!(true);
        closing.push(json!({"type": "response.completed", "response": response}));
        (
            closing.into_iter().map(|v| self.stamp(v)).collect(),
            response,
        )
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
    let error = if let Some(policy) = match code {
        "content_policy_violation" => Some("content_policy_violation"),
        "misalignment_policy_violation" => Some("misalignment_policy_violation"),
        "cyber_policy" => Some("cyber_policy"),
        "bio_policy" => Some("bio_policy"),
        "inference_hook_denied" => Some("inference_hook_denied"),
        _ => None,
    } {
        let mut error = ProviderError::bad_request(policy, message);
        if policy == "inference_hook_denied" {
            error.status = axum::http::StatusCode::FORBIDDEN;
        }
        error
    } else if code == "policy_capacity_unavailable" {
        ProviderError::unavailable("policy_capacity_unavailable", message)
    } else if code_lc == "backend_http_429"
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
