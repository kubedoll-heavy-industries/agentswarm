use serde::{Deserialize, Serialize};

use crate::artifact::Artifact;
use crate::error::ProtoError;
use crate::message::Message;

/// Task lifecycle states per A2A protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Submitted,
    Working,
    Completed,
    Failed,
    Canceled,
    Rejected,
    InputRequired,
    AuthRequired,
}

impl TaskState {
    /// Returns whether a transition from this state to `next` is valid.
    pub fn can_transition_to(self, next: TaskState) -> bool {
        use TaskState::*;
        matches!(
            (self, next),
            (Submitted, Working)
                | (Submitted, Rejected)
                | (Submitted, Canceled)
                | (Submitted, InputRequired)
                | (Submitted, AuthRequired)
                | (Working, Working)
                | (Working, Completed)
                | (Working, Failed)
                | (Working, Canceled)
                | (Working, InputRequired)
                | (Working, AuthRequired)
                | (InputRequired, Working)
                | (InputRequired, Canceled)
                | (AuthRequired, Working)
                | (AuthRequired, Canceled)
        )
    }

    /// Returns true if this is a terminal state (no further transitions possible).
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            TaskState::Completed | TaskState::Failed | TaskState::Canceled | TaskState::Rejected
        )
    }
}

/// The fundamental unit of work in A2A.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    pub status: TaskStatus,
    /// Message history for this task (called "history" in the A2A spec wire format).
    #[serde(default, alias = "messages")]
    pub history: Vec<Message>,
    #[serde(default)]
    pub artifacts: Vec<Artifact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatus {
    pub state: TaskState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<Message>,
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

impl Task {
    /// Attempt to transition to a new state, updating the timestamp.
    pub fn transition(&mut self, next: TaskState) -> Result<(), ProtoError> {
        if !self.status.state.can_transition_to(next) {
            return Err(ProtoError::InvalidTransition {
                from: self.status.state,
                to: next,
            });
        }
        self.status.state = next;
        self.status.timestamp = chrono::Utc::now();
        Ok(())
    }
}

/// Streaming event: task status changed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatusUpdateEvent {
    pub task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    pub status: TaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

/// Streaming event: new artifact or artifact chunk.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskArtifactUpdateEvent {
    pub task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    pub artifact: Artifact,
    #[serde(default)]
    pub append: bool,
    #[serde(default)]
    pub last_chunk: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}
