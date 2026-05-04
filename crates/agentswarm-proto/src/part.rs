use crate::error::ProtoError;
use serde::{Deserialize, Serialize};

/// The smallest content unit within messages or artifacts.
///
/// Conforms to the A2A specification: `Text`, `File`, and `Data` part types.
/// The `File` variant replaces the previous `Raw`/`Url` split with a single
/// `FileContent` that carries either inline bytes or a URI reference.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Part {
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        metadata: Option<serde_json::Value>,
    },
    File {
        file: FileContent,
        #[serde(skip_serializing_if = "Option::is_none")]
        metadata: Option<serde_json::Value>,
    },
    Data {
        data: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        metadata: Option<serde_json::Value>,
    },
}

/// File content carried inside a [`Part::File`].
///
/// Exactly one of `bytes` (base64url-encoded inline data) or `uri` (a URL
/// to retrieve the content from) should be set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FileContent {
    /// IANA MIME type of the file content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Base64url-encoded file bytes. Mutually exclusive with `uri`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<String>,
    /// URL to retrieve the file from. Mutually exclusive with `bytes`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
}

impl FileContent {
    /// Create a `FileContent` with inline base64url-encoded bytes.
    pub fn with_bytes(mime_type: impl Into<String>, bytes: impl Into<String>) -> Self {
        Self {
            mime_type: Some(mime_type.into()),
            bytes: Some(bytes.into()),
            uri: None,
        }
    }

    /// Create a `FileContent` with a URI reference.
    pub fn with_uri(mime_type: impl Into<String>, uri: impl Into<String>) -> Self {
        Self {
            mime_type: Some(mime_type.into()),
            bytes: None,
            uri: Some(uri.into()),
        }
    }

    pub fn validate(&self) -> Result<(), ProtoError> {
        match (self.bytes.is_some(), self.uri.is_some()) {
            (true, false) | (false, true) => Ok(()),
            (true, true) => Err(ProtoError::InvalidFileContent(
                "exactly one of bytes or uri must be present, but both are set".into(),
            )),
            (false, false) => Err(ProtoError::InvalidFileContent(
                "exactly one of bytes or uri must be present, but neither is set".into(),
            )),
        }
    }
}
