//! agentswarm node — ties together identity, networking, and execution.

use std::path::Path;
use std::sync::Arc;

use agentswarm_did::document::DidDocument;
use agentswarm_did::key_manager::{Ed25519KeyManager, KeyManager};
use agentswarm_did::method::{DidMethod, DidP2p};
use agentswarm_net::MessageRouter;
use agentswarm_net::behaviour::topics;
use agentswarm_net::config::SwarmConfig;
use agentswarm_net::swarm::{NetEvent, start as start_swarm};
use agentswarm_proto::agent_card::{AgentCapabilities, AgentCard, AgentSkill};
use agentswarm_runtime::agent::Agent;
use agentswarm_runtime::auth::AuthMiddleware;
use agentswarm_runtime::executor::{EventSink, TaskExecutor};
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
const AGENT_CARD_DHT_KEY_PREFIX: &str = "agent-card:";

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
    /// GossipSub namespace used for publication topics.
    pub topic_namespace: String,
    /// Whether DHT publication is enabled for this node.
    pub dht_enabled: bool,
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
            if let Some(parent) = db_path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            let store = SqliteTaskStore::open(db_path.to_str().unwrap_or("tasks.db")).await?;
            executor = executor.with_store(Arc::new(store));
        }
        if config.auth.require_ucan {
            executor = executor.with_auth(AuthMiddleware::for_audience(did.clone()));
        }
        // Build network config.
        let mut listen_addrs = Vec::new();
        let mut invalid_listen_addrs = Vec::new();
        for raw_addr in &config.network.listen_addrs {
            match raw_addr.parse() {
                Ok(addr) => listen_addrs.push(addr),
                Err(error) => invalid_listen_addrs.push(format!("{raw_addr}: {error}")),
            }
        }

        if listen_addrs.is_empty() {
            if config.network.listen_addrs.is_empty() {
                anyhow::bail!("network.listen_addrs is empty");
            }
            anyhow::bail!(
                "no valid listen addresses in network.listen_addrs: {:?}",
                invalid_listen_addrs
            );
        }

        if !invalid_listen_addrs.is_empty() {
            warn!(
                valid = listen_addrs.len(),
                invalid = invalid_listen_addrs.len(),
                invalid_listen_addrs = ?invalid_listen_addrs,
                "ignoring invalid listen addresses"
            );
        }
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
        let task_topic = format!("/{}/{}", config.network.topic_namespace, topics::TASKS);
        executor = executor.with_event_sink(Arc::new(TaskGossipEventSink {
            swarm: swarm.clone(),
            task_topic,
        }));
        let executor = Arc::new(executor);

        Ok(Self {
            did_doc,
            did,
            swarm,
            executor,
            agent_card: card,
            topic_namespace: config.network.topic_namespace,
            dht_enabled: config.network.enable_dht,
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
        self.publish_identity_metadata().await?;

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

    /// Publish local DID and AgentCard metadata through the configured network.
    pub async fn publish_identity_metadata(&self) -> anyhow::Result<AgentPublicationManifest> {
        let manifest =
            agent_publication_manifest(&self.did, &self.agent_card, &self.topic_namespace)?;
        if self.dht_enabled {
            if let Err(error) = self
                .swarm
                .dht_put(
                    manifest.did_document_key.as_bytes().to_vec(),
                    serde_json::to_vec(&self.did_doc)?,
                )
                .await
            {
                warn!(%error, key = %manifest.did_document_key, "failed to publish DID document to DHT");
            }
            if let Err(error) = self
                .swarm
                .dht_put(
                    manifest.agent_card_key.as_bytes().to_vec(),
                    serde_json::to_vec(&self.agent_card)?,
                )
                .await
            {
                warn!(%error, key = %manifest.agent_card_key, "failed to publish AgentCard to DHT");
            }
        }
        if let Err(error) = self
            .swarm
            .publish(
                &manifest.agent_card_topic,
                serde_json::to_vec(&agent_card_gossip_envelope(&self.did, &self.agent_card))?,
            )
            .await
        {
            warn!(%error, topic = %manifest.agent_card_topic, "failed to publish AgentCard gossip envelope");
        }
        info!(
            did = %manifest.did,
            topic = %manifest.agent_card_topic,
            did_document_key = %manifest.did_document_key,
            agent_card_key = %manifest.agent_card_key,
            "published local identity metadata"
        );
        Ok(manifest)
    }
}

struct TaskGossipEventSink {
    swarm: Arc<agentswarm_net::swarm::SwarmHandle>,
    task_topic: String,
}

#[async_trait::async_trait]
impl EventSink for TaskGossipEventSink {
    async fn on_status_update(&self, event: agentswarm_proto::task::TaskStatusUpdateEvent) {
        let envelope = serde_json::json!({
            "schemaVersion": 1,
            "kind": "agentswarm.taskStatusUpdate",
            "event": event,
        });
        match serde_json::to_vec(&envelope) {
            Ok(data) => {
                if let Err(error) = self.swarm.publish(&self.task_topic, data).await {
                    warn!(%error, topic = %self.task_topic, "failed to publish task status event");
                }
            }
            Err(error) => {
                warn!(%error, "failed to encode task status event");
            }
        }
    }

    async fn on_artifact_update(&self, event: agentswarm_proto::task::TaskArtifactUpdateEvent) {
        let envelope = serde_json::json!({
            "schemaVersion": 1,
            "kind": "agentswarm.taskArtifactUpdate",
            "event": event,
        });
        match serde_json::to_vec(&envelope) {
            Ok(data) => {
                if let Err(error) = self.swarm.publish(&self.task_topic, data).await {
                    warn!(%error, topic = %self.task_topic, "failed to publish task artifact event");
                }
            }
            Err(error) => {
                warn!(%error, "failed to encode task artifact event");
            }
        }
    }
}

/// Local publication metadata for runnable-node readiness.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPublicationManifest {
    pub schema_version: u8,
    pub did: String,
    pub agent_card_topic: String,
    pub did_document_key: String,
    pub agent_card_key: String,
    pub agent_card_bytes: usize,
}

