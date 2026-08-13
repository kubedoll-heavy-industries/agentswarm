//! agentswarm node — ties together identity, networking, and execution.

use std::path::Path;
use std::sync::Arc;

use agentswarm_did::document::DidDocument;
use agentswarm_did::key_manager::{Ed25519KeyManager, KeyManager};
use agentswarm_did::method::{DidMethod, DidP2p};
use agentswarm_net::config::SwarmConfig;
use agentswarm_net::swarm::{NetEvent, start as start_swarm};
use agentswarm_proto::agent_card::{AgentCapabilities, AgentCard, AgentSkill};
use agentswarm_runtime::agent::Agent;
use agentswarm_runtime::executor::TaskExecutor;
use agentswarm_runtime::llm::LlmAgent;
use agentswarm_runtime::simple_agent::SimpleAgent;
use agentswarm_runtime::store::SqliteTaskStore;
use agentswarm_runtime::tools::ToolRegistry;
use keyring::{Entry, Error as KeyringError};
use libp2p::Multiaddr;
use tracing::{info, warn};

use crate::config::{KeyBackend, ModelConfig, NodeConfig, StorageConfig, ToolConfig};

const DEFAULT_NODE_KEY_PATH: &str = "keys/did.pem";
const DEFAULT_KEYCHAIN_SERVICE: &str = "agentswarm";
const DEFAULT_KEYCHAIN_ACCOUNT_PREFIX: &str = "agentswarm-node";

/// A running agentswarm node.
#[allow(dead_code)]
pub struct Node {
    /// The node's DID Document.
    pub did_doc: DidDocument,
    /// The node's DID string.
    pub did: String,
    /// Handle to the libp2p swarm.
    pub swarm: Arc<agentswarm_net::swarm::SwarmHandle>,
    /// The task executor.
    pub executor: Arc<TaskExecutor>,
    /// Agent card published to the network.
    pub agent_card: AgentCard,
}

impl Node {
    /// Initialize a new node from configuration.
    ///
    /// # Arguments
    /// * `config` — Node configuration.
    /// * `key_manager` — DID key manager (must have an active key).
    pub async fn new(config: NodeConfig, key_manager: &dyn KeyManager) -> anyhow::Result<Self> {
        let keypair = key_manager.keypair()?;
        let did = DidP2p::new().create(keypair)?;
        let did_doc = key_manager.did_document()?;

        info!(%did, "initialized node identity");

        // Build agent card from config.
        let card = build_agent_card(&config, &did);

        // Build agent implementation.
        let agent: Arc<dyn Agent> = build_agent(&config.agent.model, card.clone()).await?;

        // Build executor with optional persistent store.
        let mut executor = TaskExecutor::new(agent.clone());
        if let Some(ref db_path) = config.storage.db_path {
            let store = SqliteTaskStore::open(db_path.to_str().unwrap_or("tasks.db")).await?;
            executor = executor.with_store(Arc::new(store));
        }
        let executor = Arc::new(executor);

        // Build network config.
        let listen_addrs: Vec<Multiaddr> = config
            .network
            .listen_addrs
            .iter()
            .filter_map(|s| s.parse().ok())
            .collect();
        let bootstrap_peers: Vec<Multiaddr> = config
            .network
            .bootstrap_peers
            .iter()
            .filter_map(|s| s.parse().ok())
            .collect();

        let swarm_config = SwarmConfig {
            listen_addrs,
            bootstrap_peers,
            enable_mdns: config.network.enable_mdns,
            enable_dht: config.network.enable_dht,
            topic_namespace: config.network.topic_namespace.clone(),
            allow_private_addrs: config.network.allow_private_addrs,
            dht_max_records: 1024,
            dht_max_record_size: 64 * 1024,
        };

        // Convert libp2p-identity Keypair to libp2p Keypair for swarm.
        let kp_bytes = keypair.to_protobuf_encoding()?;
        let swarm_keypair = libp2p::identity::Keypair::from_protobuf_encoding(&kp_bytes)?;

        let (swarm, _join) = start_swarm(swarm_keypair, swarm_config).await?;
        let swarm = Arc::new(swarm);

        Ok(Self {
            did_doc,
            did,
            swarm,
            executor,
            agent_card: card,
        })
    }

