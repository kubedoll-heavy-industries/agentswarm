//! OpenCode harness adapter.
//!
//! This adapter uses OpenCode's local HTTP server as the execution substrate.
//! AgentSwarm owns durable team and agent addressing; OpenCode sessions are
//! treated as worker execution contexts.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep};
use url::Url;
use uuid::Uuid;

use crate::error::RuntimeError;
use crate::events::{EventBus, EventStore, HarnessEvent, HarnessEventKind};
use crate::harness::{
    AgentHandle, AgentId, AgentMessage, ArtifactRef, ArtifactStore, HarnessAdapter, HarnessStatus,
    MessageId, SendOptions, SpawnSpec, TargetStatus, TeamHandle, TeamId, TeamSpec, TerminationMode,
    WaitResult,
};

#[derive(Debug, Clone)]
pub struct OpenCodeClient {
    base_url: Url,
    http: reqwest::Client,
}

impl OpenCodeClient {
    /// Default request timeout for OpenCode HTTP calls.
    const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
    /// Default connection timeout.
    const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

    pub fn new(base_url: impl AsRef<str>) -> Result<Self, RuntimeError> {
        let http = reqwest::Client::builder()
            .timeout(Self::DEFAULT_TIMEOUT)
            .connect_timeout(Self::DEFAULT_CONNECT_TIMEOUT)
            .build()
            .map_err(|e| RuntimeError::AgentError(format!("http client: {e}")))?;
        Ok(Self {
            base_url: Url::parse(base_url.as_ref())?,
            http,
        })
    }

    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    fn endpoint(&self, path: &str) -> Result<Url, RuntimeError> {
        let path = path.trim_start_matches('/');
        let mut url = self.base_url.clone();
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| RuntimeError::AgentError("base URL cannot be a base".to_string()))?;
            segments.pop_if_empty();
            for segment in path.split('/').filter(|segment| !segment.is_empty()) {
                segments.push(segment);
            }
        }
        Ok(url)
    }

    pub async fn health(&self) -> Result<OpenCodeHealth, RuntimeError> {
        self.get_json("global/health").await
    }

    pub async fn create_session(
        &self,
        input: OpenCodeCreateSession,
    ) -> Result<OpenCodeSession, RuntimeError> {
        self.post_json("session", &input).await
    }

    pub async fn get_session(&self, session_id: &str) -> Result<OpenCodeSession, RuntimeError> {
        self.get_json(&format!("session/{session_id}")).await
    }

    pub async fn children(&self, session_id: &str) -> Result<Vec<OpenCodeSession>, RuntimeError> {
        self.get_json(&format!("session/{session_id}/children"))
            .await
    }

    pub async fn status(&self) -> Result<HashMap<String, OpenCodeSessionStatus>, RuntimeError> {
        self.get_json("session/status").await
    }

    pub async fn prompt_async(
        &self,
        session_id: &str,
        input: OpenCodePrompt,
    ) -> Result<Option<serde_json::Value>, RuntimeError> {
        let url = self.endpoint(&format!("session/{session_id}/prompt_async"))?;
        let response = self.http.post(url).json(&input).send().await?;
        let response = Self::check_status(response).await?;
        let bytes = response.bytes().await?;
        if bytes.is_empty() {
            return Ok(None);
        }
        let value = serde_json::from_slice(&bytes).map_err(|error| {
            RuntimeError::AgentError(format!("OpenCode response JSON: {error}"))
        })?;
        Ok(Some(value))
    }

    pub async fn abort(&self, session_id: &str) -> Result<bool, RuntimeError> {
        self.post_json(
            &format!("session/{session_id}/abort"),
            &serde_json::json!({}),
        )
        .await
    }

    pub async fn diff(
        &self,
        session_id: &str,
        message_id: Option<&str>,
    ) -> Result<serde_json::Value, RuntimeError> {
        let mut url = self.endpoint(&format!("session/{session_id}/diff"))?;
        if let Some(message_id) = message_id {
            url.query_pairs_mut().append_pair("messageID", message_id);
        }
        let response = self.http.get(url).send().await?;
        let response = Self::check_status(response).await?;
        Ok(response.json().await?)
    }

    pub async fn messages(
        &self,
        session_id: &str,
        directory: Option<&str>,
        limit: Option<u64>,
    ) -> Result<serde_json::Value, RuntimeError> {
        let mut url = self.endpoint(&format!("session/{session_id}/message"))?;
        {
            let mut query = url.query_pairs_mut();
            if let Some(directory) = directory {
                query.append_pair("directory", directory);
            }
            if let Some(limit) = limit {
                query.append_pair("limit", &limit.to_string());
            }
        }
        let response = self.http.get(url).send().await?;
        let response = Self::check_status(response).await?;
        Ok(response.json().await?)
    }

    pub async fn events(
        &self,
        directory: Option<&str>,
        workspace: Option<&str>,
    ) -> Result<OpenCodeEventStream, RuntimeError> {
        let mut url = self.endpoint("event")?;
        {
            let mut query = url.query_pairs_mut();
            if let Some(directory) = directory {
                query.append_pair("directory", directory);
            }
            if let Some(workspace) = workspace {
                query.append_pair("workspace", workspace);
            }
        }
        let response = self.http.get(url).send().await?;
        let response = Self::check_status(response).await?;
        Ok(OpenCodeEventStream {
            chunks: response.bytes_stream().boxed(),
            buffer: String::new(),
        })
    }

    async fn get_json<T>(&self, path: &str) -> Result<T, RuntimeError>
    where
        T: for<'de> Deserialize<'de>,
    {
        let response = self.http.get(self.endpoint(path)?).send().await?;
        let response = Self::check_status(response).await?;
        Ok(response.json().await?)
    }

    async fn post_json<T, B>(&self, path: &str, body: &B) -> Result<T, RuntimeError>
    where
        T: for<'de> Deserialize<'de>,
        B: Serialize + ?Sized,
    {
        let response = self
            .http
            .post(self.endpoint(path)?)
            .json(body)
            .send()
            .await?;
        let response = Self::check_status(response).await?;
        Ok(response.json().await?)
    }

    /// Check HTTP status and preserve the error response body.
    async fn check_status(response: reqwest::Response) -> Result<reqwest::Response, RuntimeError> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = response.text().await.unwrap_or_default();
        Err(RuntimeError::AgentError(format!(
            "OpenCode {status}: {body}"
        )))
    }
}

