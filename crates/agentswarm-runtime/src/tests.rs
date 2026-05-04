use std::sync::Arc;

use agentswarm_proto::agent_card::*;
use agentswarm_proto::artifact::Artifact;
use agentswarm_proto::jsonrpc::JsonRpcRequest;
use agentswarm_proto::message::*;
use agentswarm_proto::method::A2AMethod;
use agentswarm_proto::part::Part;
use agentswarm_proto::task::*;

use crate::agent::Agent;
use crate::error::RuntimeError;
use crate::executor::TaskExecutor;
use crate::tools::{Tool, ToolRegistry};

// ── Mock agent ───────────────────────────────────────────────────────

struct EchoAgent {
    card: AgentCard,
}

impl EchoAgent {
    fn new() -> Self {
        Self {
            card: AgentCard {
                name: "echo".into(),
                description: Some("Echoes input".into()),
                did: "did:key:z6MkTest".into(),
                version: "0.1.0".into(),
                capabilities: AgentCapabilities {
                    streaming: false,
                    push_notifications: false,
                    state_transition_history: false,
                    extended_agent_card: false,
                },
                skills: vec![],
                default_input_modes: vec!["text".into()],
                default_output_modes: vec!["text".into()],
                provider: None,
                documentation_url: None,
                icon_url: None,
                security_schemes: None,
                security: None,
                extensions: None,
                metadata: None,
            },
        }
    }
}

#[async_trait::async_trait]
impl Agent for EchoAgent {
    async fn handle_message(&self, message: Message) -> Result<Message, RuntimeError> {
        let text = message
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");

        let mut response = Message::new(
            Role::Agent,
            vec![Part::Text {
                text: format!("echo: {text}"),
                metadata: None,
            }],
        );
        response.context_id = message.context_id.clone();
        response.task_id = message.task_id.clone();
        Ok(response)
    }

    fn agent_card(&self) -> &AgentCard {
        &self.card
    }

    async fn handle_task(&self, _task: &mut Task) -> Result<Vec<Artifact>, RuntimeError> {
        Ok(vec![])
    }
}

// ── Mock tool ────────────────────────────────────────────────────────

struct AddTool;

#[async_trait::async_trait]
impl Tool for AddTool {
    fn name(&self) -> &str {
        "add"
    }

    fn description(&self) -> &str {
        "Adds two numbers"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "a": {"type": "number"},
                "b": {"type": "number"}
            }
        })
    }

    async fn execute(&self, input: serde_json::Value) -> Result<serde_json::Value, RuntimeError> {
        let a = input["a"].as_f64().unwrap_or(0.0);
        let b = input["b"].as_f64().unwrap_or(0.0);
        Ok(serde_json::json!({"result": a + b}))
    }
}

// ── Helper ───────────────────────────────────────────────────────────

fn sample_message(text: &str) -> Message {
    let mut msg = Message::new(
        Role::User,
        vec![Part::Text {
            text: text.into(),
            metadata: None,
        }],
    );
    msg.context_id = None;
    msg.task_id = None;
    msg.reference_task_ids = None;
    msg.extensions = None;
    msg.metadata = None;
    msg
}

// ── Tool registry tests ──────────────────────────────────────────────

#[test]
fn tool_registry_register_and_lookup() {
    let mut registry = ToolRegistry::new();
    assert!(registry.is_empty());

    registry.register(Box::new(AddTool));
    assert_eq!(registry.len(), 1);
    assert!(registry.get("add").is_some());
    assert!(registry.get("nonexistent").is_none());
}

#[test]
fn tool_registry_list() {
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(AddTool));
    let names = registry.list();
    assert!(names.contains(&"add"));
}

#[tokio::test]
async fn tool_registry_call() {
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(AddTool));

    let result = registry
        .call("add", serde_json::json!({"a": 3, "b": 4}))
        .await
        .unwrap();
    assert_eq!(result["result"], 7.0);
}

