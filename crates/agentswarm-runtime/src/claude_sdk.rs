//! Minimal Claude Agent SDK direct-session harness adapter.
//!
//! The adapter talks to a small JSONL sidecar over stdio. Requests are
//! `{"id","method","params"}` objects, responses echo `id` with either
//! `result` or `error`, and all non-response objects are retained as raw
//! events so the sidecar can evolve without losing observability.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, Notify, oneshot};
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use crate::error::RuntimeError;
use crate::events::{EventBus, EventStore, HarnessEvent, HarnessEventKind};
use crate::harness::{
    AgentHandle, AgentId, AgentMessage, ArtifactRef, ArtifactStore, HarnessAdapter, HarnessStatus,
    MessageId, SendOptions, SpawnSpec, TargetStatus, TeamHandle, TeamId, TeamSpec, TerminationMode,
    WaitResult,
};

type PendingResponses = HashMap<String, oneshot::Sender<Result<Value, String>>>;

#[derive(Debug, Clone)]
pub struct ClaudeSdkConfig {
    pub program: String,
    pub args: Vec<String>,
    pub current_dir: Option<PathBuf>,
    pub env: HashMap<String, String>,
    pub poll_interval: Duration,
}

impl Default for ClaudeSdkConfig {
    fn default() -> Self {
        Self {
            program: "claude-agent-sdk-sidecar".to_string(),
            args: vec!["direct-session".to_string(), "--stdio".to_string()],
            current_dir: None,
            env: HashMap::new(),
            poll_interval: Duration::from_millis(250),
        }
    }
}

#[derive(Clone)]
pub struct ClaudeSdkClient {
    inner: Arc<ClaudeSdkClientInner>,
    child: Option<Arc<Mutex<Child>>>,
}

struct ClaudeSdkClientInner {
    writer: Mutex<Box<dyn AsyncWrite + Send + Unpin>>,
    pending: Mutex<PendingResponses>,
    state: ClaudeSdkState,
    next_id: AtomicU64,
    changed: Notify,
}

#[derive(Debug, Default)]
struct ClaudeSdkState {
    events: Mutex<Vec<ClaudeSdkEvent>>,
    statuses: Mutex<HashMap<String, HarnessStatus>>,
    artifacts: Mutex<HashMap<String, Vec<Value>>>,
}

impl ClaudeSdkClient {
    pub async fn spawn(config: &ClaudeSdkConfig) -> Result<Self, RuntimeError> {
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
            .map_err(|e| RuntimeError::AgentError(format!("spawn Claude SDK sidecar: {e}")))?;
        let stdout = child.stdout.take().ok_or_else(|| {
            RuntimeError::AgentError("Claude SDK sidecar stdout unavailable".into())
        })?;
        let stdin = child.stdin.take().ok_or_else(|| {
            RuntimeError::AgentError("Claude SDK sidecar stdin unavailable".into())
        })?;

        Ok(Self::from_parts(stdout, stdin, Some(child)))
    }

