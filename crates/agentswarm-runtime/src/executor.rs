//! Task executor: processes tasks through the A2A state machine.
//!
//! Receives JSON-RPC requests from the network, creates or retrieves tasks,
//! dispatches to Agent implementations, and produces responses with streaming events.
//!
//! ## TOCTOU safety
//!
//! The task store uses per-task `Mutex` guards so that long-running agent
//! processing doesn't hold the global lock, while still preventing concurrent
//! state corruption on the same task.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::{Mutex, RwLock, broadcast};
use tracing::{info, warn};

use agentswarm_proto::jsonrpc::{JsonRpcRequest, JsonRpcResponse, error_codes};
use agentswarm_proto::message::{Message, Role};
use agentswarm_proto::method::A2AMethod;
use agentswarm_proto::notification::TaskPushNotificationConfig;
use agentswarm_proto::part::Part;
use agentswarm_proto::request::*;
use agentswarm_proto::task::{Task, TaskState, TaskStatus, TaskStatusUpdateEvent};

use crate::agent::Agent;
use crate::auth::{AuthMiddleware, auth_error_code};
use crate::error::RuntimeError;
use crate::store::TaskStore;

/// Default maximum number of tasks retained in memory.
const DEFAULT_MAX_TASKS: usize = 10_000;

/// Callback for streaming task events to the network layer.
#[async_trait::async_trait]
pub trait EventSink: Send + Sync {
    async fn on_status_update(&self, event: TaskStatusUpdateEvent);
    async fn on_artifact_update(&self, event: agentswarm_proto::task::TaskArtifactUpdateEvent);
}

/// Orchestrates task lifecycle, dispatching work to an Agent implementation.
pub struct TaskExecutor {
    agent: Arc<dyn Agent>,
    tasks: Arc<RwLock<HashMap<String, Arc<Mutex<Task>>>>>,
    event_sink: Option<Arc<dyn EventSink>>,
    max_tasks: usize,
    subscriptions: Arc<RwLock<HashMap<String, broadcast::Sender<TaskStatusUpdateEvent>>>>,
    notification_configs: Arc<RwLock<HashMap<String, TaskPushNotificationConfig>>>,
    auth: Option<AuthMiddleware>,
    max_subscriptions: usize,
    max_notification_configs: usize,
    store: Option<Arc<dyn TaskStore>>,
}

impl TaskExecutor {
    /// Create a new executor backed by the given agent.
    pub fn new(agent: Arc<dyn Agent>) -> Self {
        Self {
            agent,
            tasks: Arc::new(RwLock::new(HashMap::new())),
            event_sink: None,
            max_tasks: DEFAULT_MAX_TASKS,
            subscriptions: Arc::new(RwLock::new(HashMap::new())),
            notification_configs: Arc::new(RwLock::new(HashMap::new())),
            auth: None,
            max_subscriptions: 1000,
            max_notification_configs: 1000,
            store: None,
        }
    }

    /// Attach an event sink for streaming updates.
    pub fn with_event_sink(mut self, sink: Arc<dyn EventSink>) -> Self {
        self.event_sink = Some(sink);
        self
    }

    /// Set the maximum number of tasks retained in memory.
    pub fn with_max_tasks(mut self, max: usize) -> Self {
        self.max_tasks = max;
        self
    }

    /// Attach authentication middleware.
    pub fn with_auth(mut self, auth: AuthMiddleware) -> Self {
        self.auth = Some(auth);
        self
    }

    /// Set the maximum number of subscriptions.
    pub fn with_max_subscriptions(mut self, max: usize) -> Self {
        self.max_subscriptions = max;
        self
    }

    /// Set the maximum number of push notification configs.
    pub fn with_max_notification_configs(mut self, max: usize) -> Self {
        self.max_notification_configs = max;
        self
    }

