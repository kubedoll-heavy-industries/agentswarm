//! Node configuration for agentswarm.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Top-level configuration for an agentswarm node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeConfig {
    /// Human-readable name for this agent.
    pub agent: AgentConfig,
    /// Network configuration.
    #[serde(default)]
    pub network: NetworkConfig,
    /// Optional persistent storage path.
    #[serde(default)]
    pub storage: StorageConfig,
    /// Optional tracing/logging configuration.
    #[serde(default)]
    pub tracing: TracingConfig,
    /// Ingress authentication configuration.
    #[serde(default)]
    pub auth: AuthConfig,
}

/// Configuration for the agent identity and capabilities.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    /// Human-readable name (e.g., "code-reviewer").
    pub name: String,
    /// Display name / title for the agent card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Brief description of what this agent does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Skills this agent advertises (e.g., ["rust", "code-review", "refactoring"]).
    #[serde(default)]
    pub skills: Vec<String>,
    /// Model provider configuration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelConfig>,
    /// Tools this agent can use.
    #[serde(default)]
    pub tools: Vec<ToolConfig>,
}

/// Model provider configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    /// Provider ID (e.g., "anthropic", "openai", "local").
    pub provider: String,
    /// Model ID (e.g., "claude-sonnet-4", "gpt-4o").
    pub model: String,
    /// Optional API key or base URL for local models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Optional base URL for the provider API.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

/// Tool configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolConfig {
    /// Execute a shell command.
    Shell { name: String, command: String },
    /// Read a file.
    ReadFile { name: String },
    /// Call an HTTP endpoint.
    Http {
        name: String,
        url: String,
        #[serde(default)]
        method: String,
    },
}

/// Network configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkConfig {
    /// Multiaddrs to listen on.
    #[serde(default = "default_listen_addrs")]
    pub listen_addrs: Vec<String>,
    /// Bootstrap peer multiaddrs.
    #[serde(default)]
    pub bootstrap_peers: Vec<String>,
    /// Enable mDNS for local peer discovery.
    #[serde(default = "default_true")]
    pub enable_mdns: bool,
    /// Enable Kademlia DHT.
    #[serde(default = "default_true")]
    pub enable_dht: bool,
    /// GossipSub topic namespace.
    #[serde(default = "default_topic_namespace")]
    pub topic_namespace: String,
    /// Allow private/reserved IP addresses.
    #[serde(default)]
    pub allow_private_addrs: bool,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            listen_addrs: default_listen_addrs(),
            bootstrap_peers: vec![],
            enable_mdns: true,
            enable_dht: true,
            topic_namespace: default_topic_namespace(),
            allow_private_addrs: false,
        }
    }
}

/// Storage configuration.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StorageConfig {
    /// Path to the SQLite database file.
    /// If unset, uses in-memory storage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db_path: Option<PathBuf>,
    /// Path to the DID key file.
    /// Defaults to `keys/did.pem` relative to the config file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_path: Option<PathBuf>,
}

/// Network ingress authentication configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthConfig {
    /// Require UCAN authorization tokens on inbound A2A JSON-RPC requests.
    #[serde(default = "default_true")]
    pub require_ucan: bool,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self { require_ucan: true }
    }
}

/// Tracing configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TracingConfig {
    /// Log level filter (e.g., "info", "debug", "agentswarm=debug").
    #[serde(default = "default_log_level")]
    pub log_level: String,
    /// Emit structured JSON logs.
    #[serde(default)]
    pub json: bool,
}

impl Default for TracingConfig {
    fn default() -> Self {
        Self {
            log_level: default_log_level(),
            json: false,
        }
    }
}

fn default_listen_addrs() -> Vec<String> {
    vec!["/ip4/0.0.0.0/tcp/0".to_string()]
}

fn default_topic_namespace() -> String {
    "agentswarm".to_string()
}

fn default_log_level() -> String {
    "info".to_string()
}

fn default_true() -> bool {
    true
}

impl NodeConfig {
    /// Load a configuration from a TOML file.
    pub fn from_file(path: &std::path::Path) -> anyhow::Result<Self> {
        let content = std::fs::read_to_string(path)?;
        let mut config: Self = toml::from_str(&content)?;
        // Resolve relative key path against config file directory.
        if let Some(ref key_path) = config.storage.key_path
            && key_path.is_relative()
            && let Some(parent) = path.parent()
        {
            config.storage.key_path = Some(parent.join(key_path));
        }
        // Resolve relative db path against config file directory.
        if let Some(ref db_path) = config.storage.db_path
            && db_path.is_relative()
            && let Some(parent) = path.parent()
        {
            config.storage.db_path = Some(parent.join(db_path));
        }
        Ok(config)
    }

    /// Save the configuration to a TOML file.
    pub fn to_file(&self, path: &std::path::Path) -> anyhow::Result<()> {
        let content = toml::to_string_pretty(self)?;
        std::fs::write(path, content)?;
        Ok(())
    }

    /// Generate a default configuration for a new agent.
    pub fn default_for(name: impl Into<String>) -> Self {
        Self {
            agent: AgentConfig {
                name: name.into(),
                title: None,
                description: None,
                skills: vec![],
                model: None,
                tools: vec![],
            },
            network: NetworkConfig::default(),
            storage: StorageConfig::default(),
            tracing: TracingConfig::default(),
            auth: AuthConfig::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_toml() {
        let config = NodeConfig::default_for("test-agent");
        let tmpfile = tempfile::NamedTempFile::new().unwrap();
        config.to_file(tmpfile.path()).unwrap();
        let loaded = NodeConfig::from_file(tmpfile.path()).unwrap();
        assert_eq!(loaded.agent.name, "test-agent");
    }

    #[test]
    fn parse_full_config() {
        let toml = r#"
[agent]
name = "code-reviewer"
title = "Code Reviewer"
description = "Reviews Rust code for correctness and style"
skills = ["rust", "code-review"]

[agent.model]
provider = "anthropic"
model = "claude-sonnet-4"

[[agent.tools]]
type = "shell"
name = "cargo-check"
command = "cargo check"

[network]
listen_addrs = ["/ip4/0.0.0.0/tcp/9090"]
bootstrap_peers = []
enable_mdns = true
enable_dht = true

[storage]
db_path = "data/tasks.db"
key_path = "keys/did.pem"

[auth]
require_ucan = true

[tracing]
log_level = "debug"
json = false
"#;
        let config: NodeConfig = toml::from_str(toml).unwrap();
        assert_eq!(config.agent.name, "code-reviewer");
        assert_eq!(config.agent.skills.len(), 2);
        assert_eq!(config.network.listen_addrs.len(), 1);
        assert!(config.storage.db_path.is_some());
        assert!(config.auth.require_ucan);
    }

    #[test]
    fn auth_defaults_to_require_ucan() {
        let config = NodeConfig::default_for("secure-node");
        assert!(config.auth.require_ucan);
    }

    #[test]
    fn auth_can_be_explicitly_disabled_for_local_development() {
        let toml = r#"
[agent]
name = "dev-node"

[auth]
require_ucan = false
"#;
        let config: NodeConfig = toml::from_str(toml).unwrap();
        assert!(!config.auth.require_ucan);
    }
}
