//! Harness-neutral orchestration primitives.
//!
//! A harness adapter maps AgentSwarm's stable team/agent semantics onto a
//! concrete coding runtime such as OpenCode, Codex, or Claude Code.

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::RuntimeError;
use crate::events::{EventBus, EventStore};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactEnvelopeKind {
    Transcript,
    Trace,
    Diff,
    CommandLog,
    RawEventExport,
    ProviderPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactEnvelope {
    pub schema_version: u32,
    pub kind: ArtifactEnvelopeKind,
    pub source_kind: String,
    pub target_id: AgentId,
    pub raw_payload: bool,
    pub payload: serde_json::Value,
}

impl ArtifactRef {
    pub const ENVELOPE_SCHEMA_VERSION: u32 = 1;

    pub fn envelope_kind(&self) -> ArtifactEnvelopeKind {
        let kind = self.kind.as_str();
        if matches!(kind, "transcript" | "messages") || kind.ends_with(".transcript") {
            ArtifactEnvelopeKind::Transcript
        } else if kind == "trace" || kind.ends_with(".trace") {
            ArtifactEnvelopeKind::Trace
        } else if kind == "diff" || kind.ends_with(".diff") {
            ArtifactEnvelopeKind::Diff
        } else if kind == "command_log" || kind.ends_with(".command_log") {
            ArtifactEnvelopeKind::CommandLog
        } else if matches!(kind, "raw_event" | "raw_events" | "raw_event_export")
            || kind.ends_with(".raw_event")
            || kind.ends_with(".raw_events")
            || kind.ends_with(".raw_event_export")
            || kind.ends_with(".events")
        {
            ArtifactEnvelopeKind::RawEventExport
        } else {
            ArtifactEnvelopeKind::ProviderPayload
        }
    }

    pub fn raw_payload(&self) -> bool {
        matches!(
            self.envelope_kind(),
            ArtifactEnvelopeKind::RawEventExport | ArtifactEnvelopeKind::ProviderPayload
        )
    }

    pub fn envelope(&self) -> ArtifactEnvelope {
        ArtifactEnvelope {
            schema_version: Self::ENVELOPE_SCHEMA_VERSION,
            kind: self.envelope_kind(),
            source_kind: self.kind.clone(),
            target_id: self.target_id.clone(),
            raw_payload: self.raw_payload(),
            payload: self.payload.clone(),
        }
    }
}

pub fn artifact_envelopes(artifacts: &[ArtifactRef]) -> Vec<ArtifactEnvelope> {
    artifacts.iter().map(ArtifactRef::envelope).collect()
}

/// Shared persistence boundary for harness artifacts.
pub trait HarnessArtifactStore: Send + Sync {
    fn append(&self, artifact: ArtifactRef);
    fn list(&self, target_id: &AgentId) -> Vec<ArtifactRef>;
    fn clear(&self, target_id: &AgentId);

    fn envelopes(&self, target_id: &AgentId) -> Vec<ArtifactEnvelope> {
        artifact_envelopes(&self.list(target_id))
    }
}

/// Bounded in-memory artifact index with optional JSONL write-through.
#[derive(Debug, Clone)]
pub struct ArtifactStore {
    inner: Arc<std::sync::Mutex<HashMap<AgentId, VecDeque<ArtifactRef>>>>,
    log: Option<Arc<std::sync::Mutex<File>>>,
    capacity: usize,
}

impl Default for ArtifactStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ArtifactStore {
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
                let Ok(artifact) = serde_json::from_str::<ArtifactRef>(&line) else {
                    continue;
                };
                Self::push_bounded(&mut guard, artifact, capacity);
            }
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            inner,
            log: Some(Arc::new(std::sync::Mutex::new(file))),
            capacity,
        })
    }

    pub fn append(&self, artifact: ArtifactRef) {
        let mut guard = self.inner.lock().unwrap();
        Self::push_bounded(&mut guard, artifact.clone(), self.capacity);
        drop(guard);

        if let Some(log) = &self.log
            && let Ok(line) = serde_json::to_string(&artifact)
        {
            let mut log = log.lock().unwrap();
            let _ = writeln!(log, "{line}");
            let _ = log.flush();
        }
    }

    fn push_bounded(
        guard: &mut HashMap<AgentId, VecDeque<ArtifactRef>>,
        artifact: ArtifactRef,
        capacity: usize,
    ) {
        let artifacts = guard.entry(artifact.target_id.clone()).or_default();
        if artifacts.len() >= capacity {
            artifacts.pop_front();
        }
        artifacts.push_back(artifact);
    }

    pub fn list(&self, target_id: &AgentId) -> Vec<ArtifactRef> {
        let guard = self.inner.lock().unwrap();
        guard
            .get(target_id)
            .map(|artifacts| artifacts.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn envelopes(&self, target_id: &AgentId) -> Vec<ArtifactEnvelope> {
        artifact_envelopes(&self.list(target_id))
    }

    pub fn clear(&self, target_id: &AgentId) {
        let mut guard = self.inner.lock().unwrap();
        guard.remove(target_id);
    }
}

impl HarnessArtifactStore for ArtifactStore {
    fn append(&self, artifact: ArtifactRef) {
        Self::append(self, artifact);
    }

    fn list(&self, target_id: &AgentId) -> Vec<ArtifactRef> {
        Self::list(self, target_id)
    }

    fn clear(&self, target_id: &AgentId) {
        Self::clear(self, target_id);
    }
}

#[async_trait]
pub trait HarnessAdapter: Send + Sync {
    /// Shared normalized event stream for this adapter.
    fn event_bus(&self) -> &EventBus;

    /// Replayable normalized event history for this adapter.
    fn event_store(&self) -> &EventStore;

    /// Replayable normalized artifact index for this adapter.
    fn artifact_store(&self) -> &ArtifactStore;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_envelope_classifies_all_stable_categories() {
        let agent = AgentId("agent_1".to_string());
        let cases = [
            ("transcript", ArtifactEnvelopeKind::Transcript, false),
            ("codex_app_server.trace", ArtifactEnvelopeKind::Trace, false),
            ("opencode.diff", ArtifactEnvelopeKind::Diff, false),
            ("command_log", ArtifactEnvelopeKind::CommandLog, false),
            (
                "claude_sdk.raw_events",
                ArtifactEnvelopeKind::RawEventExport,
                true,
            ),
            (
                "codex_app_server.raw_event",
                ArtifactEnvelopeKind::RawEventExport,
                true,
            ),
            (
                "provider_raw_log",
                ArtifactEnvelopeKind::ProviderPayload,
                true,
            ),
            (
                "pi.provider_payload",
                ArtifactEnvelopeKind::ProviderPayload,
                true,
            ),
        ];

        for (source_kind, expected_kind, expected_raw) in cases {
            let artifact = ArtifactRef {
                kind: source_kind.to_string(),
                target_id: agent.clone(),
                payload: serde_json::json!({ "source": source_kind }),
            };
            let envelope = artifact.envelope();
            assert_eq!(
                envelope.schema_version,
                ArtifactRef::ENVELOPE_SCHEMA_VERSION
            );
            assert_eq!(envelope.kind, expected_kind);
            assert_eq!(envelope.source_kind, source_kind);
            assert_eq!(envelope.target_id, agent);
            assert_eq!(envelope.raw_payload, expected_raw);
            assert_eq!(envelope.payload["source"], source_kind);
        }
    }

    #[test]
    fn artifact_envelopes_project_refs_without_losing_order() {
        let agent = AgentId("agent_1".to_string());
        let artifacts = vec![
            ArtifactRef {
                kind: "transcript".to_string(),
                target_id: agent.clone(),
                payload: serde_json::json!({ "index": 1 }),
            },
            ArtifactRef {
                kind: "opencode.diff".to_string(),
                target_id: agent,
                payload: serde_json::json!({ "index": 2 }),
            },
        ];

        let envelopes = artifact_envelopes(&artifacts);
        assert_eq!(envelopes.len(), 2);
        assert_eq!(envelopes[0].kind, ArtifactEnvelopeKind::Transcript);
        assert_eq!(envelopes[0].payload["index"], 1);
        assert_eq!(envelopes[1].kind, ArtifactEnvelopeKind::Diff);
        assert_eq!(envelopes[1].payload["index"], 2);
    }

    #[test]
    fn artifact_store_persists_and_replays_enveloped_artifacts() {
        let dir = std::env::temp_dir().join(format!(
            "agentswarm-artifacts-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("artifacts.jsonl");
        let store = ArtifactStore::with_jsonl_log(&path, 8).unwrap();
        let agent = AgentId("agent_1".to_string());

        store.append(ArtifactRef {
            kind: "opencode.diff".to_string(),
            target_id: agent.clone(),
            payload: serde_json::json!({ "files": ["src/lib.rs"] }),
        });

        let artifacts = store.list(&agent);
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].kind, "opencode.diff");

        let envelopes = store.envelopes(&agent);
        assert_eq!(envelopes.len(), 1);
        assert_eq!(envelopes[0].kind, ArtifactEnvelopeKind::Diff);
        assert_eq!(envelopes[0].source_kind, "opencode.diff");
        assert!(!envelopes[0].raw_payload);

        let reopened = ArtifactStore::with_jsonl_log(&path, 8).unwrap();
        let replayed = reopened.envelopes(&agent);
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0].payload["files"][0], "src/lib.rs");
        let _ = std::fs::remove_dir_all(dir);
    }
}