    /// Attach a persistent task store.
    pub fn with_store(mut self, store: Arc<dyn TaskStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// Handle an inbound JSON-RPC request and produce a response.
    pub async fn handle_request(&self, request: JsonRpcRequest) -> JsonRpcResponse {
        let id = request.id.clone();
        if let Some(ref auth) = self.auth {
            let agent_did = &self.agent.agent_card().did;
            let resource = format!("a2a://{agent_did}/tasks");
            let action = match request.method {
                A2AMethod::SendMessage
                | A2AMethod::SendStreamingMessage
                | A2AMethod::CancelTask => "a2a/invoke",
                _ => "a2a/read",
            };
            if let Err(e) = auth
                .verify_request(request.ucan.as_deref(), &resource, action)
                .await
            {
                return JsonRpcResponse::error(id, auth_error_code(&e), e.to_string(), None);
            }
        }
        match self.dispatch(request).await {
            Ok(result) => JsonRpcResponse::success(id, result),
            Err(e) => JsonRpcResponse::error(id, error_code(&e), e.to_string(), None),
        }
    }

    /// Dispatch a request to the appropriate handler based on the A2A method.
    async fn dispatch(&self, request: JsonRpcRequest) -> Result<serde_json::Value, RuntimeError> {
        match request.method {
            A2AMethod::SendMessage => {
                let params: SendMessageRequest =
                    serde_json::from_value(request.params.unwrap_or(serde_json::Value::Null))
                        .map_err(|e| RuntimeError::AgentError(format!("invalid params: {e}")))?;
                let task = self.handle_send_message(params).await?;
                serde_json::to_value(&task).map_err(|e| RuntimeError::AgentError(e.to_string()))
            }
            A2AMethod::GetTask => {
                let params: GetTaskRequest =
                    serde_json::from_value(request.params.unwrap_or(serde_json::Value::Null))
                        .map_err(|e| RuntimeError::AgentError(format!("invalid params: {e}")))?;

                let task_snapshot = self.get_task_with_fallback(&params.id).await?;

                // Truncate history if requested
                let mut task = task_snapshot;
                if let Some(hist_len) = params.history_length {
                    truncate_history(&mut task, hist_len);
                }

                serde_json::to_value(&task).map_err(|e| RuntimeError::AgentError(e.to_string()))
            }
            A2AMethod::ListTasks => {
                let params: ListTasksRequest =
                    serde_json::from_value(request.params.unwrap_or(serde_json::json!({})))
                        .map_err(|e| RuntimeError::AgentError(format!("invalid params: {e}")))?;

                let mut all_tasks = self.list_all_tasks().await?;

                // Context filter
                if let Some(ref cid) = params.context_id {
                    all_tasks.retain(|t| t.context_id.as_ref() == Some(cid));
                }

                // Status filter
                if let Some(ref status_filter) = params.status {
                    let desired_state: TaskState =
                        serde_json::from_str(status_filter).map_err(|e| {
                            RuntimeError::AgentError(format!("invalid status filter: {e}"))
                        })?;
                    all_tasks.retain(|t| t.status.state == desired_state);
                }

                // Truncate history if requested
                if let Some(hist_len) = params.history_length {
                    for task in &mut all_tasks {
                        truncate_history(task, hist_len);
                    }
                }

                // Strip artifacts if not requested
                if params.include_artifacts != Some(true) {
                    for task in &mut all_tasks {
                        task.artifacts.clear();
                    }
                }

                let resp = ListTasksResponse {
                    tasks: all_tasks,
                    next_page_token: None,
                };
                serde_json::to_value(&resp).map_err(|e| RuntimeError::AgentError(e.to_string()))
            }
            A2AMethod::CancelTask => {
                let params: CancelTaskRequest =
                    serde_json::from_value(request.params.unwrap_or(serde_json::Value::Null))
                        .map_err(|e| RuntimeError::AgentError(format!("invalid params: {e}")))?;
                let task_arc = {
                    let tasks = self.tasks.read().await;
                    tasks
                        .get(&params.id)
                        .ok_or_else(|| {
                            RuntimeError::Proto(agentswarm_proto::error::ProtoError::TaskNotFound(
                                params.id.clone(),
                            ))
                        })?
                        .clone()
                };
                let mut task = task_arc.lock().await;
                task.transition(TaskState::Canceled)?;
                let task_snapshot = task.clone();
                drop(task);
                self.persist_task(&task_snapshot).await;
                self.emit_status_update(&task_snapshot).await;
                serde_json::to_value(&task_snapshot)
                    .map_err(|e| RuntimeError::AgentError(e.to_string()))
            }
            A2AMethod::GetExtendedAgentCard => {
                let card = self.agent.agent_card();
                serde_json::to_value(card).map_err(|e| RuntimeError::AgentError(e.to_string()))
            }
            A2AMethod::SendStreamingMessage => {
                let params: SendMessageRequest =
                    serde_json::from_value(request.params.unwrap_or(serde_json::Value::Null))
                        .map_err(|e| RuntimeError::AgentError(format!("invalid params: {e}")))?;
                let task = self.handle_send_message(params).await?;
                serde_json::to_value(&task).map_err(|e| RuntimeError::AgentError(e.to_string()))
            }
            A2AMethod::SubscribeToTask => {
                let params: SubscribeTaskRequest =
                    serde_json::from_value(request.params.unwrap_or(serde_json::Value::Null))
                        .map_err(|e| RuntimeError::AgentError(format!("invalid params: {e}")))?;
                self.subscribe_to_task(&params.id).await?;
                Ok(serde_json::Value::Null)
            }
            A2AMethod::CreateTaskPushNotificationConfig => {
                let params: CreatePushNotificationConfigRequest =
                    serde_json::from_value(request.params.unwrap_or(serde_json::Value::Null))
                        .map_err(|e| RuntimeError::AgentError(format!("invalid params: {e}")))?;
                let config = self.create_push_notification_config(params).await?;
                serde_json::to_value(&config).map_err(|e| RuntimeError::AgentError(e.to_string()))
            }
            A2AMethod::GetTaskPushNotificationConfig => {
                let params: GetPushNotificationConfigRequest =
                    serde_json::from_value(request.params.unwrap_or(serde_json::Value::Null))
                        .map_err(|e| RuntimeError::AgentError(format!("invalid params: {e}")))?;
                let config = self.get_push_notification_config(&params.id).await?;
                serde_json::to_value(&config).map_err(|e| RuntimeError::AgentError(e.to_string()))
            }
            A2AMethod::ListTaskPushNotificationConfigs => {
                let params: ListPushNotificationConfigsRequest =
                    serde_json::from_value(request.params.unwrap_or(serde_json::Value::Null))
                        .map_err(|e| RuntimeError::AgentError(format!("invalid params: {e}")))?;
                let configs = self
                    .list_push_notification_configs(params.task_id.as_deref())
                    .await?;
                serde_json::to_value(&configs).map_err(|e| RuntimeError::AgentError(e.to_string()))
            }
            A2AMethod::DeleteTaskPushNotificationConfig => {
                let params: DeletePushNotificationConfigRequest =
                    serde_json::from_value(request.params.unwrap_or(serde_json::Value::Null))
                        .map_err(|e| RuntimeError::AgentError(format!("invalid params: {e}")))?;
                self.delete_push_notification_config(&params.id).await?;
                Ok(serde_json::Value::Null)
            }
        }
    }

    /// Process a `message/send` request: create or update a task, then dispatch to the agent.
    ///
    /// Uses a per-task locking strategy: the global lock is held only for
    /// the initial state setup and the final state persistence, avoiding
    /// TOCTOU races where concurrent requests corrupt the same task state.
    async fn handle_send_message(&self, params: SendMessageRequest) -> Result<Task, RuntimeError> {
        let task_id = params
            .message
            .task_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());

        let immediate = params
            .configuration
            .as_ref()
            .is_some_and(|c| c.return_immediately);

        let hist_len = params.configuration.as_ref().and_then(|c| c.history_length);

        // Phase 1: Get or create the per-task mutex under global write lock.
        let task_arc = {
            let mut tasks = self.tasks.write().await;

            // Evict oldest completed task if at capacity.
            if !tasks.contains_key(&task_id) && tasks.len() >= self.max_tasks {
                let mut oldest: Option<(String, chrono::DateTime<chrono::Utc>)> = None;
                for (id, arc) in tasks.iter() {
                    let task = arc.lock().await;
                    if task.status.state.is_terminal()
                        && oldest
                            .as_ref()
                            .is_none_or(|(_, ts)| task.status.timestamp < *ts)
                    {
                        oldest = Some((id.clone(), task.status.timestamp));
                    }
                }
                if let Some((evict_id, _)) = oldest {
                    tasks.remove(&evict_id);
                }
            }

            let arc = tasks.entry(task_id.clone()).or_insert_with(|| {
                info!(task_id = %task_id, "creating new task");
                Arc::new(Mutex::new(Task {
                    id: task_id.clone(),
                    context_id: params.message.context_id.clone(),
                    status: TaskStatus {
                        state: TaskState::Submitted,
                        message: None,
                        timestamp: chrono::Utc::now(),
                    },
                    history: vec![],
                    artifacts: vec![],
                    metadata: params.metadata.clone(),
                }))
            });
            arc.clone()
        };

        // Phase 2: Lock per-task mutex and set up state.
        let task_snapshot = {
            let mut task = task_arc.lock().await;

            // Append the incoming message to history.
            task.history.push(params.message.clone());

            // Transition to Working.
            if task.status.state == TaskState::Submitted
                || task.status.state == TaskState::InputRequired
            {
                task.transition(TaskState::Working)?;
                self.emit_status_update(&task).await;
            }

            task.clone()
        };

        // If `return_immediately` is set, spawn background work and return.
        if immediate {
            let agent = self.agent.clone();
            let event_sink = self.event_sink.clone();
            let subscriptions = self.subscriptions.clone();
            let store = self.store.clone();
            let task_arc = task_arc.clone();
            let message = params.message.clone();
            let task_id_spawn = task_id.clone();
            let hist_len_spawn = hist_len;

            tokio::spawn(async move {
                let mut snapshot = {
                    let t = task_arc.lock().await;
                    t.clone()
                };

                match agent.handle_task(&mut snapshot).await {
                    Ok(artifacts) => {
                        if let Ok(response_msg) = agent.handle_message(message).await {
                            snapshot.history.push(response_msg);
                        }
                        snapshot.artifacts.extend(artifacts);
                        let _ = snapshot.transition(TaskState::Completed);
                        let event = TaskStatusUpdateEvent {
                            task_id: snapshot.id.clone(),
                            context_id: snapshot.context_id.clone(),
                            status: snapshot.status.clone(),
                            metadata: None,
                        };
                        if let Some(sink) = &event_sink {
                            sink.on_status_update(event.clone()).await;
                        }
                        let subs = subscriptions.read().await;
                        for (_, sender) in subs.iter() {
                            let _ = sender.send(event.clone());
                        }
                    }
                    Err(_) => {
                        let _ = snapshot.transition(TaskState::Failed);
                        let mut error_msg = Message::new(
                            Role::Agent,
                            vec![Part::Text {
                                text: "Task execution failed".to_string(),
                                metadata: None,
                            }],
                        );
                        error_msg.task_id = Some(task_id_spawn.clone());
                        snapshot.status.message = Some(error_msg);
                        let event = TaskStatusUpdateEvent {
                            task_id: snapshot.id.clone(),
                            context_id: snapshot.context_id.clone(),
                            status: snapshot.status.clone(),
                            metadata: None,
                        };
                        if let Some(sink) = &event_sink {
                            sink.on_status_update(event.clone()).await;
                        }
                        let subs = subscriptions.read().await;
                        for (_, sender) in subs.iter() {
                            let _ = sender.send(event.clone());
                        }
                    }
                }

                // Merge back.
                {
                    let mut stored = task_arc.lock().await;
                    stored.status = snapshot.status;
                    stored.artifacts = snapshot.artifacts;
                    stored.history = snapshot.history;
                }

                if let Some(hist_len) = hist_len_spawn {
                    let mut stored = task_arc.lock().await;
                    truncate_history(&mut stored, hist_len);
                }

                // Persist to store if configured.
                {
                    let stored = task_arc.lock().await;
                    if let Some(ref s) = store {
                        let _ = s.save(&stored).await;
                    }
                }
            });

            return Ok(task_snapshot);
        }

        // Phase 3: Process with the agent outside the lock.
        let mut task_snapshot = task_snapshot;
        match self.agent.handle_task(&mut task_snapshot).await {
            Ok(artifacts) => {
                let response_msg = self.agent.handle_message(params.message).await?;
                task_snapshot.history.push(response_msg);
                task_snapshot.artifacts.extend(artifacts);
                task_snapshot.transition(TaskState::Completed)?;
                self.emit_status_update(&task_snapshot).await;
            }
            Err(e) => {
                warn!(task_id = %task_id, error = %e, "task execution failed");
                task_snapshot.transition(TaskState::Failed)?;
                let mut error_msg = Message::new(
                    Role::Agent,
                    vec![Part::Text {
                        text: "Task execution failed".to_string(),
                        metadata: None,
                    }],
                );
                error_msg.task_id = Some(task_id.clone());
                task_snapshot.status.message = Some(error_msg);
                self.emit_status_update(&task_snapshot).await;
            }
        }

        // Phase 4: Merge back under per-task lock.
        {
            let mut stored = task_arc.lock().await;
            stored.status = task_snapshot.status;
            stored.artifacts = task_snapshot.artifacts;
            stored.history = task_snapshot.history;
        }

        // Apply history length truncation if requested.
        if let Some(hist_len) = hist_len {
            let mut stored = task_arc.lock().await;
            truncate_history(&mut stored, hist_len);
        }

        // Persist to store if configured.
        {
            let stored = task_arc.lock().await;
            self.persist_task(&stored).await;
        }

        // Return a fresh snapshot.
        let stored = task_arc.lock().await;
        Ok(stored.clone())
    }

