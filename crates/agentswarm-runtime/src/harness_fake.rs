//! In-memory fake harness for testing the `HarnessAdapter` contract.
//!
//! This module provides a deterministic, synchronous-friendly fake that
//! implements the full `HarnessAdapter` trait. It is intended for
//! conformance tests and for downstream consumers who need a harness
//! double that does not touch the network or subprocesses.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Mutex;

use crate::error::RuntimeError;
use crate::events::{EventBus, EventStore, HarnessEvent, HarnessEventKind};
use crate::harness::{
    AgentHandle, AgentId, AgentMessage, ArtifactRef, ArtifactStore, HarnessAdapter, HarnessStatus,
    MessageId, SendOptions, SpawnSpec, TargetStatus, TeamHandle, TeamId, TeamSpec, TerminationMode,
    WaitResult,
};

/// Internal mutable state for a single fake agent.
#[derive(Debug, Clone)]
#[allow(dead_code)]
struct FakeAgentState {
    team_id: TeamId,
    name: String,
    external_id: String,
    status: HarnessStatus,
    messages: Vec<(AgentMessage, SendOptions)>,
    artifacts: Vec<ArtifactRef>,
}

/// In-memory fake harness.
///
/// All operations are immediate (no network, no subprocesses). `send_message`
/// transitions the agent to `Busy` so that `wait` has something to poll.
///
/// The fake also emits `HarnessEvent`s into a shared `EventBus` and persists
/// them into an `EventStore`, demonstrating the normalization pattern that
/// real adapters should follow.
#[derive(Debug, Clone, Default)]
pub struct FakeHarnessAdapter {
    state: Arc<Mutex<FakeHarnessState>>,
    bus: EventBus,
    store: EventStore,
    artifact_store: ArtifactStore,
}

#[derive(Debug, Default)]
struct FakeHarnessState {
    teams: HashMap<TeamId, TeamHandle>,
    agents: HashMap<AgentId, FakeAgentState>,
}

impl FakeHarnessAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn event_bus(&self) -> &EventBus {
        &self.bus
    }

    pub fn event_store(&self) -> &EventStore {
        &self.store
    }

    pub fn artifact_store(&self) -> &ArtifactStore {
        &self.artifact_store
    }

    /// Programmatically set the status of an agent (useful for test setup).
    pub async fn set_status(&self, agent_id: &AgentId, status: HarnessStatus) {
        let mut guard = self.state.lock().await;
        if let Some(agent) = guard.agents.get_mut(agent_id) {
            agent.status = status.clone();
            drop(guard);
            self.emit(
                agent_id,
                HarnessEventKind::StatusChange {
                    previous: None,
                    current: status,
                },
            );
        }
    }

    /// Programmatically inject an artifact (useful for test setup).
    pub async fn inject_artifact(&self, agent_id: &AgentId, artifact: ArtifactRef) {
        let mut guard = self.state.lock().await;
        if let Some(agent) = guard.agents.get_mut(agent_id) {
            agent.artifacts.push(artifact.clone());
        }
        drop(guard);
        self.artifact_store.append(artifact.clone());
        self.emit(
            agent_id,
            HarnessEventKind::FileChange {
                path: artifact.payload.to_string(),
                change: crate::events::FileChangeKind::Created,
            },
        );
    }

    fn emit(&self, agent_id: &AgentId, kind: HarnessEventKind) {
        let event = HarnessEvent {
            timestamp: chrono::Utc::now().to_rfc3339(),
            kind,
            source: "fake".into(),
            agent_id: agent_id.clone(),
            payload: serde_json::Value::Null,
        };
        self.bus.publish(event.clone());
        self.store.append(agent_id, event);
    }
}

#[async_trait]
impl HarnessAdapter for FakeHarnessAdapter {
    fn event_bus(&self) -> &EventBus {
        &self.bus
    }

    fn event_store(&self) -> &EventStore {
        &self.store
    }

    fn artifact_store(&self) -> &ArtifactStore {
        &self.artifact_store
    }

    async fn create_team(&self, spec: TeamSpec) -> Result<TeamHandle, RuntimeError> {
        let mut guard = self.state.lock().await;
        let id = TeamId(format!("team_{}", guard.teams.len()));
        let handle = TeamHandle {
            id: id.clone(),
            external_id: format!("ext_{}", id.0),
            title: spec.title.unwrap_or_else(|| spec.name.clone()),
            metadata: None,
        };
        guard.teams.insert(id, handle.clone());
        Ok(handle)
    }

