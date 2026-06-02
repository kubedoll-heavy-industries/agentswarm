# AgentSwarm

AgentSwarm is an incubating Rust workspace for native-feeling agent
orchestration across coding harnesses. It separates durable agent identity
from disposable harness runtime sessions, then exposes local harness control
planes through compact, handle-first tools.

The current focus is practical local orchestration:

- DID/PeerId-backed agent identity and runtime bindings
- OpenCode workers addressed through persisted AgentSwarm aliases
- Codex app-server thread orchestration with catchup, transcript, and trace
  reads
- Progressive-disclosure MCP tools for spawning, sending, steering, aborting,
  retrying, waiting, and inspecting agents without inline transcript dumps
- libp2p and A2A protocol crates that will become the network substrate once
  the local harness contract stabilizes

This repository is private while the project is being incubated.

## Workspace

- `agentswarm-proto` - A2A protocol types: agent cards, tasks, messages, parts,
  artifacts, notifications, and JSON-RPC
- `agentswarm-did` - `did:p2p` identity, DID documents, UCAN helpers, and key
  management
- `agentswarm-net` - libp2p transport, Kademlia, GossipSub, request-response,
  mDNS, and swarm behavior
- `agentswarm-runtime` - local execution abstractions, harness adapters, task
  executor, identity registry, tools, and persistence
- `agentswarm` - facade crate and CLI/MCP binary

See [ROADMAP.md](ROADMAP.md) and
[notes/harness-swarm-research.md](notes/harness-swarm-research.md) for the
current design direction and implementation status.

## Build

```bash
cargo fmt --all --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --workspace
```

The workspace uses Rust edition 2024 and declares MSRV 1.94 in
`Cargo.toml`.

## Local State

AgentSwarm creates local harness state under `.agentswarm/`, including
runtime bindings and local key material. That directory is intentionally
ignored by git and should not be committed.

## Documentation

- [Usage guide](docs/src/content/docs/usage.md) — agent bootstrap, key storage,
  MCP usage, and agent registry workflows.
- [Documentation site](docs/) — Starlight source in `docs/` that publishes to
  Cloudflare Pages.
- [Roadmap](ROADMAP.md) — planned milestones and execution tracks.

## MCP Dogfood

The current MCP entrypoint is:

```bash
agentswarm mcp serve
```

It exposes the preferred unified `agentswarm.*` tools plus legacy Codex
app-server tools under `agents.*` and legacy OpenCode tools under
`opencode.*`. MCP results are compact by default. Use `includeDetails` for
identity/runtime details and `includeRaw` for persisted or provider-specific
payloads where a tool supports those flags.

Compatibility alias (deprecated):

```bash
agentswarm mcp codex-app-server
```

Use this only for transition windows; all new MCP client wiring should use
`agentswarm mcp serve`.
