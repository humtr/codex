//! Bounded observation via Codex 0.177.1 RPCs of the exact original turn.
use codex_daemon_client::{DaemonClient, Result as DaemonResult};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const PAGES: usize = 3;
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
            )
        })
        .map_err(|e| e.to_string())?
}

fn wait_by(
    mut peek: impl FnMut() -> Result<Value, String>,
    deadline: Instant,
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
        let item = match peek() {
            Ok(item) => item,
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
    let metadata = bounded_rpc(
        "thread/read",
        json!({"threadId":thread,"includeTurns":false}),
    )?;
    let meta = &metadata["thread"];
    if meta["id"].as_str() != Some(thread) {
        return Err("metadata did not identify the requested thread".into());
    }
    let approval = meta["status"]["activeFlags"]
        .as_array()
        .is_some_and(|flags| flags.iter().any(|f| f == "waitingOnApproval"));
    let user_input = meta["status"]["activeFlags"]
        .as_array()
        .is_some_and(|flags| flags.iter().any(|f| f == "waitingOnUserInput"));

    let mut cursor = None;
    let mut found = None;
    for _ in 0..PAGES {
        let page = bounded_rpc(
            "thread/turns/list",
            json!({"threadId":thread,"itemsView":"notLoaded","sortDirection":"desc",
                "limit":PAGE_LIMIT,"cursor":cursor}),
        )?;
        if let Some(original) = page["data"]
            .as_array()
            .and_then(|turns| turns.iter().find(|t| t["id"].as_str() == Some(turn)))
        {
            let status = original["status"]
                .as_str()
                .filter(|s| matches!(*s, "inProgress" | "completed" | "failed" | "interrupted"))
                .ok_or("original turn has unrecognized status")?;
            found = Some(status.to_owned());
            break;
        }
        let Some(next) = page["nextCursor"].as_str().filter(|next| !next.is_empty()) else {
            break;
        };
        if cursor.as_deref() == Some(next) {
            return Err("turn page repeated its cursor".into());
        }
        cursor = Some(next.to_owned());
    }
    let status = found.ok_or("original turn not identified in bounded turn pages")?;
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
        )
        .unwrap();
        assert_eq!(result["observer_samples"], 1);
        assert_eq!(result["state"], "in_progress");
        assert_eq!(result["wait_expired"], true);
        println!("mock shared wait cutoff {}ms", t.elapsed().as_millis());
    }

    #[test]
    fn bounded_wait_returns_approval_without_sleep_or_final_item_read() {
        let t = Instant::now();
        let result = wait_by(
            || Ok(json!({"state":"in_progress","thread_waiting_on_approval":true})),
            t + Duration::from_secs(2),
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