pub fn agent_publication_manifest(
    did: &str,
    agent_card: &AgentCard,
    topic_namespace: &str,
) -> anyhow::Result<AgentPublicationManifest> {
    Ok(AgentPublicationManifest {
        schema_version: 1,
        did: did.to_string(),
        agent_card_topic: format!("/{topic_namespace}/{}", topics::AGENT_CARDS),
        did_document_key: did.to_string(),
        agent_card_key: agent_card_dht_key(did),
        agent_card_bytes: serde_json::to_vec(agent_card)?.len(),
    })
}

fn agent_card_dht_key(did: &str) -> String {
    format!("{AGENT_CARD_DHT_KEY_PREFIX}{did}")
}

fn agent_card_gossip_envelope(did: &str, agent_card: &AgentCard) -> serde_json::Value {
    serde_json::json!({
        "schemaVersion": 1,
        "kind": "agentswarm.agentCard",
        "did": did,
        "agentCard": agent_card,
    })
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

pub(crate) fn build_agent_card(config: &NodeConfig, did: &str) -> AgentCard {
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

    #[test]
    fn publication_manifest_uses_agent_card_topic_and_dht_keys() {
        let mut config = NodeConfig::default_for("publisher");
        config.network.topic_namespace = "agentswarm-test".to_string();
        config.agent.skills = vec!["review".to_string()];
        let did = "did:p2p:12D3KooWPublisher";
        let card = build_agent_card(&config, did);

        let manifest =
            agent_publication_manifest(did, &card, &config.network.topic_namespace).unwrap();

        assert_eq!(manifest.schema_version, 1);
        assert_eq!(manifest.did, did);
        assert_eq!(manifest.agent_card_topic, "/agentswarm-test/agent-cards");
        assert_eq!(manifest.did_document_key, did);
        assert_eq!(
            manifest.agent_card_key,
            "agent-card:did:p2p:12D3KooWPublisher"
        );
        assert!(manifest.agent_card_bytes > 0);
    }

    #[test]
    fn agent_card_gossip_envelope_is_bounded_and_versioned() {
        let config = NodeConfig::default_for("publisher");
        let did = "did:p2p:12D3KooWPublisher";
        let card = build_agent_card(&config, did);

        let envelope = agent_card_gossip_envelope(did, &card);

        assert_eq!(envelope["schemaVersion"], 1);
        assert_eq!(envelope["kind"], "agentswarm.agentCard");
        assert_eq!(envelope["did"], did);
        assert_eq!(envelope["agentCard"]["did"], did);
        assert!(envelope.get("rawPayload").is_none());
    }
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

    #[tokio::test]
    async fn node_executor_rejects_unauthenticated_rpc_by_default() {
        let tmpdir = tempfile::tempdir().unwrap();
        let storage = StorageConfig {
            key_path: Some(tmpdir.path().join("did.key")),
            ..Default::default()
        };
        let key_manager = load_or_create_key_manager(&storage, "secure-node")
            .await
            .unwrap();
        let mut config = NodeConfig::default_for("secure-node");
        config.network.listen_addrs = vec!["/ip4/127.0.0.1/tcp/0".to_string()];
        config.network.enable_mdns = false;
        config.network.enable_dht = false;
        config.storage = storage;

        let node = Node::new(config, &key_manager).await.unwrap();
        let response = node
            .executor
            .handle_request(agentswarm_proto::jsonrpc::JsonRpcRequest::new(
                1_i64,
                agentswarm_proto::method::A2AMethod::GetExtendedAgentCard,
                None,
            ))
            .await;
        node.swarm.shutdown().await.unwrap();

        assert_eq!(
            response.error.unwrap().code,
            agentswarm_proto::jsonrpc::error_codes::AUTH_REQUIRED
        );
    }

    #[tokio::test]
    async fn node_executor_allows_unauthenticated_rpc_only_when_explicitly_disabled() {
        let tmpdir = tempfile::tempdir().unwrap();
        let storage = StorageConfig {
            key_path: Some(tmpdir.path().join("did.key")),
            ..Default::default()
        };
        let key_manager = load_or_create_key_manager(&storage, "dev-node")
            .await
            .unwrap();
        let mut config = NodeConfig::default_for("dev-node");
        config.auth.require_ucan = false;
        config.network.listen_addrs = vec!["/ip4/127.0.0.1/tcp/0".to_string()];
        config.network.enable_mdns = false;
        config.network.enable_dht = false;
        config.storage = storage;

        let node = Node::new(config, &key_manager).await.unwrap();
        let response = node
            .executor
            .handle_request(agentswarm_proto::jsonrpc::JsonRpcRequest::new(
                1_i64,
                agentswarm_proto::method::A2AMethod::GetExtendedAgentCard,
                None,
            ))
            .await;
        node.swarm.shutdown().await.unwrap();

        assert!(response.error.is_none());
        assert!(response.result.is_some());
    }
}