    pub fn from_parts<R, W>(reader: R, writer: W, child: Option<Child>) -> Self
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        Self::from_bufread(BufReader::new(reader), writer, child)
    }

    fn from_bufread<R, W>(reader: R, writer: W, child: Option<Child>) -> Self
    where
        R: AsyncBufRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let inner = Arc::new(ClaudeSdkClientInner {
            writer: Mutex::new(Box::new(writer)),
            pending: Mutex::new(HashMap::new()),
            state: ClaudeSdkState::default(),
            next_id: AtomicU64::new(1),
            changed: Notify::new(),
        });
        tokio::spawn(read_loop(reader, inner.clone()));
        Self {
            inner,
            child: child.map(|child| Arc::new(Mutex::new(child))),
        }
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, RuntimeError> {
        let id = format!(
            "claude_req_{}",
            self.inner.next_id.fetch_add(1, Ordering::Relaxed)
        );
        let (sender, receiver) = oneshot::channel();
        self.inner.pending.lock().await.insert(id.clone(), sender);
        let message = json!({
            "id": id,
            "method": method,
            "params": params,
        });

        if let Err(error) = self.write_json(message).await {
            self.inner.pending.lock().await.remove(&id);
            return Err(error);
        }

        receiver
            .await
            .map_err(|_| RuntimeError::AgentError(format!("{method} response channel closed")))?
            .map_err(RuntimeError::AgentError)
    }

    pub async fn create_team(
        &self,
        params: ClaudeCreateTeamParams,
    ) -> Result<ClaudeSession, RuntimeError> {
        decode_session(
            self.request(
                "team/create",
                serde_json::to_value(params).map_err(encode_error)?,
            )
            .await?,
            "team/create",
        )
    }

    pub async fn spawn_agent(
        &self,
        params: ClaudeSpawnAgentParams,
    ) -> Result<ClaudeSession, RuntimeError> {
        decode_session(
            self.request(
                "agent/spawn",
                serde_json::to_value(params).map_err(encode_error)?,
            )
            .await?,
            "agent/spawn",
        )
    }

    pub async fn send_message(
        &self,
        params: ClaudeSendMessageParams,
    ) -> Result<ClaudeMessage, RuntimeError> {
        decode_message(
            self.request(
                "message/send",
                serde_json::to_value(params).map_err(encode_error)?,
            )
            .await?,
            "message/send",
        )
    }

    pub async fn wait(
        &self,
        session_ids: &[String],
        timeout: Duration,
    ) -> Result<Vec<ClaudeTargetStatus>, RuntimeError> {
        let value = self
            .request(
                "agent/wait",
                json!({
                    "sessionIds": session_ids,
                    "timeoutMs": timeout.as_millis() as u64,
                }),
            )
            .await?;
        let statuses = decode_target_statuses(value, "agent/wait")?;
        {
            let mut cached = self.inner.state.statuses.lock().await;
            for status in &statuses {
                cached.insert(status.session_id.clone(), status.status.clone());
            }
        }
        Ok(statuses)
    }

    pub async fn status(&self, session_id: &str) -> Result<HarnessStatus, RuntimeError> {
        if let Some(status) = self
            .inner
            .state
            .statuses
            .lock()
            .await
            .get(session_id)
            .cloned()
        {
            return Ok(status);
        }
        let value = self
            .request("agent/status", json!({"sessionId": session_id}))
            .await?;
        let status = decode_status(value, "agent/status")?;
        self.inner
            .state
            .statuses
            .lock()
            .await
            .insert(session_id.to_string(), status.clone());
        Ok(status)
    }

    pub async fn terminate(
        &self,
        session_id: &str,
        mode: TerminationMode,
    ) -> Result<HarnessStatus, RuntimeError> {
        let value = self
            .request(
                "agent/terminate",
                json!({
                    "sessionId": session_id,
                    "mode": mode,
                }),
            )
            .await?;
        decode_status(value, "agent/terminate")
    }

    pub async fn artifacts(&self, session_id: &str) -> Result<Vec<Value>, RuntimeError> {
        let value = self
            .request("agent/artifacts", json!({"sessionId": session_id}))
            .await?;
        let mut artifacts = self
            .inner
            .state
            .artifacts
            .lock()
            .await
            .get(session_id)
            .cloned()
            .unwrap_or_default();
        artifacts.extend(decode_artifacts(value, "agent/artifacts")?);
        Ok(artifacts)
    }

    pub async fn raw_events(&self) -> Vec<ClaudeSdkEvent> {
        self.inner.state.events.lock().await.clone()
    }

    pub async fn wait_for_idle(
        &self,
        session_id: &str,
        timeout: Duration,
    ) -> Result<Option<HarnessStatus>, RuntimeError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self
                .inner
                .state
                .statuses
                .lock()
                .await
                .get(session_id)
                .cloned()
                && status.is_final_for_wait()
            {
                return Ok(Some(status));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            tokio::select! {
                _ = self.inner.changed.notified() => {}
                _ = sleep(remaining.min(Duration::from_millis(100))) => {}
            }
        }
    }

    async fn write_json(&self, message: Value) -> Result<(), RuntimeError> {
        let line = serde_json::to_vec(&message)
            .map_err(|e| RuntimeError::AgentError(format!("encode Claude SDK request: {e}")))?;
        let mut writer = self.inner.writer.lock().await;
        writer
            .write_all(&line)
            .await
            .map_err(|e| RuntimeError::AgentError(format!("write Claude SDK request: {e}")))?;
        writer
            .write_all(b"\n")
            .await
            .map_err(|e| RuntimeError::AgentError(format!("write Claude SDK newline: {e}")))?;
        writer
            .flush()
            .await
            .map_err(|e| RuntimeError::AgentError(format!("flush Claude SDK request: {e}")))?;
        Ok(())
    }
}

