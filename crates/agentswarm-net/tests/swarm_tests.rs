use std::sync::Arc;
use std::time::Duration;

use agentswarm_net::{MessageRouter, NetEvent, PeerDiscovery, SwarmConfig, start};
use agentswarm_proto::jsonrpc::{JsonRpcId, JsonRpcRequest, JsonRpcResponse};
use agentswarm_proto::method::A2AMethod;
use libp2p::Multiaddr;

/// Helper: create a config for localhost with mDNS disabled.
fn localhost_config() -> SwarmConfig {
    SwarmConfig {
        listen_addrs: vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()],
        enable_mdns: false,
        allow_private_addrs: true,
        ..Default::default()
    }
}

/// Helper: wait for the swarm to have at least one listen address.
async fn wait_for_listen_addr(handle: &agentswarm_net::SwarmHandle) -> Multiaddr {
    for _ in 0..50 {
        let addrs = handle.listen_addrs().await;
        if let Some(addr) = addrs.into_iter().next() {
            return addr;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for listen address");
}

/// Helper: wait until a peer is connected (polls `is_connected`).
async fn wait_for_peer(handle: &agentswarm_net::SwarmHandle, peer: libp2p::PeerId) {
    for _ in 0..100 {
        if handle.is_connected(&peer) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for peer {peer} to connect");
}

/// Helper: start two connected nodes. Returns (handle_a, join_a, handle_b, join_b).
async fn start_connected_pair() -> (
    Arc<agentswarm_net::SwarmHandle>,
    tokio::task::JoinHandle<()>,
    Arc<agentswarm_net::SwarmHandle>,
    tokio::task::JoinHandle<()>,
) {
    let keypair_a = libp2p::identity::Keypair::generate_ed25519();
    let (handle_a, join_a) = start(keypair_a, localhost_config()).await.unwrap();
    let addr_a = wait_for_listen_addr(&handle_a).await;

    let keypair_b = libp2p::identity::Keypair::generate_ed25519();
    let (handle_b, join_b) = start(keypair_b, localhost_config()).await.unwrap();
    handle_b.dial(addr_a).await.unwrap();

    wait_for_peer(&handle_b, handle_a.local_peer_id()).await;
    wait_for_peer(&handle_a, handle_b.local_peer_id()).await;

    (Arc::new(handle_a), join_a, Arc::new(handle_b), join_b)
}

// ── Unit tests ──────────────────────────────────────────────────────────

#[test]
fn test_swarm_config_defaults() {
    let config = SwarmConfig::default();
    assert!(config.enable_mdns);
    assert!(config.enable_dht);
    assert!(!config.allow_private_addrs);
    assert_eq!(config.dht_max_records, 1024);
    assert_eq!(config.dht_max_record_size, 64 * 1024);
    assert!(config.bootstrap_peers.is_empty());
    assert_eq!(config.topic_namespace, "agentswarm");
    assert_eq!(config.listen_addrs.len(), 1);
}

#[test]
fn test_topic_for() {
    let config = SwarmConfig::default();
    assert_eq!(config.topic_for("agent-cards"), "/agentswarm/agent-cards");
    assert_eq!(config.topic_for("tasks"), "/agentswarm/tasks");
    assert_eq!(config.topic_for("messages"), "/agentswarm/messages");
}

#[test]
fn test_swarm_config_builder() {
    let addr: Multiaddr = "/ip4/127.0.0.1/tcp/9000".parse().unwrap();
    let config = SwarmConfig::default()
        .with_listen_addr(addr.clone())
        .with_mdns(false)
        .with_dht(false);
    assert!(!config.enable_mdns);
    assert!(!config.enable_dht);
    assert_eq!(config.listen_addrs.len(), 2);
    assert_eq!(config.listen_addrs[1], addr);
}

// ── Lifecycle tests ─────────────────────────────────────────────────────

#[tokio::test]
async fn test_start_and_shutdown() {
    let keypair = libp2p::identity::Keypair::generate_ed25519();
    let (handle, join) = start(keypair, localhost_config()).await.unwrap();

    assert!(!handle.local_peer_id().to_string().is_empty());
    assert!(handle.known_peers().is_empty());

    handle.shutdown().await.unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn test_listen_addrs_populated() {
    let keypair = libp2p::identity::Keypair::generate_ed25519();
    let (handle, join) = start(keypair, localhost_config()).await.unwrap();

    let addr = wait_for_listen_addr(&handle).await;
    assert!(addr.to_string().contains("127.0.0.1"));

    handle.shutdown().await.unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn test_multiple_listen_addrs() {
    let keypair = libp2p::identity::Keypair::generate_ed25519();
    let config = SwarmConfig {
        listen_addrs: vec![
            "/ip4/127.0.0.1/tcp/0".parse().unwrap(),
            "/ip4/127.0.0.1/tcp/0".parse().unwrap(),
        ],
        enable_mdns: false,
        ..Default::default()
    };
    let (handle, join) = start(keypair, config).await.unwrap();

    for _ in 0..50 {
        if handle.listen_addrs().await.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let addrs = handle.listen_addrs().await;
    assert!(
        addrs.len() >= 2,
        "expected at least 2 listen addrs, got {}",
        addrs.len()
    );

    handle.shutdown().await.unwrap();
    join.await.unwrap();
}

// ── Peer discovery tests ────────────────────────────────────────────────

#[tokio::test]
async fn test_peer_discovery_via_dial() {
    let keypair_a = libp2p::identity::Keypair::generate_ed25519();
    let (handle_a, join_a) = start(keypair_a, localhost_config()).await.unwrap();
    let addr_a = wait_for_listen_addr(&handle_a).await;

    let keypair_b = libp2p::identity::Keypair::generate_ed25519();
    let (handle_b, join_b) = start(keypair_b, localhost_config()).await.unwrap();

    handle_b.dial(addr_a).await.unwrap();

    wait_for_peer(&handle_b, handle_a.local_peer_id()).await;
    wait_for_peer(&handle_a, handle_b.local_peer_id()).await;

    assert!(handle_a.is_connected(&handle_b.local_peer_id()));
    assert!(handle_b.is_connected(&handle_a.local_peer_id()));
    assert!(handle_a.known_peers().contains(&handle_b.local_peer_id()));
    assert!(handle_b.known_peers().contains(&handle_a.local_peer_id()));

    handle_a.shutdown().await.unwrap();
    handle_b.shutdown().await.unwrap();
    join_a.await.unwrap();
    join_b.await.unwrap();
}

#[tokio::test]
async fn test_bootstrap_peer_dial() {
    let keypair_a = libp2p::identity::Keypair::generate_ed25519();
    let (handle_a, join_a) = start(keypair_a, localhost_config()).await.unwrap();
    let addr_a = wait_for_listen_addr(&handle_a).await;

    let keypair_b = libp2p::identity::Keypair::generate_ed25519();
    let config_b = SwarmConfig {
        listen_addrs: vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()],
        bootstrap_peers: vec![addr_a],
        enable_mdns: false,
        ..Default::default()
    };
    let (handle_b, join_b) = start(keypair_b, config_b).await.unwrap();

    wait_for_peer(&handle_b, handle_a.local_peer_id()).await;
    assert!(handle_b.is_connected(&handle_a.local_peer_id()));

    handle_a.shutdown().await.unwrap();
    handle_b.shutdown().await.unwrap();
    join_a.await.unwrap();
    join_b.await.unwrap();
}

#[tokio::test]
async fn test_peer_connect_event_received() {
    let keypair_a = libp2p::identity::Keypair::generate_ed25519();
    let (handle_a, join_a) = start(keypair_a, localhost_config()).await.unwrap();
    let addr_a = wait_for_listen_addr(&handle_a).await;

    let keypair_b = libp2p::identity::Keypair::generate_ed25519();
    let (handle_b, join_b) = start(keypair_b, localhost_config()).await.unwrap();

    handle_b.dial(addr_a).await.unwrap();

    let peer_b = handle_b.local_peer_id();
    let found = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(event) = handle_a.recv_event().await
                && matches!(event, NetEvent::PeerConnected(p) if p == peer_b)
            {
                return true;
            }
        }
    })
    .await;

    assert!(found.is_ok(), "expected PeerConnected event for peer B");

    handle_a.shutdown().await.unwrap();
    handle_b.shutdown().await.unwrap();
    join_a.await.unwrap();
    join_b.await.unwrap();
}

#[tokio::test]
async fn test_peer_disconnect_event() {
    let keypair_a = libp2p::identity::Keypair::generate_ed25519();
    let (handle_a, join_a) = start(keypair_a, localhost_config()).await.unwrap();
    let addr_a = wait_for_listen_addr(&handle_a).await;

    let keypair_b = libp2p::identity::Keypair::generate_ed25519();
    let (handle_b, join_b) = start(keypair_b, localhost_config()).await.unwrap();
    let peer_b = handle_b.local_peer_id();

    handle_b.dial(addr_a).await.unwrap();
    wait_for_peer(&handle_a, peer_b).await;

    handle_b.shutdown().await.unwrap();
    join_b.await.unwrap();

    for _ in 0..100 {
        if !handle_a.is_connected(&peer_b) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!handle_a.is_connected(&peer_b));

    handle_a.shutdown().await.unwrap();
    join_a.await.unwrap();
}

#[tokio::test]
async fn test_three_node_mesh() {
    let keypair_a = libp2p::identity::Keypair::generate_ed25519();
    let (handle_a, join_a) = start(keypair_a, localhost_config()).await.unwrap();
    let addr_a = wait_for_listen_addr(&handle_a).await;

    let keypair_b = libp2p::identity::Keypair::generate_ed25519();
    let (handle_b, join_b) = start(keypair_b, localhost_config()).await.unwrap();
    let addr_b = wait_for_listen_addr(&handle_b).await;

    let keypair_c = libp2p::identity::Keypair::generate_ed25519();
    let (handle_c, join_c) = start(keypair_c, localhost_config()).await.unwrap();

    handle_b.dial(addr_a).await.unwrap();
    handle_c.dial(addr_b).await.unwrap();

    wait_for_peer(&handle_a, handle_b.local_peer_id()).await;
    wait_for_peer(&handle_b, handle_a.local_peer_id()).await;
    wait_for_peer(&handle_b, handle_c.local_peer_id()).await;
    wait_for_peer(&handle_c, handle_b.local_peer_id()).await;

    assert!(handle_a.is_connected(&handle_b.local_peer_id()));
    assert!(handle_b.is_connected(&handle_a.local_peer_id()));
    assert!(handle_b.is_connected(&handle_c.local_peer_id()));
    assert!(handle_c.is_connected(&handle_b.local_peer_id()));
    assert!(!handle_a.is_connected(&handle_c.local_peer_id()));

    handle_a.shutdown().await.unwrap();
    handle_b.shutdown().await.unwrap();
    handle_c.shutdown().await.unwrap();
    join_a.await.unwrap();
    join_b.await.unwrap();
    join_c.await.unwrap();
}

// ── GossipSub tests ─────────────────────────────────────────────────────

#[tokio::test]
async fn test_subscribe_custom_topic() {
    let keypair = libp2p::identity::Keypair::generate_ed25519();
    let (handle, join) = start(keypair, localhost_config()).await.unwrap();

    handle.subscribe("/custom/topic").await.unwrap();
    // Idempotent re-subscribe.
    handle.subscribe("/custom/topic").await.unwrap();

    handle.shutdown().await.unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn test_gossipsub_message_exchange() {
    let (handle_a, join_a, handle_b, join_b) = start_connected_pair().await;

    // Both nodes are already subscribed to the well-known topics at startup.
    // Give GossipSub mesh time to form (needs a few heartbeats).
    tokio::time::sleep(Duration::from_secs(2)).await;

    // A publishes to the agent-cards topic.
    let topic = handle_a.listen_addrs().await; // just a dummy call to confirm handle works
    let _ = topic;

    let payload = b"hello from A".to_vec();
    let topic_name = "/agentswarm/agent-cards";
    handle_a.publish(topic_name, payload.clone()).await.unwrap();

    // B should receive the GossipMessage.
    let received = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(NetEvent::GossipMessage { data, topic, .. }) = handle_b.recv_event().await
                && data == payload
                && topic.contains("agent-cards")
            {
                return data;
            }
        }
    })
    .await;

    assert!(received.is_ok(), "expected GossipMessage on node B");
    assert_eq!(received.unwrap(), b"hello from A");

    handle_a.shutdown().await.unwrap();
    handle_b.shutdown().await.unwrap();
    join_a.await.unwrap();
    join_b.await.unwrap();
}

