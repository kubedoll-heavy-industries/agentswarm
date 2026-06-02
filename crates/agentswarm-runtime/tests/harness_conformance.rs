//! Conformance suite for the `HarnessAdapter` contract.
//!
//! These tests exercise the full lifecycle against the in-memory fake harness.
//! Any adapter implementation (real or fake) that passes this suite can be
//! considered conformant to the current contract.

use std::time::Duration;

use agentswarm_runtime::codex_app_server::{CodexAppServerAdapter, CodexAppServerClient};
use agentswarm_runtime::events::{FileChangeKind, HarnessEventKind};
use agentswarm_runtime::harness::{
    AgentHandle, AgentMessage, ArtifactEnvelopeKind, HarnessAdapter, HarnessStatus, SendOptions,
    SpawnSpec, TeamSpec, TerminationMode, artifact_envelopes,
};
use agentswarm_runtime::harness_fake::FakeHarnessAdapter;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, split};

/// Helper: create a team + spawn an agent, returning both handles.
async fn setup_agent(
    harness: &FakeHarnessAdapter,
) -> (agentswarm_runtime::harness::TeamHandle, AgentHandle) {
    let team = harness
        .create_team(TeamSpec {
            name: "conformance-team".into(),
            title: Some("Conformance Team".into()),
            permission: None,
            workspace_id: None,
        })
        .await
        .expect("create_team should succeed");

    let agent = harness
        .spawn_agent(SpawnSpec {
            team_id: team.id.clone(),
            name: "worker".into(),
            agent: None,
            model: None,
            prompt: None,
            permission: None,
        })
        .await
        .expect("spawn_agent should succeed");

    (team, agent)
}

#[tokio::test]
async fn conformance_full_lifecycle() {
    let harness = FakeHarnessAdapter::new();
    let (_team, agent) = setup_agent(&harness).await;

    // 1. Status is Idle immediately after spawn.
    let status = harness
        .status(&agent.id)
        .await
        .expect("status should succeed");
    assert_eq!(
        status,
        HarnessStatus::Idle,
        "agent should be Idle after spawn"
    );

    // 2. Send message transitions to Busy.
    harness
        .send_message(
            &agent.id,
            AgentMessage {
                text: "do work".into(),
                agent: None,
                model: None,
                no_reply: false,
            },
            SendOptions::default(),
        )
        .await
        .expect("send_message should succeed");

    let status = harness
        .status(&agent.id)
        .await
        .expect("status should succeed");
    assert_eq!(
        status,
        HarnessStatus::Busy,
        "agent should be Busy after send"
    );

    // 3. Terminate returns to Idle.
    let term_status = harness
        .terminate(&agent.id, TerminationMode::Cooperative)
        .await
        .expect("terminate should succeed");
    assert_eq!(
        term_status,
        HarnessStatus::Idle,
        "terminate should return Idle"
    );

    // 4. Wait returns immediately when Idle.
    let wait_result = harness
        .wait(std::slice::from_ref(&agent.id), Duration::from_secs(5))
        .await
        .expect("wait should succeed");
    assert!(!wait_result.timed_out, "wait should not time out when Idle");
    assert_eq!(wait_result.statuses.len(), 1);
    assert_eq!(wait_result.statuses[0].status, HarnessStatus::Idle);

    // 5. Artifacts are empty by default.
    let artifacts = harness
        .artifacts(&agent.id)
        .await
        .expect("artifacts should succeed");
    assert!(artifacts.is_empty(), "artifacts should be empty by default");
}

#[tokio::test]
async fn conformance_wait_timeout() {
    let harness = FakeHarnessAdapter::new();
    let (_team, agent) = setup_agent(&harness).await;

    // Send message without terminating -> stays Busy.
    harness
        .send_message(
            &agent.id,
            AgentMessage {
                text: "stay busy".into(),
                agent: None,
                model: None,
                no_reply: false,
            },
            SendOptions::default(),
        )
        .await
        .unwrap();

    let result = harness
        .wait(std::slice::from_ref(&agent.id), Duration::from_millis(150))
        .await
        .expect("wait should succeed");

    assert!(
        result.timed_out,
        "wait should time out when agent stays Busy"
    );
    assert_eq!(result.statuses.len(), 1);
    assert_eq!(result.statuses[0].status, HarnessStatus::Busy);
}

