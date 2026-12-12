//! Bounded observation of the exact original turn via app-server RPCs.
use codex_daemon_client::{DaemonClient, Result as DaemonResult};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const PAGES: usize = 3;
const UNCONFIRMED_INTERRUPT: &str =
    "original turn interruption unconfirmed: missing or inconsistent completion time";
// Share the existing per-sample envelope: metadata + turn pages + item pages.
const ACK_RPC_BUDGET: usize = 1 + 2 * PAGES;
const PAGE_LIMIT: u32 = 16;

#[derive(Clone, Copy)]
enum View {
    Status,
    TerminalMessages,
    AllMessages,
}

pub(crate) fn snapshot(
    client: &mut DaemonClient,
    thread: &str,
    turn: &str,
    status_only: bool,
) -> Result<Value, String> {
    snapshot_by(
        |method, params| client.call(method, params),
        thread,
        turn,
        if status_only {
            View::Status
        } else {
            View::AllMessages
        },
    )
}

pub(crate) fn wait(
    client: &mut DaemonClient,
    thread: &str,
    turn: &str,
    deadline: Instant,
    status_only: bool,
    peer_gone: &dyn Fn() -> bool,
) -> Result<Value, String> {
    let view = if status_only {
        View::Status
    } else {
        View::TerminalMessages
    };
    client
        .with_observation_deadline(deadline, |client| {
            wait_by(
                || {
                    snapshot_by(
                        |method, params| client.call(method, params),
                        thread,
                        turn,
                        view,
                    )
                },
                deadline,
                peer_gone,
            )
        })
        .map_err(|e| e.to_string())?
}

fn wait_by(
    mut peek: impl FnMut() -> Result<Value, String>,
    deadline: Instant,
    peer_gone: &dyn Fn() -> bool,
) -> Result<Value, String> {
    let mut delay = Duration::from_millis(100);
    let mut last = None;
    let mut samples = 0;
    let mut bytes = 0;
    let reply = |mut value: Value, expired: bool, samples: u64, bytes: u64| {
        value["wait_expired"] = json!(expired);
        value["observer_samples"] = json!(samples);
        value["projected_rpc_response_bytes"] = json!(bytes);
        value
    };
    loop {
        if Instant::now() >= deadline {
            return last
                .map(|item| reply(item, true, samples, bytes))
                .ok_or_else(|| {
                    "observation budget expired before a verified original turn was read".into()
                });
        }
        // Only this read-only observer goes away. Never interrupt the turn,
        // change its receipt, or affect another client observing the same IDs.
        if peer_gone() {
            return Err("original turn observer disconnected".into());
        }
        let item = match peek() {
            Ok(item) => item,
            // A newer ambiguous observation must not be replaced by stale progress.
            Err(e) if e == UNCONFIRMED_INTERRUPT => return Err(e),
            Err(e) if Instant::now() >= deadline => {
                return last.map(|item| reply(item, true, samples, bytes)).ok_or(e);
            }
            Err(e) => return Err(e),
        };
        samples += 1;
        bytes += item["projected_rpc_response_bytes"].as_u64().unwrap_or(0);
        if item["state"] == "settled"
            || item["thread_waiting_on_approval"] == true
            || item["thread_waiting_on_user_input"] == true
        {
            return Ok(reply(item, false, samples, bytes));
        }
        last = Some(item);
        std::thread::sleep(delay.min(deadline.saturating_duration_since(Instant::now())));
        delay = (delay * 2).min(Duration::from_secs(1));
    }
}

#[derive(Debug)]
pub(super) enum PollError {
    Daemon(codex_daemon_client::DaemonError),
    Limit(String),
    Invalid(&'static str),
    Deadline,
}

impl From<&'static str> for PollError {
    fn from(reason: &'static str) -> Self {
        Self::Invalid(reason)
    }
}

