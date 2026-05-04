use crate::agent_card::*;
use crate::artifact::Artifact;
use crate::cid_util;
use crate::error::ProtoError;
use crate::jsonrpc::*;
use crate::message::*;
use crate::method::A2AMethod;
use crate::notification::*;
use crate::part::{FileContent, Part};
use crate::request::*;
use crate::task::*;

// ── helpers ──────────────────────────────────────────────────────────

fn sample_message(role: Role) -> Message {
    let mut msg = Message::new(
        role,
        vec![Part::Text {
            text: "hello".into(),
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

fn sample_task() -> Task {
    Task {
        id: "task-1".into(),
        context_id: None,
        status: TaskStatus {
            state: TaskState::Submitted,
            message: None,
            timestamp: chrono::Utc::now(),
        },
        history: vec![],
        artifacts: vec![],
        metadata: None,
    }
}

// ── TaskState transition tests ───────────────────────────────────────

#[test]
fn valid_transitions_from_submitted() {
    assert!(TaskState::Submitted.can_transition_to(TaskState::Working));
    assert!(TaskState::Submitted.can_transition_to(TaskState::Rejected));
    assert!(TaskState::Submitted.can_transition_to(TaskState::Canceled));
}

#[test]
fn valid_transitions_from_working() {
    assert!(TaskState::Working.can_transition_to(TaskState::Completed));
    assert!(TaskState::Working.can_transition_to(TaskState::Failed));
    assert!(TaskState::Working.can_transition_to(TaskState::Canceled));
    assert!(TaskState::Working.can_transition_to(TaskState::InputRequired));
    assert!(TaskState::Working.can_transition_to(TaskState::AuthRequired));
}

#[test]
fn valid_transitions_from_input_required() {
    assert!(TaskState::InputRequired.can_transition_to(TaskState::Working));
    assert!(TaskState::InputRequired.can_transition_to(TaskState::Canceled));
}

#[test]
fn valid_transitions_from_auth_required() {
    assert!(TaskState::AuthRequired.can_transition_to(TaskState::Working));
    assert!(TaskState::AuthRequired.can_transition_to(TaskState::Canceled));
}

#[test]
fn terminal_states_cannot_transition() {
    for terminal in [
        TaskState::Completed,
        TaskState::Failed,
        TaskState::Canceled,
        TaskState::Rejected,
    ] {
        assert!(terminal.is_terminal());
        for target in [
            TaskState::Submitted,
            TaskState::Working,
            TaskState::Completed,
            TaskState::Failed,
            TaskState::Canceled,
            TaskState::Rejected,
            TaskState::InputRequired,
            TaskState::AuthRequired,
        ] {
            assert!(
                !terminal.can_transition_to(target),
                "{terminal:?} should not transition to {target:?}"
            );
        }
    }
}

#[test]
fn invalid_transitions() {
    assert!(!TaskState::Submitted.can_transition_to(TaskState::Completed));
    assert!(!TaskState::Submitted.can_transition_to(TaskState::Failed));
    assert!(!TaskState::Submitted.can_transition_to(TaskState::Submitted));
    assert!(!TaskState::Working.can_transition_to(TaskState::Submitted));
    assert!(!TaskState::Working.can_transition_to(TaskState::Rejected));
    assert!(!TaskState::InputRequired.can_transition_to(TaskState::Completed));
    assert!(!TaskState::AuthRequired.can_transition_to(TaskState::Failed));
}

#[test]
fn task_transition_method_succeeds() {
    let mut task = sample_task();
    assert!(task.transition(TaskState::Working).is_ok());
    assert_eq!(task.status.state, TaskState::Working);
}

#[test]
fn task_transition_method_fails_on_invalid() {
    let mut task = sample_task();
    let err = task.transition(TaskState::Completed).unwrap_err();
    assert!(matches!(err, ProtoError::InvalidTransition { .. }));
    assert_eq!(task.status.state, TaskState::Submitted); // unchanged
}

#[test]
fn full_happy_path_transitions() {
    let mut task = sample_task();
    task.transition(TaskState::Working).unwrap();
    task.transition(TaskState::InputRequired).unwrap();
    task.transition(TaskState::Working).unwrap();
    task.transition(TaskState::Completed).unwrap();
    assert!(task.status.state.is_terminal());
}

// ── Serialization round-trip tests ───────────────────────────────────

#[test]
fn task_state_roundtrip() {
    for state in [
        TaskState::Submitted,
        TaskState::Working,
        TaskState::Completed,
        TaskState::Failed,
        TaskState::Canceled,
        TaskState::Rejected,
        TaskState::InputRequired,
        TaskState::AuthRequired,
    ] {
        let json = serde_json::to_string(&state).unwrap();
        let back: TaskState = serde_json::from_str(&json).unwrap();
        assert_eq!(state, back);
    }
}

#[test]
fn task_roundtrip() {
    let task = sample_task();
    let json = serde_json::to_string(&task).unwrap();
    let back: Task = serde_json::from_str(&json).unwrap();
    assert_eq!(back.id, task.id);
    assert_eq!(back.status.state, TaskState::Submitted);
}

#[test]
fn task_timestamp_is_rfc3339() {
    let task = sample_task();
    let val: serde_json::Value = serde_json::to_value(&task).unwrap();
    let ts = val["status"]["timestamp"].as_str().unwrap();
    // Must parse as RFC 3339
    chrono::DateTime::parse_from_rfc3339(ts).unwrap();
}

#[test]
fn task_history_field_name() {
    let task = sample_task();
    let val: serde_json::Value = serde_json::to_value(&task).unwrap();
    assert!(
        val.get("history").is_some(),
        "field should serialize as 'history'"
    );
    assert!(val.get("messages").is_none());
}

#[test]
fn message_roundtrip() {
    let msg = sample_message(Role::User);
    let json = serde_json::to_string(&msg).unwrap();
    let back: Message = serde_json::from_str(&json).unwrap();
    assert_eq!(back.role, Role::User);
}

#[test]
fn part_text_roundtrip() {
    let part = Part::Text {
        text: "hello".into(),
        metadata: None,
    };
    let json = serde_json::to_string(&part).unwrap();
    assert!(json.contains("\"type\":\"text\""));
    let back: Part = serde_json::from_str(&json).unwrap();
    assert_eq!(part, back);
}

#[test]
fn part_file_with_bytes_roundtrip() {
    let part = Part::File {
        file: FileContent::with_bytes("application/octet-stream", "AQID"),
        metadata: None,
    };
    let json = serde_json::to_string(&part).unwrap();
    assert!(json.contains("\"type\":\"file\""));
    let back: Part = serde_json::from_str(&json).unwrap();
    assert_eq!(part, back);
}

#[test]
fn part_file_with_uri_roundtrip() {
    let part = Part::File {
        file: FileContent::with_uri("application/pdf", "https://example.com/doc.pdf"),
        metadata: None,
    };
    let json = serde_json::to_string(&part).unwrap();
    let back: Part = serde_json::from_str(&json).unwrap();
    assert_eq!(part, back);
}

#[test]
fn part_data_roundtrip() {
    let part = Part::Data {
        data: serde_json::json!({"key": "value"}),
        metadata: None,
    };
    let json = serde_json::to_string(&part).unwrap();
    let back: Part = serde_json::from_str(&json).unwrap();
    assert_eq!(part, back);
}

#[test]
fn artifact_roundtrip() {
    let artifact = Artifact::new(vec![Part::Text {
        text: "result".into(),
        metadata: None,
    }])
    .with_name("output".into());
    let json = serde_json::to_string(&artifact).unwrap();
    let back: Artifact = serde_json::from_str(&json).unwrap();
    assert_eq!(back.parts.len(), 1);
}

#[test]
fn a2a_method_roundtrip() {
    let method = A2AMethod::SendMessage;
    let json = serde_json::to_string(&method).unwrap();
    assert_eq!(json, "\"message/send\"");
    let back: A2AMethod = serde_json::from_str(&json).unwrap();
    assert_eq!(back, A2AMethod::SendMessage);
}

#[test]
fn all_a2a_methods_roundtrip() {
    let methods = [
        A2AMethod::SendMessage,
        A2AMethod::SendStreamingMessage,
        A2AMethod::GetTask,
        A2AMethod::ListTasks,
        A2AMethod::CancelTask,
        A2AMethod::SubscribeToTask,
        A2AMethod::CreateTaskPushNotificationConfig,
        A2AMethod::GetTaskPushNotificationConfig,
        A2AMethod::ListTaskPushNotificationConfigs,
        A2AMethod::DeleteTaskPushNotificationConfig,
        A2AMethod::GetExtendedAgentCard,
    ];
    for method in methods {
        let json = serde_json::to_string(&method).unwrap();
        let back: A2AMethod = serde_json::from_str(&json).unwrap();
        assert_eq!(method, back);
    }
}

#[test]
fn jsonrpc_id_roundtrip() {
    let id_str = JsonRpcId::String("abc".to_string());
    let json = serde_json::to_string(&id_str).unwrap();
    let back: JsonRpcId = serde_json::from_str(&json).unwrap();
    assert_eq!(id_str, back);

    let id_num = JsonRpcId::Number(42);
    let json = serde_json::to_string(&id_num).unwrap();
    let back: JsonRpcId = serde_json::from_str(&json).unwrap();
    assert_eq!(id_num, back);

    let id_null = JsonRpcId::Null;
    let json = serde_json::to_string(&id_null).unwrap();
    let back: JsonRpcId = serde_json::from_str(&json).unwrap();
    assert_eq!(id_null, back);
}

#[test]
fn jsonrpc_request_roundtrip() {
    let req = JsonRpcRequest::new(1, A2AMethod::GetTask, Some(serde_json::json!({"id": "t1"})));
    let json = serde_json::to_string(&req).unwrap();
    let back: JsonRpcRequest = serde_json::from_str(&json).unwrap();
    assert_eq!(back.jsonrpc, "2.0");
    assert_eq!(back.method, A2AMethod::GetTask);
}

#[test]
fn jsonrpc_response_success_helpers() {
    let resp = JsonRpcResponse::success(JsonRpcId::Number(1), serde_json::json!({"ok": true}));
    assert!(resp.result.is_some());
    assert!(resp.error.is_none());

    let resp = JsonRpcResponse::error(JsonRpcId::Number(1), -32600, "Invalid request", None);
    assert!(resp.result.is_none());
    assert!(resp.error.is_some());
    assert_eq!(resp.error.unwrap().code, -32600);
}

#[test]
fn jsonrpc_response_error_roundtrip() {
    let resp = JsonRpcResponse {
        jsonrpc: "2.0".into(),
        id: JsonRpcId::Number(1),
        result: None,
        error: Some(JsonRpcError {
            code: -32600,
            message: "Invalid request".into(),
            data: None,
        }),
    };
    let json = serde_json::to_string(&resp).unwrap();
    let back: JsonRpcResponse = serde_json::from_str(&json).unwrap();
    assert!(back.error.is_some());
    assert_eq!(back.error.unwrap().code, -32600);
}

#[test]
fn agent_card_roundtrip() {
    let card = AgentCard {
        name: "test-agent".into(),
        description: Some("A test agent".into()),
        did: "did:key:z6Mk...".into(),
        version: "1.0.0".into(),
        capabilities: AgentCapabilities {
            streaming: true,
            push_notifications: false,
            state_transition_history: true,
            extended_agent_card: false,
        },
        skills: vec![AgentSkill {
            id: "echo".into(),
            name: "Echo".into(),
            description: Some("Echoes input".into()),
            tags: vec!["test".into()],
            examples: vec!["say hello".into()],
            input_modes: None,
            output_modes: None,
        }],
        default_input_modes: vec!["text".into()],
        default_output_modes: vec!["text".into()],
        provider: Some(AgentProvider {
            organization: "Test Corp".into(),
            url: None,
        }),
        documentation_url: None,
        icon_url: None,
        security_schemes: None,
        security: None,
        extensions: None,
        metadata: None,
    };
    let json = serde_json::to_string(&card).unwrap();
    let back: AgentCard = serde_json::from_str(&json).unwrap();
    assert_eq!(back.name, "test-agent");
    assert_eq!(back.did, "did:key:z6Mk...");
    assert!(back.capabilities.streaming);
    assert_eq!(back.skills.len(), 1);
}

#[test]
fn push_notification_config_roundtrip() {
    let config = TaskPushNotificationConfig {
        id: Some("cfg-1".into()),
        task_id: Some("task-1".into()),
        url: "/ip4/127.0.0.1/tcp/4001".into(),
        token: Some("tok-abc".into()),
        authentication: Some(AuthenticationInfo {
            scheme: "Bearer".into(),
            credentials: Some("secret".into()),
        }),
    };
    let json = serde_json::to_string(&config).unwrap();
    let back: TaskPushNotificationConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(back.url, "/ip4/127.0.0.1/tcp/4001");
    assert_eq!(back.authentication.unwrap().scheme, "Bearer");
}

#[test]
fn send_message_request_roundtrip() {
    let req = SendMessageRequest {
        message: sample_message(Role::User),
        configuration: Some(SendMessageConfiguration {
            accepted_output_modes: Some(vec!["text".into()]),
            task_push_notification_config: None,
            history_length: Some(10),
            return_immediately: false,
        }),
        metadata: None,
    };
    let json = serde_json::to_string(&req).unwrap();
    let back: SendMessageRequest = serde_json::from_str(&json).unwrap();
    assert!(back.configuration.is_some());
}

#[test]
fn task_status_update_event_roundtrip() {
    let event = TaskStatusUpdateEvent {
        task_id: "task-1".into(),
        context_id: None,
        status: TaskStatus {
            state: TaskState::Working,
            message: None,
            timestamp: chrono::Utc::now(),
        },
        metadata: None,
    };
    let json = serde_json::to_string(&event).unwrap();
    let back: TaskStatusUpdateEvent = serde_json::from_str(&json).unwrap();
    assert_eq!(back.task_id, "task-1");
    assert_eq!(back.status.state, TaskState::Working);
}

#[test]
fn task_artifact_update_event_roundtrip() {
    let event = TaskArtifactUpdateEvent {
        task_id: "task-1".into(),
        context_id: None,
        artifact: Artifact::new(vec![Part::Text {
            text: "chunk".into(),
            metadata: None,
        }]),
        append: true,
        last_chunk: false,
        metadata: None,
    };
    let json = serde_json::to_string(&event).unwrap();
    let back: TaskArtifactUpdateEvent = serde_json::from_str(&json).unwrap();
    assert!(back.append);
    assert!(!back.last_chunk);
}

#[test]
fn role_serialization() {
    assert_eq!(serde_json::to_string(&Role::User).unwrap(), "\"user\"");
    assert_eq!(serde_json::to_string(&Role::Agent).unwrap(), "\"agent\"");
}

#[test]
fn error_display() {
    let err = ProtoError::InvalidTransition {
        from: TaskState::Submitted,
        to: TaskState::Completed,
    };
    let msg = err.to_string();
    assert!(msg.contains("Submitted"));
    assert!(msg.contains("Completed"));
}

// ── Critical: CID completeness tests ─────────────────────────────────

#[test]
fn message_compute_id_includes_all_fields() {
    let prev = cid_util::cid_from_blake3(b"prev");
    let msg1 = Message::new(
        Role::User,
        vec![Part::Text {
            text: "hello".into(),
            metadata: None,
        }],
    )
    .chain(prev);
    let mut base = Message::new(
        Role::User,
        vec![Part::Text {
            text: "hello".into(),
            metadata: None,
        }],
    );
    base.context_id = Some("ctx-1".into());
    let msg2 = base.chain(prev);
    assert_ne!(msg1.message_id, msg2.message_id);
}

#[test]
fn artifact_compute_id_includes_all_fields() {
    let a1 = Artifact::new(vec![Part::Text {
        text: "result".into(),
        metadata: None,
    }]);
    let a2 = Artifact::new(vec![Part::Text {
        text: "result".into(),
        metadata: None,
    }])
    .with_description("desc".into());
    assert_ne!(a1.artifact_id, a2.artifact_id);
}

#[test]
fn artifact_with_description_recomputes_id() {
    let a1 = Artifact::new(vec![Part::Text {
        text: "result".into(),
        metadata: None,
    }]);
    let a2 = a1.clone().with_description("desc".into());
    assert_ne!(a1.artifact_id, a2.artifact_id);
    assert_eq!(a2.description, Some("desc".into()));
}

// ── High: state transition tests ─────────────────────────────────────

#[test]
fn valid_transitions_submitted_to_input_required_and_auth_required() {
    assert!(TaskState::Submitted.can_transition_to(TaskState::InputRequired));
    assert!(TaskState::Submitted.can_transition_to(TaskState::AuthRequired));
}

#[test]
fn valid_transition_working_to_working() {
    assert!(TaskState::Working.can_transition_to(TaskState::Working));
}

// ── High: JSON-RPC validation tests ──────────────────────────────────

#[test]
fn jsonrpc_request_validate_ok() {
    let req = JsonRpcRequest::new(1, A2AMethod::GetTask, None);
    assert!(req.validate().is_ok());
}

#[test]
fn jsonrpc_request_validate_fails_on_wrong_version() {
    let mut req = JsonRpcRequest::new(1, A2AMethod::GetTask, None);
    req.jsonrpc = "1.0".into();
    let err = req.validate().unwrap_err();
    assert!(matches!(err, ProtoError::InvalidJsonRpcRequest(..)));
}

#[test]
fn jsonrpc_response_validate_ok_for_success() {
    let resp = JsonRpcResponse::success(JsonRpcId::Number(1), serde_json::json!({"ok": true}));
    assert!(resp.validate().is_ok());
}

#[test]
fn jsonrpc_response_validate_ok_for_error() {
    let resp = JsonRpcResponse::error(JsonRpcId::Number(1), -32600, "bad request", None);
    assert!(resp.validate().is_ok());
}

#[test]
fn jsonrpc_response_validate_fails_when_both_set() {
    let mut resp = JsonRpcResponse::success(JsonRpcId::Number(1), serde_json::json!({"ok": true}));
    resp.error = Some(JsonRpcError {
        code: -1,
        message: "err".into(),
        data: None,
    });
    let err = resp.validate().unwrap_err();
    assert!(matches!(err, ProtoError::InvalidJsonRpcResponse(..)));
}

#[test]
fn jsonrpc_response_validate_fails_when_neither_set() {
    let resp = JsonRpcResponse {
        jsonrpc: "2.0".into(),
        id: JsonRpcId::Number(1),
        result: None,
        error: None,
    };
    let err = resp.validate().unwrap_err();
    assert!(matches!(err, ProtoError::InvalidJsonRpcResponse(..)));
}

// ── High: FileContent validation tests ───────────────────────────────

#[test]
fn file_content_validate_ok_with_bytes() {
    let fc = FileContent::with_bytes("text/plain", "hello");
    assert!(fc.validate().is_ok());
}

#[test]
fn file_content_validate_ok_with_uri() {
    let fc = FileContent::with_uri("text/plain", "https://example.com");
    assert!(fc.validate().is_ok());
}

#[test]
fn file_content_validate_fails_when_both_set() {
    let mut fc = FileContent::with_bytes("text/plain", "hello");
    fc.uri = Some("https://example.com".into());
    let err = fc.validate().unwrap_err();
    assert!(matches!(err, ProtoError::InvalidFileContent(..)));
}

#[test]
fn file_content_validate_fails_when_neither_set() {
    let fc = FileContent {
        mime_type: None,
        bytes: None,
        uri: None,
    };
    let err = fc.validate().unwrap_err();
    assert!(matches!(err, ProtoError::InvalidFileContent(..)));
}

// ── High: request validation tests ───────────────────────────────────

#[test]
fn send_message_request_validate_rejects_negative_history_length() {
    let req = SendMessageRequest {
        message: sample_message(Role::User),
        configuration: Some(SendMessageConfiguration {
            accepted_output_modes: None,
            task_push_notification_config: None,
            history_length: Some(-1),
            return_immediately: false,
        }),
        metadata: None,
    };
    let err = req.validate().unwrap_err();
    assert!(matches!(err, ProtoError::InvalidHistoryLength(-1)));
}

#[test]
fn send_message_request_validate_accepts_positive_history_length() {
    let req = SendMessageRequest {
        message: sample_message(Role::User),
        configuration: Some(SendMessageConfiguration {
            accepted_output_modes: None,
            task_push_notification_config: None,
            history_length: Some(10),
            return_immediately: false,
        }),
        metadata: None,
    };
    assert!(req.validate().is_ok());
}

#[test]
fn get_task_request_validate_rejects_negative_history_length() {
    let req = GetTaskRequest {
        id: "task-1".into(),
        history_length: Some(-5),
    };
    let err = req.validate().unwrap_err();
    assert!(matches!(err, ProtoError::InvalidHistoryLength(-5)));
}

#[test]
fn get_task_request_validate_accepts_positive_history_length() {
    let req = GetTaskRequest {
        id: "task-1".into(),
        history_length: Some(5),
    };
    assert!(req.validate().is_ok());
}

#[test]
fn list_tasks_request_validate_rejects_negative_page_size() {
    let req = ListTasksRequest {
        context_id: None,
        status: None,
        page_size: Some(-1),
        page_token: None,
        history_length: None,
        include_artifacts: None,
    };
    let err = req.validate().unwrap_err();
    assert!(matches!(err, ProtoError::InvalidPageSize(-1)));
}

#[test]
fn list_tasks_request_validate_rejects_negative_history_length() {
    let req = ListTasksRequest {
        context_id: None,
        status: None,
        page_size: None,
        page_token: None,
        history_length: Some(-1),
        include_artifacts: None,
    };
    let err = req.validate().unwrap_err();
    assert!(matches!(err, ProtoError::InvalidHistoryLength(-1)));
}

#[test]
fn list_tasks_request_validate_accepts_valid_values() {
    let req = ListTasksRequest {
        context_id: None,
        status: None,
        page_size: Some(10),
        page_token: None,
        history_length: Some(5),
        include_artifacts: None,
    };
    assert!(req.validate().is_ok());
}

// ── CID content addressing tests ─────────────────────────────────────

#[test]
fn test_blake3_hash_deterministic() {
    let h1 = cid_util::blake3_hash(b"hello agentswarm");
    let h2 = cid_util::blake3_hash(b"hello agentswarm");
    assert_eq!(h1, h2);
}

#[test]
fn test_blake3_hash_differs_on_input() {
    assert_ne!(cid_util::blake3_hash(b"foo"), cid_util::blake3_hash(b"bar"));
}

#[test]
fn test_cid_roundtrip() {
    let data = br#"{"message_id":"m1","role":"user"}"#;
    let cid = cid_util::cid_from_blake3(data);
    let cid_str = cid.to_string();
    let parsed = cid_util::parse_cid(&cid_str).unwrap();
    assert_eq!(cid, parsed);
}

#[test]
fn test_cid_different_data_different_cid() {
    let cid1 = cid_util::cid_from_blake3(b"data-A");
    let cid2 = cid_util::cid_from_blake3(b"data-B");
    assert_ne!(cid1, cid2);
}
