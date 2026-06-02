//! Minimal Codex app-server harness adapter.
//!
//! Codex app-server speaks line-delimited JSON-RPC over stdio. This module
//! keeps the protocol surface intentionally small and stores unknown events as
//! raw JSON so the adapter remains useful while the app-server API evolves.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, Notify, oneshot};
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use crate::error::RuntimeError;
use crate::events::{EventBus, EventStore, FileChangeKind, HarnessEvent, HarnessEventKind};
use crate::harness::{
    AgentHandle, AgentId, AgentMessage, ArtifactRef, ArtifactStore, HarnessAdapter, HarnessStatus,
    MessageId, SendOptions, SpawnSpec, TargetStatus, TeamHandle, TeamId, TeamSpec, TerminationMode,
    WaitResult,
};

type PendingResponses = HashMap<String, oneshot::Sender<Result<Value, String>>>;

#[derive(Debug, Clone, Default)]
pub struct CodexAppServerSpawnOptions {
    pub bin: Option<String>,
    pub args: Vec<String>,
}

pub struct CodexAppServerClient {
    inner: Arc<CodexAppServerClientInner>,
    child: Option<Arc<Mutex<Child>>>,
}

struct CodexAppServerClientInner {
    writer: Mutex<Box<dyn AsyncWrite + Send + Unpin>>,
    pending: Mutex<PendingResponses>,
    state: CodexAppServerState,
    next_id: AtomicU64,
    completed: Notify,
}

#[derive(Debug, Default)]
struct CodexAppServerState {
    notifications: Mutex<Vec<Value>>,
    thread_statuses: Mutex<HashMap<String, HarnessStatus>>,
    active_turns: Mutex<HashMap<String, String>>,
    completed_turns: Mutex<HashMap<String, Vec<String>>>,
    artifacts: Mutex<HashMap<String, Vec<Value>>>,
}

impl CodexAppServerClient {
    pub async fn spawn() -> Result<Self, RuntimeError> {
        Self::spawn_with_options(CodexAppServerSpawnOptions::default()).await
    }