    /// Emit a status update event if a sink is configured.
    async fn emit_status_update(&self, task: &Task) {
        let event = TaskStatusUpdateEvent {
            task_id: task.id.clone(),
            context_id: task.context_id.clone(),
            status: task.status.clone(),
            metadata: None,
        };
        if let Some(sink) = &self.event_sink {
            sink.on_status_update(event.clone()).await;
        }
        let subs = self.subscriptions.read().await;
        for (_, sender) in subs.iter() {
            let _ = sender.send(event.clone());
        }
    }

    /// Subscribe to status updates for a task.
    async fn subscribe_to_task(&self, task_id: &str) -> Result<(), RuntimeError> {
        let exists = {
            let tasks = self.tasks.read().await;
            tasks.contains_key(task_id)
        };
        if !exists {
            return Err(RuntimeError::Proto(
                agentswarm_proto::error::ProtoError::TaskNotFound(task_id.to_string()),
            ));
        }
        let mut subs = self.subscriptions.write().await;
        if subs.len() >= self.max_subscriptions {
            return Err(RuntimeError::AgentError(
                "maximum subscriptions reached".to_string(),
            ));
        }
        let (tx, _) = broadcast::channel(32);
        if let Some(old) = subs.get(task_id) {
            let _ = old.send(TaskStatusUpdateEvent {
                task_id: task_id.to_string(),
                context_id: None,
                status: agentswarm_proto::task::TaskStatus {
                    state: agentswarm_proto::task::TaskState::Canceled,
                    message: None,
                    timestamp: chrono::Utc::now(),
                },
                metadata: None,
            });
        }
        subs.insert(task_id.to_string(), tx);
        Ok(())
    }

