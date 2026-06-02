//! Shared event normalization for harness adapters.
//!
//! Every harness adapter (OpenCode, Codex, Pi, Claude SDK) produces raw events
//! in a harness-specific format. This module defines a harness-neutral event
//! schema and a broadcast bus so that consumers (MCP tools, graph executor,
//! telemetry) can subscribe to a single stream instead of per-adapter polling.

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Error, ErrorKind, Write};
use std::path::Path;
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
/// This is intentionally simple: an in-memory ring buffer per agent with an
/// optional JSONL write-through log. When opened with a JSONL log, existing
/// log entries are replayed into the bounded in-memory index so adapters can
/// resume local event replay after a process restart.
#[derive(Debug, Clone)]
pub struct EventStore {
    inner: Arc<std::sync::Mutex<HashMap<AgentId, VecDeque<HarnessEvent>>>>,
    log: Option<Arc<std::sync::Mutex<File>>>,
    capacity: usize,
}

/// A cursor-addressed replay result from a persisted harness event log.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventReplay {
    pub cursor_before: Option<String>,
    pub next_cursor: String,
    pub entries: Vec<EventReplayEntry>,
}

/// A single replayed event and its stable per-agent cursor.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventReplayEntry {
    pub cursor: String,
    pub event: HarnessEvent,
}

/// Shared persistence boundary for normalized harness events.
///
/// Adapters and orchestration surfaces should depend on this interface when
/// they only need to append or replay normalized events. `EventStore` remains
/// the default in-memory plus optional JSONL implementation while the
/// registry/redb/DHT-backed store boundary evolves.
pub trait HarnessEventStore: Send + Sync {
    fn append(&self, agent_id: &AgentId, event: HarnessEvent);
    fn get(&self, agent_id: &AgentId) -> Vec<HarnessEvent>;
    fn clear(&self, agent_id: &AgentId);
}

impl Default for EventStore {
    fn default() -> Self {
        Self::new()
    }
}

impl EventStore {
    const DEFAULT_CAPACITY: usize = 1024;

    pub fn new() -> Self {
        Self::with_capacity(Self::DEFAULT_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Arc::new(std::sync::Mutex::new(HashMap::new())),
            log: None,
            capacity: capacity.max(1),
        }
    }

    pub fn with_jsonl_log(path: impl AsRef<Path>, capacity: usize) -> std::io::Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let capacity = capacity.max(1);
        let inner = Arc::new(std::sync::Mutex::new(HashMap::new()));
        if path.exists() {
            let file = File::open(path)?;
            let reader = BufReader::new(file);
            let mut guard = inner.lock().unwrap();
            for line in reader.lines() {
                let line = line?;
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(event) = serde_json::from_str::<HarnessEvent>(&line) else {
                    continue;
                };
                Self::push_bounded(&mut guard, event, capacity);
            }
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            inner,
            log: Some(Arc::new(std::sync::Mutex::new(file))),
            capacity,
        })
    }

    pub fn append(&self, agent_id: &AgentId, event: HarnessEvent) {
        let mut guard = self.inner.lock().unwrap();
        let events = guard.entry(agent_id.clone()).or_default();
        if events.len() >= self.capacity {
            events.pop_front();
        }
        events.push_back(event.clone());
        drop(guard);

        if let Some(log) = &self.log
            && let Ok(line) = serde_json::to_string(&event)
        {
            let mut log = log.lock().unwrap();
            let _ = writeln!(log, "{line}");
            let _ = log.flush();
        }
    }

    fn push_bounded(
        guard: &mut HashMap<AgentId, VecDeque<HarnessEvent>>,
        event: HarnessEvent,
        capacity: usize,
    ) {
        let events = guard.entry(event.agent_id.clone()).or_default();
        if events.len() >= capacity {
            events.pop_front();
        }
        events.push_back(event);
    }

    pub fn get(&self, agent_id: &AgentId) -> Vec<HarnessEvent> {
        let guard = self.inner.lock().unwrap();
        guard
            .get(agent_id)
            .map(|events| events.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear(&self, agent_id: &AgentId) {
        let mut guard = self.inner.lock().unwrap();
        guard.remove(agent_id);
    }

    pub fn replay_jsonl_for_agent(
        path: impl AsRef<Path>,
        agent_id: &AgentId,
    ) -> std::io::Result<Vec<HarnessEvent>> {
        Self::replay_jsonl_for_agent_limited(path, agent_id, None)
    }

    pub fn replay_jsonl_for_agent_limited(
        path: impl AsRef<Path>,
        agent_id: &AgentId,
        limit: Option<usize>,
    ) -> std::io::Result<Vec<HarnessEvent>> {
        Ok(
            Self::replay_jsonl_for_agent_after_cursor_limited(path, agent_id, None, limit)?
                .entries
                .into_iter()
                .map(|entry| entry.event)
                .collect(),
        )
    }

    pub fn replay_jsonl_for_agent_after_cursor_limited(
        path: impl AsRef<Path>,
        agent_id: &AgentId,
        after_cursor: Option<&str>,
        limit: Option<usize>,
    ) -> std::io::Result<EventReplay> {
        let cursor_before = after_cursor.map(str::to_string);
        let after = parse_event_cursor(after_cursor)?;
        let file = File::open(path)?;
        let reader = BufReader::new(file);
        let mut entries = VecDeque::new();
        let limit = limit.filter(|limit| *limit > 0);
        let mut matched = 0usize;
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let Ok(event) = serde_json::from_str::<HarnessEvent>(&line) else {
                continue;
            };
            if &event.agent_id == agent_id {
                matched += 1;
                if matched <= after {
                    continue;
                }
                if let Some(limit) = limit
                    && entries.len() >= limit
                {
                    entries.pop_front();
                }
                entries.push_back(EventReplayEntry {
                    cursor: matched.to_string(),
                    event,
                });
            }
        }
        Ok(EventReplay {
            cursor_before,
            next_cursor: matched.to_string(),
            entries: entries.into_iter().collect(),
        })
    }
}