// ── Request-Response (RPC) tests ────────────────────────────────────────

#[tokio::test]
async fn test_rpc_request_response() {
    let (handle_a, join_a, handle_b, join_b) = start_connected_pair().await;
    let peer_a = handle_a.local_peer_id();

    // Spawn: B sends an RPC request to A.
    let handle_b_clone = Arc::clone(&handle_b);
    let rpc_task = tokio::spawn(async move {
        let request = JsonRpcRequest::new(
            JsonRpcId::Number(1),
            A2AMethod::GetTask,
            Some(serde_json::json!({"id": "task-123"})),
        );
        handle_b_clone.send_rpc(peer_a, request).await
    });

    // A drains events, finds InboundRpc, and responds.
    let responded = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(NetEvent::InboundRpc {
                peer,
                request,
                channel,
            }) = handle_a.recv_event().await
            {
                // Verify the request.
                assert_eq!(peer, handle_b.local_peer_id());
                assert_eq!(request.method, A2AMethod::GetTask);
                assert_eq!(request.id, JsonRpcId::Number(1));

                // Send response.
                let response = JsonRpcResponse::success(
                    request.id,
                    serde_json::json!({"status": "completed"}),
                );
                handle_a.respond_rpc(channel, response).await.unwrap();
                return true;
            }
        }
    })
    .await;

    assert!(
        responded.is_ok(),
        "A should have received and responded to the RPC"
    );

    // B should get the response.
    let rpc_result = tokio::time::timeout(Duration::from_secs(5), rpc_task)
        .await
        .expect("rpc_task should complete")
        .expect("task should not panic");

    let response = rpc_result.expect("RPC should succeed");
    assert_eq!(response.jsonrpc, "2.0");
    assert_eq!(response.id, JsonRpcId::Number(1));
    assert_eq!(
        response.result,
        Some(serde_json::json!({"status": "completed"}))
    );
    assert!(response.error.is_none());

    handle_a.shutdown().await.unwrap();
    handle_b.shutdown().await.unwrap();
    join_a.await.unwrap();
    join_b.await.unwrap();
}

