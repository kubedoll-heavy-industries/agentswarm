use crate::task::TaskState;

#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("invalid state transition from {from:?} to {to:?}")]
    InvalidTransition { from: TaskState, to: TaskState },

    #[error("task not found: {0}")]
    TaskNotFound(String),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("invalid message: {0}")]
    InvalidMessage(String),

    #[error("invalid file content: {0}")]
    InvalidFileContent(String),

    #[error("invalid history length: {0}")]
    InvalidHistoryLength(i32),

    #[error("invalid page size: {0}")]
    InvalidPageSize(i32),

    #[error("invalid JSON-RPC request: {0}")]
    InvalidJsonRpcRequest(String),

    #[error("invalid JSON-RPC response: {0}")]
    InvalidJsonRpcResponse(String),
}
