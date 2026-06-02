//! Swarm builder and event loop.
//!
//! Builds a libp2p swarm with Noise encryption, Yamux multiplexing,
//! TCP+QUIC transports, and runs an event loop dispatching swarm events
//! to handlers.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures::StreamExt;
use libp2p::{
    Multiaddr, PeerId, Swarm, gossipsub, identify, kad, mdns,
    multiaddr::Protocol,
    request_response::{self, ResponseChannel},
    swarm::SwarmEvent,
};
use tokio::sync::{RwLock, mpsc, oneshot};
use tracing::{debug, info, warn};

use crate::behaviour::{self, SwarmBehaviour, SwarmBehaviourEvent, topics};
use crate::config::SwarmConfig;
use crate::discovery::{MessageRouter, PeerDiscovery};
use crate::error::{NetError, NetResult};

use agentswarm_proto::jsonrpc::{JsonRpcRequest, JsonRpcResponse};

/// Events emitted by the swarm to application code.
#[derive(Debug)]
pub enum NetEvent {
    /// A new peer connected.
    PeerConnected(PeerId),
    /// A peer disconnected.
    PeerDisconnected(PeerId),
    /// A GossipSub message was received.
    GossipMessage {
        topic: String,
        source: Option<PeerId>,
        data: Vec<u8>,
    },
    /// An inbound JSON-RPC request was received.
    InboundRpc {
        peer: PeerId,
        request: JsonRpcRequest,
        channel: ResponseChannel<JsonRpcResponse>,
    },
    /// A DHT record was found.
    DhtRecord { key: Vec<u8>, value: Vec<u8> },
}

/// Commands sent to the swarm event loop.
enum SwarmCommand {
    Publish {
        topic: String,
        data: Vec<u8>,
        reply: oneshot::Sender<NetResult<()>>,
    },
    SendRpc {
        peer: PeerId,
        request: JsonRpcRequest,
        reply: oneshot::Sender<NetResult<JsonRpcResponse>>,
    },
    RespondRpc {
        channel: ResponseChannel<JsonRpcResponse>,
        response: JsonRpcResponse,
    },
    DhtPut {
        key: Vec<u8>,
        value: Vec<u8>,
        reply: oneshot::Sender<NetResult<()>>,
    },
    DhtGet {
        key: Vec<u8>,
        reply: oneshot::Sender<NetResult<Option<Vec<u8>>>>,
    },
    Dial {
        addr: Multiaddr,
        reply: oneshot::Sender<NetResult<()>>,
    },
    Subscribe {
        topic: String,
        reply: oneshot::Sender<NetResult<()>>,
    },
    Shutdown,
}

/// Handle to a running swarm. Thread-safe.
pub struct SwarmHandle {
    cmd_tx: mpsc::Sender<SwarmCommand>,
    event_rx: tokio::sync::Mutex<mpsc::Receiver<NetEvent>>,
    local_peer_id: PeerId,
    peers: Arc<RwLock<PeerState>>,
}

#[derive(Debug, Default)]
struct PeerState {
    connected: HashSet<PeerId>,
    addresses: HashMap<PeerId, Vec<Multiaddr>>,
    local_listen_addrs: Vec<Multiaddr>,
}

impl SwarmHandle {
    /// The local peer ID of this node.
    pub fn local_peer_id(&self) -> PeerId {
        self.local_peer_id
    }

    /// Receive the next swarm event.
    pub async fn recv_event(&self) -> Option<NetEvent> {
        self.event_rx.lock().await.recv().await
    }

    /// Returns the local listen addresses that this node is bound to.
    pub async fn listen_addrs(&self) -> Vec<Multiaddr> {
        self.peers.read().await.local_listen_addrs.clone()
    }

