//! Shared event normalization for harness adapters.
//!
//! Every harness adapter (OpenCode, Codex, Pi, Claude SDK) produces raw events
//! in a harness-specific format. This module defines a harness-neutral event
//! schema and a broadcast bus so that consumers (MCP tools, graph executor,
//! telemetry) can subscribe to a single stream instead of per-adapter polling.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::harness::{AgentId, HarnessStatus};

/// A harness-neutral event emitted by any adapter.
///
/// Events are timestamped, tagged with the source harness, and carry a typed
/// payload. If an event cannot be losslessly normalized, the `kind` is
/// `RawFallback` and the original payload is preserved behind the
/// `includeRaw` opt-in flag.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessEvent {
    /// RFC3339 timestamp.
    pub timestamp: String,
    /// Event kind.
    pub kind: HarnessEventKind,
    /// Source harness identifier (e.g. `opencode`, `codex_app_server`).
    pub source: String,
    /// Agent that produced the event.
    pub agent_id: AgentId,
    /// Structured payload. Schema depends on `kind`.
    pub payload: serde_json::Value,
}

/// Kinds of harness-neutral events.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum HarnessEventKind {
    /// A delta (incremental text update) from an assistant message.
    MessageDelta {
        /// Field being updated (e.g. `text`, `reasoning`).
        field: String,
        /// Incremental content.
        delta: String,
    },
    /// A complete message part was updated.
    MessagePartUpdated {
        /// Message identifier, harness-specific.
        message_id: String,
        /// Part identifier, harness-specific.
        part_id: String,
    },
    /// Agent status changed.
    StatusChange {
        /// Previous status, if known.
        previous: Option<HarnessStatus>,
        /// New status.
        current: HarnessStatus,
    },
    /// A tool call was issued by the agent.
    ToolCall {
        /// Tool name.
        tool: String,
        /// Tool arguments.
        arguments: serde_json::Value,
    },
    /// A file was created, modified, or deleted.
    FileChange {
        /// Path relative to workspace.
        path: String,
        /// Change classification.
        change: FileChangeKind,
    },
    /// The harness requested permission for an action.
    PermissionRequest {
        /// Action being requested (e.g. `shell`, `file_write`).
        action: String,
        /// Additional context.
        context: serde_json::Value,
    },
    /// The agent reached a terminal state for the current turn.
    Completion {
        /// Terminal status.
        status: HarnessStatus,
    },
    /// The event could not be normalized; original payload preserved.
    RawFallback,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeKind {
    Created,
    Modified,
    Deleted,
}

/// Broadcast bus for harness events.
///
/// Adapters hold a sender; consumers subscribe to a receiver. The bus is
/// lossy — if a consumer lags, old events are dropped. Consumers that need
/// durability should persist events separately.
#[derive(Debug, Clone)]
pub struct EventBus {
    sender: broadcast::Sender<HarnessEvent>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(256)
    }
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (sender, _receiver) = broadcast::channel(capacity);
        Self { sender }
    }

    /// Publish an event to all subscribers.
    pub fn publish(&self, event: HarnessEvent) {
        // Ignore send errors — means no subscribers or lagging receivers.
        let _ = self.sender.send(event);
    }

    /// Subscribe to events.
    pub fn subscribe(&self) -> broadcast::Receiver<HarnessEvent> {
        self.sender.subscribe()
    }

    /// Number of active subscribers.
    pub fn subscriber_count(&self) -> usize {
        self.sender.receiver_count()
    }
}

/// An event store that persists events for later replay (transcript/trace).
///
/// This is intentionally simple: an in-memory ring buffer per agent. A future
/// version can spill to the registry (lattica) for cross-session durability.
#[derive(Debug, Clone, Default)]
pub struct EventStore {
    inner: Arc<std::sync::Mutex<std::collections::HashMap<AgentId, Vec<HarnessEvent>>>>,
}

impl EventStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn append(&self, agent_id: &AgentId, event: HarnessEvent) {
        let mut guard = self.inner.lock().unwrap();
        guard.entry(agent_id.clone()).or_default().push(event);
    }

    pub fn get(&self, agent_id: &AgentId) -> Vec<HarnessEvent> {
        let guard = self.inner.lock().unwrap();
        guard.get(agent_id).cloned().unwrap_or_default()
    }

    pub fn clear(&self, agent_id: &AgentId) {
        let mut guard = self.inner.lock().unwrap();
        guard.remove(agent_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_bus_round_trip() {
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe();

        let event = HarnessEvent {
            timestamp: "2026-05-09T12:00:00Z".into(),
            kind: HarnessEventKind::StatusChange {
                previous: None,
                current: HarnessStatus::Busy,
            },
            source: "fake".into(),
            agent_id: AgentId("a1".into()),
            payload: serde_json::Value::Null,
        };

        bus.publish(event.clone());
        let received = rx.try_recv().expect("should receive event");
        assert_eq!(received.agent_id.0, "a1");
        match received.kind {
            HarnessEventKind::StatusChange { current, .. } => {
                assert_eq!(current, HarnessStatus::Busy);
            }
            _ => panic!("wrong kind"),
        }
    }

    #[test]
    fn event_store_persists_per_agent() {
        let store = EventStore::new();
        let a1 = AgentId("a1".into());
        let a2 = AgentId("a2".into());

        store.append(
            &a1,
            HarnessEvent {
                timestamp: "2026-05-09T12:00:00Z".into(),
                kind: HarnessEventKind::Completion {
                    status: HarnessStatus::Idle,
                },
                source: "fake".into(),
                agent_id: a1.clone(),
                payload: serde_json::Value::Null,
            },
        );

        assert_eq!(store.get(&a1).len(), 1);
        assert!(store.get(&a2).is_empty());
    }
}