#[tokio::test]
async fn conformance_multiple_agents_wait() {
    let harness = FakeHarnessAdapter::new();
    let (team, a1) = setup_agent(&harness).await;

    let a2 = harness
        .spawn_agent(SpawnSpec {
            team_id: team.id,
            name: "worker-2".into(),
            agent: None,
            model: None,
            prompt: None,
            permission: None,
        })
        .await
        .unwrap();

    // Both start Idle.
    let result = harness
        .wait(&[a1.id.clone(), a2.id.clone()], Duration::from_secs(1))
        .await
        .unwrap();

    assert!(!result.timed_out);
    assert_eq!(result.statuses.len(), 2);
    assert!(
        result
            .statuses
            .iter()
            .all(|s| s.status == HarnessStatus::Idle)
    );
}

#[tokio::test]
async fn conformance_wait_requires_all_targets_final() {
    let harness = FakeHarnessAdapter::new();
    let (team, idle_agent) = setup_agent(&harness).await;

    let busy_agent = harness
        .spawn_agent(SpawnSpec {
            team_id: team.id,
            name: "busy-worker".into(),
            agent: None,
            model: None,
            prompt: None,
            permission: None,
        })
        .await
        .unwrap();

    harness
        .set_status(&busy_agent.id, HarnessStatus::Busy)
        .await;

    let result = harness
        .wait(
            &[idle_agent.id.clone(), busy_agent.id.clone()],
            Duration::from_millis(150),
        )
        .await
        .unwrap();

    assert!(
        result.timed_out,
        "wait should time out until every target is final"
    );
    assert_eq!(result.statuses.len(), 2);
    assert!(
        result
            .statuses
            .iter()
            .any(|status| status.status == HarnessStatus::Busy)
    );
}

#[tokio::test]
async fn conformance_artifact_collection() {
    let harness = FakeHarnessAdapter::new();
    let (_team, agent) = setup_agent(&harness).await;

    harness
        .inject_artifact(
            &agent.id,
            agentswarm_runtime::harness::ArtifactRef {
                kind: "transcript".into(),
                target_id: agent.id.clone(),
                payload: serde_json::json!({"turns": 3}),
            },
        )
        .await;

    harness
        .inject_artifact(
            &agent.id,
            agentswarm_runtime::harness::ArtifactRef {
                kind: "diff".into(),
                target_id: agent.id.clone(),
                payload: serde_json::json!({"files": ["src/lib.rs"]}),
            },
        )
        .await;

    let artifacts = harness.artifacts(&agent.id).await.unwrap();
    assert_eq!(artifacts.len(), 2);
    assert!(artifacts.iter().any(|a| a.kind == "transcript"));
    assert!(artifacts.iter().any(|a| a.kind == "diff"));
    assert!(
        artifacts
            .iter()
            .any(|a| a.envelope_kind() == ArtifactEnvelopeKind::Transcript)
    );
    assert!(
        artifacts
            .iter()
            .any(|a| a.envelope_kind() == ArtifactEnvelopeKind::Diff)
    );
    let envelopes = artifact_envelopes(&artifacts);
    assert_eq!(envelopes.len(), 2);
    assert_eq!(envelopes[0].kind, ArtifactEnvelopeKind::Transcript);
    assert_eq!(envelopes[1].kind, ArtifactEnvelopeKind::Diff);
}

#[tokio::test]
async fn conformance_send_with_interrupt() {
    let harness = FakeHarnessAdapter::new();
    let (_team, agent) = setup_agent(&harness).await;

    // First send -> Busy.
    harness
        .send_message(
            &agent.id,
            AgentMessage {
                text: "first".into(),
                agent: None,
                model: None,
                no_reply: false,
            },
            SendOptions::default(),
        )
        .await
        .unwrap();

    // Send with interrupt -> still Busy (fake does not model interruption semantics deeply).
    harness
        .send_message(
            &agent.id,
            AgentMessage {
                text: "second".into(),
                agent: None,
                model: None,
                no_reply: false,
            },
            SendOptions { interrupt: true },
        )
        .await
        .unwrap();

    let status = harness.status(&agent.id).await.unwrap();
    assert_eq!(status, HarnessStatus::Busy);
}

