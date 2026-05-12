//! Conformance suite for the `HarnessAdapter` contract.
//!
//! These tests exercise the full lifecycle against the in-memory fake harness.
//! Any adapter implementation (real or fake) that passes this suite can be
//! considered conformant to the current contract.

use std::time::Duration;

use agentswarm_runtime::harness::{
    AgentHandle, AgentMessage, HarnessAdapter, HarnessStatus, SendOptions, SpawnSpec, TeamSpec,
    TerminationMode,
};
use agentswarm_runtime::harness_fake::FakeHarnessAdapter;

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