pub struct OpenCodeEventStream {
    chunks: BoxStream<'static, Result<bytes::Bytes, reqwest::Error>>,
    buffer: String,
}

impl OpenCodeEventStream {
    pub async fn next_event(&mut self) -> Result<Option<serde_json::Value>, RuntimeError> {
        loop {
            if let Some(raw) = take_sse_data(&mut self.buffer) {
                if raw.is_empty() {
                    continue;
                }
                let value = serde_json::from_str(&raw).map_err(|error| {
                    RuntimeError::AgentError(format!("decode OpenCode SSE event: {error}: {raw}"))
                })?;
                return Ok(Some(value));
            }

            match self.chunks.next().await {
                Some(Ok(bytes)) => {
                    let text = std::str::from_utf8(&bytes).map_err(|error| {
                        RuntimeError::AgentError(format!("decode OpenCode SSE bytes: {error}"))
                    })?;
                    self.buffer.push_str(text);
                }
                Some(Err(error)) => return Err(error.into()),
                None => {
                    let remaining = self.buffer.trim();
                    if remaining.is_empty() {
                        return Ok(None);
                    }
                    let raw = parse_sse_frame(remaining);
                    self.buffer.clear();
                    if raw.is_empty() {
                        return Ok(None);
                    }
                    let value = serde_json::from_str(&raw).map_err(|error| {
                        RuntimeError::AgentError(format!(
                            "decode trailing OpenCode SSE event: {error}: {raw}"
                        ))
                    })?;
                    return Ok(Some(value));
                }
            }
        }
    }
}

fn take_sse_data(buffer: &mut String) -> Option<String> {
    let split = buffer.find("\n\n").or_else(|| buffer.find("\r\n\r\n"))?;
    let frame = buffer[..split].to_string();
    let drain_to = if buffer[split..].starts_with("\r\n\r\n") {
        split + 4
    } else {
        split + 2
    };
    buffer.drain(..drain_to);
    Some(parse_sse_frame(&frame))
}

fn parse_sse_frame(frame: &str) -> String {
    frame
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim_start)
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Clone)]
pub struct OpenCodeEventNormalizer {
    message_roles: HashMap<String, String>,
    message_sessions: HashMap<String, String>,
    message_order: VecDeque<String>,
    capacity: usize,
}

impl OpenCodeEventNormalizer {
    const DEFAULT_CAPACITY: usize = 1024;

    pub fn new() -> Self {
        Self {
            message_roles: HashMap::new(),
            message_sessions: HashMap::new(),
            message_order: VecDeque::new(),
            capacity: Self::DEFAULT_CAPACITY,
        }
    }

    pub fn normalize(
        &mut self,
        session_id: &str,
        event: &serde_json::Value,
    ) -> Vec<HarnessEventKind> {
        let event_type = event
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let properties = event
            .get("properties")
            .cloned()
            .unwrap_or(serde_json::Value::Null);

        match event_type {
            "session.idle" if opencode_event_session_id(&properties) == Some(session_id) => {
                vec![HarnessEventKind::Completion {
                    status: HarnessStatus::Idle,
                }]
            }
            "session.status" if opencode_event_session_id(&properties) == Some(session_id) => {
                let status = properties
                    .get("status")
                    .map(opencode_harness_status)
                    .unwrap_or(HarnessStatus::Unknown("missing status".to_string()));
                let mut events = vec![HarnessEventKind::StatusChange {
                    previous: None,
                    current: status.clone(),
                }];
                if status.is_final_for_wait() {
                    events.push(HarnessEventKind::Completion { status });
                }
                events
            }
            "message.updated" => {
                self.record_message(&properties);
                Vec::new()
            }
            "message.part.delta" => self.normalize_part_delta(session_id, &properties),
            "message.part.updated" => self.normalize_part_update(session_id, &properties),
            _ => Vec::new(),
        }
    }

    fn record_message(&mut self, properties: &serde_json::Value) {
        let Some(info) = properties.get("info") else {
            return;
        };
        let Some(message_id) = info.get("id").and_then(serde_json::Value::as_str) else {
            return;
        };
        if let Some(role) = info.get("role").and_then(serde_json::Value::as_str) {
            self.remember_message(message_id);
            self.message_roles
                .insert(message_id.to_string(), role.to_string());
        }
        if let Some(session_id) = info.get("sessionID").and_then(serde_json::Value::as_str) {
            self.remember_message(message_id);
            self.message_sessions
                .insert(message_id.to_string(), session_id.to_string());
        }
    }

    fn normalize_part_delta(
        &self,
        session_id: &str,
        properties: &serde_json::Value,
    ) -> Vec<HarnessEventKind> {
        let Some(message_id) = properties
            .get("messageID")
            .and_then(serde_json::Value::as_str)
        else {
            return Vec::new();
        };
        if !self.message_matches(session_id, message_id) {
            return Vec::new();
        }
        if opencode_event_session_id(properties).is_some_and(|seen| seen != session_id) {
            return Vec::new();
        }
        let Some(delta) = properties.get("delta").and_then(serde_json::Value::as_str) else {
            return Vec::new();
        };
        let field = properties
            .get("field")
            .and_then(serde_json::Value::as_str)
            .or_else(|| {
                properties
                    .get("partType")
                    .or_else(|| properties.get("type"))
                    .and_then(serde_json::Value::as_str)
            })
            .unwrap_or("text")
            .to_string();
        vec![HarnessEventKind::MessageDelta {
            field,
            delta: delta.to_string(),
        }]
    }

