---
title: First Swarm Runbook
draft: false
---

This runbook is the shortest supported path from a fresh checkout to one local
AgentSwarm-controlled worker. It is intentionally local-first: MCP discovery,
registry aliases, and harness bindings are local persisted state today.

## Prerequisites

- `agentswarm` is on `PATH`.
- Run commands from the repository workspace you want agents to operate on.
- For OpenCode-backed workers, `opencode serve` must be reachable or
  auto-startable.
- For Codex-backed workers, a socket-backed `codex app-server` session must be
  initialized before Codex-specific message-back works.

Check the binary and the unified MCP entrypoint:

```bash
agentswarm --help
agentswarm mcp serve --help
```

## 1. Initialize a local node identity

Create a local config and DID key:

```bash
agentswarm init local-operator --provider opencode --model kimi-k2.6
```

On macOS this stores the DID key in the OS keychain by default. Use
`--key-backend file` only for explicit portable/test setups where local key
bytes under `keys/did.pem` are acceptable.

Confirm the identity can be loaded:

```bash
agentswarm identity --config agent.toml
```

Run the bounded node-readiness check:

```bash
agentswarm run --check --config agent.toml
```

This proves local config, DID identity, storage settings, and advertised
addresses are coherent. It also reports the adjacent `.agentswarm` registry
state so operators can see whether MCP-created aliases are visible to the
workspace. The report includes the DID document DHT key, AgentCard DHT key, and
agent-card gossip topic that runtime startup uses for local publication shape.
It does not prove cross-node task delegation.

If `agent.toml` contains configured tools, `run --check` fails closed until
node-mode tool execution is wired. Use MCP/harness tools explicitly for current
operator workflows.

Then prove the local node can actually start and stop:

```bash
agentswarm run --smoke --config agent.toml
```

This starts one local node, opens the configured task database, publishes the
local DID/AgentCard metadata shape, exercises an inbound JSON-RPC request through
the executor, and exits after shutting the swarm down. The expected auth-safe
default is `auth.unauthenticatedRequestRejected = true`; set `[auth]
require_ucan = false` only for local development.

For bounded cross-node task evidence on a local machine, enable loopback DHT
addresses and run the two-node smoke:

```toml
[network]
enable_dht = true
allow_private_addrs = true
```

```bash
agentswarm run --smoke --two-node --config agent.toml
```

This starts a verifier peer in the same process, dials the configured node,
retrieves the DID document and AgentCard via DHT, confirms unauthenticated and
wrong-scope remote JSON-RPC are rejected, then uses a scoped UCAN for one remote
`SendMessage`/`GetTask` lifecycle. It also exercises `SendStreamingMessage` over
the current request-response path while receiving incremental task status events
over GossipSub, confirms expired-token and missing-task error codes, then
restarts the publisher from the same key/task database and reads the task again.
It is still a bounded local smoke, not a broad distributed scheduling, full
failure-matrix, or artifact-stream fanout guarantee.

## 2. Configure one MCP server block

Use exactly one shared MCP server entrypoint:

```bash
agentswarm mcp serve
```

Client configuration should point to:

```json
{
  "command": "agentswarm",
  "args": ["mcp", "serve"]
}
```

Do not create separate Codex and OpenCode MCP blocks. Harness selection belongs
inside the unified `agentswarm.*` tools.

Restart the MCP client after rebuilding or reinstalling the binary. MCP clients
cache the tool schema for the server process they already started, so a running
client will not see newly added tools until the server is restarted.

## 3. Discover persistent aliases

Call the MCP tool:

```json
{
  "name": "agentswarm.list",
  "arguments": {}
}
```

Expected shape:

- `agents` lists persistent role aliases.
- Each binding includes `harness`, `runtimeHandle`, `messagingTool`, and
  `bindingLiveness`.
- `codex.ready = false` means Codex state is not initialized. It is not an MCP
  startup failure.

Healthy role aliases should describe repository responsibilities, not vendors.
Prefer names such as `runtime-implementer`, `harness-specialist`,
`docs-operator`, `conformance-reviewer`, `security-reviewer`, and
`release-manager`.

## 4. Delegate handle-first work

Send work through the unified facade:

```json
{
  "name": "agentswarm.delegate",
  "arguments": {
    "name": "docs-operator",
    "message": "Inspect the docs for missing first-swarm steps. Do not edit files. Return the top three gaps.",
    "waitMs": 0
  }
}
```

Expected result:

- `target` is the persistent alias.
- `runtimeHandle` identifies the harness session, such as `opencode:ses_*`.
- `waited = false` means the work was queued and observation is separate.

If delegation fails before a handle is returned, use the troubleshooting guide
to check the harness endpoint before retrying.

## 5. Poll compactly

For one worker:

```json
{
  "name": "agentswarm.wait",
  "arguments": {
    "target": "docs-operator",
    "timeoutSeconds": 30,
    "includeTranscript": true,
    "limit": 20
  }
}
```

For a role batch, prefer `agentswarm.batchStatus` when the MCP client exposes
it. It summarizes bindings, liveness, and latest event summaries without
inlining transcripts, traces, artifacts, or raw provider payloads.

## 6. Inspect output deliberately

Use transcript for visible output:

```json
{
  "name": "agentswarm.transcript",
  "arguments": {
    "target": "docs-operator",
    "limit": 20
  }
}
```

Use trace when the worker is idle with no visible answer or appears
reasoning-only:

```json
{
  "name": "agentswarm.trace",
  "arguments": {
    "target": "docs-operator",
    "includeReasoning": true,
    "limit": 20
  }
}
```

Use artifact replay after completion:

```json
{
  "name": "agentswarm.artifacts",
  "arguments": {
    "target": "docs-operator"
  }
}
```

For a role batch, prefer `agentswarm.batchArtifacts` when available. The default
view redacts raw/provider payload envelopes.

## 7. Record the dogfood result

Before calling a swarm drill complete, record:

- aliases used
- harness and model bindings
- delegate handles
- wait result for each alias
- transcript or trace evidence for blank outputs
- recovery steps for stale, busy, or missing workers
- whether artifact replay worked without raw payload expansion

This record belongs in release evidence or a release checklist, not in generated
local `.agentswarm/` state.
