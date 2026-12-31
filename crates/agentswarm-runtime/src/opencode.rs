//! OpenCode harness adapter.
//!
//! This adapter uses OpenCode's local HTTP server as the execution substrate.
//! AgentSwarm owns durable team and agent addressing; OpenCode sessions are
//! treated as worker execution contexts.

use std::collections::HashMap;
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
use crate::harness::{
    AgentHandle, AgentId, AgentMessage, ArtifactRef, HarnessAdapter, HarnessStatus, MessageId,
    SendOptions, SpawnSpec, TargetStatus, TeamHandle, TeamId, TeamSpec, TerminationMode,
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
    ) -> Result<(), RuntimeError> {
        let url = self.endpoint(&format!("session/{session_id}/prompt_async"))?;
        let response = self.http.post(url).json(&input).send().await?;
        let _ = Self::check_status(response).await?;
        Ok(())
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
            pending_utf8: Vec::new(),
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
    // A transport chunk may end in the middle of a UTF-8 code point.
    pending_utf8: Vec<u8>,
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
                    self.append_utf8_chunk(&bytes)?;
                }
                Some(Err(error)) => return Err(error.into()),
                None => {
                    if !self.pending_utf8.is_empty() {
                        return Err(RuntimeError::AgentError(
                            "decode OpenCode SSE bytes: incomplete UTF-8 at end of stream".to_string(),
                        ));
                    }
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

    fn append_utf8_chunk(&mut self, bytes: &[u8]) -> Result<(), RuntimeError> {
        self.pending_utf8.extend_from_slice(bytes);
        match std::str::from_utf8(&self.pending_utf8) {
            Ok(text) => {
                self.buffer.push_str(text);
                self.pending_utf8.clear();
            }
            Err(error) if error.error_len().is_none() => {
                // Keep only the incomplete suffix; complete characters can be parsed now.
                let valid = error.valid_up_to();
                let text = std::str::from_utf8(&self.pending_utf8[..valid]).map_err(|error| {
                    RuntimeError::AgentError(format!("decode OpenCode SSE bytes: {error}"))
                })?;
                self.buffer.push_str(text);
                self.pending_utf8.drain(..valid);
            }
            Err(error) => {
                return Err(RuntimeError::AgentError(format!(
                    "decode OpenCode SSE bytes: {error}"
                )));
            }
        }
        Ok(())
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
}

#[async_trait]
impl HarnessAdapter for OpenCodeOrchestrator {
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
        let deadline = Instant::now() + timeout;
        loop {
            // Fetch all session statuses in a single call (fixes N+1).
            let all_statuses = self.client.status().await?;

            let mut statuses = Vec::with_capacity(targets.len());
            let mut any_final = false;
            for target in targets {
                let status = self.status_from_map(target, &all_statuses).await?;
                any_final |= status.is_final_for_wait();
                statuses.push(TargetStatus {
                    agent_id: target.clone(),
                    status,
                });
            }

            if any_final {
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

        Ok(previous)
    }

    async fn artifacts(&self, target: &AgentId) -> Result<Vec<ArtifactRef>, RuntimeError> {
        let record = self.agent_record(target).await?;
        let diff = self.client.diff(&record.handle.external_id, None).await?;
        Ok(vec![ArtifactRef {
            kind: "opencode.diff".to_string(),
            target_id: target.clone(),
            payload: diff,
        }])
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

    #[tokio::test]
    async fn sse_preserves_utf8_across_every_byte_boundary() {
        let text = "Ghana ɛ ɔ ₵ 🧪";
        let encoded = format!("data: {{\"text\":\"{text}\"}}\n\n");
        for split in 1..encoded.len() {
            let chunks = vec![
                Ok(bytes::Bytes::copy_from_slice(&encoded.as_bytes()[..split])),
                Ok(bytes::Bytes::copy_from_slice(&encoded.as_bytes()[split..])),
            ];
            let mut events = OpenCodeEventStream {
                chunks: futures::stream::iter(chunks).boxed(),
                buffer: String::new(),
                pending_utf8: Vec::new(),
            };
            let decoded = events.next_event().await.unwrap().unwrap();
            assert_eq!(decoded["text"], text, "split at byte {split}");
            assert!(events.next_event().await.unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn sse_preserves_utf8_one_byte_at_a_time() {
        let encoded = "data: {\"text\":\"ɛ ɔ ₵ 🧪\"}\n\n";
        let chunks = encoded
            .as_bytes()
            .iter()
            .map(|byte| Ok(bytes::Bytes::copy_from_slice(&[*byte])))
            .collect::<Vec<_>>();
        let mut events = OpenCodeEventStream {
            chunks: futures::stream::iter(chunks).boxed(),
            buffer: String::new(),
            pending_utf8: Vec::new(),
        };
        assert_eq!(events.next_event().await.unwrap().unwrap()["text"], "ɛ ɔ ₵ 🧪");
        assert!(events.next_event().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn sse_rejects_invalid_utf8() {
        let mut events = OpenCodeEventStream {
            chunks: futures::stream::iter(vec![Ok(bytes::Bytes::from_static(b"data: \xff"))]).boxed(),
            buffer: String::new(),
            pending_utf8: Vec::new(),
        };
        assert!(events.next_event().await.is_err());
    }

    #[tokio::test]
    async fn sse_rejects_truncated_utf8_at_stream_end() {
        let mut events = OpenCodeEventStream {
            chunks: futures::stream::iter(vec![Ok(bytes::Bytes::from_static(b"data: \xc9"))]).boxed(),
            buffer: String::new(),
            pending_utf8: Vec::new(),
        };
        assert!(events.next_event().await.is_err());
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