    fn normalize_part_update(
        &self,
        session_id: &str,
        properties: &serde_json::Value,
    ) -> Vec<HarnessEventKind> {
        let Some(part) = properties.get("part") else {
            return Vec::new();
        };
        if part.get("sessionID").and_then(serde_json::Value::as_str) != Some(session_id) {
            return Vec::new();
        }
        let Some(message_id) = part.get("messageID").and_then(serde_json::Value::as_str) else {
            return Vec::new();
        };
        if !self.message_matches(session_id, message_id) {
            return Vec::new();
        }
        let Some(part_id) = part.get("id").and_then(serde_json::Value::as_str) else {
            return Vec::new();
        };
        vec![HarnessEventKind::MessagePartUpdated {
            message_id: message_id.to_string(),
            part_id: part_id.to_string(),
        }]
    }

    fn message_matches(&self, session_id: &str, message_id: &str) -> bool {
        self.message_roles
            .get(message_id)
            .is_some_and(|role| role == "assistant")
            && self
                .message_sessions
                .get(message_id)
                .is_some_and(|seen_session| seen_session == session_id)
    }

    fn remember_message(&mut self, message_id: &str) {
        if self.message_roles.contains_key(message_id)
            || self.message_sessions.contains_key(message_id)
            || self
                .message_order
                .iter()
                .any(|known_id| known_id == message_id)
        {
            return;
        }
        while self.message_order.len() >= self.capacity {
            if let Some(evicted) = self.message_order.pop_front() {
                self.message_roles.remove(&evicted);
                self.message_sessions.remove(&evicted);
            }
        }
        self.message_order.push_back(message_id.to_string());
    }
}

impl Default for OpenCodeEventNormalizer {
    fn default() -> Self {
        Self::new()
    }
}

fn opencode_event_session_id(properties: &serde_json::Value) -> Option<&str> {
    properties
        .get("sessionID")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            properties
                .get("info")
                .and_then(|info| info.get("sessionID"))
                .and_then(serde_json::Value::as_str)
        })
}