    async fn spawn_agent(&self, spec: SpawnSpec) -> Result<AgentHandle, RuntimeError> {
        let mut guard = self.state.lock().await;
        let id = AgentId(format!("agent_{}", guard.agents.len()));
        let handle = AgentHandle {
            id: id.clone(),
            team_id: spec.team_id,
            external_id: format!("ext_{}", id.0),
            name: spec.name,
            agent: spec.agent,
            metadata: None,
        };
        let state = FakeAgentState {
            team_id: handle.team_id.clone(),
            name: handle.name.clone(),
            external_id: handle.external_id.clone(),
            status: HarnessStatus::Idle,
            messages: Vec::new(),
            artifacts: Vec::new(),
        };
        guard.agents.insert(id.clone(), state);
        drop(guard);
        self.emit(
            &id,
            HarnessEventKind::StatusChange {
                previous: None,
                current: HarnessStatus::Idle,
            },
        );
        Ok(handle)
    }

    async fn send_message(
        &self,
        agent_id: &AgentId,
        message: AgentMessage,
        options: SendOptions,
    ) -> Result<MessageId, RuntimeError> {
        let mut guard = self.state.lock().await;
        let agent = guard
            .agents
            .get_mut(agent_id)
            .ok_or_else(|| RuntimeError::AgentError(format!("agent not found: {}", agent_id.0)))?;
        agent.messages.push((message.clone(), options));
        let prev = agent.status.clone();
        agent.status = HarnessStatus::Busy;
        let msg_id = MessageId(format!("msg_{}", agent.messages.len()));
        drop(guard);
        self.emit(
            agent_id,
            HarnessEventKind::StatusChange {
                previous: Some(prev),
                current: HarnessStatus::Busy,
            },
        );
        self.emit(
            agent_id,
            HarnessEventKind::MessageDelta {
                field: "text".into(),
                delta: message.text,
            },
        );
        Ok(msg_id)
    }

    async fn wait(
        &self,
        targets: &[AgentId],
        timeout: Duration,
    ) -> Result<WaitResult, RuntimeError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let guard = self.state.lock().await;
            let statuses: Vec<TargetStatus> = targets
                .iter()
                .map(|id| {
                    let status = guard
                        .agents
                        .get(id)
                        .map(|a| a.status.clone())
                        .unwrap_or(HarnessStatus::NotFound);
                    TargetStatus {
                        agent_id: id.clone(),
                        status,
                    }
                })
                .collect();
            let all_final = statuses.iter().all(|ts| ts.status.is_final_for_wait());
            if all_final {
                return Ok(WaitResult {
                    statuses,
                    timed_out: false,
                });
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(WaitResult {
                    statuses,
                    timed_out: true,
                });
            }
            // Drop guard before yielding.
            drop(guard);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn status(&self, target: &AgentId) -> Result<HarnessStatus, RuntimeError> {
        let guard = self.state.lock().await;
        guard
            .agents
            .get(target)
            .map(|a| a.status.clone())
            .ok_or_else(|| RuntimeError::AgentError(format!("agent not found: {}", target.0)))
    }

    async fn terminate(
        &self,
        target: &AgentId,
        _mode: TerminationMode,
    ) -> Result<HarnessStatus, RuntimeError> {
        let mut guard = self.state.lock().await;
        let agent = guard
            .agents
            .get_mut(target)
            .ok_or_else(|| RuntimeError::AgentError(format!("agent not found: {}", target.0)))?;
        let prev = agent.status.clone();
        agent.status = HarnessStatus::Idle;
        drop(guard);
        self.emit(
            target,
            HarnessEventKind::StatusChange {
                previous: Some(prev),
                current: HarnessStatus::Idle,
            },
        );
        self.emit(
            target,
            HarnessEventKind::Completion {
                status: HarnessStatus::Idle,
            },
        );
        Ok(HarnessStatus::Idle)
    }