#[tokio::test]
async fn tool_registry_call_not_found() {
    let registry = ToolRegistry::new();
    let err = registry
        .call("nope", serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(matches!(err, RuntimeError::ToolNotFound(_)));
}

// ── Agent tests ──────────────────────────────────────────────────────

#[tokio::test]
async fn echo_agent_handle_message() {
    let agent = EchoAgent::new();
    let msg = sample_message("hello world");
    let response = agent.handle_message(msg).await.unwrap();

    assert_eq!(response.role, Role::Agent);
    match &response.parts[0] {
        Part::Text { text, .. } => assert_eq!(text, "echo: hello world"),
        _ => panic!("expected text part"),
    }
}

#[test]
fn echo_agent_card() {
    let agent = EchoAgent::new();
    let card = agent.agent_card();
    assert_eq!(card.name, "echo");
    assert_eq!(card.did, "did:key:z6MkTest");
}

// ── Executor tests ───────────────────────────────────────────────────

#[tokio::test]
async fn executor_send_message_creates_task() {
    let agent = Arc::new(EchoAgent::new());
    let executor = TaskExecutor::new(agent);

    let msg = sample_message("test input");
    let request = JsonRpcRequest::new(
        1,
        A2AMethod::SendMessage,
        Some(serde_json::json!({
            "message": serde_json::to_value(&msg).unwrap()
        })),
    );

    let response = executor.handle_request(request).await;
    assert!(
        response.error.is_none(),
        "expected success: {:?}",
        response.error
    );
    assert!(response.result.is_some());

    let task: Task = serde_json::from_value(response.result.unwrap()).unwrap();
    assert_eq!(task.status.state, TaskState::Completed);
    assert!(task.history.len() >= 2); // user msg + agent response
}

#[tokio::test]
async fn executor_get_task_not_found() {
    let agent = Arc::new(EchoAgent::new());
    let executor = TaskExecutor::new(agent);

    let request = JsonRpcRequest::new(
        1,
        A2AMethod::GetTask,
        Some(serde_json::json!({"id": "nonexistent"})),
    );

    let response = executor.handle_request(request).await;
    assert!(response.error.is_some());
    assert_eq!(
        response.error.unwrap().code,
        agentswarm_proto::jsonrpc::error_codes::TASK_NOT_FOUND
    );
}

#[tokio::test]
async fn executor_get_agent_card() {
    let agent = Arc::new(EchoAgent::new());
    let executor = TaskExecutor::new(agent);

    let request = JsonRpcRequest::new(1, A2AMethod::GetExtendedAgentCard, None);

    let response = executor.handle_request(request).await;
    assert!(response.error.is_none());
    let card: AgentCard = serde_json::from_value(response.result.unwrap()).unwrap();
    assert_eq!(card.name, "echo");
}

#[tokio::test]
async fn executor_list_tasks_empty() {
    let agent = Arc::new(EchoAgent::new());
    let executor = TaskExecutor::new(agent);

    let request = JsonRpcRequest::new(1, A2AMethod::ListTasks, Some(serde_json::json!({})));

    let response = executor.handle_request(request).await;
    assert!(response.error.is_none());
}

#[tokio::test]
async fn executor_cancel_task() {
    let agent = Arc::new(EchoAgent::new());
    let executor = TaskExecutor::new(agent.clone());

    // First create a task via send message.
    let msg = sample_message("to cancel");
    let request = JsonRpcRequest::new(
        1,
        A2AMethod::SendMessage,
        Some(serde_json::json!({
            "message": serde_json::to_value(&msg).unwrap()
        })),
    );
    let response = executor.handle_request(request).await;
    let task: Task = serde_json::from_value(response.result.unwrap()).unwrap();

    // Task is already Completed, so cancel should fail.
    let cancel_req = JsonRpcRequest::new(
        2,
        A2AMethod::CancelTask,
        Some(serde_json::json!({"id": task.id})),
    );
    let cancel_resp = executor.handle_request(cancel_req).await;
    assert!(
        cancel_resp.error.is_some(),
        "canceling a completed task should fail"
    );
}
