---
title: Troubleshooting
draft: false
---

Use this guide when AgentSwarm starts but the operator loop does not behave as
expected. Prefer diagnosis before retrying; repeated retries can create stale
sessions or duplicate prompts.

## MCP server does not start

Check the configured command:

```bash
agentswarm mcp serve --help
```

If the client reports `unrecognized subcommand 'serve'`, it is running an old
binary. Reinstall or fix `PATH`, then restart the MCP client so it starts a new
server process.

If newly added tools are missing from `tools/list`, restart the MCP client. MCP
tool schemas are loaded from the running server process; rebuilding the binary
does not update an already-running MCP server.

## `agentswarm mcp serve` starts then exits with bind failures

Symptom:

```text
listen error:
```

Interpretation:

- The binary started, loaded config, and attempted a network bind.
- A low-level transport error is being surfaced from libp2p listener startup.
- Address validation and parse errors may be hidden when the listener reason string is
  empty.

Recovery:

1. Re-run with direct node startup and capture the full diagnostic:

   ```bash
   RUST_BACKTRACE=1 agentswarm run --smoke --config agent.toml
   ```

2. Confirm config has at least one valid listen address:

   ```toml
   [network]
   listen_addrs = ["/ip4/127.0.0.1/tcp/0"]
   ```

3. Ensure the address parse is valid for your platform:

   - Use `"/ip4/127.0.0.1/tcp/0"` for loopback smoke/development.
   - Use `"/ip4/0.0.0.0/tcp/0"` for host-wide listen scenarios.
   - Avoid malformed multiaddrs (`""`, missing protocol, or unsupported schemes).

4. Check for environment-level bind blockers:

   - The process has no permission restrictions for network bind.
   - There is no stale process holding the requested port if you use a fixed port.
   - macOS firewall or container networking policies are not blocking local binds.

5. If the listener still fails, run the command with explicit config path and
   collect the exact printed `listen error` reason.

## `agentswarm.list` is empty

Interpretation:

- No registry aliases were found in the configured state directory.
- Legacy harness state may not have been migrated yet.
- The MCP server can still be healthy while the registry is empty.

Recovery:

```bash
agentswarm agent migrate --state-dir .agentswarm
```

Then call `agentswarm.list` again.

## `agentswarm run --check` rejects configured tools

Symptom:

```text
unsupported configured tools for `agentswarm run`
```

Interpretation:

- `agent.toml` advertises tools such as shell, file-read, or HTTP tools.
- Node-mode tool execution is not wired yet.
- AgentSwarm fails closed instead of silently advertising tools it cannot use.

Recovery:

- Remove the configured tools from `agent.toml` for node-readiness checks.
- Use MCP/harness tools explicitly for local operator workflows.
- Do not call this cross-node ready until tool execution is wired or unsupported
  tool config is intentionally rejected by the release scope.

## `agentswarm run --check` reports publication but peers cannot discover it

Interpretation:

- `publication.shapeReady = true` means AgentSwarm knows the DID document key,
  AgentCard key, and agent-card gossip topic for local publication.
- It does not prove that a remote peer retrieved the DHT records or received the
  GossipSub envelope.

Recovery:

- Verify `network.enable_dht = true` when DHT publication is required.
- Verify bootstrap peers or mDNS are configured for the discovery environment.
- Treat remote lookup/delegation as the next-quarter P2P gate until the
  two-node smoke proves DID/AgentCard retrieval and remote task semantics.

## `agentswarm run --smoke` fails to open `data/tasks.db`

Interpretation:

- The smoke path opens the same persistent task store as normal node startup.
- A failure here means the configured task DB path is not usable by the current
  process.

Recovery:

- Confirm the parent directory is writable.
- Prefer a relative path under the config directory for local development:

  ```toml
  [storage]
  db_path = "data/tasks.db"
  ```

- If the smoke reports `storage.taskDbConfigured = false`, the node is running
  with in-memory task state and will not persist tasks across restarts.

## `agentswarm run --smoke` reports unauthenticated ingress allowed

Interpretation:

- `[auth] require_ucan = false` is configured.
- The smoke intentionally reports `auth.unauthenticatedRequestAllowed = true`.

Recovery:

- Remove the local/dev bypass before release unless the release notes explicitly
  document why fail-open ingress is acceptable for that environment.

