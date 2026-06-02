use thiserror::Error;

#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("agent {alias} not found")]
    NotFound { alias: String },

    #[error("agent {alias} has no binding for harness {harness}")]
    NoBindingForHarness { alias: String, harness: String },

    #[error("agent {alias} has no bindings")]
    NoBindings { alias: String },

    #[error("agent {alias} already exists")]
    AlreadyExists { alias: String },

    #[error("DID {did} is already registered as agent {alias}")]
    DidAlreadyExists { did: String, alias: String },

    #[error("encoding error: {0}")]
    Encoding(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("storage error: {0}")]
    Storage(String),
}

pub type Result<T> = std::result::Result<T, RegistryError>;