    /// Dial a remote peer by multiaddr.
    pub async fn dial(&self, addr: Multiaddr) -> NetResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SwarmCommand::Dial { addr, reply: tx })
            .await
            .map_err(|_| NetError::SwarmNotRunning)?;
        rx.await.map_err(|_| NetError::SwarmNotRunning)?
    }

    /// Subscribe to a GossipSub topic.
    pub async fn subscribe(&self, topic: &str) -> NetResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SwarmCommand::Subscribe {
                topic: topic.to_string(),
                reply: tx,
            })
            .await
            .map_err(|_| NetError::SwarmNotRunning)?;
        rx.await.map_err(|_| NetError::SwarmNotRunning)?
    }

    /// Respond to an inbound RPC request.
    pub async fn respond_rpc(
        &self,
        channel: ResponseChannel<JsonRpcResponse>,
        response: JsonRpcResponse,
    ) -> NetResult<()> {
        self.cmd_tx
            .send(SwarmCommand::RespondRpc { channel, response })
            .await
            .map_err(|_| NetError::SwarmNotRunning)
    }

    /// Shut down the swarm event loop.
    pub async fn shutdown(&self) -> NetResult<()> {
        self.cmd_tx
            .send(SwarmCommand::Shutdown)
            .await
            .map_err(|_| NetError::SwarmNotRunning)
    }
}

impl PeerDiscovery for SwarmHandle {
    fn known_peers(&self) -> Vec<PeerId> {
        match self.peers.try_read() {
            Ok(state) => state.connected.iter().copied().collect(),
            Err(_) => vec![],
        }
    }

    fn addresses_of(&self, peer: &PeerId) -> Vec<Multiaddr> {
        match self.peers.try_read() {
            Ok(state) => state.addresses.get(peer).cloned().unwrap_or_default(),
            Err(_) => vec![],
        }
    }

    fn is_connected(&self, peer: &PeerId) -> bool {
        match self.peers.try_read() {
            Ok(state) => state.connected.contains(peer),
            Err(_) => false,
        }
    }
}

impl MessageRouter for SwarmHandle {
    async fn send_rpc(&self, peer: PeerId, request: JsonRpcRequest) -> NetResult<JsonRpcResponse> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SwarmCommand::SendRpc {
                peer,
                request,
                reply: tx,
            })
            .await
            .map_err(|_| NetError::SwarmNotRunning)?;
        rx.await.map_err(|_| NetError::SwarmNotRunning)?
    }

    async fn publish(&self, topic: &str, data: Vec<u8>) -> NetResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SwarmCommand::Publish {
                topic: topic.to_string(),
                data,
                reply: tx,
            })
            .await
            .map_err(|_| NetError::SwarmNotRunning)?;
        rx.await.map_err(|_| NetError::SwarmNotRunning)?
    }

    async fn dht_put(&self, key: Vec<u8>, value: Vec<u8>) -> NetResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SwarmCommand::DhtPut {
                key,
                value,
                reply: tx,
            })
            .await
            .map_err(|_| NetError::SwarmNotRunning)?;
        rx.await.map_err(|_| NetError::SwarmNotRunning)?
    }

    async fn dht_get(&self, key: Vec<u8>) -> NetResult<Option<Vec<u8>>> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SwarmCommand::DhtGet { key, reply: tx })
            .await
            .map_err(|_| NetError::SwarmNotRunning)?;
        rx.await.map_err(|_| NetError::SwarmNotRunning)?
    }
}

