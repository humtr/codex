use serde_json::{json, Value};
use std::fs::{self, DirBuilder};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_termux-shell-mcp"))
}

fn ordered_replies(mut child: std::process::Child, requests: &[Value]) -> Vec<Value> {
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut replies = Vec::new();
    for request in requests {
        writeln!(stdin, "{request}").unwrap();
        if let Some(id) = request.get("id") {
            let mut line = String::new();
            assert_ne!(stdout.read_line(&mut line).unwrap(), 0);
            let response: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(&response["id"], id);
            replies.push(response);
        }
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    replies
}

fn temp_dir(prefix: &str) -> PathBuf {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{ns}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    dir
}

#[test]
fn compiled_binary_describe_tools_stdio_replay_and_cwd_validation() {
    let root = temp_dir("termux-shell-e2e");
    let rcpt = root.join("receipts");
    DirBuilder::new().mode(0o700).create(&rcpt).unwrap();

    let desc = Command::new(bin())
        .arg("--describe-tools")
        .output()
        .unwrap();
    assert!(desc.status.success());
    let desc_json: Value = serde_json::from_slice(&desc.stdout).unwrap();
    assert_eq!(desc_json["tools"].as_array().unwrap().len(), 1);
    assert_eq!(desc_json["tools"][0]["name"], "termux_shell");
    let timeout = &desc_json["tools"][0]["inputSchema"]["properties"]["timeout_ms"];
    assert_eq!(timeout["minimum"], 1_000);
    assert_eq!(timeout["default"], 180_000);
    assert_eq!(timeout["maximum"], 3_600_000);
    assert_eq!(desc_json["tools"][0]["annotations"]["readOnlyHint"], true);
    assert_eq!(
        desc_json["tools"][0]["annotations"]["destructiveHint"],
        false
    );
    assert_eq!(desc_json["tools"][0]["annotations"]["openWorldHint"], false);
    assert_eq!(
        desc_json["tools"][0]["annotations"]["idempotentHint"],
        false
    );

    let child = Command::new(bin())
        .env("TERMUX_SHELL_RECEIPT_DIR", &rcpt)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let marker = root.join("once");
    let cmd = format!("printf 'E2E_OK'; printf 1 >> '{}'", marker.display());
    let reqs = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"termux_shell","arguments":{"intent":"fresh","call_id":"e2e-1","command":cmd,"cwd":root}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"termux_shell","arguments":{"intent":"fresh","call_id":"e2e-1","command":cmd,"cwd":root}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"termux_shell","arguments":{"intent":"fresh","call_id":"e2e-badcwd","command":"echo hi","cwd":"/nonexistent-dir-test"}}}),
    ];
    let lines = ordered_replies(child, &reqs);
    assert_eq!(lines.len(), 4);

    let r1: Value =
        serde_json::from_str(lines[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(r1["stdout"], "E2E_OK");
    assert_eq!(r1["replay_safe"], true);

    let r2: Value =
        serde_json::from_str(lines[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(r2["replayed_from_receipt"], true);
    assert_eq!(r2["replay_safe"], true);
    assert_eq!(fs::read(&marker).unwrap(), b"1");

    let r3: Value =
        serde_json::from_str(lines[3]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(r3["error"], "termux_cwd_not_found");
    assert_eq!(r3["executed"], false);
    assert_eq!(lines[3]["result"]["isError"], true);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pending_shell_call_does_not_block_independent_call_or_reexecute_duplicate() {
    let root = temp_dir("termux-shell-overlap");
    let receipt = root.join("receipts");
    let mut child = Command::new(bin())
        .env("TERMUX_SHELL_RECEIPT_DIR", &receipt)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let make = |id, call_id, command| {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":"termux_shell","arguments":{"intent":"fresh","call_id":call_id,"command":command,"cwd":root,"timeout_ms":5000}}})
    };
    let slow = "printf x >> count; while [ ! -e release ]; do sleep 0.02; done";
    writeln!(input, "{}", make(1, "slow", slow)).unwrap();
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !root.join("count").exists() {
        assert!(std::time::Instant::now() < limit);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    writeln!(input, "{}", make(2, "slow", slow)).unwrap();
    writeln!(input, "{}", make(3, "fast", "printf fast")).unwrap();
    let mut matched = Vec::new();
    for _ in 0..2 {
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        let payload: Value =
            serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        match reply["id"].as_u64() {
            Some(2) => assert_eq!(payload["state"], "delivery_unknown"),
            Some(3) => assert_eq!(payload["stdout"], "fast"),
            _ => panic!("original returned before release: {reply}"),
        }
        matched.push(reply["id"].as_u64().unwrap());
    }
    matched.sort_unstable();
    assert_eq!(matched, [2, 3]);
    fs::write(root.join("release"), "").unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["id"], 1);
    writeln!(input, "{}", make(4, "slow", slow)).unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let replay: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(replay["id"], 4);
    let original: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let recovered: Value =
        serde_json::from_str(replay["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(original["exit_code"], 0);
    assert_eq!(recovered["exit_code"], original["exit_code"]);
    assert_eq!(recovered["stdout"], original["stdout"]);
    assert_eq!(recovered["replayed_from_receipt"], true);
    writeln!(input, "{}", make(5, "slow", "printf y >> count")).unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let conflict: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(conflict["id"], 5);
    assert_eq!(conflict["result"]["isError"], true);
    let conflict: Value =
        serde_json::from_str(conflict["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(conflict["error"], "termux_call_id_payload_conflict");
    drop(input);
    assert!(child.wait().unwrap().success());
    assert_eq!(fs::read(root.join("count")).unwrap(), b"x");
    fs::remove_dir_all(root).unwrap();
}