    /// Create a push notification config for a task.
    async fn create_push_notification_config(
        &self,
        params: CreatePushNotificationConfigRequest,
    ) -> Result<TaskPushNotificationConfig, RuntimeError> {
        let mut configs = self.notification_configs.write().await;
        if configs.len() >= self.max_notification_configs {
            return Err(RuntimeError::AgentError(
                "maximum notification configs reached".to_string(),
            ));
        }
        let id = params
            .push_notification_config
            .id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
        let mut config = params.push_notification_config;
        config.id = Some(id.clone());
        config.task_id = Some(params.task_id);
        configs.insert(id.clone(), config.clone());
        Ok(config)
    }

    /// Get a push notification config by ID.
    async fn get_push_notification_config(
        &self,
        id: &str,
    ) -> Result<TaskPushNotificationConfig, RuntimeError> {
        let configs = self.notification_configs.read().await;
        configs
            .get(id)
            .cloned()
            .ok_or_else(|| RuntimeError::AgentError(format!("config {id} not found")))
    }

    /// List push notification configs, optionally filtered by task ID.
    async fn list_push_notification_configs(
        &self,
        task_id: Option<&str>,
    ) -> Result<Vec<TaskPushNotificationConfig>, RuntimeError> {
        let configs = self.notification_configs.read().await;
        let mut result: Vec<_> = configs
            .values()
            .filter(|c| task_id.is_none_or(|tid| c.task_id.as_ref() == Some(&tid.to_string())))
            .cloned()
            .collect();
        result.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(result)
    }