/// Build and start the agentswarm swarm.
///
/// Returns a [`SwarmHandle`] for interacting with the running swarm and
/// a [`tokio::task::JoinHandle`] for the event loop task.
pub async fn start(
    keypair: libp2p::identity::Keypair,
    config: SwarmConfig,
) -> NetResult<(SwarmHandle, tokio::task::JoinHandle<()>)> {
    let local_peer_id = PeerId::from(keypair.public());
    info!(%local_peer_id, "starting agentswarm swarm");

    let mut swarm = libp2p::SwarmBuilder::with_existing_identity(keypair.clone())
        .with_tokio()
        .with_tcp(
            libp2p::tcp::Config::default(),
            libp2p::noise::Config::new,
            libp2p::yamux::Config::default,
        )
        .map_err(|e| NetError::Transport(format!("{:?}", e)))?
        .with_quic()
        .with_behaviour(
            |key| -> Result<SwarmBehaviour, Box<dyn std::error::Error + Send + Sync>> {
                let kademlia = libp2p::swarm::behaviour::toggle::Toggle::from(
                    config
                        .enable_dht
                        .then(|| behaviour::build_kademlia(local_peer_id)),
                );
                let gossipsub = behaviour::build_gossipsub(key).map_err(|e| {
                    Box::new(std::io::Error::other(e)) as Box<dyn std::error::Error + Send + Sync>
                })?;
                let mdns = libp2p::swarm::behaviour::toggle::Toggle::from(if config.enable_mdns {
                    Some(
                        mdns::tokio::Behaviour::new(mdns::Config::default(), local_peer_id)
                            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {
                                Box::new(e)
                            })?,
                    )
                } else {
                    None
                });
                let identify = identify::Behaviour::new(identify::Config::new(
                    "/agentswarm/id/1.0.0".to_string(),
                    key.public(),
                ));
                let rpc = behaviour::build_rpc();

                Ok(SwarmBehaviour {
                    kademlia,
                    gossipsub,
                    mdns,
                    identify,
                    rpc,
                })
            },
        )
        .map_err(|e| NetError::Transport(format!("{:?}", e)))?
        .build();

    for addr in &config.listen_addrs {
        let listen_error = format!("{:?}", addr);
        swarm
            .listen_on(addr.clone())
            .map_err(|e| {
                let reason = e.to_string();
                NetError::Listen(format!(
                    "{:?} ({})",
                    listen_error,
                    if reason.is_empty() { format!("{e:?}") } else { reason }
                ))
            })?;
    }

    for channel in [topics::AGENT_CARDS, topics::TASKS, topics::MESSAGES] {
        let topic = gossipsub::IdentTopic::new(config.topic_for(channel));
        swarm
            .behaviour_mut()
            .gossipsub
            .subscribe(&topic)
            .map_err(|e| NetError::Subscription {
                topic: channel.to_string(),
                reason: e.to_string(),
            })?;
    }

    for addr in &config.bootstrap_peers {
        if let Err(e) = swarm.dial(addr.clone()) {
            warn!(%addr, err = %e, "failed to dial bootstrap peer");
        }
    }

    if config.enable_dht
        && !config.bootstrap_peers.is_empty()
        && let Some(kad) = swarm.behaviour_mut().kademlia.as_mut()
        && let Err(e) = kad.bootstrap()
    {
        warn!(err = %e, "kademlia bootstrap failed");
    }

    let (cmd_tx, cmd_rx) = mpsc::channel(256);
    let (event_tx, event_rx) = mpsc::channel(512);
    let peers = Arc::new(RwLock::new(PeerState::default()));

    let handle = SwarmHandle {
        cmd_tx,
        event_rx: tokio::sync::Mutex::new(event_rx),
        local_peer_id,
        peers: peers.clone(),
    };

    let join = tokio::spawn(event_loop(swarm, cmd_rx, event_tx, peers, config));

    Ok((handle, join))
}

/// Pending DHT GET queries awaiting completion.
struct PendingDhtGet {
    reply: oneshot::Sender<NetResult<Option<Vec<u8>>>>,
}

/// Returns true if the multiaddr contains only public IP addresses.
fn is_public_addr(addr: &Multiaddr) -> bool {
    for proto in addr.iter() {
        match proto {
            Protocol::Ip4(ip)
                if ip.is_loopback()
                    || ip.is_private()
                    || ip.is_link_local()
                    || ip.is_multicast()
                    || ip.is_unspecified()
                    || ip.is_broadcast() =>
            {
                return false;
            }
            Protocol::Ip6(ip) => {
                if ip.is_loopback() || ip.is_multicast() || ip.is_unspecified() {
                    return false;
                }
                let segments = ip.segments();
                if (segments[0] & 0xfe00) == 0xfc00 {
                    return false; // unique local (fc00::/7)
                }
                if (segments[0] & 0xffc0) == 0xfe80 {
                    return false; // link-local (fe80::/10)
                }
            }
            _ => {}
        }
    }
    true
}