#[tokio::test]
async fn conformance_status_not_found() {
    let harness = FakeHarnessAdapter::new();
    let missing = agentswarm_runtime::harness::AgentId("nonexistent".into());
    let status = harness.status(&missing).await;
    assert!(status.is_err(), "status for missing agent should error");
}

#[tokio::test]
async fn conformance_terminate_not_found() {
    let harness = FakeHarnessAdapter::new();
    let missing = agentswarm_runtime::harness::AgentId("nonexistent".into());
    let result = harness.terminate(&missing, TerminationMode::Force).await;
    assert!(result.is_err(), "terminate for missing agent should error");
}

#[tokio::test]
async fn conformance_force_termination() {
    let harness = FakeHarnessAdapter::new();
    let (_team, agent) = setup_agent(&harness).await;

    harness
        .send_message(
            &agent.id,
            AgentMessage {
                text: "work".into(),
                agent: None,
                model: None,
                no_reply: false,
            },
            SendOptions::default(),
        )
        .await
        .unwrap();

    let status = harness
        .terminate(&agent.id, TerminationMode::Force)
        .await
        .unwrap();
    assert_eq!(status, HarnessStatus::Idle);
}

#[tokio::test]
async fn conformance_event_accessors_expose_replayable_stream() {
    let harness = FakeHarnessAdapter::new();
    let adapter: &dyn HarnessAdapter = &harness;
    let mut receiver = adapter.event_bus().subscribe();
    let (_team, agent) = setup_agent(&harness).await;

    adapter
        .send_message(
            &agent.id,
            AgentMessage {
                text: "record this".into(),
                agent: None,
                model: None,
                no_reply: false,
            },
            SendOptions::default(),
        )
        .await
        .unwrap();
    adapter
        .terminate(&agent.id, TerminationMode::Cooperative)
        .await
        .unwrap();

    assert!(
        receiver.try_recv().is_ok(),
        "event bus should expose live normalized events"
    );

    let events = adapter.event_store().get(&agent.id);
    assert!(
        events
            .iter()
            .any(|event| matches!(event.kind, HarnessEventKind::StatusChange { .. })),
        "event store should retain status changes"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event.kind, HarnessEventKind::MessageDelta { .. })),
        "event store should retain message deltas"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event.kind, HarnessEventKind::Completion { .. })),
        "event store should retain completion events"
    );
}