impl Drop for ClaudeSdkClient {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            tokio::spawn(async move {
                let mut child = child.lock().await;
                let _ = child.kill().await;
            });
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCreateTeamParams {
    pub name: String,
    pub title: Option<String>,
    pub permission: Option<Value>,
    pub workspace_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSpawnAgentParams {
    pub team_session_id: String,
    pub name: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub prompt: Option<String>,
    pub permission: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSendMessageParams {
    pub session_id: String,
    pub text: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub no_reply: bool,
    pub interrupt: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSession {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeMessage {
    pub id: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClaudeTargetStatus {
    pub session_id: String,
    pub status: HarnessStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClaudeSdkEvent {
    pub kind: String,
    pub raw: Value,
}

#[derive(Debug, Clone)]
struct ClaudeTeamRecord {
    handle: TeamHandle,
}

#[derive(Debug, Clone)]
struct ClaudeAgentRecord {
    handle: AgentHandle,
    last_message_id: Option<String>,
}

pub struct ClaudeSdkAdapter {
    client: ClaudeSdkClient,
    teams: Mutex<HashMap<TeamId, ClaudeTeamRecord>>,
    agents: Mutex<HashMap<AgentId, ClaudeAgentRecord>>,
    bus: EventBus,
    store: EventStore,
    artifact_store: ArtifactStore,
    poll_interval: Duration,
}

impl ClaudeSdkAdapter {
    pub async fn spawn(config: ClaudeSdkConfig) -> Result<Self, RuntimeError> {
        Ok(Self::new(ClaudeSdkClient::spawn(&config).await?)
            .with_poll_interval(config.poll_interval))
    }

    pub async fn spawn_default() -> Result<Self, RuntimeError> {
        Self::spawn(ClaudeSdkConfig::default()).await
    }

    pub fn new(client: ClaudeSdkClient) -> Self {
        Self {
            client,
            teams: Mutex::new(HashMap::new()),
            agents: Mutex::new(HashMap::new()),
            bus: EventBus::default(),
            store: EventStore::default(),
            artifact_store: ArtifactStore::default(),
            poll_interval: Duration::from_millis(250),
        }
    }

    pub fn client(&self) -> &ClaudeSdkClient {
        &self.client
    }

    pub fn with_poll_interval(mut self, poll_interval: Duration) -> Self {
        self.poll_interval = poll_interval;
        self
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
            source: "claude_sdk".to_string(),
            agent_id: agent_id.clone(),
            payload,
        };
        self.bus.publish(event.clone());
        self.store.append(agent_id, event);
    }

    async fn team_record(&self, team_id: &TeamId) -> Result<ClaudeTeamRecord, RuntimeError> {
        self.teams
            .lock()
            .await
            .get(team_id)
            .cloned()
            .ok_or_else(|| RuntimeError::AgentError(format!("unknown team: {}", team_id.0)))
    }

    async fn agent_record(&self, agent_id: &AgentId) -> Result<ClaudeAgentRecord, RuntimeError> {
        self.agents
            .lock()
            .await
            .get(agent_id)
            .cloned()
            .ok_or_else(|| RuntimeError::AgentError(format!("unknown agent: {}", agent_id.0)))
    }

    async fn set_last_message(&self, agent_id: &AgentId, message_id: String) {
        if let Some(record) = self.agents.lock().await.get_mut(agent_id) {
            record.last_message_id = Some(message_id);
        }
    }
}

#[async_trait]
impl HarnessAdapter for ClaudeSdkAdapter {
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
        let session = self
            .client
            .create_team(ClaudeCreateTeamParams {
                name: spec.name,
                title: Some(title.clone()),
                permission: spec.permission,
                workspace_id: spec.workspace_id,
            })
            .await?;
        let handle = TeamHandle {
            id: TeamId(format!("team_{}", Uuid::now_v7())),
            external_id: session.id.clone(),
            title,
            metadata: Some(json!({
                "harness": "claude_sdk",
                "claude": session,
            })),
        };
        self.teams.lock().await.insert(
            handle.id.clone(),
            ClaudeTeamRecord {
                handle: handle.clone(),
            },
        );
        Ok(handle)
    }

    async fn spawn_agent(&self, spec: SpawnSpec) -> Result<AgentHandle, RuntimeError> {
        let team = self.team_record(&spec.team_id).await?;
        let session = self
            .client
            .spawn_agent(ClaudeSpawnAgentParams {
                team_session_id: team.handle.external_id.clone(),
                name: spec.name.clone(),
                agent: spec.agent.clone(),
                model: spec.model.as_ref().map(|model| model.model_id.clone()),
                provider: spec.model.as_ref().map(|model| model.provider_id.clone()),
                prompt: spec.prompt.clone(),
                permission: spec.permission,
            })
            .await?;
        let handle = AgentHandle {
            id: AgentId(format!("agent_{}", Uuid::now_v7())),
            team_id: spec.team_id,
            external_id: session.id.clone(),
            name: spec.name,
            agent: spec.agent,
            metadata: Some(json!({
                "harness": "claude_sdk",
                "teamExternalId": team.handle.external_id,
                "claude": session,
            })),
        };
        self.agents.lock().await.insert(
            handle.id.clone(),
            ClaudeAgentRecord {
                handle: handle.clone(),
                last_message_id: None,
            },
        );

        self.emit(
            &handle.id,
            HarnessEventKind::StatusChange {
                previous: None,
                current: HarnessStatus::Idle,
            },
            json!({
                "claude_sdk": {
                    "sessionId": &handle.external_id,
                    "event": "agent.spawned",
                }
            }),
        );

        Ok(handle)
    }

    async fn send_message(
        &self,
        agent_id: &AgentId,
        message: AgentMessage,
        options: SendOptions,
    ) -> Result<MessageId, RuntimeError> {
        let record = self.agent_record(agent_id).await?;
        let response = self
            .client
            .send_message(ClaudeSendMessageParams {
                session_id: record.handle.external_id.clone(),
                text: message.text,
                agent: message.agent,
                model: message.model.as_ref().map(|model| model.model_id.clone()),
                provider: message
                    .model
                    .as_ref()
                    .map(|model| model.provider_id.clone()),
                no_reply: message.no_reply,
                interrupt: options.interrupt,
            })
            .await?;
        self.set_last_message(agent_id, response.id.clone()).await;

        self.emit(
            agent_id,
            HarnessEventKind::StatusChange {
                previous: None,
                current: HarnessStatus::Busy,
            },
            json!({
                "claude_sdk": {
                    "sessionId": &record.handle.external_id,
                    "messageId": &response.id,
                    "event": "prompt.sent",
                }
            }),
        );

        Ok(MessageId(response.id))
    }

    async fn wait(
        &self,
        targets: &[AgentId],
        timeout: Duration,
    ) -> Result<WaitResult, RuntimeError> {
        let records = records_for_targets(self, targets).await?;
        let session_ids = records
            .iter()
            .map(|record| record.handle.external_id.clone())
            .collect::<Vec<_>>();
        if let Ok(client_statuses) = self.client.wait(&session_ids, timeout).await {
            let statuses: Vec<TargetStatus> = client_statuses
                .into_iter()
                .zip(targets.iter())
                .map(|(status, target)| TargetStatus {
                    agent_id: target.clone(),
                    status: status.status.clone(),
                })
                .collect();
            let timed_out = statuses.iter().any(|s| !s.status.is_final_for_wait());
            for status in &statuses {
                if status.status.is_final_for_wait() {
                    self.emit(
                        &status.agent_id,
                        HarnessEventKind::StatusChange {
                            previous: None,
                            current: status.status.clone(),
                        },
                        json!({ "claude_sdk": { "event": "wait.status" } }),
                    );
                    self.emit(
                        &status.agent_id,
                        HarnessEventKind::Completion {
                            status: status.status.clone(),
                        },
                        json!({ "claude_sdk": { "event": "wait.final" } }),
                    );
                }
            }
            return Ok(WaitResult {
                timed_out,
                statuses,
            });
        }

        let deadline = Instant::now() + timeout;
        loop {
            let mut statuses = Vec::with_capacity(records.len());
            let mut all_final = !records.is_empty();
            for (target, record) in targets.iter().zip(records.iter()) {
                let status = self.client.status(&record.handle.external_id).await?;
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
                            json!({ "claude_sdk": { "event": "wait.status" } }),
                        );
                        self.emit(
                            &status.agent_id,
                            HarnessEventKind::Completion {
                                status: status.status.clone(),
                            },
                            json!({ "claude_sdk": { "event": "wait.final" } }),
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
            sleep(self.poll_interval).await;
        }
    }

    async fn status(&self, target: &AgentId) -> Result<HarnessStatus, RuntimeError> {
        let record = self.agent_record(target).await?;
        self.client.status(&record.handle.external_id).await
    }

    async fn terminate(
        &self,
        target: &AgentId,
        mode: TerminationMode,
    ) -> Result<HarnessStatus, RuntimeError> {
        let record = self.agent_record(target).await?;
        let previous = self.status(target).await?;
        let status = self
            .client
            .terminate(&record.handle.external_id, mode)
            .await?;
        self.emit(
            target,
            HarnessEventKind::StatusChange {
                previous: Some(previous),
                current: status.clone(),
            },
            json!({
                "claude_sdk": {
                    "sessionId": &record.handle.external_id,
                    "event": "terminate.status",
                }
            }),
        );
        self.emit(
            target,
            HarnessEventKind::Completion {
                status: status.clone(),
            },
            json!({
                "claude_sdk": {
                    "sessionId": &record.handle.external_id,
                    "event": "terminate.completion",
                }
            }),
        );
        Ok(status)
    }

    async fn artifacts(&self, target: &AgentId) -> Result<Vec<ArtifactRef>, RuntimeError> {
        let record = self.agent_record(target).await?;
        let mut artifacts = self
            .client
            .artifacts(&record.handle.external_id)
            .await?
            .into_iter()
            .map(|payload| ArtifactRef {
                kind: "claude_sdk.artifact".to_string(),
                target_id: target.clone(),
                payload,
            })
            .collect::<Vec<_>>();
        artifacts.push(ArtifactRef {
            kind: "claude_sdk.raw_events".to_string(),
            target_id: target.clone(),
            payload: serde_json::to_value(self.client.raw_events().await).map_err(encode_error)?,
        });
        for artifact in artifacts.iter().cloned() {
            self.artifact_store.append(artifact);
        }
        Ok(artifacts)
    }
}

async fn records_for_targets(
    adapter: &ClaudeSdkAdapter,
    targets: &[AgentId],
) -> Result<Vec<ClaudeAgentRecord>, RuntimeError> {
    let mut records = Vec::with_capacity(targets.len());
    for target in targets {
        records.push(adapter.agent_record(target).await?);
    }
    Ok(records)
}

async fn read_loop<R>(mut reader: R, inner: Arc<ClaudeSdkClientInner>)
where
    R: AsyncBufRead + Send + Unpin + 'static,
{
    let mut line = String::new();
    let mut close_reason = "Claude SDK sidecar transport closed".to_string();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim_end();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(message) => handle_message(message, &inner).await,
                    Err(error) => {
                        tracing::debug!(?error, raw = %trimmed, "invalid Claude SDK JSONL")
                    }
                }
            }
            Err(error) => {
                tracing::debug!(?error, "Claude SDK read loop stopped");
                close_reason = format!("Claude SDK read loop stopped: {error}");
                break;
            }
        }
    }
    fail_pending_requests(&inner, close_reason).await;
}

async fn handle_message(message: Value, inner: &Arc<ClaudeSdkClientInner>) {
    if let Some(id) = message.get("id").and_then(request_id_key)
        && (message.get("result").is_some() || message.get("error").is_some())
    {
        let result = if let Some(error) = message.get("error") {
            Err(format!("Claude SDK sidecar error for {id}: {error}"))
        } else {
            Ok(message.get("result").cloned().unwrap_or(Value::Null))
        };
        if let Some(sender) = inner.pending.lock().await.remove(&id) {
            let _ = sender.send(result);
            return;
        }
    }
    record_event(message, inner).await;
}

async fn fail_pending_requests(inner: &ClaudeSdkClientInner, reason: String) {
    let mut pending = inner.pending.lock().await;
    for (_, sender) in pending.drain() {
        let _ = sender.send(Err(reason.clone()));
    }
}

async fn record_event(message: Value, inner: &Arc<ClaudeSdkClientInner>) {
    if let Some(session_id) = extract_session_id(&message) {
        if let Some(status) = event_field(&message, "status")
            .or_else(|| event_field(&message, "state"))
            .map(parse_status)
        {
            inner
                .state
                .statuses
                .lock()
                .await
                .insert(session_id.to_string(), status);
            inner.changed.notify_waiters();
        }

        if is_artifact_event(&message) {
            inner
                .state
                .artifacts
                .lock()
                .await
                .entry(session_id.to_string())
                .or_default()
                .push(message.clone());
        }
    }

    inner.state.events.lock().await.push(ClaudeSdkEvent {
        kind: event_kind(&message),
        raw: message,
    });
}

fn decode_session(value: Value, method: &str) -> Result<ClaudeSession, RuntimeError> {
    let value = value.get("session").cloned().unwrap_or(value);
    serde_json::from_value(value)
        .map_err(|e| RuntimeError::AgentError(format!("decode {method} session: {e}")))
}

fn decode_message(value: Value, method: &str) -> Result<ClaudeMessage, RuntimeError> {
    let value = value.get("message").cloned().unwrap_or(value);
    serde_json::from_value(value)
        .map_err(|e| RuntimeError::AgentError(format!("decode {method} message: {e}")))
}

fn decode_target_statuses(
    value: Value,
    method: &str,
) -> Result<Vec<ClaudeTargetStatus>, RuntimeError> {
    let statuses = value
        .get("statuses")
        .and_then(Value::as_array)
        .ok_or_else(|| RuntimeError::AgentError(format!("{method} missing statuses")))?;
    statuses
        .iter()
        .map(|status| {
            let session_id = status
                .get("sessionId")
                .or_else(|| status.get("session_id"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    RuntimeError::AgentError(format!("{method} status missing sessionId"))
                })?;
            Ok(ClaudeTargetStatus {
                session_id: session_id.to_string(),
                status: parse_status(status.get("status").unwrap_or(&Value::Null)),
            })
        })
        .collect()
}

fn decode_status(value: Value, method: &str) -> Result<HarnessStatus, RuntimeError> {
    value.get("status").map(parse_status).ok_or_else(|| {
        RuntimeError::AgentError(format!("{method} missing status in response: {value}"))
    })
}

fn decode_artifacts(value: Value, method: &str) -> Result<Vec<Value>, RuntimeError> {
    value
        .get("artifacts")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| RuntimeError::AgentError(format!("{method} missing artifacts")))
}

fn parse_status(value: &Value) -> HarnessStatus {
    match value
        .as_str()
        .or_else(|| value.get("type").and_then(Value::as_str))
    {
        Some("idle" | "completed" | "complete" | "done") => HarnessStatus::Idle,
        Some("busy" | "running" | "in_progress" | "inProgress" | "streaming") => {
            HarnessStatus::Busy
        }
        Some("not_found" | "notFound" | "missing") => HarnessStatus::NotFound,
        Some("retry") => HarnessStatus::Retry {
            attempt: value.get("attempt").and_then(Value::as_u64).unwrap_or(0),
            message: value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            next: value.get("next").and_then(Value::as_u64).unwrap_or(0),
        },
        Some(other) => HarnessStatus::Unknown(other.to_string()),
        None => HarnessStatus::Unknown(value.to_string()),
    }
}

fn event_kind(value: &Value) -> String {
    event_field(value, "type")
        .or_else(|| event_field(value, "event"))
        .or_else(|| event_field(value, "method"))
        .or_else(|| event_field(value, "kind"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string()
}

fn extract_session_id(value: &Value) -> Option<&str> {
    event_field(value, "sessionId")
        .or_else(|| event_field(value, "session_id"))
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .get("session")
                .and_then(|session| session.get("id"))
                .and_then(Value::as_str)
        })
}

fn event_field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value
        .get(key)
        .or_else(|| value.get("params").and_then(|params| params.get(key)))
}

