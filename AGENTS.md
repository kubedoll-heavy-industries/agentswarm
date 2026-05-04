# AgentSwarm

Decentralized A2A (Agent-to-Agent) protocol implementation over libp2p with W3C DID identity.

## Architecture

Multi-crate Rust workspace:

- `agentswarm-proto` — A2A protocol types: AgentCard, Task (state machine), Message, Part, Artifact, JSON-RPC
- `agentswarm-did` — W3C DID identity: `did:p2p` method, DID Documents, key management, resolution
- `agentswarm-net` — libp2p transport: Kademlia DHT, GossipSub, request-response, mDNS, swarm management
- `agentswarm-runtime` — Agent execution: Agent trait, LLM integration (rig-core), tool registry, task executor
- `agentswarm` — Facade crate + CLI binary

## Build

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Roadmap

See [ROADMAP.md](ROADMAP.md) for development milestones and priorities.

## Conventions

- Edition 2024, MSRV 1.94
- Trait-based module design (follow geodesic patterns)
- Async-first with tokio
- `thiserror` for library errors, `anyhow` for binary errors
- serde derive on all protocol types
- camelCase JSON serialization for A2A spec compatibility

## Key Dependencies

- `libp2p` 0.56 — P2P networking (tcp, noise, yamux, kad, gossipsub, mdns, request-response, quic)
- `libp2p-identity` 0.2 — Cryptographic peer identity (Ed25519)
- `rig-core` — LLM agent framework for model abstraction and tool calling
- `ssi` 0.15 — W3C DID/VC standards