    /// Delete a push notification config by ID.
    async fn delete_push_notification_config(&self, id: &str) -> Result<(), RuntimeError> {
        let mut configs = self.notification_configs.write().await;
        configs
            .remove(id)
            .map(|_| ())
            .ok_or_else(|| RuntimeError::AgentError(format!("config {id} not found")))
    }

    /// Get the number of tracked tasks.
    pub async fn task_count(&self) -> usize {
        self.tasks.read().await.len()
    }

    /// Get a snapshot of a task by ID.
    pub async fn get_task(&self, id: &str) -> Option<Task> {
        let tasks = self.tasks.read().await;
        let task_arc = tasks.get(id)?;
        let task = task_arc.lock().await;
        Some(task.clone())
    }

    /// Persist a task to the configured store, if any.
    async fn persist_task(&self, task: &Task) {
        if let Some(ref store) = self.store
            && let Err(e) = store.save(task).await
        {
            warn!(task_id = %task.id, error = %e, "failed to persist task");
        }
    }

    /// Get a task from cache, falling back to the persistent store.
    async fn get_task_with_fallback(&self, id: &str) -> Result<Task, RuntimeError> {
        // Fast path: in-memory cache
        {
            let tasks = self.tasks.read().await;
            if let Some(arc) = tasks.get(id) {
                let task = arc.lock().await;
                return Ok(task.clone());
            }
        }

        // Slow path: persistent store
        if let Some(ref store) = self.store
            && let Some(task) = store.get(id).await?
        {
            // Load into cache for future locking
            let mut tasks = self.tasks.write().await;
            tasks.insert(id.to_string(), Arc::new(Mutex::new(task.clone())));
            return Ok(task);
        }

        Err(RuntimeError::Proto(
            agentswarm_proto::error::ProtoError::TaskNotFound(id.to_string()),
        ))
    }