## `agentswarm run --smoke --two-node` rejects the config

Symptom:

```text
requires `network.enable_dht = true`
```

or:

```text
requires `network.allow_private_addrs = true`
```

Interpretation:

- The two-node smoke uses a loopback verifier peer.
- DHT lookup must be enabled.
- Loopback/private listen addresses must be accepted for local peer discovery.

Recovery:

```toml
[network]
listen_addrs = ["/ip4/127.0.0.1/tcp/0"]
enable_mdns = false
enable_dht = true
allow_private_addrs = true
```

Then rerun:

```bash
agentswarm run --smoke --two-node --config agent.toml
```

If `discovery.connected = true` but DHT records are missing, inspect bootstrap,
Identify, and private-address filtering before treating the peer as unreachable.
If `remoteRpc.wrongScopeRejected = false`, the UCAN capability check is too
permissive and the release gate should fail. If `authorizedTask.getTaskSucceeded
= false`, inspect `authorizedTask.sendErrorCode`, `authorizedTask.getErrorCode`,
and the publisher task store before retrying. If
`remoteStreaming.incrementalEventsSupported = false`, inspect the publisher task
event sink, the task GossipSub topic in `remoteStreaming.eventsTopic`, peer
subscription health, and whether `remoteStreaming.statusEventStates` contains
`["working", "completed"]` for the streaming task. If
`failureSemantics.expiredUcanRejected = false`, token expiration is not being
enforced at remote ingress. If `failureSemantics.missingTaskRejected = false`,
the remote task store is not returning the expected task-missing JSON-RPC error.
If `failureSemantics.cancelReadOnlyUcanRejected = false`, mutating task methods
are not correctly requiring `a2a/invoke`. If
`failureSemantics.cancelCompletedTaskRejected = false`, terminal task state
transitions are too permissive. The expected codes are
`failureSemantics.expiredUcanErrorCode = -32006`,
`failureSemantics.missingTaskErrorCode = -32001`,
`failureSemantics.cancelReadOnlyUcanErrorCode = -32006`, and
`failureSemantics.cancelCompletedTaskErrorCode = -32002`. If
`restartPersistence.getTaskAfterRestartSucceeded = false`, confirm
`storage.db_path` is configured, writable, and points at the same file before and
after restart.

## Inbound RPC returns `UCAN token required`

Interpretation:

- Node ingress is fail-closed by default.
- A2A JSON-RPC requests must include an `authorization` UCAN token with a
  matching resource/action capability.

Recovery:

- For real peer ingress, issue a UCAN for the requested task resource and retry.
- For local development only, set:

  ```toml
  [auth]
  require_ucan = false
  ```

- `agentswarm run --check` reports `auth.unauthenticatedIngress = true` when
  this bypass is active. Do not treat that as a release-safe ingress posture.

## `agents.list` is empty

`agents.list` is the Codex app-server legacy surface. Empty output usually means
Codex app-server state is missing or uninitialized, not that the unified MCP
server failed.

Recovery:

- Use `agentswarm.list` for the unified registry view.
- Initialize a socket-backed Codex app-server session before using Codex
  message-back.
- Inspect `error.data.category` on Codex MCP failures.

Known categories include `missing_codex_binary`, `missing_codex_state`,
`missing_codex_socket`, `non_resumable_codex_worker`, and `unsupported`.

## OpenCode delegate times out waiting for `opencode serve`

Symptom:

```text
timed out waiting for opencode serve at http://127.0.0.1:4096
```

Diagnosis:

```bash
opencode --version
curl -m 2 -fsS http://127.0.0.1:4096/global/health
```

If nothing is listening, start a durable endpoint:

```bash
nohup opencode serve --hostname 127.0.0.1 --port 4096 --print-logs \
  >/tmp/agentswarm-opencode-serve.log 2>&1 &
```

Then confirm health:

```bash
curl -m 2 -fsS http://127.0.0.1:4096/global/health
```

If the server starts and exits, inspect:

```bash
tail -100 /tmp/agentswarm-opencode-serve.log
```

Run MCP with `--opencode-server-logs` when diagnosing auto-start failures so
OpenCode stderr is not hidden behind a generic timeout.

## `bindingLiveness = stale`

Interpretation:

- The registry alias exists.
- The stored OpenCode session ID is not present on the reachable OpenCode
  endpoint.

