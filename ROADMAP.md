# AgentSwarm Roadmap

## Next Quarter Execution Plan

The next quarter focuses on making AgentSwarm a reliable local multi-harness
control plane before expanding graph execution or network delegation.

Execution order:

1. Registry/MCP coherence and stale-state recovery
2. Codex app-server initialization and message-back
3. HarnessAdapter contract freeze and fake conformance
4. OpenCode reference adapter
5. Codex adapter parity and approval/user-input handling
6. Runnable node and release readiness

Capacity model: run one focused team of roughly eight agents at a time, with
disjoint implementation lanes and a standing review/risk lane. See
`docs/src/content/docs/quarter-roadmap.md` for the detailed 12-week plan.

## Current State (Milestone 0: Foundation)

**Completed:**
- A2A protocol types with CID-based content addressing and spec compliance
- W3C DID (`did:p2p`) identity with UCAN capability-based auth
- libp2p networking: Kademlia DHT, GossipSub, request-response, mDNS
- Task executor with per-task locking, SQLite persistence, and bounded memory
- Harness-neutral `AgentIdentity` and `RuntimeBinding` model for separating
  stable DID/PeerId-backed agents from disposable harness sessions
- OpenCode harness adapter for local agent orchestration, including persisted
  DID-backed worker aliases, workspace SSE response streaming, handle-first MCP
  delegation flows, and explicit opt-in detail/raw payloads
- Codex app-server persisted thread orchestration with DID-backed aliases,
  runtime bindings, legacy thread-state migration, observation cursors,
  catchup/transcript/trace reads, and unified MCP handle tools
- Pi RPC and Claude SDK sidecar adapter slices
- LLM integration via rig-core
- Machine-readable conformance and evidence reporting for MCP, node, harness,
  docs, supply-chain, and release-binary gates
- Bounded runnable-node and two-node delegation smoke coverage with scoped
  remote failure semantics
- Harness-focused tests passing, clippy clean