    /// List all tasks, merging the in-memory cache with the persistent store.
    async fn list_all_tasks(&self) -> Result<Vec<Task>, RuntimeError> {
        let mut seen = std::collections::HashSet::new();
        let mut result = Vec::new();

        // Collect from cache
        {
            let tasks = self.tasks.read().await;
            for arc in tasks.values() {
                let task = arc.lock().await;
                seen.insert(task.id.clone());
                result.push(task.clone());
            }
        }

        // Collect from store, skipping those already in cache
        if let Some(ref store) = self.store {
            for task in store.list().await? {
                if seen.insert(task.id.clone()) {
                    result.push(task);
                }
            }
        }

        Ok(result)
    }
}

/// Truncate task history to the most recent `max_len` messages.
fn truncate_history(task: &mut Task, max_len: i32) {
    if max_len <= 0 {
        return;
    }
    let max = max_len as usize;
    if task.history.len() > max {
        let start = task.history.len() - max;
        task.history = task.history.split_off(start);
    }
}

/// Map runtime errors to JSON-RPC error codes.
fn error_code(err: &RuntimeError) -> i32 {
    match err {
        RuntimeError::Proto(agentswarm_proto::error::ProtoError::TaskNotFound(_)) => {
            error_codes::TASK_NOT_FOUND
        }
        RuntimeError::Proto(agentswarm_proto::error::ProtoError::InvalidTransition { .. }) => {
            error_codes::INVALID_STATE_TRANSITION
        }
        RuntimeError::ToolNotFound(_) => error_codes::TOOL_NOT_FOUND,
        RuntimeError::LlmError(_) => error_codes::LLM_ERROR,
        _ => error_codes::AGENT_ERROR,
    }
}