fn parse_event_cursor(cursor: Option<&str>) -> std::io::Result<usize> {
    let Some(cursor) = cursor else {
        return Ok(0);
    };
    cursor.parse::<usize>().map_err(|_| {
        Error::new(
            ErrorKind::InvalidInput,
            format!("invalid event cursor `{cursor}`"),
        )
    })
}

impl HarnessEventStore for EventStore {
    fn append(&self, agent_id: &AgentId, event: HarnessEvent) {
        Self::append(self, agent_id, event);
    }

    fn get(&self, agent_id: &AgentId) -> Vec<HarnessEvent> {
        Self::get(self, agent_id)
    }

    fn clear(&self, agent_id: &AgentId) {
        Self::clear(self, agent_id);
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

    #[test]
    fn event_store_bounds_events_per_agent() {
        let store = EventStore::with_capacity(2);
        let agent = AgentId("a1".into());

        for index in 0..3 {
            store.append(
                &agent,
                HarnessEvent {
                    timestamp: format!("2026-05-09T12:00:0{index}Z"),
                    kind: HarnessEventKind::Completion {
                        status: HarnessStatus::Idle,
                    },
                    source: "fake".into(),
                    agent_id: agent.clone(),
                    payload: serde_json::json!({ "index": index }),
                },
            );
        }

        let events = store.get(&agent);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].payload["index"], 1);
        assert_eq!(events[1].payload["index"], 2);
    }

    #[test]
    fn event_store_writes_and_replays_jsonl_log() {
        let dir = std::env::temp_dir().join(format!(
            "agentswarm-events-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let store = EventStore::with_jsonl_log(&path, 2).unwrap();
        let a1 = AgentId("a1".into());
        let a2 = AgentId("a2".into());

        for (agent, index) in [(&a1, 1), (&a2, 2), (&a1, 3)] {
            store.append(
                agent,
                HarnessEvent {
                    timestamp: format!("2026-05-09T12:00:0{index}Z"),
                    kind: HarnessEventKind::Completion {
                        status: HarnessStatus::Idle,
                    },
                    source: "fake".into(),
                    agent_id: agent.clone(),
                    payload: serde_json::json!({ "index": index }),
                },
            );
        }

        let replayed = EventStore::replay_jsonl_for_agent(&path, &a1).unwrap();
        assert_eq!(replayed.len(), 2);
        assert_eq!(replayed[0].payload["index"], 1);
        assert_eq!(replayed[1].payload["index"], 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn event_store_hydrates_bounded_index_from_existing_jsonl_log() {
        let dir = std::env::temp_dir().join(format!(
            "agentswarm-events-hydrate-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let agent = AgentId("a1".into());
        {
            let store = EventStore::with_jsonl_log(&path, 2).unwrap();
            for index in 0..3 {
                store.append(
                    &agent,
                    HarnessEvent {
                        timestamp: format!("2026-05-09T12:00:0{index}Z"),
                        kind: HarnessEventKind::Completion {
                            status: HarnessStatus::Idle,
                        },
                        source: "fake".into(),
                        agent_id: agent.clone(),
                        payload: serde_json::json!({ "index": index }),
                    },
                );
            }
        }

        let reopened = EventStore::with_jsonl_log(&path, 2).unwrap();
        let events = reopened.get(&agent);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].payload["index"], 1);
        assert_eq!(events[1].payload["index"], 2);

        reopened.append(
            &agent,
            HarnessEvent {
                timestamp: "2026-05-09T12:00:03Z".into(),
                kind: HarnessEventKind::Completion {
                    status: HarnessStatus::Idle,
                },
                source: "fake".into(),
                agent_id: agent.clone(),
                payload: serde_json::json!({ "index": 3 }),
            },
        );
        let replayed = EventStore::replay_jsonl_for_agent(&path, &agent).unwrap();
        assert_eq!(replayed.len(), 4);
        assert_eq!(replayed[3].payload["index"], 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn event_store_replay_skips_malformed_jsonl_lines() {
        let dir = std::env::temp_dir().join(format!(
            "agentswarm-events-malformed-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let agent = AgentId("a1".into());
        let valid = serde_json::to_string(&HarnessEvent {
            timestamp: "2026-05-09T12:00:00Z".into(),
            kind: HarnessEventKind::Completion {
                status: HarnessStatus::Idle,
            },
            source: "fake".into(),
            agent_id: agent.clone(),
            payload: serde_json::json!({ "index": 1 }),
        })
        .unwrap();
        std::fs::write(&path, format!("{valid}\nnot-json\n")).unwrap();

        let replayed = EventStore::replay_jsonl_for_agent(&path, &agent).unwrap();
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0].payload["index"], 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn event_store_replay_can_keep_only_latest_matching_events() {
        let dir = std::env::temp_dir().join(format!(
            "agentswarm-events-limited-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let store = EventStore::with_jsonl_log(&path, 8).unwrap();
        let agent = AgentId("a1".into());

        for index in 0..5 {
            store.append(
                &agent,
                HarnessEvent {
                    timestamp: format!("2026-05-09T12:00:0{index}Z"),
                    kind: HarnessEventKind::Completion {
                        status: HarnessStatus::Idle,
                    },
                    source: "fake".into(),
                    agent_id: agent.clone(),
                    payload: serde_json::json!({ "index": index }),
                },
            );
        }

        let replayed = EventStore::replay_jsonl_for_agent_limited(&path, &agent, Some(2)).unwrap();
        assert_eq!(replayed.len(), 2);
        assert_eq!(replayed[0].payload["index"], 3);
        assert_eq!(replayed[1].payload["index"], 4);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn event_store_replay_can_resume_after_cursor() {
        let dir = std::env::temp_dir().join(format!(
            "agentswarm-events-cursor-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let store = EventStore::with_jsonl_log(&path, 8).unwrap();
        let agent = AgentId("a1".into());
        let other = AgentId("other".into());

        for index in 0..3 {
            store.append(
                &agent,
                HarnessEvent {
                    timestamp: format!("2026-05-09T12:00:0{index}Z"),
                    kind: HarnessEventKind::Completion {
                        status: HarnessStatus::Idle,
                    },
                    source: "fake".into(),
                    agent_id: agent.clone(),
                    payload: serde_json::json!({ "index": index }),
                },
            );
            store.append(
                &other,
                HarnessEvent {
                    timestamp: format!("2026-05-09T12:00:1{index}Z"),
                    kind: HarnessEventKind::Completion {
                        status: HarnessStatus::Idle,
                    },
                    source: "fake".into(),
                    agent_id: other.clone(),
                    payload: serde_json::json!({ "index": index + 10 }),
                },
            );
        }

        let replay =
            EventStore::replay_jsonl_for_agent_after_cursor_limited(&path, &agent, Some("1"), None)
                .unwrap();
        assert_eq!(replay.cursor_before.as_deref(), Some("1"));
        assert_eq!(replay.next_cursor, "3");
        assert_eq!(replay.entries.len(), 2);
        assert_eq!(replay.entries[0].cursor, "2");
        assert_eq!(replay.entries[0].event.payload["index"], 1);
        assert_eq!(replay.entries[1].cursor, "3");
        assert_eq!(replay.entries[1].event.payload["index"], 2);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn event_store_can_be_used_behind_shared_persistence_boundary() {
        fn append_through_boundary(store: &dyn HarnessEventStore, event: HarnessEvent) {
            let agent = event.agent_id.clone();
            store.append(&agent, event);
        }

        let dir = std::env::temp_dir().join(format!(
            "agentswarm-events-boundary-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let store = EventStore::with_jsonl_log(&path, 8).unwrap();
        let agent = AgentId("a1".into());

        append_through_boundary(
            &store,
            HarnessEvent {
                timestamp: "2026-05-09T12:00:00Z".into(),
                kind: HarnessEventKind::Completion {
                    status: HarnessStatus::Idle,
                },
                source: "fake".into(),
                agent_id: agent.clone(),
                payload: serde_json::json!({ "index": 1 }),
            },
        );

        assert_eq!(store.get(&agent).len(), 1);
        let replayed = EventStore::replay_jsonl_for_agent(&path, &agent).unwrap();
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0].payload["index"], 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