fn opencode_harness_status(value: &serde_json::Value) -> HarnessStatus {
    match value
        .get("type")
        .or(Some(value))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
    {
        "idle" => HarnessStatus::Idle,
        "busy" | "running" | "streaming" => HarnessStatus::Busy,
        "retry" => HarnessStatus::Retry {
            attempt: value
                .get("attempt")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
            message: value
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            next: value
                .get("next")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
        },
        other => HarnessStatus::Unknown(other.to_string()),
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeHealth {
    pub healthy: bool,
    pub version: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeCreateSession {
    #[serde(rename = "parentID", skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<serde_json::Value>,
    #[serde(rename = "workspaceID", skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeSession {
    pub id: String,
    pub title: String,
    #[serde(rename = "parentID", default)]
    pub parent_id: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OpenCodeSessionStatus {
    Idle,
    Busy,
    Retry {
        attempt: u64,
        message: String,
        next: u64,
    },
}

impl From<OpenCodeSessionStatus> for HarnessStatus {
    fn from(value: OpenCodeSessionStatus) -> Self {
        match value {
            OpenCodeSessionStatus::Idle => Self::Idle,
            OpenCodeSessionStatus::Busy => Self::Busy,
            OpenCodeSessionStatus::Retry {
                attempt,
                message,
                next,
            } => Self::Retry {
                attempt,
                message,
                next,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodePrompt {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<OpenCodeModelRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_reply: Option<bool>,
    pub parts: Vec<OpenCodePromptPart>,
}

impl OpenCodePrompt {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            model: None,
            agent: None,
            no_reply: None,
            parts: vec![OpenCodePromptPart::Text { text: text.into() }],
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeModelRef {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum OpenCodePromptPart {
    Text { text: String },
}

#[derive(Debug, Clone)]
struct OpenCodeAgentRecord {
    handle: AgentHandle,
}

#[derive(Debug, Clone)]
struct OpenCodeTeamRecord {
    handle: TeamHandle,
}

/// Default maximum tracked teams and agents to prevent unbounded growth.
const DEFAULT_MAX_TRACKED: usize = 10_000;

pub struct OpenCodeOrchestrator {
    client: OpenCodeClient,
    teams: Mutex<HashMap<TeamId, OpenCodeTeamRecord>>,
    agents: Mutex<HashMap<AgentId, OpenCodeAgentRecord>>,
    normalizers: Arc<Mutex<HashMap<AgentId, OpenCodeEventNormalizer>>>,
    bus: EventBus,
    store: EventStore,
    artifact_store: ArtifactStore,
    poll_interval: Duration,
    max_teams: usize,
    max_agents: usize,
}

impl OpenCodeOrchestrator {
    pub fn new(client: OpenCodeClient) -> Self {
        Self {
            client,
            teams: Mutex::new(HashMap::new()),
            agents: Mutex::new(HashMap::new()),
            normalizers: Arc::new(Mutex::new(HashMap::new())),
            bus: EventBus::default(),
            store: EventStore::default(),
            artifact_store: ArtifactStore::default(),
            poll_interval: Duration::from_millis(250),
            max_teams: DEFAULT_MAX_TRACKED,
            max_agents: DEFAULT_MAX_TRACKED,
        }
    }

    pub fn client(&self) -> &OpenCodeClient {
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

    /// Set the maximum number of tracked teams (default 10_000).
    pub fn with_max_teams(mut self, max: usize) -> Self {
        self.max_teams = max;
        self
    }

    /// Set the maximum number of tracked agents (default 10_000).
    pub fn with_max_agents(mut self, max: usize) -> Self {
        self.max_agents = max;
        self
    }

    async fn agent_record(&self, agent_id: &AgentId) -> Result<OpenCodeAgentRecord, RuntimeError> {
        self.agents
            .lock()
            .await
            .get(agent_id)
            .cloned()
            .ok_or_else(|| RuntimeError::AgentError(format!("unknown agent: {}", agent_id.0)))
    }

    async fn team_record(&self, team_id: &TeamId) -> Result<OpenCodeTeamRecord, RuntimeError> {
        self.teams
            .lock()
            .await
            .get(team_id)
            .cloned()
            .ok_or_else(|| RuntimeError::AgentError(format!("unknown team: {}", team_id.0)))
    }

    /// Insert a team, evicting the oldest entry if at capacity.
    async fn insert_team(&self, id: TeamId, record: OpenCodeTeamRecord) {
        let mut teams = self.teams.lock().await;
        if teams.len() >= self.max_teams && !teams.contains_key(&id) {
            // Simple eviction: remove an arbitrary entry.
            // For production, consider LRU via `lru` crate.
            let evict = teams.keys().next().cloned();
            if let Some(key) = evict {
                teams.remove(&key);
            }
        }
        teams.insert(id, record);
    }

    /// Insert an agent, evicting the oldest entry if at capacity.
    async fn insert_agent(&self, id: AgentId, record: OpenCodeAgentRecord) {
        let mut agents = self.agents.lock().await;
        if agents.len() >= self.max_agents && !agents.contains_key(&id) {
            let evict = agents.keys().next().cloned();
            if let Some(key) = evict {
                agents.remove(&key);
            }
        }
        agents.insert(id, record);
    }

    /// Look up a single agent's status from a pre-fetched status map.
    /// Returns `NotFound` when the session is absent from OpenCode.
    async fn status_from_map(
        &self,
        target: &AgentId,
        statuses: &HashMap<String, OpenCodeSessionStatus>,
    ) -> Result<HarnessStatus, RuntimeError> {
        let record = self.agent_record(target).await?;
        Ok(statuses
            .get(&record.handle.external_id)
            .cloned()
            .map(HarnessStatus::from)
            .unwrap_or(HarnessStatus::NotFound))
    }

    fn emit(&self, agent_id: &AgentId, kind: HarnessEventKind, payload: serde_json::Value) {
        let event = HarnessEvent {
            timestamp: chrono::Utc::now().to_rfc3339(),
            kind,
            source: "opencode".to_string(),
            agent_id: agent_id.clone(),
            payload,
        };
        self.bus.publish(event.clone());
        self.store.append(agent_id, event);
    }

    pub async fn ingest_event(
        &self,
        agent_id: &AgentId,
        event: &serde_json::Value,
    ) -> Result<usize, RuntimeError> {
        let record = self.agent_record(agent_id).await?;
        Ok(publish_opencode_event(
            &self.bus,
            &self.store,
            &self.normalizers,
            agent_id,
            &record.handle.external_id,
            event,
        )
        .await)
    }

    pub async fn start_event_listener(
        &self,
        agent_id: &AgentId,
        directory: Option<String>,
        workspace: Option<String>,
    ) -> Result<tokio::task::JoinHandle<Result<(), RuntimeError>>, RuntimeError> {
        let record = self.agent_record(agent_id).await?;
        let session_id = record.handle.external_id;
        let client = self.client.clone();
        let bus = self.bus.clone();
        let store = self.store.clone();
        let normalizers = self.normalizers.clone();
        let agent_id = agent_id.clone();

        Ok(tokio::spawn(async move {
            let mut backoff = Duration::from_millis(250);
            loop {
                match client
                    .events(directory.as_deref(), workspace.as_deref())
                    .await
                {
                    Ok(mut stream) => {
                        backoff = Duration::from_millis(250);
                        loop {
                            match stream.next_event().await {
                                Ok(Some(event)) => {
                                    publish_opencode_event(
                                        &bus,
                                        &store,
                                        &normalizers,
                                        &agent_id,
                                        &session_id,
                                        &event,
                                    )
                                    .await;
                                }
                                Ok(None) => return Ok(()),
                                Err(error) => {
                                    tracing::debug!(
                                        ?error,
                                        session_id,
                                        "OpenCode event stream dropped; reconnecting"
                                    );
                                    break;
                                }
                            }
                        }
                    }
                    Err(error) => {
                        tracing::debug!(
                            ?error,
                            session_id,
                            "OpenCode event stream connect failed; retrying"
                        );
                    }
                }
                sleep(backoff).await;
                backoff = std::cmp::min(backoff * 2, Duration::from_secs(30));
            }
        }))
    }
}

async fn publish_opencode_event(
    bus: &EventBus,
    store: &EventStore,
    normalizers: &Mutex<HashMap<AgentId, OpenCodeEventNormalizer>>,
    agent_id: &AgentId,
    session_id: &str,
    event: &serde_json::Value,
) -> usize {
    let mut normalizers = normalizers.lock().await;
    let normalizer = normalizers.entry(agent_id.clone()).or_default();
    let kinds = normalizer.normalize(session_id, event);
    let count = kinds.len();
    drop(normalizers);
    for kind in kinds {
        let event = HarnessEvent {
            timestamp: chrono::Utc::now().to_rfc3339(),
            kind,
            source: "opencode".to_string(),
            agent_id: agent_id.clone(),
            payload: serde_json::json!({
                "opencode": {
                    "sessionID": session_id,
                    "event": event,
                }
            }),
        };
        bus.publish(event.clone());
        store.append(agent_id, event);
    }
    count
}

#[async_trait]
impl HarnessAdapter for OpenCodeOrchestrator {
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
            .create_session(OpenCodeCreateSession {
                parent_id: None,
                title: Some(title.clone()),
                permission: spec.permission,
                workspace_id: spec.workspace_id,
            })
            .await?;

        let handle = TeamHandle {
            id: TeamId(format!("team_{}", Uuid::now_v7())),
            external_id: session.id.clone(),
            title,
            metadata: Some(serde_json::json!({
                "harness": "opencode",
                "opencode": session,
            })),
        };

        self.insert_team(
            handle.id.clone(),
            OpenCodeTeamRecord {
                handle: handle.clone(),
            },
        )
        .await;

        Ok(handle)
    }

    async fn spawn_agent(&self, spec: SpawnSpec) -> Result<AgentHandle, RuntimeError> {
        let team = self.team_record(&spec.team_id).await?;
        let session = self
            .client
            .create_session(OpenCodeCreateSession {
                parent_id: Some(team.handle.external_id.clone()),
                title: Some(format!("{} (@opencode worker)", spec.name)),
                permission: spec.permission,
                workspace_id: None,
            })
            .await?;

        let handle = AgentHandle {
            id: AgentId(format!("agent_{}", Uuid::now_v7())),
            team_id: spec.team_id,
            external_id: session.id.clone(),
            name: spec.name,
            agent: spec.agent.clone(),
            metadata: Some(serde_json::json!({
                "harness": "opencode",
                "opencode": session,
            })),
        };

        self.insert_agent(
            handle.id.clone(),
            OpenCodeAgentRecord {
                handle: handle.clone(),
            },
        )
        .await;
        self.normalizers
            .lock()
            .await
            .insert(handle.id.clone(), OpenCodeEventNormalizer::default());

        self.emit(
            &handle.id,
            HarnessEventKind::StatusChange {
                previous: None,
                current: HarnessStatus::Idle,
            },
            serde_json::json!({
                "opencode": {
                    "sessionID": &handle.external_id,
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
        if options.interrupt {
            self.client.abort(&record.handle.external_id).await?;
        }

        let mut prompt = OpenCodePrompt::text(message.text);
        prompt.agent = message.agent.or(record.handle.agent.clone());
        prompt.model = message.model.map(|model| OpenCodeModelRef {
            provider_id: model.provider_id,
            model_id: model.model_id,
        });
        prompt.no_reply = message.no_reply.then_some(true);

        // Only generate the ID after confirming OpenCode accepted the prompt.
        self.client
            .prompt_async(&record.handle.external_id, prompt)
            .await?;

        Ok(MessageId(format!("msg_{}", Uuid::now_v7())))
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
            // Fetch all session statuses in a single call (fixes N+1).
            let all_statuses = self.client.status().await?;

            let mut statuses = Vec::with_capacity(targets.len());
            let mut all_final = !targets.is_empty();
            for target in targets {
                let status = self.status_from_map(target, &all_statuses).await?;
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
                            serde_json::json!({
                                "opencode": {
                                    "event": "wait.status",
                                }
                            }),
                        );
                        self.emit(
                            &status.agent_id,
                            HarnessEventKind::Completion {
                                status: status.status.clone(),
                            },
                            serde_json::json!({
                                "opencode": {
                                    "event": "wait.final",
                                }
                            }),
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
        let all_statuses = self.client.status().await?;
        self.status_from_map(target, &all_statuses).await
    }

    async fn terminate(
        &self,
        target: &AgentId,
        mode: TerminationMode,
    ) -> Result<HarnessStatus, RuntimeError> {
        let previous = self.status(target).await?;
        let record = self.agent_record(target).await?;

        match mode {
            TerminationMode::Force => {
                self.client.abort(&record.handle.external_id).await?;
            }
            TerminationMode::Cooperative => {
                // OpenCode does not expose a graceful shutdown endpoint;
                // send a no-reply prompt asking the agent to finish and idle.
                let prompt = OpenCodePrompt {
                    model: None,
                    agent: record.handle.agent.clone(),
                    no_reply: Some(true),
                    parts: vec![OpenCodePromptPart::Text {
                        text: "Please finish your current work and stop.".into(),
                    }],
                };
                let _ = self
                    .client
                    .prompt_async(&record.handle.external_id, prompt)
                    .await;
            }
        }

        self.emit(
            target,
            HarnessEventKind::StatusChange {
                previous: Some(previous),
                current: HarnessStatus::Idle,
            },
            serde_json::json!({
                "opencode": {
                    "sessionID": &record.handle.external_id,
                    "event": "terminate.status",
                }
            }),
        );
        self.emit(
            target,
            HarnessEventKind::Completion {
                status: HarnessStatus::Idle,
            },
            serde_json::json!({
                "opencode": {
                    "sessionID": &record.handle.external_id,
                    "event": "terminate.completion",
                }
            }),
        );

        Ok(HarnessStatus::Idle)
    }

    async fn artifacts(&self, target: &AgentId) -> Result<Vec<ArtifactRef>, RuntimeError> {
        let record = self.agent_record(target).await?;
        let diff = self.client.diff(&record.handle.external_id, None).await?;
        let artifacts = vec![ArtifactRef {
            kind: "opencode.diff".to_string(),
            target_id: target.clone(),
            payload: diff,
        }];
        for artifact in artifacts.iter().cloned() {
            self.artifact_store.append(artifact);
        }
        Ok(artifacts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{ModelRef, TeamSpec};
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    #[test]
    fn endpoint_appends_to_base_path() {
        let client = OpenCodeClient::new("http://127.0.0.1:4096/api").unwrap();
        let url = client.endpoint("/session/root/prompt_async").unwrap();
        assert_eq!(
            url.as_str(),
            "http://127.0.0.1:4096/api/session/root/prompt_async"
        );
    }

    #[test]
    fn create_session_uses_opencode_camel_case() {
        let body = OpenCodeCreateSession {
            parent_id: Some("parent".to_string()),
            title: Some("worker".to_string()),
            permission: None,
            workspace_id: Some("workspace".to_string()),
        };
        let value = serde_json::to_value(body).unwrap();
        assert_eq!(value["parentID"], "parent");
        assert_eq!(value["workspaceID"], "workspace");
    }

    #[test]
    fn prompt_serializes_text_part() {
        let prompt = OpenCodePrompt::text("do work");
        let value = serde_json::to_value(prompt).unwrap();
        assert_eq!(value["parts"][0]["type"], "text");
        assert_eq!(value["parts"][0]["text"], "do work");
    }

    #[test]
    fn parses_sse_data_frames() {
        let mut buffer = concat!(
            "event: message\n",
            "data: {\"type\":\"message.part.delta\",\n",
            "data: \"properties\":{\"delta\":\"hi\"}}\n",
            "\n",
            ": keepalive\n",
            "\n",
        )
        .to_string();

        assert_eq!(
            take_sse_data(&mut buffer).as_deref(),
            Some("{\"type\":\"message.part.delta\",\n\"properties\":{\"delta\":\"hi\"}}")
        );
        assert_eq!(take_sse_data(&mut buffer).as_deref(), Some(""));
        assert!(take_sse_data(&mut buffer).is_none());
    }

    #[test]
    fn normalizes_opencode_message_events() {
        let mut normalizer = OpenCodeEventNormalizer::default();
        assert!(
            normalizer
                .normalize(
                    "child",
                    &serde_json::json!({
                        "type": "message.updated",
                        "properties": {
                            "info": {
                                "id": "msg_assistant",
                                "sessionID": "child",
                                "role": "assistant"
                            }
                        }
                    }),
                )
                .is_empty()
        );

        let events = normalizer.normalize(
            "child",
            &serde_json::json!({
                "type": "message.part.delta",
                "properties": {
                    "messageID": "msg_assistant",
                    "partID": "prt_1",
                    "partType": "text",
                    "field": "text",
                    "delta": "hello"
                }
            }),
        );
        assert_eq!(events.len(), 1);
        match &events[0] {
            HarnessEventKind::MessageDelta { field, delta } => {
                assert_eq!(field, "text");
                assert_eq!(delta, "hello");
            }
            other => panic!("wrong event kind: {other:?}"),
        }

        let events = normalizer.normalize(
            "child",
            &serde_json::json!({
                "type": "message.part.updated",
                "properties": {
                    "part": {
                        "id": "prt_1",
                        "messageID": "msg_assistant",
                        "sessionID": "child",
                        "type": "text",
                        "text": "hello"
                    }
                }
            }),
        );
        assert_eq!(events.len(), 1);
        match &events[0] {
            HarnessEventKind::MessagePartUpdated {
                message_id,
                part_id,
            } => {
                assert_eq!(message_id, "msg_assistant");
                assert_eq!(part_id, "prt_1");
            }
            other => panic!("wrong event kind: {other:?}"),
        }
    }

    #[test]
    fn normalizer_requires_assistant_message_metadata_before_delta() {
        let mut normalizer = OpenCodeEventNormalizer::default();
        let events = normalizer.normalize(
            "child",
            &serde_json::json!({
                "type": "message.part.delta",
                "properties": {
                    "messageID": "msg_unknown",
                    "partID": "prt_1",
                    "partType": "text",
                    "field": "text",
                    "delta": "should not leak"
                }
            }),
        );
        assert!(events.is_empty());

        normalizer.normalize(
            "child",
            &serde_json::json!({
                "type": "message.updated",
                "properties": {
                    "info": {
                        "id": "msg_user",
                        "sessionID": "child",
                        "role": "user"
                    }
                }
            }),
        );
        let events = normalizer.normalize(
            "child",
            &serde_json::json!({
                "type": "message.part.delta",
                "properties": {
                    "messageID": "msg_user",
                    "partID": "prt_1",
                    "partType": "text",
                    "field": "text",
                    "delta": "user text"
                }
            }),
        );
        assert!(events.is_empty());
    }

    #[test]
    fn normalizer_bounds_message_metadata() {
        let mut normalizer = OpenCodeEventNormalizer::new();
        normalizer.capacity = 2;

        for id in ["msg_1", "msg_2", "msg_3"] {
            normalizer.normalize(
                "child",
                &serde_json::json!({
                    "type": "message.updated",
                    "properties": {
                        "info": {
                            "id": id,
                            "sessionID": "child",
                            "role": "assistant"
                        }
                    }
                }),
            );
        }

        assert!(!normalizer.message_roles.contains_key("msg_1"));
        assert!(normalizer.message_roles.contains_key("msg_2"));
        assert!(normalizer.message_roles.contains_key("msg_3"));
    }

    #[test]
    fn normalizes_opencode_session_events() {
        let mut normalizer = OpenCodeEventNormalizer::default();

        let events = normalizer.normalize(
            "child",
            &serde_json::json!({
                "type": "session.status",
                "properties": {
                    "sessionID": "child",
                    "status": { "type": "busy" }
                }
            }),
        );
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            HarnessEventKind::StatusChange {
                current: HarnessStatus::Busy,
                ..
            }
        ));

        let events = normalizer.normalize(
            "child",
            &serde_json::json!({
                "type": "session.idle",
                "properties": { "sessionID": "child" }
            }),
        );
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            HarnessEventKind::Completion {
                status: HarnessStatus::Idle
            }
        ));
    }

    #[test]
    fn normalizes_opencode_event_stream_fixture_to_golden_sequence() {
        let mut normalizer = OpenCodeEventNormalizer::default();
        let fixture = [
            serde_json::json!({
                "type": "message.updated",
                "properties": {
                    "info": {
                        "id": "msg_assistant",
                        "sessionID": "child",
                        "role": "assistant"
                    }
                }
            }),
            serde_json::json!({
                "type": "message.part.delta",
                "properties": {
                    "messageID": "msg_assistant",
                    "partID": "prt_1",
                    "partType": "text",
                    "field": "text",
                    "delta": "hello"
                }
            }),
            serde_json::json!({
                "type": "message.part.updated",
                "properties": {
                    "part": {
                        "id": "prt_1",
                        "messageID": "msg_assistant",
                        "sessionID": "child",
                        "type": "text",
                        "text": "hello"
                    }
                }
            }),
            serde_json::json!({
                "type": "session.idle",
                "properties": { "sessionID": "child" }
            }),
        ];

        let golden = fixture
            .iter()
            .flat_map(|event| normalizer.normalize("child", event))
            .map(|kind| serde_json::to_value(kind).unwrap())
            .collect::<Vec<_>>();

        assert_eq!(
            serde_json::Value::Array(golden),
            serde_json::json!([
                {
                    "kind": "message_delta",
                    "field": "text",
                    "delta": "hello"
                },
                {
                    "kind": "message_part_updated",
                    "message_id": "msg_assistant",
                    "part_id": "prt_1"
                },
                {
                    "kind": "completion",
                    "status": "idle"
                }
            ])
        );
    }

    #[tokio::test]
    async fn orchestrator_ingests_opencode_events_into_store() {
        let client = OpenCodeClient::new("http://127.0.0.1:1").unwrap();
        let orchestrator = OpenCodeOrchestrator::new(client);
        let agent_id = AgentId("agent_1".to_string());
        let team_id = TeamId("team_1".to_string());
        orchestrator
            .insert_agent(
                agent_id.clone(),
                OpenCodeAgentRecord {
                    handle: AgentHandle {
                        id: agent_id.clone(),
                        team_id,
                        external_id: "child".to_string(),
                        name: "worker".to_string(),
                        agent: None,
                        metadata: None,
                    },
                },
            )
            .await;

        let count = orchestrator
            .ingest_event(
                &agent_id,
                &serde_json::json!({
                    "type": "session.idle",
                    "properties": { "sessionID": "child" }
                }),
            )
            .await
            .unwrap();
        assert_eq!(count, 1);

        let events = orchestrator.event_store().get(&agent_id);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0].kind,
            HarnessEventKind::Completion {
                status: HarnessStatus::Idle
            }
        ));
    }

    #[tokio::test]
    async fn orchestrator_wait_empty_targets_returns_immediately() {
        let client = OpenCodeClient::new("http://127.0.0.1:1").unwrap();
        let orchestrator = OpenCodeOrchestrator::new(client);

        let wait = orchestrator
            .wait(&[], Duration::from_secs(60))
            .await
            .unwrap();

        assert!(!wait.timed_out);
        assert!(wait.statuses.is_empty());
    }

    #[tokio::test]
    #[ignore = "requires binding a loopback TCP listener"]
    async fn orchestrator_event_listener_ingests_server_sse() {
        let server = TestOpenCodeServer::spawn().await;
        let client = OpenCodeClient::new(server.base_url()).unwrap();
        let orchestrator = OpenCodeOrchestrator::new(client);
        let agent_id = AgentId("agent_1".to_string());
        orchestrator
            .insert_agent(
                agent_id.clone(),
                OpenCodeAgentRecord {
                    handle: AgentHandle {
                        id: agent_id.clone(),
                        team_id: TeamId("team_1".to_string()),
                        external_id: "child".to_string(),
                        name: "worker".to_string(),
                        agent: None,
                        metadata: None,
                    },
                },
            )
            .await;

        let handle = orchestrator
            .start_event_listener(&agent_id, None, None)
            .await
            .unwrap();
        handle.await.unwrap().unwrap();

        let events = orchestrator.event_store().get(&agent_id);
        assert!(events.iter().any(|event| {
            matches!(
                event.kind,
                HarnessEventKind::MessageDelta {
                    ref field,
                    ref delta
                } if field == "text" && delta == "hello"
            )
        }));
        assert!(events.iter().any(|event| {
            matches!(
                event.kind,
                HarnessEventKind::Completion {
                    status: HarnessStatus::Idle
                }
            )
        }));
    }

    #[tokio::test]
    #[ignore = "requires binding a loopback TCP listener"]
    async fn client_round_trips_core_opencode_routes() {
        let server = TestOpenCodeServer::spawn().await;
        let client = OpenCodeClient::new(server.base_url()).unwrap();

        let health = client.health().await.unwrap();
        assert!(health.healthy);

        let root = client
            .create_session(OpenCodeCreateSession {
                parent_id: None,
                title: Some("team".to_string()),
                permission: None,
                workspace_id: None,
            })
            .await
            .unwrap();
        assert_eq!(root.id, "root");

        let child = client
            .create_session(OpenCodeCreateSession {
                parent_id: Some(root.id.clone()),
                title: Some("worker".to_string()),
                permission: None,
                workspace_id: None,
            })
            .await
            .unwrap();
        assert_eq!(child.id, "child");
        assert_eq!(child.parent_id.as_deref(), Some("root"));

        client
            .prompt_async(&child.id, OpenCodePrompt::text("hello"))
            .await
            .unwrap();

        let children = client.children(&root.id).await.unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].id, "child");

        let statuses = client.status().await.unwrap();
        assert!(matches!(
            statuses.get("child"),
            Some(OpenCodeSessionStatus::Idle)
        ));

        let diff = client.diff(&child.id, None).await.unwrap();
        assert_eq!(diff[0]["path"], "src/lib.rs");

        assert!(client.abort(&child.id).await.unwrap());

        let requests = server.requests();
        assert!(requests.iter().any(|req| {
            req.method == "POST"
                && req.path == "/session/child/prompt_async"
                && req.body.contains("hello")
        }));
    }

    #[tokio::test]
    #[ignore = "requires binding a loopback TCP listener"]
    async fn orchestrator_creates_worker_sends_and_collects_artifacts() {
        let server = TestOpenCodeServer::spawn().await;
        let client = OpenCodeClient::new(server.base_url()).unwrap();
        let orchestrator =
            OpenCodeOrchestrator::new(client).with_poll_interval(Duration::from_millis(1));

        let team = orchestrator
            .create_team(TeamSpec {
                name: "team".to_string(),
                title: None,
                permission: None,
                workspace_id: None,
            })
            .await
            .unwrap();
        assert_eq!(team.external_id, "root");

        let agent = orchestrator
            .spawn_agent(SpawnSpec {
                team_id: team.id.clone(),
                name: "worker".to_string(),
                agent: Some("general".to_string()),
                model: Some(ModelRef {
                    provider_id: "anthropic".to_string(),
                    model_id: "claude-sonnet-4".to_string(),
                }),
                prompt: Some("do the work".to_string()),
                permission: None,
            })
            .await
            .unwrap();
        assert_eq!(agent.external_id, "child");

        assert_eq!(
            orchestrator.status(&agent.id).await.unwrap(),
            HarnessStatus::Idle
        );

        let wait = orchestrator
            .wait(std::slice::from_ref(&agent.id), Duration::from_millis(25))
            .await
            .unwrap();
        assert!(!wait.timed_out);

        let artifacts = orchestrator.artifacts(&agent.id).await.unwrap();
        assert_eq!(artifacts[0].kind, "opencode.diff");
        assert_eq!(artifacts[0].payload[0]["path"], "src/lib.rs");
    }

    #[derive(Debug, Clone)]
    struct CapturedRequest {
        method: String,
        path: String,
        body: String,
    }

    struct TestOpenCodeServer {
        addr: SocketAddr,
        requests: Arc<StdMutex<Vec<CapturedRequest>>>,
    }

    impl TestOpenCodeServer {
        async fn spawn() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let requests = Arc::new(StdMutex::new(Vec::new()));
            let state = Arc::new(TestServerState {
                requests: requests.clone(),
            });

            tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        break;
                    };
                    let state = state.clone();
                    tokio::spawn(async move {
                        let _ = state.handle(stream).await;
                    });
                }
            });

            Self { addr, requests }
        }

        fn base_url(&self) -> String {
            format!("http://{}", self.addr)
        }

        fn requests(&self) -> Vec<CapturedRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    struct TestServerState {
        requests: Arc<StdMutex<Vec<CapturedRequest>>>,
    }

    impl TestServerState {
        async fn handle(&self, mut stream: TcpStream) -> std::io::Result<()> {
            let request = read_request(&mut stream).await?;
            let response = self.response(&request);
            self.requests.lock().unwrap().push(request);
            stream.write_all(response.as_bytes()).await?;
            stream.shutdown().await
        }

        fn response(&self, request: &CapturedRequest) -> String {
            let path = request.path.split('?').next().unwrap_or(&request.path);
            match (request.method.as_str(), path) {
                ("GET", "/global/health") => {
                    json_response(200, r#"{"healthy":true,"version":"test"}"#)
                }
                ("POST", "/session") => {
                    if request.body.contains(r#""parentID":"root""#) {
                        json_response(200, r#"{"id":"child","title":"worker","parentID":"root"}"#)
                    } else {
                        json_response(200, r#"{"id":"root","title":"team"}"#)
                    }
                }
                ("GET", "/session/root/children") => json_response(
                    200,
                    r#"[{"id":"child","title":"worker","parentID":"root"}]"#,
                ),
                ("GET", "/session/status") => json_response(200, r#"{"child":{"type":"idle"}}"#),
                ("GET", "/event") => response(
                    200,
                    "text/event-stream",
                    concat!(
                        "data: {\"type\":\"message.updated\",\"properties\":{\"info\":{\"id\":\"msg_assistant\",\"sessionID\":\"child\",\"role\":\"assistant\"}}}\n\n",
                        "data: {\"type\":\"message.part.delta\",\"properties\":{\"messageID\":\"msg_assistant\",\"partID\":\"prt_1\",\"partType\":\"text\",\"field\":\"text\",\"delta\":\"hello\"}}\n\n",
                        "data: {\"type\":\"session.idle\",\"properties\":{\"sessionID\":\"child\"}}\n\n",
                    ),
                ),
                ("GET", "/session/child/diff") => {
                    json_response(200, r#"[{"path":"src/lib.rs","type":"modified"}]"#)
                }
                ("POST", "/session/child/prompt_async") => empty_response(204),
                ("POST", "/session/child/abort") => json_response(200, "true"),
                _ => json_response(404, r#"{"error":"not found"}"#),
            }
        }
    }

    async fn read_request(stream: &mut TcpStream) -> std::io::Result<CapturedRequest> {
        let mut buf = Vec::new();
        let header_end = loop {
            let mut chunk = [0_u8; 1024];
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                break find_header_end(&buf).unwrap_or(buf.len());
            }
            buf.extend_from_slice(&chunk[..read]);
            if let Some(end) = find_header_end(&buf) {
                break end;
            }
        };

        let headers = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let content_length = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .or_else(|| {
                headers
                    .lines()
                    .find_map(|line| line.strip_prefix("Content-Length:"))
            })
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(0);

        let body_start = header_end + 4;
        while buf.len().saturating_sub(body_start) < content_length {
            let mut chunk = [0_u8; 1024];
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read]);
        }

        let request_line = headers.lines().next().unwrap_or_default();
        let mut request_parts = request_line.split_whitespace();
        let method = request_parts.next().unwrap_or_default().to_string();
        let path = request_parts.next().unwrap_or_default().to_string();
        let body = String::from_utf8_lossy(&buf[body_start..]).to_string();

        Ok(CapturedRequest { method, path, body })
    }

    fn find_header_end(buf: &[u8]) -> Option<usize> {
        buf.windows(4).position(|window| window == b"\r\n\r\n")
    }

    fn json_response(status: u16, body: &str) -> String {
        response(status, "application/json", body)
    }

    fn empty_response(status: u16) -> String {
        response(status, "text/plain", "")
    }

    fn response(status: u16, content_type: &str, body: &str) -> String {
        let reason = match status {
            200 => "OK",
            204 => "No Content",
            404 => "Not Found",
            _ => "OK",
        };
        format!(
            "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }
}