#[tokio::test]
async fn codex_app_server_adapter_conformance_lifecycle_events() {
    let (client_io, server_io) = duplex(32 * 1024);
    let (client_read, client_write) = split(client_io);
    let adapter = CodexAppServerAdapter::new(CodexAppServerClient::from_parts(
        client_read,
        client_write,
        None,
    ))
    .with_poll_interval(Duration::from_millis(1));

    let server = tokio::spawn(async move {
        let (server_read, mut server_write) = split(server_io);
        let mut lines = BufReader::new(server_read).lines();
        let mut next_thread = 1;

        while let Some(line) = lines.next_line().await.unwrap() {
            let request: Value = serde_json::from_str(&line).unwrap();
            match request["method"].as_str().unwrap() {
                "thread/start" => {
                    let id = format!("thread_{next_thread}");
                    next_thread += 1;
                    server_write
                        .write_all(
                            format!(
                                "{}\n",
                                json!({
                                    "id": request["id"],
                                    "result": {"thread": fake_codex_thread(&id, "idle")}
                                })
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                }
                "thread/read" => {
                    server_write
                        .write_all(
                            format!(
                                "{}\n",
                                json!({
                                    "id": request["id"],
                                    "result": {
                                        "thread": fake_codex_thread(
                                            request["params"]["threadId"].as_str().unwrap(),
                                            "idle",
                                        )
                                    }
                                })
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                }
                "turn/start" => {
                    let thread_id = request["params"]["threadId"].clone();
                    server_write
                        .write_all(
                            format!(
                                "{}\n",
                                json!({
                                    "id": request["id"],
                                    "result": {"turn": fake_codex_turn("turn_1", "inProgress")}
                                })
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                    server_write
                        .write_all(
                            format!(
                                "{}\n",
                                json!({
                                    "method": "item/fileChange/patchUpdated",
                                    "params": {
                                        "threadId": thread_id,
                                        "turnId": "turn_1",
                                        "itemId": "item_1",
                                        "changes": [{"path": "src/lib.rs"}],
                                    }
                                })
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                    server_write
                        .write_all(
                            format!(
                                "{}\n",
                                json!({
                                    "method": "approval/requested",
                                    "params": {
                                        "threadId": request["params"]["threadId"],
                                        "turnId": "turn_1",
                                        "reason": "shell",
                                    }
                                })
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                    server_write
                        .write_all(
                            format!(
                                "{}\n",
                                json!({
                                    "method": "turn/completed",
                                    "params": {
                                        "threadId": request["params"]["threadId"],
                                        "turn": fake_codex_turn("turn_1", "completed"),
                                    }
                                })
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                }
                method => panic!("unexpected codex app-server method: {method}"),
            }
        }
    });

    let team = adapter
        .create_team(TeamSpec {
            name: "codex-conformance".into(),
            title: None,
            permission: None,
            workspace_id: None,
        })
        .await
        .unwrap();
    let agent = adapter
        .spawn_agent(SpawnSpec {
            team_id: team.id,
            name: "worker".into(),
            agent: None,
            model: None,
            prompt: None,
            permission: None,
        })
        .await
        .unwrap();
    assert_eq!(
        adapter.status(&agent.id).await.unwrap(),
        HarnessStatus::Idle
    );

    let message_id = adapter
        .send_message(
            &agent.id,
            AgentMessage {
                text: "exercise codex adapter".into(),
                agent: None,
                model: None,
                no_reply: false,
            },
            SendOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(message_id.0, "turn_1");

    let wait = adapter
        .wait(std::slice::from_ref(&agent.id), Duration::from_secs(1))
        .await
        .unwrap();
    assert!(!wait.timed_out);
    assert_eq!(wait.statuses[0].status, HarnessStatus::Idle);

    let events = adapter.event_store().get(&agent.id);
    assert!(
        events.iter().any(|event| matches!(
            event.kind,
            HarnessEventKind::StatusChange {
                current: HarnessStatus::Busy,
                ..
            }
        )),
        "Codex adapter should emit Busy after send"
    );
    assert!(
        events.iter().any(|event| matches!(
            event.kind,
            HarnessEventKind::Completion {
                status: HarnessStatus::Idle
            }
        )),
        "Codex adapter should emit completion after wait"
    );
    assert!(
        events.iter().any(|event| matches!(
            event.kind,
            HarnessEventKind::FileChange {
                ref path,
                change: FileChangeKind::Modified,
            } if path == "src/lib.rs"
        )),
        "Codex adapter should normalize file-change artifacts"
    );
    assert!(
        events.iter().any(|event| matches!(
            event.kind,
            HarnessEventKind::PermissionRequest {
                ref action,
                ..
            } if action == "approval"
        )),
        "Codex adapter should surface blocking approval notifications"
    );

    drop(adapter);
    server.abort();
}

fn fake_codex_thread(id: &str, status: &str) -> Value {
    json!({
        "id": id,
        "status": {"type": status},
        "preview": "",
        "ephemeral": false,
        "modelProvider": "openai",
        "createdAt": 0,
        "updatedAt": 0,
        "path": null,
        "cwd": "/tmp",
        "cliVersion": "test",
        "source": "appServer",
        "agentNickname": null,
        "agentRole": null,
        "gitInfo": null,
        "name": null,
        "forkedFromId": null,
        "turns": [],
    })
}

fn fake_codex_turn(id: &str, status: &str) -> Value {
    json!({
        "id": id,
        "items": [],
        "status": status,
        "createdAt": 0,
        "updatedAt": 0,
    })
}