#[tokio::test]
async fn test_rpc_error_response() {
    let (handle_a, join_a, handle_b, join_b) = start_connected_pair().await;
    let peer_a = handle_a.local_peer_id();

    // B sends RPC to A.
    let handle_b_clone = Arc::clone(&handle_b);
    let rpc_task = tokio::spawn(async move {
        let request = JsonRpcRequest::new(
            JsonRpcId::String("err-1".to_string()),
            A2AMethod::CancelTask,
            None,
        );
        handle_b_clone.send_rpc(peer_a, request).await
    });

    // A responds with an error.
    let responded = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(NetEvent::InboundRpc {
                request, channel, ..
            }) = handle_a.recv_event().await
            {
                let response = JsonRpcResponse::error(request.id, -32600, "task not found", None);
                handle_a.respond_rpc(channel, response).await.unwrap();
                return true;
            }
        }
    })
    .await;

    assert!(responded.is_ok());

    let response = tokio::time::timeout(Duration::from_secs(5), rpc_task)
        .await
        .expect("should complete")
        .expect("should not panic")
        .expect("RPC transport should succeed");

    assert!(response.result.is_none());
    let err = response.error.unwrap();
    assert_eq!(err.code, -32600);
    assert_eq!(err.message, "task not found");

    handle_a.shutdown().await.unwrap();
    handle_b.shutdown().await.unwrap();
    join_a.await.unwrap();
    join_b.await.unwrap();
}

// ── DHT tests ───────────────────────────────────────────────────────────

#[tokio::test]
async fn test_dht_put_and_get() {
    let (handle_a, join_a, handle_b, join_b) = start_connected_pair().await;

    // Wait for Kademlia routing table to populate after identify exchange.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // A stores a record.
    let key = b"did:p2p:test-agent-123".to_vec();
    let value = b"{\"id\":\"did:p2p:test-agent-123\",\"verificationMethod\":[]}".to_vec();

    handle_a.dht_put(key.clone(), value.clone()).await.unwrap();

    // Give the DHT a moment to replicate.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // B retrieves the record.
    let result = tokio::time::timeout(Duration::from_secs(10), handle_b.dht_get(key))
        .await
        .expect("dht_get should not time out");

    let retrieved = result.expect("dht_get should succeed");
    assert!(retrieved.is_some(), "DHT record should be found");
    assert_eq!(retrieved.unwrap(), value);

    handle_a.shutdown().await.unwrap();
    handle_b.shutdown().await.unwrap();
    join_a.await.unwrap();
    join_b.await.unwrap();
}