fn is_artifact_event(value: &Value) -> bool {
    let kind = event_kind(value);
    kind.contains("artifact")
        || kind.contains("file")
        || kind.contains("diff")
        || event_field(value, "artifact").is_some()
}

fn request_id_key(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| value.as_i64().map(|id| id.to_string()))
}

fn encode_error(error: serde_json::Error) -> RuntimeError {
    RuntimeError::AgentError(format!("encode Claude SDK JSON: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::ModelRef;
    use tokio::io::{AsyncWriteExt, duplex, split};

    #[tokio::test]
    async fn client_correlates_responses_and_preserves_raw_events() {
        let (client_io, server_io) = duplex(16 * 1024);
        let (client_read, client_write) = split(client_io);
        let client = ClaudeSdkClient::from_parts(client_read, client_write, None);

        tokio::spawn(async move {
            let (server_read, mut server_write) = split(server_io);
            let mut lines = BufReader::new(server_read).lines();
            let request: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(request["method"], "agent/status");
            server_write
                .write_all(
                    format!(
                        "{}\n",
                        json!({
                            "method": "session/status",
                            "params": {
                                "sessionId": "session_1",
                                "status": "busy"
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
                        json!({"id": request["id"], "result": {"status": "idle"}})
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });

        let status = client.status("session_1").await.unwrap();
        assert_eq!(status, HarnessStatus::Idle);
        let events = client.raw_events().await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "session/status");
        assert_eq!(events[0].raw["params"]["sessionId"], "session_1");
    }

    #[tokio::test]
    async fn client_fails_pending_request_when_sidecar_closes() {
        let (client_io, server_io) = duplex(16 * 1024);
        let (client_read, client_write) = split(client_io);
        let client = ClaudeSdkClient::from_parts(client_read, client_write, None);

        tokio::spawn(async move {
            let (server_read, _server_write) = split(server_io);
            let mut lines = BufReader::new(server_read).lines();
            let _ = lines.next_line().await.unwrap();
        });

        let result = tokio::time::timeout(
            Duration::from_secs(1),
            client.request("agent/status", json!({"sessionId": "missing"})),
        )
        .await
        .unwrap();

        let error = result.unwrap_err().to_string();
        assert!(error.contains("Claude SDK sidecar transport closed"));
    }

    #[tokio::test]
    async fn adapter_maps_harness_calls_to_sidecar_rpc() {
        let (client_io, server_io) = duplex(32 * 1024);
        let (client_read, client_write) = split(client_io);
        let adapter =
            ClaudeSdkAdapter::new(ClaudeSdkClient::from_parts(client_read, client_write, None))
                .with_poll_interval(Duration::from_millis(1));

        tokio::spawn(async move {
            let (server_read, mut server_write) = split(server_io);
            let mut lines = BufReader::new(server_read).lines();

            while let Some(line) = lines.next_line().await.unwrap() {
                let request: Value = serde_json::from_str(&line).unwrap();
                match request["method"].as_str().unwrap() {
                    "team/create" => {
                        assert_eq!(request["params"]["workspaceId"], "/tmp/work");
                        server_write
                            .write_all(
                                format!(
                                    "{}\n",
                                    json!({"id": request["id"], "result": {"session": {"id": "team_session", "title": "Team"}}})
                                )
                                .as_bytes(),
                            )
                            .await
                            .unwrap();
                    }
                    "agent/spawn" => {
                        assert_eq!(request["params"]["teamSessionId"], "team_session");
                        assert_eq!(request["params"]["provider"], "anthropic");
                        server_write
                            .write_all(
                                format!(
                                    "{}\n",
                                    json!({"id": request["id"], "result": {"session": {"id": "agent_session", "status": "idle"}}})
                                )
                                .as_bytes(),
                            )
                            .await
                            .unwrap();
                    }
                    "message/send" => {
                        assert_eq!(request["params"]["sessionId"], "agent_session");
                        assert_eq!(request["params"]["text"], "do work");
                        server_write
                            .write_all(
                                format!(
                                    "{}\n",
                                    json!({"id": request["id"], "result": {"message": {"id": "msg_1"}}})
                                )
                                .as_bytes(),
                            )
                            .await
                            .unwrap();
                    }
                    "agent/wait" => {
                        server_write
                            .write_all(
                                format!(
                                    "{}\n",
                                    json!({"id": request["id"], "result": {"statuses": [{"sessionId": "agent_session", "status": "idle"}]}})
                                )
                                .as_bytes(),
                            )
                            .await
                            .unwrap();
                    }
                    "agent/status" => {
                        server_write
                            .write_all(
                                format!(
                                    "{}\n",
                                    json!({"id": request["id"], "result": {"status": "busy"}})
                                )
                                .as_bytes(),
                            )
                            .await
                            .unwrap();
                    }
                    "agent/terminate" => {
                        server_write
                            .write_all(
                                format!(
                                    "{}\n",
                                    json!({"id": request["id"], "result": {"status": "idle"}})
                                )
                                .as_bytes(),
                            )
                            .await
                            .unwrap();
                    }
                    "agent/artifacts" => {
                        server_write
                            .write_all(
                                format!(
                                    "{}\n",
                                    json!({
                                        "method": "artifact",
                                        "params": {
                                            "sessionId": "agent_session",
                                            "artifact": {"path": "a.txt"}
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
                                    json!({"id": request["id"], "result": {"artifacts": [{"kind": "transcript", "entries": []}]}})
                                )
                                .as_bytes(),
                            )
                            .await
                            .unwrap();
                    }
                    other => panic!("unexpected method {other}"),
                }
            }
        });

        let team = adapter
            .create_team(TeamSpec {
                name: "team".into(),
                title: Some("Team".into()),
                permission: None,
                workspace_id: Some("/tmp/work".into()),
            })
            .await
            .unwrap();
        let agent = adapter
            .spawn_agent(SpawnSpec {
                team_id: team.id,
                name: "worker".into(),
                agent: Some("reviewer".into()),
                model: Some(ModelRef {
                    provider_id: "anthropic".into(),
                    model_id: "claude-sonnet-4-5".into(),
                }),
                prompt: None,
                permission: None,
            })
            .await
            .unwrap();
        let message = adapter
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
            .unwrap();
        assert_eq!(message.0, "msg_1");
        let wait = adapter
            .wait(std::slice::from_ref(&agent.id), Duration::from_secs(1))
            .await
            .unwrap();
        assert!(!wait.timed_out);
        assert_eq!(wait.statuses[0].status, HarnessStatus::Idle);
        assert_eq!(
            adapter.status(&agent.id).await.unwrap(),
            HarnessStatus::Idle
        );
        assert_eq!(
            adapter
                .terminate(&agent.id, TerminationMode::Cooperative)
                .await
                .unwrap(),
            HarnessStatus::Idle
        );
        let artifacts = adapter.artifacts(&agent.id).await.unwrap();
        assert_eq!(artifacts[0].kind, "claude_sdk.artifact");
        assert_eq!(artifacts[1].kind, "claude_sdk.artifact");
        assert_eq!(artifacts[2].kind, "claude_sdk.raw_events");
    }

    #[test]
    fn parse_status_accepts_common_sidecar_shapes() {
        assert_eq!(parse_status(&json!("idle")), HarnessStatus::Idle);
        assert_eq!(
            parse_status(&json!({"type": "running"})),
            HarnessStatus::Busy
        );
        assert_eq!(
            parse_status(&json!({"type": "retry", "attempt": 2, "message": "rate", "next": 10})),
            HarnessStatus::Retry {
                attempt: 2,
                message: "rate".into(),
                next: 10
            }
        );
    }
}