**Known Gaps:**
- No agent graph composition (can't chain/branch agents)
- Pi and Claude SDK artifacts/streaming/parity remain `partial` pending stronger
  fixture/live evidence for stable claims
- User-facing documentation added for bootstrap, key storage, MCP usage, and agent
  lifecycle; examples and operational docs are now in `docs/`
- No multi-hop distributed scheduling
- No production-grade cross-node observability
- No graph execution runtime or persistent workflow checkpointing

---

## Track H: Harness-Orchestration Execution
**Target: Parallel with Milestones 1-2**

Goal: make AgentSwarm useful as a local multi-harness control plane before
network delegation is complete. A2A remains an interop edge; harness control
planes are the execution source of truth.

### H1: Adapter Contract Stabilization

- Freeze the `HarnessAdapter` lifecycle around team creation, agent spawn,
  send, wait, status, terminate, and artifacts.
- Add shared normalization for raw harness events, diffs, file changes, command
  logs, transcripts, and exported conversations.
- Move persisted harness state onto a common agent registry where agents own
  identity and harnesses own runtime bindings.
- Define permission-routing placeholders that can later connect to UCAN without
  blocking local orchestration.
- Add a conformance suite over fake HTTP/stdio harnesses.
- Add ignored/manual live-smoke gates for subprocess-backed adapters.

### H2: OpenCode First-Class Adapter

- Treat OpenCode as the reference high-fidelity adapter because its HTTP server
  exposes stable sessions, child sessions, async prompts, abort, status, diffs,
  permissions, and artifacts.
- Keep the persisted `.agentswarm/opencode.json` CLI path aligned with Codex's
  root/worker thread flow: `delegate`, `start`, `attach`, `spawn`, `send`,
  `stream`, `wait`, `status`, `children`, `diff`, and `abort`.
- Extend the initial workspace SSE bridge into shared adapter events, while
  keeping status polling as a fallback.
- Keep `delegate` as the native-subagent-like dogfood path: auto-start OpenCode
  when needed, create/reuse the team and worker aliases, collect the response
  stream without forcing inline display, and persist message handles.
- Keep the MCP surface handle-first: `opencode.delegate` queues or waits on a
  worker and returns stable handles by default, while `opencode.wait`,
  `opencode.transcript`, `opencode.trace`, and `opencode.diff` handle later
  inspection. Keep identity/runtime/raw state behind `includeDetails` and
  `includeRaw`.
- Normalize `GET /session/:id/diff` into stable AgentSwarm artifacts.
- Add a live ignored smoke test over `opencode serve`.

### H2.5: Shared Registry/DHT Store

- Evaluate the Lattica fork's Kademlia `RecordStore` persistence pattern as the
  shared substrate for AgentSwarm and Geodesic.
- Prefer a redb-backed equivalent of Lattica's in-memory-plus-persistent DHT
  store for DID documents, agent registry records, runtime bindings, provider
  records, and local DHT cache.
- Avoid splitting identity registry persistence from network DHT persistence
  unless the trust or durability requirements diverge.

### H3: Codex App-Server Adapter

- Keep Codex version-sensitive and app-server based.
- Treat the current adapter as external-control mode over Codex threads; native
  Codex multi-agent orchestration remains a research target.
- Use the persisted CLI dogfood path for local coordination: `serve` over a
  Unix socket, `start` root thread, `attach` known thread IDs, `spawn`/`fork`
  workers, `send`, `steer`, `wait`, `catchup`, `transcript`, `trace`,
  `status`, and `review`.
- Keep the deprecated `agentswarm mcp codex-app-server` compatibility alias
  aligned with `agentswarm mcp serve` so MCP clients get stable handles and
  compact tool text instead of shell-oriented flows or large inline JSON dumps;
  expose in-flight Codex steering through the unified `agentswarm.steer` tool.
- Keep Codex persisted root/worker aliases on the shared `AgentIdentity` plus
  `RuntimeBindingKind::CodexAppServer` model; raw thread IDs stay disposable
  harness handles.
- Implement responses for server-originated approval, dynamic-tool, and
  user-input requests.
- Promote the persisted Codex state file into the shared harness event store and
  redb/DHT registry once the adapter contract stabilizes.
- Add a live ignored smoke test over `codex app-server`.

### H4: Pi RPC Adapter

- Keep Pi as a JSONL RPC process adapter with feature detection.
- Avoid model/agent specialization until RPC exposes stable fields.
- Normalize message history and HTML export as artifacts.
- Add a live ignored smoke test for `pi --mode rpc`.
- Test Oh My Pi compatibility if it preserves core Pi RPC semantics.

### H5: Claude SDK Adapter

- Complete direct-session mode first through the Rust-owned JSONL sidecar
  boundary.
- Implement the TypeScript sidecar on top of `@anthropic-ai/claude-agent-sdk`.
- Add a live ignored smoke test for create, spawn, send, wait, interrupt, and
  artifact collection.
- Add native-subagent mode later by mapping Claude `Agent` tool calls,
  `agentId`, `parent_tool_use_id`, `SubagentStart`, and `SubagentStop` into
  AgentSwarm events.

### Roadmap Integration

Track H feeds Milestone 2 graph execution by making each harness an executable
graph node. Mature harness adapters then become local executors behind
Milestone 3 P2P delegation, and their stable artifacts feed Milestone 4 demos
through HTTP, A2A, and MCP bridges.

---

## Milestone 1: Runnable Node — "Hello, Swarm"
**Target: 2-3 weeks**

Goal: A user can `cargo install agentswarm`, configure an agent, and run a node that speaks A2A over libp2p.

### Deliverables
1. **Configuration system**
   - Agent config file (TOML): name, skills, model provider, tools, DID key path
   - Node config: listen addrs, bootstrap peers, DHT mode, mDNS toggle
   - CLI: `agentswarm init` to generate config template + DID key

2. **Working `agentswarm run`**
   - Load config, initialize DID identity, start libp2p swarm
   - Start JSON-RPC request-response handler on libp2p
   - Serve `AgentCard` via DHT record + local cache
   - Log peer connections, DHT routing table size, active tasks

3. **Agent identity persistence**
   - DID key stored encrypted at rest (age or similar)
   - Key rotation with `alsoKnownAs` continuity
   - Peer ID ↔ DID resolution cached on startup

4. **Tool registry bootstrap**
   - Load tools from config (file read, shell exec, HTTP call)
   - Register tools with executor on node start
   - Tool schemas exposed in AgentCard

### Success Criteria
```bash
agentswarm init --name "code-reviewer" --model anthropic/claude-sonnet-4
agentswarm run --config agent.toml
# Node starts, prints DID and multiaddrs, listens for A2A requests
```

### Dependencies
- `agentswarm-net`: Wire RPC request handler into swarm event loop
- `agentswarm-did`: Key storage encryption
- `agentswarm-runtime`: Config-driven tool loading
- `agentswarm`: CLI implementation

---

## Milestone 2: Multi-Agent Workflows — "Graph Execution"
**Target: 3-4 weeks**

Goal: A single node can compose multiple agents into workflows (sequential, parallel, conditional) and execute them with full state tracking.

### Deliverables
1. **Agent Graph DSL**
   ```rust
   let workflow = Graph::new()
       .add_node("planner", planner_agent)
       .add_node("coder", coder_agent)
       .add_node("reviewer", reviewer_agent)
       .add_edge("planner", "coder")
       .add_conditional_edge("coder", "reviewer", |task| task.artifacts.len() > 0)
       .add_edge("reviewer", Graph::END);
   ```

2. **Graph executor**
   - Pregel-inspired execution: supersteps, checkpointing between steps
   - Each node runs as a task with its own history and artifacts
   - Edges carry artifact references (CIDs), not full copies
   - Conditional routing evaluated by lightweight LLM call or deterministic predicate

3. **Checkpointing**
   - SQLite `checkpoints` table: graph_id, step, node_states (JSON)
   - Resume from checkpoint on node restart
   - Human-in-the-loop: pause at specific nodes, inspect state, approve continuation

4. **Streaming updates**
   - Per-graph broadcast channel for status updates
   - Subscribers receive `TaskStatusUpdateEvent` for each node completion
   - Integrate with executor's existing subscription system

### Success Criteria
```rust
// A user defines a workflow and executes it
let result = executor.run_graph(workflow, "Implement a REST API").await?;
assert_eq!(result.final_node, "reviewer");
```

### Dependencies
- `agentswarm-runtime`: Graph types, checkpoint store, graph executor
- `agentswarm-proto`: May need `GraphArtifact`, `GraphStatus` types

---

## Milestone 3: P2P Network — "Delegated Computation"
**Target: 3-4 weeks**

Goal: Tasks can be delegated across nodes. Node A discovers Node B via DHT, verifies its DID, delegates a task, and receives streaming updates.

### Deliverables
1. **DID-based peer discovery**
   - Publish DID Document as IPNS-like DHT record
   - Resolve `did:p2p:<peer_id>` to multiaddrs via DHT
   - Cache resolutions with TTL

2. **UCAN-enforced network auth**
   - Every inbound request includes UCAN token in JSON-RPC `authorization` field
   - Network layer verifies UCAN before handing to executor
   - Capability attenuation: delegator issues sub-UCANs with narrowed scope

3. **Cross-node task delegation**
   - `DelegateTaskRequest` JSON-RPC method
   - Delegating node creates task, forwards to remote node's executor
   - Streaming status updates proxied back via libp2p stream
   - Result artifacts fetched by CID (from remote or via Bitswap if needed)

4. **Multi-node integration tests**
   - 3-node test harness: spawn 3 libp2p nodes in-process
   - Test: Node A delegates to B, B delegates sub-task to C
   - Test: Node goes offline mid-task, task resumes from checkpoint on restart
   - Test: Malicious node presents invalid UCAN → request rejected

### Success Criteria
```bash
# Node A (user's laptop)
agentswarm delegate --to did:p2p:QmNodeB --task "Analyze this codebase"
# Receives streaming updates from Node B, which may delegate to Node C
```

### Dependencies
- `agentswarm-net`: UCAN verification in request handler
- `agentswarm-did`: DHT-based DID resolution
- `agentswarm-runtime`: Cross-node task state machine

---

## Milestone 4: Ecosystem Interop — "Speak Their Language"
**Target: 2-3 weeks**

Goal: AgentSwarm nodes can interoperate with HTTP-based A2A agents and MCP clients.

### Deliverables
1. **Minimal HTTP bridge**
   - Axum server exposing: `GET /.well-known/agent.json`, `POST /tasks/send`
   - Translates HTTP bodies ↔ `JsonRpcRequest`
   - Proxies to local executor
   - SSE streaming for `tasks/sendSubscribe`

2. **MCP server adapter**
   - Expose AgentSwarm capabilities as MCP tools
   - `a2a_discover`, `a2a_send_message`, `a2a_get_task`
   - Claude Desktop / Cursor can invoke AgentSwarm agents via MCP

3. **A2A compliance validation**
   - Run `a2a-inspector` against HTTP bridge
   - Fix any serialization or behavioral mismatches
   - Document which A2A features are supported

4. **Example: Distributed code review**
   - 3-node setup: planner (local), coder (remote OpenCode), reviewer (remote)
   - HTTP bridge on each node for external access
   - End-to-end demo script with `curl` commands

### Success Criteria
```bash
# A2A inspector validates our agent
cd a2a-inspector && uv run app.py
# Enter http://localhost:8080 → passes all checks

# Claude Desktop uses AgentSwarm via MCP
# User asks "Review my code" → Claude invokes a2a_send_message → AgentSwarm delegates to code reviewer node
```

### Dependencies
- New crate: `agentswarm-bridge` (Axum HTTP server)
- New crate: `agentswarm-mcp` (MCP server wrapper)
- `agentswarm-runtime`: HTTP-compatible JSON-RPC serialization

---

## Milestone 5: Production Hardening — "Ship It"
**Target: Ongoing**

Goal: Users can deploy AgentSwarm confidently with observability, security, and operational tooling.

### Deliverables
1. **Metrics and health**
   - Prometheus metrics: active tasks, task latency, peer count, DHT size, UCAN verification rate
   - `/health` endpoint: node readiness, sync status
   - Grafana dashboard JSON

2. **Deployment artifacts**
   - Dockerfile (multi-stage, distroless final)
   - Docker Compose: node + SQLite + optional Postgres
   - Kubernetes manifests: StatefulSet, Service, Ingress for HTTP bridge
   - Helm chart

3. **Security audit**
   - Fuzz JSON-RPC request handler
   - Fuzz DID resolution
   - Review UCAN delegation chains for privilege escalation
   - Document threat model

4. **Documentation**
   - `docs/` mdBook: architecture, quickstart, protocol reference
   - Rustdoc for all public APIs
   - Tutorial: "Build a distributed research agent"
   - Tutorial: "Deploy a 3-node swarm on Kubernetes"

### Success Criteria
```bash
docker run -p 8080:8080 -v ./agent.toml:/config/agent.toml agentswarm:latest
# Node starts, serves A2A over HTTP, exposes metrics on :9090
```

---

## Priorities and Dependencies

```
M1 (Runnable Node)
  ├─ Required for: everything else
  └─ Blockers: None

M2 (Graph Execution)
  ├─ Required for: meaningful agent workflows
  └─ Blockers: M1

M3 (P2P Delegation)
  ├─ Required for: decentralized compute
  └─ Blockers: M1, M2 (graphs need to delegate subgraphs)

M4 (Ecosystem Interop)
  ├─ Required for: user adoption, A2A compliance
  └─ Blockers: M1 (HTTP bridge needs running node)

M5 (Production)
  ├─ Required for: production deployments
  └─ Blockers: M1-M4 stabilized
```

**Recommended execution order:** M1 → M2 → M3 in sequence (each depends on previous). M4 can be developed in parallel with M3 once M1 is done. M5 is continuous.

---

## Open Questions

1. **Graph language**: Should we support YAML/JSON graph definitions, or is the Rust DSL sufficient?
2. **Persistence**: Should we invest in Sled event store (M2.5) before or after P2P delegation?
3. **Incentives**: How do we prevent freeloading in open DHT? Reputation system? Staking?
4. **LLM costs**: Who pays for LLM inference in delegated tasks? Micro-payments? Pre-authorized budgets?
5. **Governance**: Should the DID method (`did:p2p`) be submitted to W3C DID Method Registry?