Recovery:

- Reuse the alias with `agentswarm.delegate` to attach or recreate a binding.
- If the alias was a one-off task, unregister it intentionally.
- Do not edit `.agentswarm/opencode.json` by hand unless you are doing state
  forensics.

## Registry binding metadata looks inconsistent

Interpretation:

- The alias exists, but a runtime binding may carry stale `agentId` or
  `agentDid` metadata.
- This can happen after manual state edits or old harness-state migrations.

Recovery:

```bash
agentswarm agent repair runtime-implementer --dry-run
```

Dry-run repair reports proposed actions and does not mutate registry state.
If the alias has no repair actions, inspect harness liveness before retrying
work. Destructive repair requires future explicit flags; do not hand-edit the
sled store.

## Worker is busy with no visible answer

Wait calls are bounded and should be polled:

```json
{
  "name": "agentswarm.wait",
  "arguments": {
    "target": "harness-specialist",
    "timeoutSeconds": 30,
    "includeTranscript": true,
    "limit": 20
  }
}
```

If `timedOut = true` and the transcript says
`latestAssistantHasReasoningOnly = true`, the worker may still be thinking or
calling tools. Poll again or inspect trace with reasoning enabled:

```json
{
  "name": "agentswarm.trace",
  "arguments": {
    "target": "harness-specialist",
    "includeReasoning": true,
    "limit": 20
  }
}
```

Do not assume a reasoning-only worker is dead without checking trace or
liveness state.

## Codex worker needs more context while still running

Use `agentswarm.steer` when a Codex app-server turn should continue with added
guidance instead of being interrupted or replaced:

```json
{
  "name": "agentswarm.steer",
  "arguments": {
    "harness": "codex_app_server",
    "target": "codex-coder",
    "message": "Use the registry cursor and continue from the current turn.",
    "turnId": "turn_123"
  }
}
```

If `turnId` is omitted, AgentSwarm uses the registry cursor's stored last
Codex turn ID when one is available.

## Worker is idle with an empty assistant message

Symptoms:

- `agentswarm.wait` returns `completed = true`, `finalStatus = idle`.
- Transcript has the user message but no visible assistant text.
- Trace shows an assistant message with zero parts.

Interpretation:

- The harness accepted the prompt, but no usable visible output was produced.
- This can be provider/model behavior, an interrupted stream, or a harness
  adapter collection gap.

Recovery:

1. Inspect trace with reasoning enabled.
2. Check the provider model binding for the alias.
3. Retry only if the trace proves no response is still in progress.
4. Record the blank-output case in dogfood evidence.

## Worker needs to be stopped without a replacement prompt

Use `agentswarm.abort` for OpenCode-backed aliases when a worker is busy,
runaway, or no longer useful and you do not want to queue a new prompt. For
Codex app-server aliases, pass `harness: "codex_app_server"` plus `turnId`, or
rely on a stored last-turn cursor when one exists:

```json
{
  "name": "agentswarm.abort",
  "arguments": {
    "target": "harness-specialist"
  }
}
```

Codex app-server interrupt example:

```json
{
  "name": "agentswarm.abort",
  "arguments": {
    "harness": "codex_app_server",
    "target": "codex-coder",
    "turnId": "turn_123"
  }
}
```

After aborting, poll with `agentswarm.wait` and inspect `agentswarm.transcript`
or `agentswarm.trace`. If the session is stale or not found, create a fresh
binding and replacement prompt with `agentswarm.retry`:

```json
{
  "name": "agentswarm.retry",
  "arguments": {
    "target": "harness-specialist",
    "message": "Resume the previous task from the current repository state."
  }
}
```

## Raw payloads are needed for diagnosis

Default MCP responses redact raw/provider payloads. This is intentional.

Use `includeRaw` only for adapter debugging, and avoid pasting raw provider
payloads into release notes or long-lived docs.

## Artifact replay is empty

Check whether the adapter collection path wrote to the shared artifact store.
The default artifact log is `artifacts.jsonl` beside the configured event log.

Use explicit replay when diagnosing:

```json
{
  "name": "agentswarm.artifacts",
  "arguments": {
    "target": "docs-operator",
    "artifactLog": ".agentswarm/artifacts.jsonl"
  }
}
```

If the alias is not registered, artifact replay fails with a registration error
instead of silently returning an empty result.
