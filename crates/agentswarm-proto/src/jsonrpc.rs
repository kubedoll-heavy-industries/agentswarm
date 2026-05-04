use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::ProtoError;
use crate::method::A2AMethod;

/// JSON-RPC 2.0 identifier.
///
/// Per RFC 4627 / JSON-RPC 2.0 §4, the `id` member MUST be a String,
/// Number, or `null` (for notifications). Objects and arrays are forbidden.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JsonRpcId {
    String(String),
    Number(i64),
    Null,
}

impl fmt::Display for JsonRpcId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JsonRpcId::String(s) => write!(f, "{s}"),
            JsonRpcId::Number(n) => write!(f, "{n}"),
            JsonRpcId::Null => write!(f, "null"),
        }
    }
}

impl From<String> for JsonRpcId {
    fn from(s: String) -> Self {
        JsonRpcId::String(s)
    }
}

impl From<i64> for JsonRpcId {
    fn from(n: i64) -> Self {
        JsonRpcId::Number(n)
    }
}

impl From<()> for JsonRpcId {
    fn from(_: ()) -> Self {
        JsonRpcId::Null
    }
}

const JSONRPC_VERSION: &str = "2.0";

/// JSON-RPC 2.0 request adapted for libp2p streams.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: JsonRpcId,
    pub method: A2AMethod,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "authorization")]
    pub ucan: Option<String>,
}

/// JSON-RPC 2.0 response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: JsonRpcId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl JsonRpcRequest {
    pub fn new(
        id: impl Into<JsonRpcId>,
        method: A2AMethod,
        params: Option<serde_json::Value>,
    ) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: id.into(),
            method,
            params,
            ucan: None,
        }
    }

    pub fn with_ucan(
        id: impl Into<JsonRpcId>,
        method: A2AMethod,
        params: Option<serde_json::Value>,
        ucan: String,
    ) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: id.into(),
            method,
            params,
            ucan: Some(ucan),
        }
    }

    pub fn validate(&self) -> Result<(), ProtoError> {
        if self.jsonrpc != JSONRPC_VERSION {
            return Err(ProtoError::InvalidJsonRpcRequest(format!(
                "jsonrpc version must be '{}' but got '{}'",
                JSONRPC_VERSION, self.jsonrpc
            )));
        }
        Ok(())
    }
}

impl JsonRpcResponse {
    pub fn success(id: JsonRpcId, result: serde_json::Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn error(
        id: JsonRpcId,
        code: i32,
        message: impl Into<String>,
        data: Option<serde_json::Value>,
    ) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data,
            }),
        }
    }

    pub fn validate(&self) -> Result<(), ProtoError> {
        match (self.result.is_some(), self.error.is_some()) {
            (true, false) | (false, true) => Ok(()),
            (true, true) => Err(ProtoError::InvalidJsonRpcResponse(
                "exactly one of result or error must be present, but both are set".into(),
            )),
            (false, false) => Err(ProtoError::InvalidJsonRpcResponse(
                "exactly one of result or error must be present, but neither is set".into(),
            )),
        }
    }
}

/// Standard JSON-RPC 2.0 error codes.
pub mod error_codes {
    pub const PARSE_ERROR: i32 = -32700;
    pub const INVALID_REQUEST: i32 = -32600;
    pub const METHOD_NOT_FOUND: i32 = -32601;
    pub const INVALID_PARAMS: i32 = -32602;
    pub const INTERNAL_ERROR: i32 = -32603;

    // A2A-specific error codes (-32000 to -32099)
    pub const TASK_NOT_FOUND: i32 = -32001;
    pub const INVALID_STATE_TRANSITION: i32 = -32002;
    pub const AGENT_ERROR: i32 = -32000;
    pub const TOOL_NOT_FOUND: i32 = -32003;
    pub const LLM_ERROR: i32 = -32004;
    pub const AUTH_REQUIRED: i32 = -32005;
    pub const AUTH_INVALID: i32 = -32006;
}