    async fn artifacts(&self, target: &AgentId) -> Result<Vec<ArtifactRef>, RuntimeError> {
        let guard = self.state.lock().await;
        guard
            .agents
            .get(target)
            .map(|a| a.artifacts.clone())
            .ok_or_else(|| RuntimeError::AgentError(format!("agent not found: {}", target.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fake_harness_lifecycle() {
        let harness = FakeHarnessAdapter::new();

        let team = harness
            .create_team(TeamSpec {
                name: "test-team".into(),
                title: Some("Test Team".into()),
                permission: None,
                workspace_id: None,
            })
            .await
            .unwrap();
        assert_eq!(team.title, "Test Team");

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
            .unwrap();
        assert_eq!(agent.name, "worker");

        // Idle immediately after spawn.
        let status = harness.status(&agent.id).await.unwrap();
        assert_eq!(status, HarnessStatus::Idle);

        // Send message -> Busy.
        harness
            .send_message(
                &agent.id,
                AgentMessage {
                    text: "hello".into(),
                    agent: None,
                    model: None,
                    no_reply: false,
                },
                SendOptions::default(),
            )
            .await
            .unwrap();
        let status = harness.status(&agent.id).await.unwrap();
        assert_eq!(status, HarnessStatus::Busy);

        // Terminate -> Idle.
        harness
            .terminate(&agent.id, TerminationMode::Cooperative)
            .await
            .unwrap();
        let status = harness.status(&agent.id).await.unwrap();
        assert_eq!(status, HarnessStatus::Idle);

        // Wait should return immediately when Idle.
        let result = harness
            .wait(std::slice::from_ref(&agent.id), Duration::from_secs(5))
            .await
            .unwrap();
        assert!(!result.timed_out);
        assert_eq!(result.statuses.len(), 1);
        assert_eq!(result.statuses[0].status, HarnessStatus::Idle);
    }

    #[tokio::test]
    async fn fake_harness_wait_timeout() {
        let harness = FakeHarnessAdapter::new();
        let team = harness
            .create_team(TeamSpec {
                name: "t".into(),
                title: None,
                permission: None,
                workspace_id: None,
            })
            .await
            .unwrap();
        let agent = harness
            .spawn_agent(SpawnSpec {
                team_id: team.id,
                name: "w".into(),
                agent: None,
                model: None,
                prompt: None,
                permission: None,
            })
            .await
            .unwrap();

        // Keep agent Busy without terminating.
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
            .wait(std::slice::from_ref(&agent.id), Duration::from_millis(100))
            .await
            .unwrap();
        assert!(result.timed_out);
    }

    #[tokio::test]
    async fn fake_harness_artifacts() {
        let harness = FakeHarnessAdapter::new();
        let team = harness
            .create_team(TeamSpec {
                name: "t".into(),
                title: None,
                permission: None,
                workspace_id: None,
            })
            .await
            .unwrap();
        let agent = harness
            .spawn_agent(SpawnSpec {
                team_id: team.id,
                name: "w".into(),
                agent: None,
                model: None,
                prompt: None,
                permission: None,
            })
            .await
            .unwrap();

        harness
            .inject_artifact(
                &agent.id,
                ArtifactRef {
                    kind: "diff".into(),
                    target_id: agent.id.clone(),
                    payload: serde_json::json!({"files": ["src/main.rs"]}),
                },
            )
            .await;

        let arts = harness.artifacts(&agent.id).await.unwrap();
        assert_eq!(arts.len(), 1);
        assert_eq!(arts[0].kind, "diff");
    }

    #[tokio::test]
    async fn fake_harness_artifacts_are_indexed_in_shared_store() {
        let harness = FakeHarnessAdapter::new();
        let team = harness
            .create_team(TeamSpec {
                name: "t".into(),
                title: None,
                permission: None,
                workspace_id: None,
            })
            .await
            .unwrap();
        let agent = harness
            .spawn_agent(SpawnSpec {
                team_id: team.id,
                name: "w".into(),
                agent: None,
                model: None,
                prompt: None,
                permission: None,
            })
            .await
            .unwrap();

        harness
            .inject_artifact(
                &agent.id,
                ArtifactRef {
                    kind: "diff".into(),
                    target_id: agent.id.clone(),
                    payload: serde_json::json!({"files": ["src/main.rs"]}),
                },
            )
            .await;

        let envelopes = harness.artifact_store().envelopes(&agent.id);
        assert_eq!(envelopes.len(), 1);
        assert_eq!(envelopes[0].source_kind, "diff");
        assert_eq!(envelopes[0].payload["files"][0], "src/main.rs");
    }

    #[tokio::test]
    async fn fake_harness_emits_events() {
        let harness = FakeHarnessAdapter::new();
        let mut rx = harness.event_bus().subscribe();

        let team = harness
            .create_team(TeamSpec {
                name: "t".into(),
                title: None,
                permission: None,
                workspace_id: None,
            })
            .await
            .unwrap();
        let agent = harness
            .spawn_agent(SpawnSpec {
                team_id: team.id,
                name: "w".into(),
                agent: None,
                model: None,
                prompt: None,
                permission: None,
            })
            .await
            .unwrap();

        harness
            .send_message(
                &agent.id,
                AgentMessage {
                    text: "hello".into(),
                    agent: None,
                    model: None,
                    no_reply: false,
                },
                SendOptions::default(),
            )
            .await
            .unwrap();

        harness
            .terminate(&agent.id, TerminationMode::Cooperative)
            .await
            .unwrap();

        // Collect all events for this agent.
        let events = harness.event_store().get(&agent.id);
        assert!(
            events
                .iter()
                .any(|e| matches!(e.kind, HarnessEventKind::StatusChange { .. })),
            "should have status change events"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e.kind, HarnessEventKind::MessageDelta { .. })),
            "should have message delta events"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e.kind, HarnessEventKind::Completion { .. })),
            "should have completion event"
        );

        // Bus subscriber should also have received events.
        let received = rx.try_recv();
        assert!(received.is_ok(), "bus subscriber should receive events");
    }
}