// Unlike public wait, the ACK summarizes every assistant message in chronological
// order. Never project a partial page scan as a complete assistant_text.
pub(super) fn acknowledged_by(
    mut rpc: impl FnMut(&str, Value) -> DaemonResult<Value>,
    thread: &str,
    turn: &str,
    deadline: Instant,
) -> Result<(String, String), PollError> {
    let mut bytes = 0;
    let mut remaining = ACK_RPC_BUDGET;
    let mut page = |method: &str, params: Value| {
        if remaining == 0 {
            return Err(PollError::Limit(
                "turn polling RPC budget exhausted before all original items were read".to_owned(),
            ));
        }
        remaining -= 1;
        if Instant::now() >= deadline {
            return Err(PollError::Deadline);
        }
        let raw = rpc(method, params).map_err(PollError::Daemon)?;
        bytes += raw.to_string().len();
        if bytes > super::MAX_READ_RESPONSE_BYTES {
            return Err(PollError::Limit(format!(
                "response ({bytes} bytes) exceeds {} byte limit; turn polling",
                super::MAX_READ_RESPONSE_BYTES
            )));
        }
        if Instant::now() >= deadline {
            return Err(PollError::Deadline);
        }
        Ok(raw)
    };
    let (_, status) = original_by(&mut page, thread, turn)?;
    let mut items = Vec::new();
    let mut ids = std::collections::HashSet::new();
    let mut cursors = Vec::new();
    loop {
        let mut raw = page(
            "thread/items/list",
            json!({
                "threadId":thread,"turnId":turn,"sortDirection":"asc",
                "limit":super::MAX_ITEMS_LIMIT,"cursor":cursors.last()
            }),
        )?;
        let entries = raw
            .get_mut("data")
            .and_then(Value::as_array_mut)
            .ok_or("invalid original item page")?;
        if entries.len() > super::MAX_ITEMS_LIMIT as usize {
            return Err("original item page exceeded requested count".into());
        }
        for entry in entries {
            if entry["turnId"].as_str() != Some(turn) {
                return Err("item did not identify the original turn".into());
            }
            let item = &mut entry["item"];
            let id = item["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("missing original item ID")?;
            if !ids.insert(id.to_owned()) {
                return Err("duplicate original item ID".into());
            }
            if item["type"].as_str().is_none() {
                return Err("missing original item type".into());
            }
            items.push(item.take());
        }
        match &raw["nextCursor"] {
            Value::Null => return Ok((status, super::extract_turn_assistant_text(&items))),
            Value::String(next) if !next.is_empty() && !cursors.contains(next) => {
                cursors.push(next.clone())
            }
            _ => return Err("invalid or repeated original item cursor".into()),
        }
    }
}

// Both modes require the metadata identity and the exact requested turn.
// The caller owns the page budget and the projection, not the selection.
fn original_by<E: From<&'static str>>(
    page: &mut impl FnMut(&str, Value) -> Result<Value, E>,
    thread: &str,
    turn: &str,
) -> Result<(Value, String), E> {
    let metadata = page(
        "thread/read",
        json!({"threadId":thread,"includeTurns":false}),
    )?;
    if metadata["thread"]["id"].as_str() != Some(thread) {
        return Err("metadata did not identify the requested thread".into());
    }
    let mut cursor = None::<String>;
    for _ in 0..PAGES {
        let result = page(
            "thread/turns/list",
            json!({"threadId":thread,"itemsView":"notLoaded","sortDirection":"desc","limit":PAGE_LIMIT,"cursor":cursor}),
        )?;
        let mut matches = result["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["id"].as_str() == Some(turn));
        if let Some(original) = matches.next() {
            if matches.next().is_some() {
                return Err("duplicate original turn ID".into());
            }
            let status = original["status"]
                .as_str()
                .filter(|s| matches!(*s, "inProgress" | "completed" | "failed" | "interrupted"))
                .ok_or("original turn has unrecognized status")?;
            // The daemon may normalize a live InProgress snapshot to Interrupted
            // before it has observed the thread as active. A real interruption
            // can also lack timestamps; in that case neither status is proven.
            if status == "interrupted" {
                let end = original["completedAt"].as_i64().filter(|&n| n > 0);
                let start = &original["startedAt"];
                if !end.is_some_and(|end| {
                    start.is_null() || start.as_i64().is_some_and(|n| n > 0 && n <= end)
                }) {
                    return Err(UNCONFIRMED_INTERRUPT.into());
                }
            }
            return Ok((metadata, status.to_owned()));
        }
        let Some(next) = result["nextCursor"].as_str().filter(|v| !v.is_empty()) else {
            break;
        };
        if cursor.as_deref() == Some(next) {
            return Err("turn page repeated its cursor".into());
        }
        cursor = Some(next.to_owned());
    }
    Err("original turn not identified in bounded turn pages".into())
}

fn snapshot_by(
    mut rpc: impl FnMut(&str, Value) -> DaemonResult<Value>,
    thread: &str,
    turn: &str,
    view: View,
) -> Result<Value, String> {
    let mut projected_bytes = 0;
    let mut bounded_rpc = |method: &str, params: Value| -> Result<Value, String> {
        let response = rpc(method, params).map_err(|e| e.to_string())?;
        let bytes = response.to_string().len();
        if bytes > super::MAX_READ_RESPONSE_BYTES {
            return Err(format!("{method} page exceeded response limit"));
        }
        projected_bytes += bytes;
        Ok(response)
    };
    let (metadata, status) = original_by(&mut bounded_rpc, thread, turn)?;
    let meta = &metadata["thread"];
    let approval = meta["status"]["activeFlags"]
        .as_array()
        .is_some_and(|flags| flags.iter().any(|f| f == "waitingOnApproval"));
    let user_input = meta["status"]["activeFlags"]
        .as_array()
        .is_some_and(|flags| flags.iter().any(|f| f == "waitingOnUserInput"));

    let settled = status != "inProgress";
    let mut outcome = json!({"state":if settled {"settled"} else {"in_progress"},"executed":false,
        "thread_id":thread,"turn_id":turn,"turn_status":status,
        "thread_waiting_on_approval":approval,"thread_waiting_on_user_input":user_input});
    if matches!(view, View::Status) {
        outcome["projected_rpc_response_bytes"] = json!(projected_bytes);
        return Ok(outcome);
    }

    let mut final_answer = None;
    let mut latest_message = None;
    let mut cursor = None;
    let mut exhausted = false;
    for _ in 0..if settled || matches!(view, View::AllMessages) {
        PAGES
    } else {
        0
    } {
        let page = bounded_rpc(
            "thread/items/list",
            json!({"threadId":thread,"turnId":turn,"sortDirection":"desc",
                "limit":PAGE_LIMIT,"cursor":cursor}),
        )?;
        let entries = page["data"]
            .as_array()
            .ok_or("invalid original item page")?;
        for entry in entries {
            if entry["turnId"].as_str() != Some(turn) {
                return Err("item did not identify the original turn".into());
            }
            let item = &entry["item"];
            if item["type"] != "agentMessage" {
                continue;
            }
            if let Some(text) = item["text"].as_str() {
                latest_message.get_or_insert_with(|| text.to_owned());
                if item["phase"] == "final_answer" && !text.is_empty() {
                    final_answer = Some(text.to_owned());
                    break;
                }
            }
        }
        if final_answer.is_some() {
            break;
        }
        let Some(next) = page["nextCursor"].as_str().filter(|next| !next.is_empty()) else {
            exhausted = true;
            break;
        };
        if cursor.as_deref() == Some(next) {
            return Err("original item page repeated its cursor".into());
        }
        cursor = Some(next.to_owned());
    }
    let (final_text, final_truncated) = super::truncate_chars(
        final_answer.as_deref().unwrap_or(""),
        super::MAX_ASSISTANT_TEXT_CHARS,
    );
    let (progress, progress_truncated) = super::truncate_chars(
        latest_message.as_deref().unwrap_or(""),
        super::MAX_ASSISTANT_TEXT_CHARS,
    );
    outcome["final_answer"] = json!(if settled && final_answer.is_some() {
        Some(final_text)
    } else {
        None
    });
    outcome["final_answer_truncated"] = json!(final_truncated);
    outcome["latest_message"] = json!(progress);
    outcome["latest_message_truncated"] = json!(progress_truncated);
    outcome["item_scan_exhausted"] = json!(exhausted);
    outcome["projected_rpc_response_bytes"] = json!(projected_bytes);
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: usize, text: &str) -> Value {
        json!({"turnId":"requested","item":{"id":id.to_string(),"type":"agentMessage","text":text}})
    }

    fn ack_pages(pages: Vec<Value>) -> Result<(String, String), PollError> {
        let mut pages = pages.into_iter();
        acknowledged_by(
            |_, _| Ok(pages.next().expect("unexpected RPC")),
            "thread",
            "requested",
            Instant::now() + Duration::from_secs(10),
        )
    }

    #[test]
    fn interruption_needs_consistent_original_completion_evidence() {
        let probe = |end: Value| {
            ack_pages(vec![
                json!({"thread":{"id":"thread"}}),
                json!({"data":[{"id":"requested","status":"interrupted","startedAt":100,"completedAt":end}]}),
                json!({"data":[]}),
            ])
        };
        for invalid in [
            json!(null),
            json!(true),
            json!("100"),
            json!(100.5),
            json!(-1),
            json!(99),
        ] {
            assert!(matches!(
                probe(invalid),
                Err(PollError::Invalid(UNCONFIRMED_INTERRUPT))
            ));
        }
        assert_eq!(probe(json!(100)).unwrap().0, "interrupted");
        assert!(matches!(
            ack_pages(vec![
                json!({"thread":{"id":"thread"}}),
                json!({"data":[{"id":"requested","status":"interrupted"}]})
            ]),
            Err(PollError::Invalid(UNCONFIRMED_INTERRUPT))
        ));
    }

    #[test]
    fn late_ambiguous_stop_does_not_restore_stale_progress() {
        let deadline = Instant::now() + Duration::from_millis(350);
        let mut first = true;
        let result = wait_by(
            || {
                if first {
                    first = false;
                    return Ok(json!({"state":"in_progress","turn_status":"inProgress"}));
                }
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                Err(UNCONFIRMED_INTERRUPT.to_owned())
            },
            deadline,
            &|| false,
        );
        assert_eq!(result.unwrap_err(), UNCONFIRMED_INTERRUPT);
    }

    #[test]
    fn acknowledged_turn_ignores_large_history_and_keeps_chronological_text() {
        let mut calls = 0;
        let original=acknowledged_by(|method,p| {
            calls+=1;
            assert_eq!(p["threadId"],"thread");
            Ok(match (method,calls) {
                ("thread/read",1)=>{
                    if p["includeTurns"]==true{
                        json!({"thread":{"id":"thread","turns":[{"id":"old","items":[{"text":"기록".repeat(100_000)}]}]}})
                    }else{json!({"thread":{"id":"thread"}})}
                }
                ("thread/turns/list",2)=>{
                    assert_eq!(p["itemsView"],"notLoaded");
                    json!({"data":[{"id":"newer","status":"completed"}],"nextCursor":"more"})
                }
                ("thread/turns/list",3)=>{
                    assert_eq!(p["cursor"],"more");
                    json!({"data":[{"id":"requested","status":"completed"}]})
                }
                ("thread/items/list",4)=>{
                    assert_eq!(p,json!({"threadId":"thread","turnId":"requested","sortDirection":"asc","limit":100,"cursor":null}));
                    let mut data:Vec<_>=(0..100).map(|n|entry(n,"")).collect();
                    data[0]["item"]["content"]=json!([{"text":"ignored"}]);
                    data[48]=entry(48,"commentary");
                    data[48]["item"]["phase"]=json!("commentary");
                    data[99]=entry(99," ");
                    json!({"data":data,"nextCursor":"items"})
                }
                ("thread/items/list",5)=>{
                    assert_eq!(p["turnId"],"requested");
                    assert_eq!(p["cursor"],"items");
                    json!({"data":[entry(100,"final")]})
                }
                _=>panic!("unexpected {method}"),
            })
        },"thread","requested",Instant::now()+Duration::from_secs(10)).unwrap();
        assert_eq!(
            original,
            ("completed".to_owned(), "commentary\n \nfinal".to_owned())
        );
        assert_eq!(calls, 5);
    }

    #[test]
    fn acknowledged_items_share_one_sample_budget() {
        for (lookup, count, complete) in [
            (1, 49, true),
            (1, 301, true),
            (1, 500, true),
            (1, 501, false),
            (3, 300, true),
            (3, 301, false),
        ] {
            let mut pages = vec![json!({"thread":{"id":"thread"}})];
            for n in 1..lookup {
                pages.push(json!({"data":[{"id":"newer","status":"completed"}],"nextCursor":n.to_string()}));
            }
            pages.push(json!({"data":[{"id":"requested","status":"completed"}]}));
            for offset in (0..count).step_by(100) {
                let end = count.min(offset + 100);
                let data: Vec<_> = (offset..end).map(|id| entry(id, "a")).collect();
                pages.push(json!({"data":data,"nextCursor":(end<count).then(||end.to_string())}));
            }
            let sample = ack_pages(pages);
            if complete {
                assert_eq!(
                    sample.unwrap(),
                    (
                        "completed".to_owned(),
                        vec!["a"; count].join(
                            "
"
                        )
                    )
                );
            } else {
                assert!(
                    matches!(sample,Err(PollError::Limit(detail)) if detail.contains("RPC budget exhausted"))
                );
            }
        }
    }

    #[test]
    fn acknowledged_turn_never_settles_on_unverified_or_partial_pages() {
        let meta = json!({"thread":{"id":"thread"}});
        let turns = json!({"data":[{"id":"requested","status":"completed"}]});
        let run = |rest: Vec<Value>| {
            let mut pages = vec![meta.clone(), turns.clone()];
            pages.extend(rest);
            ack_pages(pages)
        };
        assert!(ack_pages(vec![json!({"thread":{"id":"foreign"}})]).is_err());
        for bad in [
            json!({"data":[{"status":"completed"}]}),
            json!({"data":[{"id":"foreign","status":"completed"}]}),
            json!({"data":[{"id":"requested","status":"failed"},{"id":"requested","status":"completed"}]}),
            json!({"data":[{"id":"requested","status":"unexpected"}]}),
        ] {
            assert!(ack_pages(vec![meta.clone(), bad]).is_err());
        }
        let repeat = json!({"data":[],"nextCursor":"same"});
        assert!(ack_pages(vec![meta.clone(), repeat.clone(), repeat.clone()]).is_err());
        assert!(run(vec![repeat.clone(), repeat]).is_err());
        for bad in [
            json!({"item":{"id":"x","type":"agentMessage"}}),
            json!({"turnId":"foreign","item":{"id":"x","type":"agentMessage"}}),
            json!({"turnId":"requested","item":{"type":"agentMessage"}}),
        ] {
            assert!(run(vec![json!({"data":[entry(0,"partial"),bad]})]).is_err());
        }
        let first = json!({"data":[entry(0,"first")],"nextCursor":"next"});
        assert!(run(vec![first, json!({"data":[entry(0,"second")]})]).is_err());
        let pages = (0..ACK_RPC_BUDGET - 2)
            .map(|i| json!({"data":[entry(i,"prefix")],"nextCursor":i.to_string()}))
            .collect();
        assert!(matches!(run(pages), Err(PollError::Limit(_))));
        let large = "a".repeat(super::super::MAX_READ_RESPONSE_BYTES / 2);
        assert!(matches!(
            run(vec![
                json!({"data":[entry(0,&large)],"nextCursor":"n"}),
                json!({"data":[entry(1,&large)]})
            ]),
            Err(PollError::Limit(_))
        ));
        assert!(matches!(
            run(vec![json!({"data":[entry(0,&large.repeat(2))]})]),
            Err(PollError::Limit(_))
        ));
        let turns = json!({"data":[{"id":"requested","status":"interrupted","completedAt":123}]});
        let (status, text) = ack_pages(vec![
            meta,
            turns,
            json!({"data":[entry(1,&"가".repeat(32769))]}),
        ])
        .unwrap();
        assert_eq!(status, "interrupted");
        assert_eq!(
            super::super::truncate_chars(&text, 32768),
            ("가".repeat(32768), true)
        );
        assert!(matches!(
            acknowledged_by(
                |_, _| panic!("past deadline"),
                "thread",
                "requested",
                Instant::now()
            ),
            Err(PollError::Deadline)
        ));
    }

    #[test]
    fn native_wait_does_not_mix_other_turns_or_commentary_with_the_final_answer() {
        let mut calls = Vec::new();
        let old = json!({"thread":{"id":"thread-1","turns":[
            {"id":"past","items":[{"text":"Z".repeat(50000)}]},
            {"id":"original","items":[{"type":"agentMessage","phase":"final_answer","text":"answer"}]}
        ]}});
        let old_len = old.to_string().len();
        let result = snapshot_by(|method, params| {
            calls.push(method.to_owned());
            Ok(match method {
                "thread/read" => {
                    assert_eq!(params["includeTurns"], false);
                    json!({"thread":{"id":"thread-1","status":{"type":"active","activeFlags":["waitingOnApproval"]}}})
                }
                "thread/turns/list" => json!({"data":[{"id":"later","status":"inProgress"},{"id":"original","status":"completed"}]}),
                "thread/items/list" => {
                    assert_eq!(params["turnId"], "original");
                    json!({"data":[
                        {"turnId":"original","item":{"type":"agentMessage","phase":"commentary","text":"not final"}},
                        {"turnId":"original","item":{"type":"agentMessage","phase":"final_answer","text":"answer"}}
                    ]})
                }
                _ => panic!("unexpected side effect: {method}"),
            })
        },"thread-1","original",View::AllMessages).unwrap();
        assert_eq!(result["final_answer"], "answer");
        assert_eq!(result["latest_message"], "not final");
        assert_eq!(result["thread_waiting_on_approval"], true);
        assert_eq!(result["executed"], false);
        assert_eq!(
            calls,
            ["thread/read", "thread/turns/list", "thread/items/list"]
        );
        println!(
            "mock_read_bytes full-history={old_len}; projected={}; effects=0",
            result["projected_rpc_response_bytes"]
        );
        assert!(result["projected_rpc_response_bytes"].as_u64().unwrap() < old_len as u64);
    }

    #[test]
    fn status_view_checks_exact_turn_without_reading_terminal_messages() {
        let mut calls = Vec::new();
        let result = snapshot_by(
            |method, params| {
                calls.push(method.to_owned());
                assert_eq!(params["threadId"], "requested");
                Ok(match method {
                    "thread/read" => {
                        assert_eq!(params["includeTurns"], false);
                        json!({"thread":{"id":"requested"}})
                    }
                    "thread/turns/list" => {
                        assert_eq!(params["itemsView"], "notLoaded");
                        json!({"data":[{"id":"other","status":"inProgress"},
                                      {"id":"original","status":"completed"}]})
                    }
                    _ => panic!("status-only must not read messages or start turns"),
                })
            },
            "requested",
            "original",
            View::Status,
        )
        .unwrap();
        assert_eq!(calls, ["thread/read", "thread/turns/list"]);
        assert_eq!(result["turn_id"], "original");
        assert_eq!(result["turn_status"], "completed");
        assert_eq!(result["executed"], false);
        assert!(result.get("final_answer").is_none());
        assert!(result.get("latest_message").is_none());
    }

    #[test]
    fn native_wait_rejects_a_foreign_item() {
        let result = snapshot_by(
            |method, _| {
                Ok(match method {
                    "thread/read" => json!({"thread":{"id":"thread-1"}}),
                    "thread/turns/list" => json!({"data":[{"id":"original","status":"completed"}]}),
                    "thread/items/list" => {
                        json!({"data":[{"turnId":"later","item":{"type":"agentMessage","text":"foreign"}}]})
                    }
                    _ => panic!("unexpected effect"),
                })
            },
            "thread-1",
            "original",
            View::AllMessages,
        );
        assert!(result.unwrap_err().contains("did not identify"));
    }

    #[test]
    fn bounded_wait_backs_off_until_terminal_and_does_not_poll_after_deadline() {
        let mut seen = 0;
        let t = Instant::now();
        let result = wait_by(
            || {
                seen += 1;
                Ok(json!({"state":if seen==1 {"in_progress"} else {"settled"},
                "projected_rpc_response_bytes":25}))
            },
            t + Duration::from_secs(2),
            &|| false,
        )
        .unwrap();
        assert!(t.elapsed() >= Duration::from_millis(100));
        assert_eq!(result["state"], "settled");
        assert_eq!(result["observer_samples"], 2);
        assert_eq!(result["projected_rpc_response_bytes"], 50);
        assert_eq!(result["wait_expired"], false);
        let t = Instant::now();
        let result = wait_by(
            || Ok(json!({"state":"in_progress"})),
            t + Duration::from_millis(32),
            &|| false,
        )
        .unwrap();
        assert_eq!(result["observer_samples"], 1);
        assert_eq!(result["state"], "in_progress");
        assert_eq!(result["wait_expired"], true);
        println!("mock shared wait cutoff {}ms", t.elapsed().as_millis());
    }

    #[test]
    fn disconnected_observer_does_not_start_another_sample() {
        let disconnected = std::cell::Cell::new(false);
        let result = wait_by(
            || {
                assert!(!disconnected.replace(true));
                Ok(json!({"state":"in_progress"}))
            },
            Instant::now() + Duration::from_secs(2),
            &|| disconnected.get(),
        );
        assert_eq!(result.unwrap_err(), "original turn observer disconnected");
    }

    #[test]
    fn bounded_wait_returns_approval_without_sleep_or_final_item_read() {
        let t = Instant::now();
        let result = wait_by(
            || Ok(json!({"state":"in_progress","thread_waiting_on_approval":true})),
            t + Duration::from_secs(2),
            &|| false,
        )
        .unwrap();
        assert_eq!(result["observer_samples"], 1);
        assert_eq!(result["wait_expired"], false);
        assert_eq!(result["thread_waiting_on_approval"], true);
        let mut calls = Vec::new();
        snapshot_by(
            |method, _| {
                calls.push(method.to_owned());
                Ok(match method {
                    "thread/read" => json!({"thread":{"id":"t"}}),
                    "thread/turns/list" => json!({"data":[{"id":"id","status":"inProgress"}]}),
                    _ => panic!("did not need final items yet"),
                })
            },
            "t",
            "id",
            View::TerminalMessages,
        )
        .unwrap();
        assert_eq!(calls, ["thread/read", "thread/turns/list"]);
    }
}