    pub async fn spawn_with_options(
        options: CodexAppServerSpawnOptions,
    ) -> Result<Self, RuntimeError> {
        let bin = options.bin.as_deref().unwrap_or("codex");
        let mut command = Command::new(bin);
        command.arg("app-server");
        if options.args.is_empty() {
            command.args(["--listen", "stdio://"]);
        } else {
            command.args(options.args);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());

        let mut child = command
            .spawn()
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => RuntimeError::AgentError(format!(
                    "codex app-server binary `{bin}` was not found; install the Codex CLI or pass the correct binary path with --bin"
                )),
                _ => RuntimeError::AgentError(format!("spawn codex app-server `{bin}`: {error}")),
            })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            RuntimeError::AgentError("codex app-server stdout unavailable".into())
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| RuntimeError::AgentError("codex app-server stdin unavailable".into()))?;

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
        let inner = Arc::new(CodexAppServerClientInner {
            writer: Mutex::new(Box::new(writer)),
            pending: Mutex::new(HashMap::new()),
            state: CodexAppServerState::default(),
            next_id: AtomicU64::new(1),
            completed: Notify::new(),
        });
        tokio::spawn(read_loop(reader, inner.clone()));
        Self {
            inner,
            child: child.map(|child| Arc::new(Mutex::new(child))),
        }
    }

    pub async fn initialize(&self) -> Result<Value, RuntimeError> {
        let result = self
            .request(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "agentswarm",
                        "title": "AgentSwarm",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": {
                        "experimentalApi": true,
                    },
                }),
            )
            .await?;
        self.notify("initialized", None).await?;
        Ok(result)
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, RuntimeError> {
        let id = format!("req_{}", self.inner.next_id.fetch_add(1, Ordering::Relaxed));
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

    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), RuntimeError> {
        let mut message = json!({ "method": method });
        if let Some(params) = params {
            message["params"] = params;
        }
        self.write_json(message).await
    }

    pub async fn thread_start(
        &self,
        params: CodexThreadStartParams,
    ) -> Result<CodexThread, RuntimeError> {
        let value = self.request("thread/start", params.into_json()).await?;
        let thread = decode_thread(value, "thread/start")?;
        self.remember_thread_status(&thread).await;
        Ok(thread)
    }

    pub async fn thread_resume(
        &self,
        thread_id: &str,
        options: CodexThreadOpenOptions,
    ) -> Result<CodexThread, RuntimeError> {
        let value = self
            .request("thread/resume", options.into_resume_json(thread_id))
            .await?;
        let thread = decode_thread(value, "thread/resume")?;
        self.remember_thread_status(&thread).await;
        Ok(thread)
    }

    pub async fn thread_fork(
        &self,
        thread_id: &str,
        options: CodexThreadOpenOptions,
    ) -> Result<CodexThread, RuntimeError> {
        let value = self
            .request("thread/fork", options.into_fork_json(thread_id))
            .await?;
        let thread = decode_thread(value, "thread/fork")?;
        self.remember_thread_status(&thread).await;
        Ok(thread)
    }

    pub async fn turn_start(
        &self,
        thread_id: &str,
        text: impl Into<String>,
        overrides: CodexTurnOverrides,
    ) -> Result<CodexTurn, RuntimeError> {
        let mut params = json!({
            "threadId": thread_id,
            "input": [{
                "type": "text",
                "text": text.into(),
                "text_elements": [],
            }],
        });
        overrides.apply(&mut params);
        let value = self.request("turn/start", params).await?;
        let turn = decode_turn(value, "turn/start")?;
        if turn.status == CodexTurnStatus::InProgress {
            self.remember_active_turn(thread_id, &turn.id).await;
        }
        Ok(turn)
    }

    pub async fn turn_steer(
        &self,
        thread_id: &str,
        expected_turn_id: &str,
        text: impl Into<String>,
    ) -> Result<String, RuntimeError> {
        let value = self
            .request(
                "turn/steer",
                json!({
                    "threadId": thread_id,
                    "expectedTurnId": expected_turn_id,
                    "input": [{
                        "type": "text",
                        "text": text.into(),
                        "text_elements": [],
                    }],
                }),
            )
            .await?;
        value
            .get("turnId")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .ok_or_else(|| RuntimeError::AgentError("turn/steer missing turnId".into()))
    }

    pub async fn turn_interrupt(
        &self,
        thread_id: &str,
        turn_id: &str,
    ) -> Result<Value, RuntimeError> {
        self.request(
            "turn/interrupt",
            json!({
                "threadId": thread_id,
                "turnId": turn_id,
            }),
        )
        .await
    }

    pub async fn thread_read(
        &self,
        thread_id: &str,
        include_turns: bool,
    ) -> Result<CodexThread, RuntimeError> {
        let value = self
            .request(
                "thread/read",
                json!({
                    "threadId": thread_id,
                    "includeTurns": include_turns,
                }),
            )
            .await?;
        let thread = decode_thread(value, "thread/read")?;
        self.remember_thread_status(&thread).await;
        Ok(thread)
    }

    pub async fn review_start(
        &self,
        thread_id: &str,
        target: Value,
        delivery: Option<&str>,
    ) -> Result<CodexReview, RuntimeError> {
        let mut params = json!({
            "threadId": thread_id,
            "target": target,
        });
        insert_optional(&mut params, "delivery", delivery.map(ToOwned::to_owned));
        let value = self.request("review/start", params).await?;
        let review_thread_id = value
            .get("reviewThreadId")
            .and_then(Value::as_str)
            .ok_or_else(|| RuntimeError::AgentError("review/start missing reviewThreadId".into()))?
            .to_string();
        let turn = decode_turn(value.clone(), "review/start")?;
        if turn.status == CodexTurnStatus::InProgress {
            self.remember_active_turn(&review_thread_id, &turn.id).await;
        }
        Ok(CodexReview {
            review_thread_id,
            turn,
            raw: value,
        })
    }

    pub async fn status(&self, thread_id: &str) -> Option<HarnessStatus> {
        self.inner
            .state
            .thread_statuses
            .lock()
            .await
            .get(thread_id)
            .cloned()
    }

    pub async fn active_turn(&self, thread_id: &str) -> Option<String> {
        self.inner
            .state
            .active_turns
            .lock()
            .await
            .get(thread_id)
            .cloned()
    }

    pub async fn artifacts(&self, thread_id: &str) -> Vec<Value> {
        self.inner
            .state
            .artifacts
            .lock()
            .await
            .get(thread_id)
            .cloned()
            .unwrap_or_default()
    }

    pub async fn raw_notifications(&self) -> Vec<Value> {
        self.inner.state.notifications.lock().await.clone()
    }

    pub async fn wait_for_completed_turn(
        &self,
        thread_id: &str,
        turn_id: &str,
        timeout: Duration,
    ) -> Result<bool, RuntimeError> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.has_completed_turn(thread_id, turn_id).await {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            tokio::select! {
                _ = self.inner.completed.notified() => {}
                _ = sleep(remaining.min(Duration::from_millis(100))) => {}
            }
        }
    }

    async fn has_completed_turn(&self, thread_id: &str, turn_id: &str) -> bool {
        self.inner
            .state
            .completed_turns
            .lock()
            .await
            .get(thread_id)
            .is_some_and(|turns| turns.iter().any(|id| id == turn_id))
    }

    async fn remember_thread_status(&self, thread: &CodexThread) {
        self.inner
            .state
            .thread_statuses
            .lock()
            .await
            .insert(thread.id.clone(), thread.status.clone());
    }

    async fn remember_active_turn(&self, thread_id: &str, turn_id: &str) {
        self.inner
            .state
            .thread_statuses
            .lock()
            .await
            .insert(thread_id.to_string(), HarnessStatus::Busy);
        self.inner
            .state
            .active_turns
            .lock()
            .await
            .insert(thread_id.to_string(), turn_id.to_string());
    }

    async fn write_json(&self, message: Value) -> Result<(), RuntimeError> {
        let mut writer = self.inner.writer.lock().await;
        let line = serde_json::to_vec(&message)
            .map_err(|e| RuntimeError::AgentError(format!("encode JSON-RPC message: {e}")))?;
        writer
            .write_all(&line)
            .await
            .map_err(|e| RuntimeError::AgentError(format!("write JSON-RPC message: {e}")))?;
        writer
            .write_all(b"\n")
            .await
            .map_err(|e| RuntimeError::AgentError(format!("write JSON-RPC newline: {e}")))?;
        writer
            .flush()
            .await
            .map_err(|e| RuntimeError::AgentError(format!("flush JSON-RPC message: {e}")))?;
        Ok(())
    }
}

