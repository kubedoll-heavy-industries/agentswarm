//! Pi RPC harness adapter.
//!
//! Pi's RPC mode is a JSONL protocol over stdin/stdout. Commands are JSON
//! objects with a `type` field and optional `id`; responses use
//! `type: "response"` and echo the request id when one was supplied. Agent
//! lifecycle and message updates are streamed as independent JSON objects.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, oneshot};
use tokio::time::{Instant, sleep};
use tracing::warn;
use uuid::Uuid;

use crate::error::RuntimeError;
use crate::events::{EventBus, EventStore, HarnessEvent, HarnessEventKind};
use crate::harness::{
    AgentHandle, AgentId, AgentMessage, ArtifactRef, ArtifactStore, HarnessAdapter, HarnessStatus,
    MessageId, SendOptions, SpawnSpec, TargetStatus, TeamHandle, TeamId, TeamSpec, TerminationMode,
    WaitResult,
};

#[derive(Debug, Clone)]
pub struct PiConfig {
    pub program: String,
    pub args: Vec<String>,
    pub current_dir: Option<PathBuf>,
    pub env: HashMap<String, String>,
    pub poll_interval: Duration,
}

impl Default for PiConfig {
    fn default() -> Self {
        Self {
            program: "pi".to_string(),
            args: vec!["--mode".to_string(), "rpc".to_string()],
            current_dir: None,
            env: HashMap::new(),
            poll_interval: Duration::from_millis(250),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PiRpcClient {
    inner: Arc<PiRpcInner>,
}

#[derive(Debug)]
struct PiRpcInner {
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    pending: Mutex<HashMap<String, oneshot::Sender<PiRpcResponse>>>,
    events: Mutex<Vec<PiRpcEvent>>,
    last_state: Mutex<Option<PiState>>,
    next_id: AtomicU64,
}

impl PiRpcClient {
    pub async fn spawn(config: &PiConfig) -> Result<Self, RuntimeError> {
        let mut command = Command::new(&config.program);
        command
            .args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);

        if let Some(current_dir) = &config.current_dir {
            command.current_dir(current_dir);
        }
        for (key, value) in &config.env {
            command.env(key, value);
        }

        let mut child = command
            .spawn()
            .map_err(|e| RuntimeError::AgentError(format!("spawn Pi RPC process: {e}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| RuntimeError::AgentError("Pi RPC stdin unavailable".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| RuntimeError::AgentError("Pi RPC stdout unavailable".to_string()))?;

        let inner = Arc::new(PiRpcInner {
            stdin: Mutex::new(stdin),
            child: Mutex::new(child),
            pending: Mutex::new(HashMap::new()),
            events: Mutex::new(Vec::new()),
            last_state: Mutex::new(None),
            next_id: AtomicU64::new(1),
        });

        tokio::spawn(read_rpc_stdout(stdout, inner.clone()));

        Ok(Self { inner })
    }

    pub async fn new_session(
        &self,
        parent_session: Option<String>,
    ) -> Result<PiRpcResponse, RuntimeError> {
        let mut command = json!({"type": "new_session"});
        if let Some(parent_session) = parent_session {
            command["parentSession"] = Value::String(parent_session);
        }
        self.request(command).await
    }

    pub async fn prompt(
        &self,
        message: impl Into<String>,
        streaming_behavior: Option<PiStreamingBehavior>,
    ) -> Result<MessageId, RuntimeError> {
        let id = self
            .send_prompt_like("prompt", message.into(), streaming_behavior)
            .await?;
        Ok(MessageId(id))
    }

    pub async fn steer(&self, message: impl Into<String>) -> Result<MessageId, RuntimeError> {
        let id = self.send_prompt_like("steer", message.into(), None).await?;
        Ok(MessageId(id))
    }

    pub async fn follow_up(&self, message: impl Into<String>) -> Result<MessageId, RuntimeError> {
        let id = self
            .send_prompt_like("follow_up", message.into(), None)
            .await?;
        Ok(MessageId(id))
    }

    pub async fn abort(&self) -> Result<PiRpcResponse, RuntimeError> {
        self.request(json!({"type": "abort"})).await
    }

    pub async fn get_state(&self) -> Result<PiState, RuntimeError> {
        let response = self.request(json!({"type": "get_state"})).await?;
        let state = response
            .data
            .clone()
            .ok_or_else(|| RuntimeError::AgentError("Pi get_state returned no data".to_string()))
            .and_then(|data| {
                serde_json::from_value::<PiState>(data)
                    .map_err(|e| RuntimeError::AgentError(format!("decode Pi state: {e}")))
            })?;
        *self.inner.last_state.lock().await = Some(state.clone());
        Ok(state)
    }

    pub async fn get_messages(&self) -> Result<Value, RuntimeError> {
        let response = self.request(json!({"type": "get_messages"})).await?;
        Ok(response.data.unwrap_or(Value::Null))
    }

    pub async fn export_html(&self, output_path: Option<String>) -> Result<Value, RuntimeError> {
        let mut command = json!({"type": "export_html"});
        if let Some(output_path) = output_path {
            command["outputPath"] = Value::String(output_path);
        }
        let response = self.request(command).await?;
        Ok(response.data.unwrap_or(Value::Null))
    }

    pub async fn fork(&self, entry_id: impl Into<String>) -> Result<Value, RuntimeError> {
        let response = self
            .request(json!({"type": "fork", "entryId": entry_id.into()}))
            .await?;
        Ok(response.data.unwrap_or(Value::Null))
    }

    pub async fn clone_session(&self) -> Result<Value, RuntimeError> {
        let response = self.request(json!({"type": "clone"})).await?;
        Ok(response.data.unwrap_or(Value::Null))
    }

    pub async fn events(&self) -> Vec<PiRpcEvent> {
        self.inner.events.lock().await.clone()
    }

    pub async fn shutdown(&self) -> Result<(), RuntimeError> {
        let mut child = self.inner.child.lock().await;
        match child.try_wait() {
            Ok(Some(_)) => Ok(()),
            Ok(None) => child
                .kill()
                .await
                .map_err(|e| RuntimeError::AgentError(format!("kill Pi RPC process: {e}"))),
            Err(e) => Err(RuntimeError::AgentError(format!(
                "poll Pi RPC process: {e}"
            ))),
        }
    }

    async fn send_prompt_like(
        &self,
        command_type: &str,
        message: String,
        streaming_behavior: Option<PiStreamingBehavior>,
    ) -> Result<String, RuntimeError> {
        let mut command = json!({"type": command_type, "message": message});
        if let Some(streaming_behavior) = streaming_behavior {
            command["streamingBehavior"] = serde_json::to_value(streaming_behavior)
                .map_err(|e| RuntimeError::AgentError(format!("encode Pi command: {e}")))?;
        }
        let response = self.request(command).await?;
        Ok(response
            .id
            .unwrap_or_else(|| format!("pi_msg_{}", Uuid::now_v7())))
    }

    async fn request(&self, mut command: Value) -> Result<PiRpcResponse, RuntimeError> {
        let id = format!(
            "pi_req_{}",
            self.inner.next_id.fetch_add(1, Ordering::Relaxed)
        );
        command["id"] = Value::String(id.clone());
        let line = serde_json::to_vec(&command)
            .map_err(|e| RuntimeError::AgentError(format!("encode Pi RPC command: {e}")))?;
        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().await.insert(id.clone(), tx);

        let write_result = async {
            let mut stdin = self.inner.stdin.lock().await;
            stdin.write_all(&line).await?;
            stdin.write_all(b"\n").await?;
            stdin.flush().await
        }
        .await;

        if let Err(e) = write_result {
            self.inner.pending.lock().await.remove(&id);
            return Err(RuntimeError::AgentError(format!(
                "write Pi RPC command: {e}"
            )));
        }

        let response = rx.await.map_err(|_| {
            RuntimeError::AgentError(format!("Pi RPC process closed before response {id}"))
        })?;
        if response.success {
            Ok(response)
        } else {
            Err(RuntimeError::AgentError(format!(
                "Pi RPC {} failed: {}",
                response.command,
                response
                    .error_message()
                    .unwrap_or_else(|| "unknown error".to_string())
            )))
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PiStreamingBehavior {
    Steer,
    FollowUp,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PiRpcResponse {
    pub id: Option<String>,
    pub command: String,
    #[serde(default)]
    pub success: bool,
    #[serde(default)]
    pub data: Option<Value>,
    #[serde(default)]
    pub error: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl PiRpcResponse {
    fn error_message(&self) -> Option<String> {
        match &self.error {
            Some(Value::String(message)) => Some(message.clone()),
            Some(Value::Object(object)) => object
                .get("message")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| Some(Value::Object(object.clone()).to_string())),
            Some(value) => Some(value.to_string()),
            None => self
                .extra
                .get("message")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PiRpcEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub raw: Value,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiState {
    #[serde(default)]
    pub model: Option<Value>,
    #[serde(default)]
    pub thinking_level: Option<String>,
    #[serde(default)]
    pub is_streaming: bool,
    #[serde(default)]
    pub is_compacting: bool,
    #[serde(default)]
    pub session_file: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub session_name: Option<String>,
    #[serde(default)]
    pub message_count: Option<u64>,
    #[serde(default)]
    pub pending_message_count: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl From<&PiState> for HarnessStatus {
    fn from(value: &PiState) -> Self {
        if value.is_streaming || value.is_compacting {
            Self::Busy
        } else {
            Self::Idle
        }
    }
}

async fn read_rpc_stdout(stdout: tokio::process::ChildStdout, inner: Arc<PiRpcInner>) {
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let read = match reader.read_until(b'\n', &mut buf).await {
            Ok(read) => read,
            Err(e) => {
                warn!("read Pi RPC stdout: {e}");
                break;
            }
        };
        if read == 0 {
            break;
        }
        if buf.last() == Some(&b'\n') {
            buf.pop();
        }
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        if buf.is_empty() {
            continue;
        }

        let value = match serde_json::from_slice::<Value>(&buf) {
            Ok(value) => value,
            Err(e) => {
                warn!("decode Pi RPC stdout line: {e}");
                continue;
            }
        };

        if value.get("type").and_then(Value::as_str) == Some("response") {
            match serde_json::from_value::<PiRpcResponse>(value.clone()) {
                Ok(response) => {
                    if let Some(id) = &response.id
                        && let Some(tx) = inner.pending.lock().await.remove(id)
                    {
                        let _ = tx.send(response);
                        continue;
                    }
                    push_event(&inner, value).await;
                }
                Err(e) => warn!("decode Pi RPC response: {e}"),
            }
        } else {
            push_event(&inner, value).await;
        }
    }

    let mut pending = inner.pending.lock().await;
    pending.clear();
}

async fn push_event(inner: &PiRpcInner, value: Value) {
    if value.get("type").and_then(Value::as_str) == Some("state")
        && let Ok(state) = serde_json::from_value::<PiState>(value.clone())
    {
        *inner.last_state.lock().await = Some(state);
    }

    let event_type = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    inner.events.lock().await.push(PiRpcEvent {
        event_type,
        raw: value,
    });
}

#[derive(Debug, Clone)]
struct PiTeamRecord {
    handle: TeamHandle,
    _client: PiRpcClient,
    state: PiState,
}

#[derive(Debug, Clone)]
struct PiAgentRecord {
    _handle: AgentHandle,
    client: PiRpcClient,
}

pub struct PiAdapter {
    config: PiConfig,
    teams: Mutex<HashMap<TeamId, PiTeamRecord>>,
    agents: Mutex<HashMap<AgentId, PiAgentRecord>>,
    bus: EventBus,
    store: EventStore,
    artifact_store: ArtifactStore,
}

impl PiAdapter {
    pub fn new(config: PiConfig) -> Self {
        Self {
            config,
            teams: Mutex::new(HashMap::new()),
            agents: Mutex::new(HashMap::new()),
            bus: EventBus::default(),
            store: EventStore::default(),
            artifact_store: ArtifactStore::default(),
        }
    }

    pub fn default_rpc() -> Self {
        Self::new(PiConfig::default())
    }

    pub fn with_event_store(mut self, store: EventStore) -> Self {
        self.store = store;
        self
    }

    pub fn with_artifact_store(mut self, store: ArtifactStore) -> Self {
        self.artifact_store = store;
        self
    }

    fn emit(&self, agent_id: &AgentId, kind: HarnessEventKind, payload: Value) {
        let event = HarnessEvent {
            timestamp: chrono::Utc::now().to_rfc3339(),
            kind,
            source: "pi".to_string(),
            agent_id: agent_id.clone(),
            payload,
        };
        self.bus.publish(event.clone());
        self.store.append(agent_id, event);
    }

    async fn team_record(&self, team_id: &TeamId) -> Result<PiTeamRecord, RuntimeError> {
        self.teams
            .lock()
            .await
            .get(team_id)
            .cloned()
            .ok_or_else(|| RuntimeError::AgentError(format!("unknown team: {}", team_id.0)))
    }

    async fn agent_record(&self, agent_id: &AgentId) -> Result<PiAgentRecord, RuntimeError> {
        self.agents
            .lock()
            .await
            .get(agent_id)
            .cloned()
            .ok_or_else(|| RuntimeError::AgentError(format!("unknown agent: {}", agent_id.0)))
    }

    async fn spawn_client_session(
        &self,
        parent_session: Option<String>,
    ) -> Result<(PiRpcClient, PiRpcResponse, PiState), RuntimeError> {
        let client = PiRpcClient::spawn(&self.config).await?;
        let response = client.new_session(parent_session).await?;
        let state = client.get_state().await.unwrap_or_default();
        Ok((client, response, state))
    }
}

impl Default for PiAdapter {
    fn default() -> Self {
        Self::default_rpc()
    }
}

#[async_trait]
impl HarnessAdapter for PiAdapter {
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
        let title = spec.title.clone().unwrap_or_else(|| spec.name.clone());
        let (client, response, state) = self.spawn_client_session(None).await?;
        let external_id = state
            .session_id
            .clone()
            .or_else(|| state.session_file.clone())
            .unwrap_or_else(|| {
                response
                    .id
                    .clone()
                    .unwrap_or_else(|| Uuid::now_v7().to_string())
            });

        let handle = TeamHandle {
            id: TeamId(format!("team_{}", Uuid::now_v7())),
            external_id,
            title,
            metadata: Some(json!({
                "harness": "pi",
                "newSession": response,
                "state": state,
            })),
        };

        self.teams.lock().await.insert(
            handle.id.clone(),
            PiTeamRecord {
                handle: handle.clone(),
                _client: client,
                state,
            },
        );

        Ok(handle)
    }

    async fn spawn_agent(&self, spec: SpawnSpec) -> Result<AgentHandle, RuntimeError> {
        let team = self.team_record(&spec.team_id).await?;
        let parent_session = team.state.session_file.clone();
        let (client, response, state) = self.spawn_client_session(parent_session).await?;
        let external_id = state
            .session_id
            .clone()
            .or_else(|| state.session_file.clone())
            .unwrap_or_else(|| {
                response
                    .id
                    .clone()
                    .unwrap_or_else(|| Uuid::now_v7().to_string())
            });

        let handle = AgentHandle {
            id: AgentId(format!("agent_{}", Uuid::now_v7())),
            team_id: spec.team_id,
            external_id,
            name: spec.name,
            agent: spec.agent.clone(),
            metadata: Some(json!({
                "harness": "pi",
                "newSession": response,
                "state": state,
                "teamExternalId": team.handle.external_id,
            })),
        };

        self.agents.lock().await.insert(
            handle.id.clone(),
            PiAgentRecord {
                _handle: handle.clone(),
                client,
            },
        );

        self.emit(
            &handle.id,
            HarnessEventKind::StatusChange {
                previous: None,
                current: HarnessStatus::Idle,
            },
            json!({
                "pi": {
                    "sessionId": &handle.external_id,
                    "event": "agent.spawned",
                }
            }),
        );

        if let Some(prompt) = spec.prompt {
            let message = AgentMessage {
                text: prompt,
                agent: spec.agent,
                model: spec.model,
                no_reply: false,
            };
            self.send_message(&handle.id, message, SendOptions::default())
                .await?;
        }

        Ok(handle)
    }

    async fn send_message(
        &self,
        agent_id: &AgentId,
        message: AgentMessage,
        options: SendOptions,
    ) -> Result<MessageId, RuntimeError> {
        let record = self.agent_record(agent_id).await?;
        let message_id = if options.interrupt {
            record.client.steer(message.text).await
        } else if message.no_reply {
            record.client.follow_up(message.text).await
        } else {
            record
                .client
                .prompt(message.text, Some(PiStreamingBehavior::FollowUp))
                .await
        }?;

        self.emit(
            agent_id,
            HarnessEventKind::StatusChange {
                previous: None,
                current: HarnessStatus::Busy,
            },
            json!({
                "pi": {
                    "sessionId": &record._handle.external_id,
                    "messageId": &message_id.0,
                    "event": "prompt.sent",
                }
            }),
        );

        Ok(message_id)
    }

    async fn wait(
        &self,
        targets: &[AgentId],
        timeout: Duration,
    ) -> Result<WaitResult, RuntimeError> {
        let deadline = Instant::now() + timeout;
        loop {
            let mut statuses = Vec::with_capacity(targets.len());
            let mut all_final = true;
            for target in targets {
                let status = self.status(target).await?;
                all_final &= status.is_final_for_wait();
                statuses.push(TargetStatus {
                    agent_id: target.clone(),
                    status,
                });
            }

            if all_final {
                for status in &statuses {
                    if status.status.is_final_for_wait() {
                        self.emit(
                            &status.agent_id,
                            HarnessEventKind::StatusChange {
                                previous: None,
                                current: status.status.clone(),
                            },
                            json!({ "pi": { "event": "wait.status" } }),
                        );
                        self.emit(
                            &status.agent_id,
                            HarnessEventKind::Completion {
                                status: status.status.clone(),
                            },
                            json!({ "pi": { "event": "wait.final" } }),
                        );
                    }
                }
                return Ok(WaitResult {
                    statuses,
                    timed_out: false,
                });
            }

            if Instant::now() >= deadline {
                return Ok(WaitResult {
                    statuses,
                    timed_out: true,
                });
            }

            sleep(self.config.poll_interval).await;
        }
    }

    async fn status(&self, target: &AgentId) -> Result<HarnessStatus, RuntimeError> {
        let record = self.agent_record(target).await?;
        Ok((&record.client.get_state().await?).into())
    }

    async fn terminate(
        &self,
        target: &AgentId,
        _mode: TerminationMode,
    ) -> Result<HarnessStatus, RuntimeError> {
        let record = self.agent_record(target).await?;
        let previous = self.status(target).await?;
        let _ = record.client.abort().await;
        self.emit(
            target,
            HarnessEventKind::StatusChange {
                previous: Some(previous.clone()),
                current: HarnessStatus::Idle,
            },
            json!({
                "pi": {
                    "sessionId": &record._handle.external_id,
                    "event": "terminate.status",
                }
            }),
        );
        self.emit(
            target,
            HarnessEventKind::Completion {
                status: HarnessStatus::Idle,
            },
            json!({
                "pi": {
                    "sessionId": &record._handle.external_id,
                    "event": "terminate.completion",
                }
            }),
        );
        Ok(HarnessStatus::Idle)
    }

    async fn artifacts(&self, target: &AgentId) -> Result<Vec<ArtifactRef>, RuntimeError> {
        let record = self.agent_record(target).await?;
        let messages = record.client.get_messages().await.unwrap_or(Value::Null);
        let events = record.client.events().await;
        let export = record.client.export_html(None).await.ok();

        let mut artifacts = vec![
            ArtifactRef {
                kind: "pi.messages".to_string(),
                target_id: target.clone(),
                payload: messages,
            },
            ArtifactRef {
                kind: "pi.events".to_string(),
                target_id: target.clone(),
                payload: serde_json::to_value(events).map_err(|e| {
                    RuntimeError::AgentError(format!("encode Pi event artifacts: {e}"))
                })?,
            },
        ];

        if let Some(export) = export {
            artifacts.push(ArtifactRef {
                kind: "pi.export_html".to_string(),
                target_id: target.clone(),
                payload: export,
            });
        }

        for artifact in artifacts.iter().cloned() {
            self.artifact_store.append(artifact);
        }
        Ok(artifacts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_behavior_serializes_pi_camel_case() {
        assert_eq!(
            serde_json::to_value(PiStreamingBehavior::FollowUp).unwrap(),
            Value::String("followUp".to_string())
        );
        assert_eq!(
            serde_json::to_value(PiStreamingBehavior::Steer).unwrap(),
            Value::String("steer".to_string())
        );
    }

    #[test]
    fn response_decodes_request_id_and_payload() {
        let response: PiRpcResponse = serde_json::from_value(json!({
            "id": "req-1",
            "type": "response",
            "command": "get_state",
            "success": true,
            "data": {
                "sessionId": "session-1",
                "isStreaming": false
            }
        }))
        .unwrap();

        assert_eq!(response.id.as_deref(), Some("req-1"));
        assert_eq!(response.command, "get_state");
        assert!(response.success);
        assert_eq!(response.data.unwrap()["sessionId"], "session-1");
    }

    #[test]
    fn pi_state_maps_busy_when_streaming_or_compacting() {
        let streaming = PiState {
            is_streaming: true,
            ..PiState::default()
        };
        let compacting = PiState {
            is_compacting: true,
            ..PiState::default()
        };
        let idle = PiState::default();

        assert_eq!(HarnessStatus::from(&streaming), HarnessStatus::Busy);
        assert_eq!(HarnessStatus::from(&compacting), HarnessStatus::Busy);
        assert_eq!(HarnessStatus::from(&idle), HarnessStatus::Idle);
    }

    #[test]
    fn event_preserves_raw_unknown_json() {
        let raw = json!({"type": "message_update", "message": {"id": "m1"}, "extra": 1});
        let event = PiRpcEvent {
            event_type: raw["type"].as_str().unwrap().to_string(),
            raw: raw.clone(),
        };

        assert_eq!(event.event_type, "message_update");
        assert_eq!(event.raw, raw);
    }

    #[test]
    fn get_state_response_data_decodes_pi_state_shape() {
        let state: PiState = serde_json::from_value(json!({
            "model": {"id": "x"},
            "thinkingLevel": "medium",
            "isStreaming": true,
            "isCompacting": false,
            "sessionFile": "/tmp/session.jsonl",
            "sessionId": "abc123",
            "sessionName": "feature",
            "messageCount": 5,
            "pendingMessageCount": 1,
            "futureField": "kept"
        }))
        .unwrap();

        assert_eq!(state.thinking_level.as_deref(), Some("medium"));
        assert!(state.is_streaming);
        assert_eq!(state.session_id.as_deref(), Some("abc123"));
        assert_eq!(state.extra["futureField"], "kept");
    }
}