/// Filter and deduplicate listen addresses from Identify.
///
/// Removes private/reserved addresses unless explicitly allowed,
/// deduplicates, and enforces a per-peer limit.
fn filter_listen_addrs(addrs: Vec<Multiaddr>, allow_private: bool) -> Vec<Multiaddr> {
    const MAX_ADDRS_PER_PEER: usize = 16;
    let mut seen = HashSet::new();
    let mut filtered = Vec::new();
    for addr in addrs {
        if !allow_private && !is_public_addr(&addr) {
            continue;
        }
        if seen.insert(addr.clone()) && filtered.len() < MAX_ADDRS_PER_PEER {
            filtered.push(addr);
        }
    }
    filtered
}

/// The main swarm event loop.
async fn event_loop(
    mut swarm: Swarm<SwarmBehaviour>,
    mut cmd_rx: mpsc::Receiver<SwarmCommand>,
    event_tx: mpsc::Sender<NetEvent>,
    peers: Arc<RwLock<PeerState>>,
    config: SwarmConfig,
) {
    let mut pending_rpc: HashMap<
        request_response::OutboundRequestId,
        oneshot::Sender<NetResult<JsonRpcResponse>>,
    > = HashMap::new();

    let mut pending_dht_gets: HashMap<kad::QueryId, PendingDhtGet> = HashMap::new();

    let mut pending_dht_puts: HashMap<kad::QueryId, oneshot::Sender<NetResult<()>>> =
        HashMap::new();

    let mut gossip_drop_count: u64 = 0;

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd {
                    SwarmCommand::Publish { topic, data, reply } => {
                        let gossip_topic = gossipsub::IdentTopic::new(&topic);
                        let result = swarm
                            .behaviour_mut()
                            .gossipsub
                            .publish(gossip_topic, data)
                            .map(|_| ())
                            .map_err(|e| NetError::Publish {
                                topic,
                                reason: e.to_string(),
                            });
                        let _ = reply.send(result);
                    }
                    SwarmCommand::SendRpc { peer, request, reply } => {
                        let req_id = swarm
                            .behaviour_mut()
                            .rpc
                            .send_request(&peer, request);
                        pending_rpc.insert(req_id, reply);
                    }
                    SwarmCommand::RespondRpc { channel, response } => {
                        if swarm
                            .behaviour_mut()
                            .rpc
                            .send_response(channel, response)
                            .is_err()
                        {
                            warn!("failed to send RPC response");
                        }
                    }
                    SwarmCommand::DhtPut { key, value, reply } => {
                        if value.len() > config.dht_max_record_size {
                            let _ = reply.send(Err(NetError::DhtStore(format!(
                                "record size {} exceeds max {}",
                                value.len(),
                                config.dht_max_record_size
                            ))));
                        } else if let Some(kad) = swarm.behaviour_mut().kademlia.as_mut() {
                            let record = kad::Record {
                                key: kad::RecordKey::new(&key),
                                value,
                                publisher: None,
                                expires: None,
                            };
                            match kad.put_record(record, kad::Quorum::One) {
                                Ok(query_id) => {
                                    pending_dht_puts.insert(query_id, reply);
                                }
                                Err(e) => {
                                    let _ = reply.send(Err(NetError::DhtStore(e.to_string())));
                                }
                            }
                        } else {
                            let _ = reply.send(Err(NetError::DhtStore("DHT disabled".to_string())));
                        }
                    }
                    SwarmCommand::DhtGet { key, reply } => {
                        if let Some(kad) = swarm.behaviour_mut().kademlia.as_mut() {
                            let query_id = kad.get_record(kad::RecordKey::new(&key));
                            pending_dht_gets.insert(query_id, PendingDhtGet { reply });
                        } else {
                            let _ = reply.send(Err(NetError::DhtLookup("DHT disabled".to_string())));
                        }
                    }
                    SwarmCommand::Dial { addr, reply } => {
                        let result = swarm
                            .dial(addr)
                            .map_err(|e| NetError::Dial(e.to_string()));
                        let _ = reply.send(result);
                    }
                    SwarmCommand::Subscribe { topic, reply } => {
                        let gossip_topic = gossipsub::IdentTopic::new(&topic);
                        let result = swarm
                            .behaviour_mut()
                            .gossipsub
                            .subscribe(&gossip_topic)
                            .map(|_| ())
                            .map_err(|e| NetError::Subscription {
                                topic,
                                reason: e.to_string(),
                            });
                        let _ = reply.send(result);
                    }
                    SwarmCommand::Shutdown => break,
                }
            }

            event = swarm.select_next_some() => {
                match event {
                    SwarmEvent::Behaviour(SwarmBehaviourEvent::Gossipsub(
                        gossipsub::Event::Message {
                            propagation_source: _,
                            message_id: _,
                            message,
                        },
                    )) => {
                        let topic = message.topic.to_string();
                        debug!(%topic, bytes = message.data.len(), "gossip message received");
                        if let Err(e) = event_tx.try_send(NetEvent::GossipMessage {
                            topic,
                            source: message.source,
                            data: message.data,
                        }) {
                            gossip_drop_count += 1;
                            warn!("gossip message dropped, channel full: {e} (total drops: {gossip_drop_count})");
                        }
                    }

                    SwarmEvent::Behaviour(SwarmBehaviourEvent::Rpc(
                        request_response::Event::Message { peer, message, .. },
                    )) => match message {
                        request_response::Message::Request {
                            request, channel, ..
                        } => {
                            debug!(%peer, method = ?request.method, "inbound RPC request");
                            let event = NetEvent::InboundRpc {
                                peer,
                                request,
                                channel,
                            };
                            match event_tx.try_send(event) {
                                Ok(()) => {}
                                Err(e) => {
                                    let (request, channel) = match e {
                                        tokio::sync::mpsc::error::TrySendError::Full(
                                            NetEvent::InboundRpc { request, channel, .. },
                                        )
                                        | tokio::sync::mpsc::error::TrySendError::Closed(
                                            NetEvent::InboundRpc { request, channel, .. },
                                        ) => (request, channel),
                                        _ => unreachable!(),
                                    };
                                    warn!("inbound RPC dropped, channel full (remote peer will time out)");
                                    let response = JsonRpcResponse::error(
                                        request.id,
                                        -32099,
                                        "server busy",
                                        None,
                                    );
                                    if swarm
                                        .behaviour_mut()
                                        .rpc
                                        .send_response(channel, response)
                                        .is_err()
                                    {
                                        warn!("failed to send 'server busy' RPC response");
                                    }
                                }
                            }
                        }
                        request_response::Message::Response {
                            request_id,
                            response,
                        } => {
                            if let Some(reply) = pending_rpc.remove(&request_id) {
                                let _ = reply.send(Ok(response));
                            }
                        }
                    },

                    SwarmEvent::Behaviour(SwarmBehaviourEvent::Rpc(
                        request_response::Event::OutboundFailure {
                            request_id,
                            error,
                            ..
                        },
                    )) => {
                        if let Some(reply) = pending_rpc.remove(&request_id) {
                            let _ = reply.send(Err(NetError::RequestResponse(
                                error.to_string(),
                            )));
                        }
                    }

                    SwarmEvent::Behaviour(SwarmBehaviourEvent::Kademlia(
                        kad::Event::OutboundQueryProgressed {
                            id,
                            result: kad::QueryResult::GetRecord(result),
                            ..
                        },
                    )) => {
                        match result {
                            Ok(kad::GetRecordOk::FoundRecord(kad::PeerRecord {
                                record,
                                ..
                            })) => {
                                let key = record.key.to_vec();
                                let value = record.value.clone();

                                if let Err(e) = event_tx.try_send(NetEvent::DhtRecord {
                                    key,
                                    value: value.clone(),
                                }) {
                                    warn!("DHT record event dropped, channel full: {e}");
                                }

                                if let Some(pending) = pending_dht_gets.remove(&id) {
                                    let _ = pending.reply.send(Ok(Some(value)));
                                }
                            }
                            Ok(kad::GetRecordOk::FinishedWithNoAdditionalRecord { .. }) => {}
                            Err(err) => {
                                if let Some(pending) = pending_dht_gets.remove(&id) {
                                    let _ = pending.reply.send(Err(NetError::DhtLookup(format!("{err:?}"))));
                                }
                            }
                        }
                    }

                    SwarmEvent::Behaviour(SwarmBehaviourEvent::Kademlia(
                        kad::Event::OutboundQueryProgressed {
                            id,
                            result: kad::QueryResult::PutRecord(result),
                            ..
                        },
                    )) => {
                        if let Some(reply) = pending_dht_puts.remove(&id) {
                            match result {
                                Ok(_) => {
                                    let _ = reply.send(Ok(()));
                                }
                                Err(e) => {
                                    let _ = reply.send(Err(NetError::DhtStore(
                                        format!("{e:?}"),
                                    )));
                                }
                            }
                        }
                    }

                    SwarmEvent::Behaviour(SwarmBehaviourEvent::Kademlia(_)) => {}

                    SwarmEvent::Behaviour(SwarmBehaviourEvent::Mdns(mdns_event)) => {
                        match mdns_event {
                            mdns::Event::Discovered(peers_list) => {
                                for (peer_id, addr) in peers_list {
                                    debug!(%peer_id, %addr, "mDNS discovered peer");
                                    if let Some(kad) = swarm.behaviour_mut().kademlia.as_mut() {
                                        kad.add_address(&peer_id, addr.clone());
                                    }
                                    let mut state = peers.write().await;
                                    let peer_addrs = state.addresses.entry(peer_id).or_default();
                                    if !peer_addrs.contains(&addr) {
                                        peer_addrs.push(addr);
                                    }
                                }
                            }
                            mdns::Event::Expired(peers_list) => {
                                for (peer_id, addr) in peers_list {
                                    debug!(%peer_id, %addr, "mDNS peer expired");
                                    if let Some(kad) = swarm.behaviour_mut().kademlia.as_mut() {
                                        kad.remove_address(&peer_id, &addr);
                                    }
                                }
                            }
                        }
                    }

                    SwarmEvent::Behaviour(SwarmBehaviourEvent::Identify(
                        identify::Event::Received { peer_id, info, .. },
                    )) => {
                        debug!(%peer_id, protocols = ?info.protocols, "identify received");
                        let addrs = filter_listen_addrs(info.listen_addrs, config.allow_private_addrs);
                        for addr in &addrs {
                            if let Some(kad) = swarm.behaviour_mut().kademlia.as_mut() {
                                kad.add_address(&peer_id, addr.clone());
                            }
                        }
                        let mut state = peers.write().await;
                        if let Some(existing) = state.addresses.get_mut(&peer_id) {
                            for addr in &addrs {
                                if !existing.contains(addr) && existing.len() < 16 {
                                    existing.push(addr.clone());
                                }
                            }
                        } else {
                            state.addresses.insert(peer_id, addrs);
                        }
                    }

                    SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                        info!(%peer_id, "peer connected");
                        peers.write().await.connected.insert(peer_id);
                        if let Err(e) = event_tx.try_send(NetEvent::PeerConnected(peer_id)) {
                            warn!("peer connected event dropped, channel full: {e}");
                        }
                    }

                    SwarmEvent::ConnectionClosed {
                        peer_id,
                        num_established: 0,
                        ..
                    } => {
                        info!(%peer_id, "peer disconnected");
                        let mut state = peers.write().await;
                        state.connected.remove(&peer_id);
                        state.addresses.remove(&peer_id);
                        if let Err(e) = event_tx.try_send(NetEvent::PeerDisconnected(peer_id)) {
                            warn!("peer disconnected event dropped, channel full: {e}");
                        }
                    }

                    SwarmEvent::ConnectionClosed { .. } => {}

                    SwarmEvent::NewListenAddr { address, .. } => {
                        info!(%address, "listening on");
                        peers.write().await.local_listen_addrs.push(address);
                    }

                    _ => {}
                }
            }
        }
    }

    info!("swarm event loop exited");
}