impl Drop for CodexAppServerClient {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            tokio::spawn(async move {
                let mut child = child.lock().await;
                let _ = child.kill().await;
            });
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CodexThreadStartParams {
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub model_provider: Option<String>,
    pub base_instructions: Option<String>,
    pub developer_instructions: Option<String>,
    pub config: Option<Value>,
    pub service_name: Option<String>,
}

impl CodexThreadStartParams {
    fn into_json(self) -> Value {
        let mut value = json!({
            "experimentalRawEvents": true,
            "persistExtendedHistory": true,
        });
        insert_optional(&mut value, "cwd", self.cwd);
        insert_optional(&mut value, "model", self.model);
        insert_optional(&mut value, "modelProvider", self.model_provider);
        insert_optional(&mut value, "baseInstructions", self.base_instructions);
        insert_optional(
            &mut value,
            "developerInstructions",
            self.developer_instructions,
        );
        insert_optional(&mut value, "config", self.config);
        insert_optional(&mut value, "serviceName", self.service_name);
        value
    }
}

#[derive(Debug, Clone, Default)]
pub struct CodexThreadOpenOptions {
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub model_provider: Option<String>,
    pub base_instructions: Option<String>,
    pub developer_instructions: Option<String>,
    pub config: Option<Value>,
    pub exclude_turns: Option<bool>,
    pub ephemeral: Option<bool>,
}

impl CodexThreadOpenOptions {
    fn into_resume_json(self, thread_id: &str) -> Value {
        self.into_json(thread_id, false)
    }

    fn into_fork_json(self, thread_id: &str) -> Value {
        self.into_json(thread_id, true)
    }

