use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

fn agentswarm_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_agentswarm"))
}

async fn write_mcp_request(
    stdin: &mut ChildStdin,
    id: u64,
    method: &str,
    params: serde_json::Value,
) {
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
    .to_string();
    stdin
        .write_all(format!("Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes())
        .await
        .unwrap();
    stdin.flush().await.unwrap();
}

async fn read_mcp_response(stdout: &mut BufReader<ChildStdout>) -> serde_json::Value {
    let mut line = String::new();
    loop {
        line.clear();
        stdout.read_line(&mut line).await.unwrap();
        if !line.trim().is_empty() {
            break;
        }
    }
    let content_length = line
        .trim()
        .strip_prefix("Content-Length:")
        .unwrap()
        .trim()
        .parse::<usize>()
        .unwrap();

    loop {
        line.clear();
        stdout.read_line(&mut line).await.unwrap();
        if line.trim().is_empty() {
            break;
        }
    }

    let mut body = vec![0; content_length];
    stdout.read_exact(&mut body).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

async fn wait_for_clean_exit(mut child: Child) {
    match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
        Ok(Ok(status)) => assert!(status.success(), "mcp server exited with {status}"),
        Ok(Err(error)) => panic!("failed waiting for mcp server: {error}"),
        Err(_) => {
            child.kill().await.unwrap();
            panic!("mcp server did not exit after stdin closed");
        }
    }
}

fn codex_state_json(workspace: &std::path::Path) -> serde_json::Value {
    json!({
        "version": 1,
        "name": "team",
        "workspace": workspace,
        "socket": null,
        "team": {
            "threadId": "thread_team",
            "title": "team",
            "lastTurnId": null,
            "metadata": {}
        },
        "agents": {
            "worker": {
                "threadId": "thread_worker",
                "title": "worker",
                "lastTurnId": null,
                "metadata": {}
            }
        }
    })
}

#[tokio::test]
async fn agentswarm_mcp_serve_handles_stdio_initialize_tools_and_list() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(agentswarm_bin())
        .args([
            "mcp",
            "serve",
            "--state-dir",
            dir.path().join("registry").to_str().unwrap(),
            "--state",
            dir.path().join("codex-app-server.json").to_str().unwrap(),
            "--opencode-url",
            "http://127.0.0.1:1",
            "--opencode-state",
            dir.path().join("opencode.json").to_str().unwrap(),
            "--opencode-workspace",
            dir.path().to_str().unwrap(),
            "--opencode-no-start-server",
            "--event-log",
            dir.path().join("events.jsonl").to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    write_mcp_request(
        &mut stdin,
        1,
        "initialize",
        json!({ "protocolVersion": "2025-06-18" }),
    )
    .await;
    let initialize = read_mcp_response(&mut stdout).await;
    assert_eq!(initialize["id"], 1);
    assert_eq!(initialize["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(initialize["result"]["serverInfo"]["name"], "agentswarm-mcp");

    write_mcp_request(&mut stdin, 2, "tools/list", json!({})).await;
    let tools = read_mcp_response(&mut stdout).await;
    let tool_names = tools["result"]["tools"].as_array().unwrap();
    assert!(
        tool_names
            .iter()
            .any(|tool| tool["name"] == "agentswarm.list")
    );
    assert!(
        tool_names
            .iter()
            .any(|tool| tool["name"] == "agentswarm.delegate")
    );

    write_mcp_request(
        &mut stdin,
        3,
        "tools/call",
        json!({
            "name": "agentswarm.list",
            "arguments": {}
        }),
    )
    .await;
    let list = read_mcp_response(&mut stdout).await;
    assert_eq!(list["id"], 3);
    assert_eq!(
        list["result"]["structuredContent"]["source"],
        "registry.sled"
    );
    assert_eq!(list["result"]["structuredContent"]["agents"], json!([]));
    assert!(
        list["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("No registry agents")
    );

    drop(stdin);
    drop(stdout);
    wait_for_clean_exit(child).await;
}

#[tokio::test]
async fn agentswarm_mcp_serve_classifies_missing_codex_binary_errors() {
    let dir = tempfile::tempdir().unwrap();
    let codex_state = dir.path().join("codex-app-server.json");
    tokio::fs::write(
        &codex_state,
        serde_json::to_vec(&codex_state_json(dir.path())).unwrap(),
    )
    .await
    .unwrap();

    let mut child = Command::new(agentswarm_bin())
        .args([
            "mcp",
            "serve",
            "--state-dir",
            dir.path().join("registry").to_str().unwrap(),
            "--state",
            codex_state.to_str().unwrap(),
            "--bin",
            "__agentswarm_missing_codex_binary__",
            "--opencode-url",
            "http://127.0.0.1:1",
            "--opencode-state",
            dir.path().join("opencode.json").to_str().unwrap(),
            "--opencode-workspace",
            dir.path().to_str().unwrap(),
            "--opencode-no-start-server",
            "--event-log",
            dir.path().join("events.jsonl").to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    write_mcp_request(
        &mut stdin,
        1,
        "tools/call",
        json!({
            "name": "agents.send",
            "arguments": {
                "target": "worker",
                "message": "hello",
                "waitMs": 1
            }
        }),
    )
    .await;
    let response = read_mcp_response(&mut stdout).await;
    assert_eq!(response["id"], 1);
    assert_eq!(response["error"]["code"], -32000);
    assert_eq!(
        response["error"]["data"]["category"],
        "missing_codex_binary"
    );
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("install the Codex CLI")
    );
    assert!(
        !response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("os error 2")
    );

    drop(stdin);
    drop(stdout);
    wait_for_clean_exit(child).await;
}