    /// Run the node event loop, dispatching swarm events to the executor.
    pub async fn run(&self) -> anyhow::Result<()> {
        info!(did = %self.did, "node running");

        // Print listen addresses.
        let addrs = self.swarm.listen_addrs().await;
        for addr in &addrs {
            info!(%addr, "listening");
        }

        // Main event loop.
        while let Some(event) = self.swarm.recv_event().await {
            match event {
                NetEvent::PeerConnected(peer) => {
                    info!(%peer, "peer connected");
                }
                NetEvent::PeerDisconnected(peer) => {
                    info!(%peer, "peer disconnected");
                }
                NetEvent::InboundRpc {
                    peer,
                    request,
                    channel,
                } => {
                    info!(%peer, method = ?request.method, "inbound rpc");
                    let executor = self.executor.clone();
                    let swarm = self.swarm.clone();
                    tokio::spawn(async move {
                        let response = executor.handle_request(request).await;
                        if let Err(e) = swarm.respond_rpc(channel, response).await {
                            warn!(error = %e, "failed to send rpc response");
                        }
                    });
                }
                NetEvent::GossipMessage { topic, source, .. } => {
                    info!(%topic, ?source, "gossip message");
                }
                NetEvent::DhtRecord { key, .. } => {
                    let key_str = String::from_utf8_lossy(&key);
                    info!(%key_str, "dht record found");
                }
            }
        }

        info!("node shutting down");
        Ok(())
    }
}

/// Load or create a DID key manager.
///
/// If the key file exists, loads it. Otherwise generates a new key and
/// saves it to the specified path.
///
/// # Key Format
///
/// The key is stored as libp2p protobuf-encoded bytes.
/// This is the standard format used by libp2p-identity.
pub async fn load_or_create_key_manager(
    storage: &StorageConfig,
    identity_label: &str,
) -> anyhow::Result<Ed25519KeyManager> {
    if storage.key_backend == KeyBackend::Keychain {
        let service = storage
            .keychain_service
            .clone()
            .unwrap_or_else(|| DEFAULT_KEYCHAIN_SERVICE.to_string());
        let account = storage.keychain_account.clone().unwrap_or_else(|| {
            format!(
                "{DEFAULT_KEYCHAIN_ACCOUNT_PREFIX}:{}",
                safe_key_ref(identity_label)
            )
        });

        load_or_create_key_manager_from_keyring(&service, &account).await
    } else {
        let key_path = storage
            .key_path
            .clone()
            .unwrap_or_else(|| Path::new(DEFAULT_NODE_KEY_PATH).to_path_buf());
        load_or_create_key_manager_from_file(&key_path).await
    }
}

async fn load_or_create_key_manager_from_file(
    key_path: &Path,
) -> anyhow::Result<Ed25519KeyManager> {
    if key_path.exists() {
        info!(path = %key_path.display(), "loading existing did key");
        let bytes = std::fs::read(key_path)?;
        let kp = libp2p_identity::Keypair::from_protobuf_encoding(&bytes)?;
        Ok(Ed25519KeyManager::from_keypair(kp)?)
    } else {
        info!(path = %key_path.display(), "generating new did key");
        let mut mgr = Ed25519KeyManager::new();
        mgr.generate()?;

        // Ensure parent directory exists.
        if let Some(parent) = key_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Save protobuf-encoded keypair.
        let kp = mgr.keypair()?;
        let encoded = kp.to_protobuf_encoding()?;
        std::fs::write(key_path, &encoded)?;
        Ok(mgr)
    }
}

async fn load_or_create_key_manager_from_keyring(
    service: &str,
    account: &str,
) -> anyhow::Result<Ed25519KeyManager> {
    let entry = Entry::new(service, account)?;
    let encoded = match entry.get_password() {
        Ok(value) => {
            info!(service, account, "loading existing did key from keyring");
            match decode_hex(&value) {
                Ok(bytes) => bytes,
                Err(error) => {
                    return Err(anyhow::anyhow!(
                        "failed to decode did key in keyring entry {}:{}: {}",
                        service,
                        account,
                        error
                    ));
                }
            }
        }
        Err(error) => {
            if matches!(error, KeyringError::NoEntry) {
                info!(
                    service,
                    account,
                    error = %error,
                    "keyring entry missing, generating new did key"
                );
                let mut mgr = Ed25519KeyManager::new();
                mgr.generate()?;
                let encoded = encode_hex(&mgr.keypair()?.to_protobuf_encoding()?);
                entry.set_password(&encoded)?;
                return Ok(mgr);
            }

            info!(
                service,
                account,
                error = %error,
                "failed to read keyring entry"
            );
            return Err(error.into());
        }
    };

    let keypair = libp2p_identity::Keypair::from_protobuf_encoding(&encoded)?;
    Ok(Ed25519KeyManager::from_keypair(keypair)?)
}