    fn into_json(self, thread_id: &str, include_fork_only: bool) -> Value {
        let mut value = json!({
            "threadId": thread_id,
            "persistExtendedHistory": true,
        });
        insert_optional(&mut value, "cwd", self.cwd);
        insert_optional(&mut value, "model", self.model);
        insert_optional(&mut value, "modelProvider", self.model_provider);
        insert_optional(&mut value, "baseInstructions", self.base_instructions);
        insert_optional(
            &mut value,
            "developerInstructions",
            self.developer_instructions,
        );
        insert_optional(&mut value, "config", self.config);
        insert_optional(&mut value, "excludeTurns", self.exclude_turns);
        if include_fork_only {
            insert_optional(&mut value, "ephemeral", self.ephemeral);
        }
        value
    }
}

#[derive(Debug, Clone, Default)]
pub struct CodexTurnOverrides {
    pub model: Option<String>,
}

impl CodexTurnOverrides {
    fn apply(self, params: &mut Value) {
        insert_optional(params, "model", self.model);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexThread {
    pub id: String,
    pub status: HarnessStatus,
    pub raw: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexTurn {
    pub id: String,
    pub status: CodexTurnStatus,
    pub raw: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexReview {
    pub review_thread_id: String,
    pub turn: CodexTurn,
    pub raw: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexTurnStatus {
    Completed,
    Interrupted,
    Failed,
    InProgress,
    Unknown,
}

#[derive(Debug, Clone)]
struct CodexAgentRecord {
    handle: AgentHandle,
    last_turn_id: Option<String>,
    observed_notifications: usize,
}

#[derive(Debug, Clone)]
struct CodexTeamRecord {
    handle: TeamHandle,
    workspace_id: Option<String>,
}

pub struct CodexAppServerAdapter {
    client: CodexAppServerClient,
    teams: Mutex<HashMap<TeamId, CodexTeamRecord>>,
    agents: Mutex<HashMap<AgentId, CodexAgentRecord>>,
    bus: EventBus,
    store: EventStore,
    artifact_store: ArtifactStore,
    poll_interval: Duration,
}

impl CodexAppServerAdapter {
    pub async fn spawn() -> Result<Self, RuntimeError> {
        let client = CodexAppServerClient::spawn().await?;
        client.initialize().await?;
        Ok(Self::new(client))
    }

    pub fn new(client: CodexAppServerClient) -> Self {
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

    pub fn client(&self) -> &CodexAppServerClient {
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

    async fn team_record(&self, team_id: &TeamId) -> Result<CodexTeamRecord, RuntimeError> {
        self.teams
            .lock()
            .await
            .get(team_id)
            .cloned()
            .ok_or_else(|| RuntimeError::AgentError(format!("unknown team: {}", team_id.0)))
    }

    async fn agent_record(&self, agent_id: &AgentId) -> Result<CodexAgentRecord, RuntimeError> {
        self.agents
            .lock()
            .await
            .get(agent_id)
            .cloned()
            .ok_or_else(|| RuntimeError::AgentError(format!("unknown agent: {}", agent_id.0)))
    }

    async fn set_last_turn(&self, agent_id: &AgentId, turn_id: String) {
        if let Some(record) = self.agents.lock().await.get_mut(agent_id) {
            record.last_turn_id = Some(turn_id);
        }
    }

    async fn status_for_thread(&self, thread_id: &str) -> Result<HarnessStatus, RuntimeError> {
        if let Some(status) = self.client.status(thread_id).await {
            return Ok(status);
        }
        match self.client.thread_read(thread_id, false).await {
            Ok(thread) => Ok(thread.status),
            Err(_) => Ok(HarnessStatus::Unknown("unavailable".into())),
        }
    }

    fn emit(&self, agent_id: &AgentId, kind: HarnessEventKind, payload: Value) {
        let event = HarnessEvent {
            timestamp: chrono::Utc::now().to_rfc3339(),
            kind,
            source: "codex_app_server".to_string(),
            agent_id: agent_id.clone(),
            payload,
        };
        self.bus.publish(event.clone());
        self.store.append(agent_id, event);
    }

    async fn emit_artifact_events(&self, agent_id: &AgentId) -> Result<(), RuntimeError> {
        let record = self.agent_record(agent_id).await?;
        for payload in self.client.artifacts(&record.handle.external_id).await {
            for path in codex_file_change_paths(&payload) {
                self.emit(
                    agent_id,
                    HarnessEventKind::FileChange {
                        path,
                        change: FileChangeKind::Modified,
                    },
                    json!({
                        "codex": {
                            "threadID": &record.handle.external_id,
                            "event": "artifact.fileChange",
                            "raw": payload,
                        }
                    }),
                );
            }
        }
        Ok(())
    }

    async fn emit_new_notification_events(&self, agent_id: &AgentId) -> Result<(), RuntimeError> {
        let (thread_id, start_index) = {
            let agents = self.agents.lock().await;
            let record = agents.get(agent_id).ok_or_else(|| {
                RuntimeError::AgentError(format!("unknown agent: {}", agent_id.0))
            })?;
            (
                record.handle.external_id.clone(),
                record.observed_notifications,
            )
        };
        let notifications = self.client.raw_notifications().await;
        for notification in notifications.iter().skip(start_index) {
            let method = notification
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let params = notification.get("params").unwrap_or(&Value::Null);
            if extract_thread_id(params) != Some(thread_id.as_str()) {
                continue;
            }
            if let Some((kind, payload)) = codex_blocking_notification_event(method, params) {
                self.emit(agent_id, kind, payload);
            }
        }
        if let Some(record) = self.agents.lock().await.get_mut(agent_id) {
            record.observed_notifications = notifications.len();
        }
        Ok(())
    }
}

#[async_trait]
impl HarnessAdapter for CodexAppServerAdapter {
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
        let workspace_id = spec.workspace_id.clone();
        let thread = self
            .client
            .thread_start(CodexThreadStartParams {
                cwd: spec.workspace_id,
                service_name: Some(title.clone()),
                config: spec.permission,
                ..CodexThreadStartParams::default()
            })
            .await?;
        let handle = TeamHandle {
            id: TeamId(format!("team_{}", Uuid::now_v7())),
            external_id: thread.id.clone(),
            title,
            metadata: Some(json!({
                "harness": "codex_app_server",
                "codex": thread.raw,
            })),
        };
        self.teams.lock().await.insert(
            handle.id.clone(),
            CodexTeamRecord {
                handle: handle.clone(),
                workspace_id,
            },
        );
        Ok(handle)
    }

    async fn spawn_agent(&self, spec: SpawnSpec) -> Result<AgentHandle, RuntimeError> {
        let team = self.team_record(&spec.team_id).await?;
        let developer_instructions = format!(
            "You are AgentSwarm worker `{}`. Parent team thread: {}.",
            spec.name, team.handle.external_id
        );
        let thread = self
            .client
            .thread_start(CodexThreadStartParams {
                cwd: team.workspace_id,
                model: spec.model.as_ref().map(|model| model.model_id.clone()),
                model_provider: spec.model.as_ref().map(|model| model.provider_id.clone()),
                service_name: Some(spec.name.clone()),
                base_instructions: spec.agent.clone(),
                developer_instructions: Some(developer_instructions),
                config: spec.permission,
            })
            .await?;
        let handle = AgentHandle {
            id: AgentId(format!("agent_{}", Uuid::now_v7())),
            team_id: spec.team_id,
            external_id: thread.id.clone(),
            name: spec.name,
            agent: spec.agent.clone(),
            metadata: Some(json!({
                "harness": "codex_app_server",
                "codex": thread.raw,
            })),
        };
        self.agents.lock().await.insert(
            handle.id.clone(),
            CodexAgentRecord {
                handle: handle.clone(),
                last_turn_id: None,
                observed_notifications: 0,
            },
        );
        self.emit(
            &handle.id,
            HarnessEventKind::StatusChange {
                previous: None,
                current: HarnessStatus::Idle,
            },
            json!({
                "codex": {
                    "threadID": &handle.external_id,
                    "event": "agent.spawned",
                }
            }),
        );

        if let Some(prompt) = spec.prompt {
            self.send_message(
                &handle.id,
                AgentMessage {
                    text: prompt,
                    agent: spec.agent,
                    model: spec.model,
                    no_reply: false,
                },
                SendOptions::default(),
            )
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
        if options.interrupt {
            let _ = self
                .terminate(agent_id, TerminationMode::Force)
                .await
                .map_err(|error| {
                    tracing::debug!(?error, "codex turn interrupt before send failed")
                });
        }
        let turn = self
            .client
            .turn_start(
                &record.handle.external_id,
                message.text,
                CodexTurnOverrides {
                    model: message.model.map(|model| model.model_id),
                },
            )
            .await?;
        self.set_last_turn(agent_id, turn.id.clone()).await;
        self.emit(
            agent_id,
            HarnessEventKind::StatusChange {
                previous: None,
                current: HarnessStatus::Busy,
            },
            json!({
                "codex": {
                    "threadID": &record.handle.external_id,
                    "turnID": &turn.id,
                    "event": "turn.started",
                }
            }),
        );
        Ok(MessageId(turn.id))
    }

    async fn wait(
        &self,
        targets: &[AgentId],
        timeout: Duration,
    ) -> Result<WaitResult, RuntimeError> {
        if targets.is_empty() {
            return Ok(WaitResult {
                statuses: Vec::new(),
                timed_out: false,
            });
        }
        let deadline = Instant::now() + timeout;
        loop {
            let mut statuses = Vec::with_capacity(targets.len());
            let mut all_final = !targets.is_empty();
            for target in targets {
                let record = self.agent_record(target).await?;
                self.emit_new_notification_events(target).await?;
                let completed = if let Some(turn_id) = record.last_turn_id.as_deref() {
                    self.client
                        .wait_for_completed_turn(
                            &record.handle.external_id,
                            turn_id,
                            Duration::from_millis(0),
                        )
                        .await?
                } else {
                    false
                };
                let status = if completed {
                    HarnessStatus::Idle
                } else {
                    self.status_for_thread(&record.handle.external_id).await?
                };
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
                            json!({
                                "codex": {
                                    "event": "wait.status",
                                }
                            }),
                        );
                        self.emit(
                            &status.agent_id,
                            HarnessEventKind::Completion {
                                status: status.status.clone(),
                            },
                            json!({
                                "codex": {
                                    "event": "wait.final",
                                }
                            }),
                        );
                        self.emit_artifact_events(&status.agent_id).await?;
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
        self.status_for_thread(&record.handle.external_id).await
    }

    async fn terminate(
        &self,
        target: &AgentId,
        _mode: TerminationMode,
    ) -> Result<HarnessStatus, RuntimeError> {
        let record = self.agent_record(target).await?;
        let status = self.status_for_thread(&record.handle.external_id).await?;
        let turn_id = self
            .client
            .active_turn(&record.handle.external_id)
            .await
            .or(record.last_turn_id);
        if let Some(turn_id) = turn_id {
            self.client
                .turn_interrupt(&record.handle.external_id, &turn_id)
                .await?;
        }
        self.emit(
            target,
            HarnessEventKind::StatusChange {
                previous: Some(status),
                current: HarnessStatus::Idle,
            },
            json!({
                "codex": {
                    "threadID": &record.handle.external_id,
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
                "codex": {
                    "threadID": &record.handle.external_id,
                    "event": "terminate.completion",
                }
            }),
        );
        Ok(HarnessStatus::Idle)
    }

    async fn artifacts(&self, target: &AgentId) -> Result<Vec<ArtifactRef>, RuntimeError> {
        let record = self.agent_record(target).await?;
        let artifacts = self
            .client
            .artifacts(&record.handle.external_id)
            .await
            .into_iter()
            .map(|payload| ArtifactRef {
                kind: "codex_app_server.raw_event".to_string(),
                target_id: target.clone(),
                payload,
            })
            .collect::<Vec<_>>();
        for artifact in artifacts.iter().cloned() {
            self.artifact_store.append(artifact);
        }
        Ok(artifacts)
    }
}

async fn read_loop<R>(mut reader: R, inner: Arc<CodexAppServerClientInner>)
where
    R: AsyncBufRead + Send + Unpin + 'static,
{
    let mut line = String::new();
    let mut close_reason = "codex app-server transport closed".to_string();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => break,
            Ok(_) => match serde_json::from_str::<Value>(line.trim_end()) {
                Ok(message) => handle_message(message, &inner).await,
                Err(error) => {
                    tracing::debug!(?error, raw = %line, "invalid codex app-server JSONL")
                }
            },
            Err(error) => {
                tracing::debug!(?error, "codex app-server read loop stopped");
                close_reason = format!("codex app-server read loop stopped: {error}");
                break;
            }
        }
    }
    fail_pending_requests(&inner, close_reason).await;
}

async fn handle_message(message: Value, inner: &Arc<CodexAppServerClientInner>) {
    if let Some(id) = message.get("id").and_then(request_id_key)
        && (message.get("result").is_some() || message.get("error").is_some())
    {
        let result = if let Some(error) = message.get("error") {
            Err(format!("codex app-server error for {id}: {error}"))
        } else {
            Ok(message.get("result").cloned().unwrap_or(Value::Null))
        };
        if let Some(sender) = inner.pending.lock().await.remove(&id) {
            let _ = sender.send(result);
            return;
        }
    }
    record_notification(message, inner).await;
}

async fn fail_pending_requests(inner: &CodexAppServerClientInner, reason: String) {
    let mut pending = inner.pending.lock().await;
    for (_, sender) in pending.drain() {
        let _ = sender.send(Err(reason.clone()));
    }
}

async fn record_notification(message: Value, inner: &Arc<CodexAppServerClientInner>) {
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let params = message.get("params").cloned().unwrap_or(Value::Null);

    if method == "thread/started" {
        if let Some(thread) = params.get("thread")
            && let Some(thread_id) = thread.get("id").and_then(Value::as_str)
        {
            let status = parse_thread_status(thread.get("status").unwrap_or(&Value::Null));
            inner
                .state
                .thread_statuses
                .lock()
                .await
                .insert(thread_id.to_string(), status);
        }
    } else if method == "thread/status/changed" {
        if let Some(thread_id) = params.get("threadId").and_then(Value::as_str) {
            let status = parse_thread_status(params.get("status").unwrap_or(&Value::Null));
            inner
                .state
                .thread_statuses
                .lock()
                .await
                .insert(thread_id.to_string(), status);
        }
    } else if method == "turn/started"
        && let (Some(thread_id), Some(turn)) = (
            params.get("threadId").and_then(Value::as_str),
            params.get("turn"),
        )
        && let Some(turn_id) = turn.get("id").and_then(Value::as_str)
    {
        inner
            .state
            .active_turns
            .lock()
            .await
            .insert(thread_id.to_string(), turn_id.to_string());
        inner
            .state
            .thread_statuses
            .lock()
            .await
            .insert(thread_id.to_string(), HarnessStatus::Busy);
    } else if method == "turn/completed"
        && let (Some(thread_id), Some(turn)) = (
            params.get("threadId").and_then(Value::as_str),
            params.get("turn"),
        )
        && let Some(turn_id) = turn.get("id").and_then(Value::as_str)
    {
        inner.state.active_turns.lock().await.remove(thread_id);
        inner
            .state
            .completed_turns
            .lock()
            .await
            .entry(thread_id.to_string())
            .or_default()
            .push(turn_id.to_string());
        inner
            .state
            .thread_statuses
            .lock()
            .await
            .insert(thread_id.to_string(), HarnessStatus::Idle);
        inner.completed.notify_waiters();
    }

    if is_artifact_notification(&method)
        && let Some(thread_id) = extract_thread_id(&params)
    {
        inner
            .state
            .artifacts
            .lock()
            .await
            .entry(thread_id.to_string())
            .or_default()
            .push(message.clone());
    }
    inner.state.notifications.lock().await.push(message);
}

fn decode_thread(value: Value, method: &str) -> Result<CodexThread, RuntimeError> {
    let thread = value
        .get("thread")
        .ok_or_else(|| RuntimeError::AgentError(format!("{method} missing thread")))?;
    let id = thread
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| RuntimeError::AgentError(format!("{method} thread missing id")))?
        .to_string();
    Ok(CodexThread {
        id,
        status: parse_thread_status(thread.get("status").unwrap_or(&Value::Null)),
        raw: thread.clone(),
    })
}

fn decode_turn(value: Value, method: &str) -> Result<CodexTurn, RuntimeError> {
    let turn = value
        .get("turn")
        .ok_or_else(|| RuntimeError::AgentError(format!("{method} missing turn")))?;
    let id = turn
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| RuntimeError::AgentError(format!("{method} turn missing id")))?
        .to_string();
    Ok(CodexTurn {
        id,
        status: parse_turn_status(turn.get("status").unwrap_or(&Value::Null)),
        raw: turn.clone(),
    })
}

fn parse_thread_status(value: &Value) -> HarnessStatus {
    match value.get("type").and_then(Value::as_str) {
        Some("idle") => HarnessStatus::Idle,
        Some("active") => HarnessStatus::Busy,
        Some("notLoaded") => HarnessStatus::NotFound,
        Some("systemError") => HarnessStatus::Unknown("system_error".into()),
        Some(other) => HarnessStatus::Unknown(other.to_string()),
        None => HarnessStatus::Unknown(value.to_string()),
    }
}

fn parse_turn_status(value: &Value) -> CodexTurnStatus {
    match value.as_str() {
        Some("completed") => CodexTurnStatus::Completed,
        Some("interrupted") => CodexTurnStatus::Interrupted,
        Some("failed") => CodexTurnStatus::Failed,
        Some("inProgress") => CodexTurnStatus::InProgress,
        _ => CodexTurnStatus::Unknown,
    }
}

fn insert_optional<T>(value: &mut Value, key: &str, item: Option<T>)
where
    T: Into<Value>,
{
    if let Some(item) = item {
        value[key] = item.into();
    }
}

fn request_id_key(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| value.as_i64().map(|id| id.to_string()))
}

fn extract_thread_id(params: &Value) -> Option<&str> {
    params
        .get("threadId")
        .and_then(Value::as_str)
        .or_else(|| {
            params
                .get("thread")
                .and_then(|thread| thread.get("id"))
                .and_then(Value::as_str)
        })
        .or_else(|| {
            params
                .get("item")
                .and_then(|item| item.get("threadId"))
                .and_then(Value::as_str)
        })
}

fn is_artifact_notification(method: &str) -> bool {
    method.starts_with("item/")
        || method.starts_with("rawResponseItem/")
        || method == "turn/diff/updated"
        || method.contains("/commandExecution/")
        || method.contains("/fileChange/")
        || method.starts_with("command/")
}

fn codex_file_change_paths(payload: &Value) -> Vec<String> {
    let method = payload
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !method.contains("fileChange") {
        return Vec::new();
    }

    let params = payload.get("params").unwrap_or(&Value::Null);
    let mut paths = Vec::new();
    if let Some(path) = params.get("path").and_then(Value::as_str) {
        paths.push(path.to_string());
    }
    if let Some(path) = params
        .get("item")
        .and_then(|item| item.get("path"))
        .and_then(Value::as_str)
    {
        paths.push(path.to_string());
    }
    if let Some(changes) = params.get("changes").and_then(Value::as_array) {
        for change in changes {
            if let Some(path) = change.get("path").and_then(Value::as_str) {
                paths.push(path.to_string());
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

fn codex_blocking_notification_event(
    method: &str,
    params: &Value,
) -> Option<(HarnessEventKind, Value)> {
    let normalized = method.replace(['-', '_'], "/").to_ascii_lowercase();
    let action = if normalized.contains("approval") {
        "approval"
    } else if normalized.contains("permission") {
        "permission"
    } else if normalized.contains("userinput") || normalized.contains("user/input") {
        "user_input"
    } else if normalized.contains("dynamic") && normalized.contains("tool") {
        "dynamic_tool"
    } else {
        return None;
    };

    Some((
        HarnessEventKind::PermissionRequest {
            action: action.to_string(),
            context: json!({
                "codex": {
                    "method": method,
                    "params": params,
                }
            }),
        },
        json!({
            "codex": {
                "event": "blocking.notification",
                "method": method,
            }
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::ModelRef;
    use tokio::io::{AsyncWriteExt, duplex, split};

    #[tokio::test]
    async fn client_round_trips_requests_and_preserves_notifications() {
        let (client_io, server_io) = duplex(16 * 1024);
        let (client_read, client_write) = split(client_io);
        let client = CodexAppServerClient::from_parts(client_read, client_write, None);

        tokio::spawn(async move {
            let (server_read, mut server_write) = split(server_io);
            let mut lines = BufReader::new(server_read).lines();

            let init: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(init["method"], "initialize");
            server_write
                .write_all(format!("{}\n", json!({"id": init["id"], "result": {"userAgent": "fake", "codexHome": "/tmp/codex", "platformFamily": "unix", "platformOs": "linux"}})).as_bytes())
                .await
                .unwrap();

            let initialized: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(initialized["method"], "initialized");

            let thread_start: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(thread_start["method"], "thread/start");
            assert_eq!(thread_start["params"]["experimentalRawEvents"], true);
            server_write
                .write_all(format!("{}\n", json!({"id": thread_start["id"], "result": {"thread": fake_thread("thread_1", "idle")}})).as_bytes())
                .await
                .unwrap();

            let turn_start: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(turn_start["method"], "turn/start");
            assert_eq!(turn_start["params"]["input"][0]["text"], "hello");
            server_write
                .write_all(format!("{}\n", json!({"method": "item/fileChange/patchUpdated", "params": {"threadId": "thread_1", "turnId": "turn_1", "itemId": "item_1", "changes": []}})).as_bytes())
                .await
                .unwrap();
            server_write
                .write_all(format!("{}\n", json!({"id": turn_start["id"], "result": {"turn": fake_turn("turn_1", "inProgress")}})).as_bytes())
                .await
                .unwrap();
            server_write
                .write_all(format!("{}\n", json!({"method": "turn/completed", "params": {"threadId": "thread_1", "turn": fake_turn("turn_1", "completed")}})).as_bytes())
                .await
                .unwrap();
        });

        client.initialize().await.unwrap();
        let thread = client
            .thread_start(CodexThreadStartParams::default())
            .await
            .unwrap();
        assert_eq!(thread.id, "thread_1");
        let turn = client
            .turn_start("thread_1", "hello", CodexTurnOverrides::default())
            .await
            .unwrap();
        assert_eq!(turn.id, "turn_1");
        assert!(
            client
                .wait_for_completed_turn("thread_1", "turn_1", Duration::from_secs(1))
                .await
                .unwrap()
        );
        let artifacts = client.artifacts("thread_1").await;
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0]["method"], "item/fileChange/patchUpdated");
    }

    #[tokio::test]
    async fn client_fails_pending_request_when_transport_closes() {
        let (client_io, server_io) = duplex(16 * 1024);
        let (client_read, client_write) = split(client_io);
        let client = CodexAppServerClient::from_parts(client_read, client_write, None);

        tokio::spawn(async move {
            let (server_read, _server_write) = split(server_io);
            let mut lines = BufReader::new(server_read).lines();
            let _ = lines.next_line().await.unwrap();
        });

        let result = tokio::time::timeout(
            Duration::from_secs(1),
            client.request("thread/read", json!({"threadId": "missing"})),
        )
        .await
        .unwrap();

        let error = result.unwrap_err().to_string();
        assert!(error.contains("codex app-server transport closed"));
    }

    #[tokio::test]
    async fn spawn_reports_missing_codex_binary_actionably() {
        let result = CodexAppServerClient::spawn_with_options(CodexAppServerSpawnOptions {
            bin: Some("__agentswarm_missing_codex_binary__".to_string()),
            args: Vec::new(),
        })
        .await;
        let error = match result {
            Ok(_) => panic!("missing codex binary unexpectedly spawned"),
            Err(error) => error.to_string(),
        };

        assert!(error.contains(
            "codex app-server binary `__agentswarm_missing_codex_binary__` was not found"
        ));
        assert!(error.contains("install the Codex CLI"));
        assert!(!error.contains("os error 2"));
    }

    #[tokio::test]
    async fn client_maps_persistent_thread_primitives() {
        let (client_io, server_io) = duplex(32 * 1024);
        let (client_read, client_write) = split(client_io);
        let client = CodexAppServerClient::from_parts(client_read, client_write, None);

        tokio::spawn(async move {
            let (server_read, mut server_write) = split(server_io);
            let mut lines = BufReader::new(server_read).lines();

            let resume: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(resume["method"], "thread/resume");
            assert_eq!(resume["params"]["threadId"], "thread_root");
            assert_eq!(resume["params"]["cwd"], "/tmp/work");
            assert_eq!(resume["params"]["persistExtendedHistory"], true);
            server_write
                .write_all(format!("{}\n", json!({"id": resume["id"], "result": {"thread": fake_thread("thread_root", "idle")}})).as_bytes())
                .await
                .unwrap();

            let fork: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(fork["method"], "thread/fork");
            assert_eq!(fork["params"]["threadId"], "thread_root");
            assert_eq!(fork["params"]["ephemeral"], false);
            server_write
                .write_all(format!("{}\n", json!({"id": fork["id"], "result": {"thread": fake_thread("thread_child", "idle")}})).as_bytes())
                .await
                .unwrap();

            let steer: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(steer["method"], "turn/steer");
            assert_eq!(steer["params"]["threadId"], "thread_child");
            assert_eq!(steer["params"]["expectedTurnId"], "turn_1");
            assert_eq!(steer["params"]["input"][0]["text"], "more context");
            server_write
                .write_all(
                    format!(
                        "{}\n",
                        json!({"id": steer["id"], "result": {"turnId": "turn_1"}})
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();

            let review: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(review["method"], "review/start");
            assert_eq!(review["params"]["threadId"], "thread_child");
            assert_eq!(review["params"]["delivery"], "detached");
            assert_eq!(review["params"]["target"]["type"], "uncommittedChanges");
            server_write
                .write_all(format!("{}\n", json!({"id": review["id"], "result": {"reviewThreadId": "thread_review", "turn": fake_turn("turn_review", "inProgress")}})).as_bytes())
                .await
                .unwrap();
        });

        let resumed = client
            .thread_resume(
                "thread_root",
                CodexThreadOpenOptions {
                    cwd: Some("/tmp/work".into()),
                    ..CodexThreadOpenOptions::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(resumed.id, "thread_root");

        let forked = client
            .thread_fork(
                "thread_root",
                CodexThreadOpenOptions {
                    ephemeral: Some(false),
                    ..CodexThreadOpenOptions::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(forked.id, "thread_child");

        let steered = client
            .turn_steer("thread_child", "turn_1", "more context")
            .await
            .unwrap();
        assert_eq!(steered, "turn_1");

        let review = client
            .review_start(
                "thread_child",
                json!({"type": "uncommittedChanges"}),
                Some("detached"),
            )
            .await
            .unwrap();
        assert_eq!(review.review_thread_id, "thread_review");
        assert_eq!(
            client.active_turn("thread_review").await.as_deref(),
            Some("turn_review")
        );
    }

    #[tokio::test]
    async fn adapter_maps_harness_calls_to_codex_threads_and_turns() {
        let (client_io, server_io) = duplex(32 * 1024);
        let (client_read, client_write) = split(client_io);
        let adapter = CodexAppServerAdapter::new(CodexAppServerClient::from_parts(
            client_read,
            client_write,
            None,
        ))
        .with_poll_interval(Duration::from_millis(1));

        tokio::spawn(async move {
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
                            .write_all(format!("{}\n", json!({"id": request["id"], "result": {"thread": fake_thread(&id, "idle")}})).as_bytes())
                            .await
                            .unwrap();
                    }
                    "turn/start" => {
                        server_write
                            .write_all(format!("{}\n", json!({"id": request["id"], "result": {"turn": fake_turn("turn_1", "inProgress")}})).as_bytes())
                            .await
                            .unwrap();
                        server_write
                            .write_all(format!("{}\n", json!({"method": "item/fileChange/patchUpdated", "params": {"threadId": request["params"]["threadId"], "turnId": "turn_1", "itemId": "item_1", "changes": [{"path": "src/lib.rs"}]}})).as_bytes())
                            .await
                            .unwrap();
                        server_write
                            .write_all(format!("{}\n", json!({"method": "approval/requested", "params": {"threadId": request["params"]["threadId"], "turnId": "turn_1", "reason": "shell"}})).as_bytes())
                            .await
                            .unwrap();
                        server_write
                            .write_all(format!("{}\n", json!({"method": "turn/completed", "params": {"threadId": request["params"]["threadId"], "turn": fake_turn("turn_1", "completed")}})).as_bytes())
                            .await
                            .unwrap();
                    }
                    "thread/read" => {
                        server_write
                            .write_all(format!("{}\n", json!({"id": request["id"], "result": {"thread": fake_thread(request["params"]["threadId"].as_str().unwrap(), "idle")}})).as_bytes())
                            .await
                            .unwrap();
                    }
                    _ => panic!("unexpected method {}", request["method"]),
                }
            }
        });

        let team = adapter
            .create_team(TeamSpec {
                name: "team".into(),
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
                agent: Some("reviewer".into()),
                model: Some(ModelRef {
                    provider_id: "openai".into(),
                    model_id: "gpt-5.1-codex".into(),
                }),
                prompt: None,
                permission: None,
            })
            .await
            .unwrap();
        let message_id = adapter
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
            "send_message should emit Busy status"
        );
        assert!(
            events.iter().any(|event| matches!(
                event.kind,
                HarnessEventKind::Completion {
                    status: HarnessStatus::Idle
                }
            )),
            "wait should emit terminal completion"
        );
        assert!(
            events.iter().any(|event| matches!(
                event.kind,
                HarnessEventKind::FileChange {
                    ref path,
                    change: FileChangeKind::Modified,
                } if path == "src/lib.rs"
            )),
            "wait should emit normalized file changes from Codex artifacts"
        );
        assert!(
            events.iter().any(|event| matches!(
                event.kind,
                HarnessEventKind::PermissionRequest {
                    ref action,
                    ..
                } if action == "approval"
            )),
            "wait should emit approval/user-input style Codex blocking notifications"
        );

        let empty_wait = adapter.wait(&[], Duration::from_secs(60)).await.unwrap();
        assert!(!empty_wait.timed_out);
        assert!(empty_wait.statuses.is_empty());
    }

    #[test]
    fn thread_start_params_use_codex_camel_case() {
        let value = CodexThreadStartParams {
            cwd: Some("/tmp/work".into()),
            model: Some("gpt-5.1-codex".into()),
            model_provider: Some("openai".into()),
            base_instructions: Some("base".into()),
            developer_instructions: Some("dev".into()),
            config: None,
            service_name: Some("worker".into()),
        }
        .into_json();

        assert_eq!(value["cwd"], "/tmp/work");
        assert_eq!(value["modelProvider"], "openai");
        assert_eq!(value["baseInstructions"], "base");
        assert_eq!(value["developerInstructions"], "dev");
        assert_eq!(value["experimentalRawEvents"], true);
        assert_eq!(value["persistExtendedHistory"], true);
    }

    #[test]
    fn codex_file_change_fixture_normalizes_paths_without_duplicates() {
        let fixture = json!({
            "method": "codex/fileChange/update",
            "params": {
                "path": "src/lib.rs",
                "item": {
                    "path": "src/main.rs"
                },
                "changes": [
                    { "path": "src/lib.rs" },
                    { "path": "tests/smoke.rs" }
                ]
            }
        });

        assert_eq!(
            codex_file_change_paths(&fixture),
            vec![
                "src/lib.rs".to_string(),
                "src/main.rs".to_string(),
                "tests/smoke.rs".to_string(),
            ]
        );
    }

    fn fake_thread(id: &str, status: &str) -> Value {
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

    fn fake_turn(id: &str, status: &str) -> Value {
        json!({
            "id": id,
            "items": [],
            "status": status,
            "error": null,
            "startedAt": 0,
            "completedAt": null,
            "durationMs": null,
        })
    }
}
