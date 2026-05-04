//! Harness-neutral orchestration primitives.
//!
//! A harness adapter maps AgentSwarm's stable team/agent semantics onto a
//! concrete coding runtime such as OpenCode, Codex, or Claude Code.

use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::RuntimeError;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TeamId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MessageId(pub String);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamSpec {
    pub name: String,
    pub title: Option<String>,
    pub permission: Option<serde_json::Value>,
    pub workspace_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamHandle {
    pub id: TeamId,
    pub external_id: String,
    pub title: String,
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnSpec {
    pub team_id: TeamId,
    pub name: String,
    pub agent: Option<String>,
    pub model: Option<ModelRef>,
    pub prompt: Option<String>,
    pub permission: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRef {
    pub provider_id: String,
    pub model_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentHandle {
    pub id: AgentId,
    pub team_id: TeamId,
    pub external_id: String,
    pub name: String,
    pub agent: Option<String>,
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentMessage {
    pub text: String,
    pub agent: Option<String>,
    pub model: Option<ModelRef>,
    pub no_reply: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SendOptions {
    pub interrupt: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitResult {
    pub statuses: Vec<TargetStatus>,
    pub timed_out: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetStatus {
    pub agent_id: AgentId,
    pub status: HarnessStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessStatus {
    Idle,
    Busy,
    Retry {
        attempt: u64,
        message: String,
        next: u64,
    },
    NotFound,
    Unknown(String),
}

impl HarnessStatus {
    pub fn is_final_for_wait(&self) -> bool {
        matches!(self, Self::Idle | Self::NotFound)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminationMode {
    Cooperative,
    Force,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub kind: String,
    pub target_id: AgentId,
    pub payload: serde_json::Value,
}

#[async_trait]
pub trait HarnessAdapter: Send + Sync {
    async fn create_team(&self, spec: TeamSpec) -> Result<TeamHandle, RuntimeError>;

    async fn spawn_agent(&self, spec: SpawnSpec) -> Result<AgentHandle, RuntimeError>;

    async fn send_message(
        &self,
        agent_id: &AgentId,
        message: AgentMessage,
        options: SendOptions,
    ) -> Result<MessageId, RuntimeError>;

    async fn wait(
        &self,
        targets: &[AgentId],
        timeout: Duration,
    ) -> Result<WaitResult, RuntimeError>;

    async fn status(&self, target: &AgentId) -> Result<HarnessStatus, RuntimeError>;

    async fn terminate(
        &self,
        target: &AgentId,
        mode: TerminationMode,
    ) -> Result<HarnessStatus, RuntimeError>;

    async fn artifacts(&self, target: &AgentId) -> Result<Vec<ArtifactRef>, RuntimeError>;
}