fn safe_key_ref(label: &str) -> String {
    let safe = label
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if safe.is_empty() {
        "identity".to_string()
    } else {
        safe
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push_str(&format!("{byte:02x}"));
    }
    encoded
}

fn decode_hex(value: &str) -> anyhow::Result<Vec<u8>> {
    if (value.len() & 1) != 0 {
        anyhow::bail!("invalid hex key material");
    }
    let mut out = Vec::with_capacity(value.len() / 2);
    let mut pairs = value.as_bytes().chunks_exact(2);
    for chunk in pairs.by_ref() {
        let byte = std::str::from_utf8(chunk)?;
        out.push(u8::from_str_radix(byte, 16)?);
    }
    if !pairs.remainder().is_empty() {
        anyhow::bail!("invalid hex key material");
    }
    Ok(out)
}

fn build_agent_card(config: &NodeConfig, did: &str) -> AgentCard {
    let skills = config
        .agent
        .skills
        .iter()
        .map(|s| AgentSkill {
            id: s.clone(),
            name: s.clone(),
            description: None,
            tags: vec![],
            examples: vec![],
            input_modes: None,
            output_modes: None,
        })
        .collect();

    AgentCard {
        name: config.agent.name.clone(),
        description: config.agent.description.clone(),
        did: did.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        capabilities: AgentCapabilities {
            streaming: true,
            push_notifications: true,
            state_transition_history: true,
            extended_agent_card: true,
        },
        skills,
        default_input_modes: vec!["text".to_string()],
        default_output_modes: vec!["text".to_string()],
        provider: None,
        documentation_url: None,
        icon_url: None,
        security_schemes: None,
        security: None,
        extensions: None,
        metadata: None,
    }
}

fn _build_tool_registry(_tools: &[ToolConfig]) -> ToolRegistry {
    // TODO: Register tools from config.
    // For now, return empty registry.
    ToolRegistry::new()
}

/// Build an agent implementation based on model configuration.
///
/// If a model is configured, creates an LLM-backed agent using rig-core.
/// Otherwise, falls back to a simple echo agent.
async fn build_agent(
    model_config: &Option<ModelConfig>,
    card: AgentCard,
) -> anyhow::Result<Arc<dyn Agent>> {
    match model_config {
        Some(model) => {
            info!(provider = %model.provider, model = %model.model, "creating llm agent");
            let tools = Arc::new(ToolRegistry::new());
            build_llm_agent(model, card, tools)
        }
        None => {
            info!("no model configured; using simple echo agent");
            Ok(Arc::new(SimpleAgent::new(card)))
        }
    }
}

/// Create an LLM agent from provider configuration.
fn build_llm_agent(
    config: &ModelConfig,
    card: AgentCard,
    tools: Arc<ToolRegistry>,
) -> anyhow::Result<Arc<dyn Agent>> {
    match config.provider.as_str() {
        "anthropic" => {
            let client = rig::providers::anthropic::Client::from_env();
            let model = client.completion_model(&config.model);
            Ok(Arc::new(LlmAgent::new(
                model,
                card,
                "You are a helpful AI agent.",
                tools,
            )))
        }
        "openai" => {
            let client = rig::providers::openai::Client::from_env();
            let model = client.completion_model(&config.model);
            Ok(Arc::new(LlmAgent::new(
                model,
                card,
                "You are a helpful AI agent.",
                tools,
            )))
        }
        provider => {
            anyhow::bail!("unsupported model provider: {provider}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_load_or_create_key_manager() {
        let tmpdir = tempfile::tempdir().unwrap();
        let key_path = tmpdir.path().join("test.key");
        let storage = StorageConfig {
            key_path: Some(key_path),
            ..Default::default()
        };

        // First call creates a new key.
        let mgr1 = load_or_create_key_manager(&storage, "local").await.unwrap();
        let did1 = DidP2p::new().create(mgr1.keypair().unwrap()).unwrap();

        // Second call loads the existing key.
        let mgr2 = load_or_create_key_manager(&storage, "local").await.unwrap();
        let did2 = DidP2p::new().create(mgr2.keypair().unwrap()).unwrap();

        assert_eq!(did1, did2);
    }
}
