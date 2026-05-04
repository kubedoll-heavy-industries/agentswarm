#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("agent error: {0}")]
    AgentError(String),

    #[error("task execution failed: {0}")]
    TaskExecution(String),

    #[error("tool not found: {0}")]
    ToolNotFound(String),

    #[error("llm error: {0}")]
    LlmError(String),

    #[error("proto error: {0}")]
    Proto(#[from] agentswarm_proto::error::ProtoError),

    #[error("network error: {0}")]
    Net(#[from] agentswarm_net::error::NetError),

    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("url error: {0}")]
    Url(#[from] url::ParseError),
}
