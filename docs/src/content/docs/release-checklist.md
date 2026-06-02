---
title: Release Checklist
draft: false
---

Use this checklist before publishing an AgentSwarm release or asking another
agent to assess release readiness.

## MCP config

- Use one MCP server entrypoint:

  ```bash
  agentswarm mcp serve
  ```

- Client config should point to `command: "agentswarm"` with args equivalent to
  `["mcp", "serve"]`.
- Do not create separate Codex/OpenCode MCP server blocks. Harness selection
  belongs inside `agentswarm.*` tools.
- Smoke the configured binary with:

  ```bash
  body='{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}'
  printf 'Content-Length: %s\r\n\r\n%s' "${#body}" "$body" | agentswarm mcp serve
  ```

- Confirm `tools/list` includes `agentswarm.list`, `agentswarm.delegate`,
  `agentswarm.wait`, `agentswarm.status`, `agentswarm.batchStatus`,
  `agentswarm.artifacts`, `agentswarm.batchArtifacts`, `agentswarm.events`,
  `agentswarm.abort`, `agentswarm.steer`, `agentswarm.retry`, and
  `agentswarm.conformance`.

## Local state

- Keep generated `.agentswarm/` runtime state out of commits.
- Verify `agentswarm.list` returns the expected persistent aliases and bindings.
- If stale aliases reappear after unregistering them, check for legacy harness
  state such as `.agentswarm/opencode.json`; unregister should now tombstone
  aliases so automatic migration cannot recreate them.
- Treat `codex.ready = false` as missing Codex app-server state, not MCP
  startup failure.
- For Codex app-server MCP failures, inspect `error.data.category` before
  retrying. Missing binary, missing state, missing socket, non-resumable worker,
  and unsupported-method errors are classified for agent recovery.
- Check `bindingLiveness` before messaging stale OpenCode sessions.
- Use `agentswarm.events` to confirm delegated work is replayable from
  `.agentswarm/events.jsonl`.

## Key backend

- Confirm new operator identities default to keychain-backed DID keys where the
  platform supports it.
- For file-backed keys, verify key paths are documented and local-only.
- For keychain-backed keys, verify `keychain_service` and `keychain_account`
  are documented.
- Verify `agentswarm init <name> --key-backend file` remains available for
  explicit portable/test setups.
- Do not commit generated DID key material.

## Smoke tests

Run focused gates before broad suites:

```bash
cargo test -p agentswarm-runtime --test harness_conformance
cargo test -p agentswarm-runtime capability_matrix
cargo test -p agentswarm mcp_request_handler_serves_unified_list_tool_without_stdio
cargo test -p agentswarm --test mcp_stdio_smoke
cargo check -p agentswarm-runtime -p agentswarm
cargo clippy -p agentswarm-runtime -p agentswarm --all-targets -- -D warnings
```

## Q4.1 release and registry hardening gate

Run this gate before calling Q4.1 complete:

```bash
agentswarm conformance --release
cargo test -p agentswarm-registry
cargo test -p agentswarm mcp_request_handler_serves_unified_list_tool_without_stdio
cargo test -p agentswarm --test mcp_stdio_smoke
cargo clippy -p agentswarm-registry -p agentswarm --all-targets -- -D warnings
(cd docs && pnpm run build:check)
bash .github/scripts/check-supply-chain-policy.sh
bash .github/scripts/check-rust-supply-chain-policy.sh
```

Q4.1 release notes must cite the conformance report directly. Registry work must
fail closed on alias/DID conflicts and keep repair workflows preview-only unless
future destructive flags are explicitly added.

For runnable-node config readiness, use the bounded check mode:

```bash
agentswarm run --check --config agent.toml
```

This validates local config, DID identity, storage settings, and advertised
listen addresses, reports adjacent registry visibility, and fails closed when
`agent.toml` contains configured tools that node mode cannot execute yet. It
also reports the DID document key, AgentCard key, and agent-card gossip topic
used by runtime publication. It does not claim cross-node task delegation.

Confirm the JSON includes:

- `registry.agentCount`
- `auth.ingressUcanRequired = true` unless the release deliberately documents
  an explicit local/dev bypass
- `publication.shapeReady = true`
- `publication.didDocumentKey`
- `publication.agentCardKey`
- `publication.gossipTopic`

Then run the bounded local startup smoke:

```bash
agentswarm run --smoke --config agent.toml
```

This starts one local node, opens the configured task store, publishes the local
DID/AgentCard metadata shape, exercises an inbound unauthenticated
`GetExtendedAgentCard` JSON-RPC request through the real executor, reports the
auth result, and shuts the swarm down. It still does not claim cross-node task
delegation. Cross-node delegation claims are in the Q4.2 gate below.

Confirm the JSON includes:

- `mode = "local_runnable_node_smoke"`
- `lifecycle.started = true`
- `lifecycle.stopped = true`
- `auth.unauthenticatedRequestRejected = true` unless an explicit local/dev
  bypass is configured
- `storage.taskDbConfigured`
- `scope.crossNodeDelegation = false`

## Q4.2 remote delegation MVP gate

Run this gate before declaring remote delegation release-ready:

```bash
agentswarm conformance --release
agentswarm run --smoke --two-node --config agent.toml
```

The release command must include these `runnerEvidence` IDs:

- `node.two_node_discovery`
- `node.two_node_task_lifecycle`
- `node.two_node_streaming_events`
- `node.two_node_failure_semantics`
- `node.two_node_restart_persistence`
- `node.two_node_smoke`

This section runs the bounded two-node smoke:

```bash
agentswarm run --smoke --two-node --config agent.toml
```

This starts a publisher node plus an in-process verifier peer, dials the
publisher over loopback, retrieves the DID document and AgentCard records through
DHT lookup, sends unauthenticated and wrong-scope remote requests to prove
fail-closed behavior, then uses a scoped UCAN for one remote `SendMessage` and
`GetTask` lifecycle, exercises `SendStreamingMessage`, receives incremental
task status events over the task GossipSub topic, confirms expired-token and
missing-task failure codes, restarts the publisher from the same key/task DB,
and reads the task back after restart. It requires local loopback DHT settings:

```toml
[network]
enable_dht = true
allow_private_addrs = true
```

Confirm the JSON includes:

- `mode = "two_node_discovery_auth_smoke"`
- `discovery.connected = true`
- `discovery.didDocumentRetrieved = true`
- `discovery.agentCardRetrieved = true`
- `remoteRpc.unauthenticatedRequestRejected = true`
- `remoteRpc.wrongScopeRejected = true`
- `authorizedTask.sendMessageSucceeded = true`
- `authorizedTask.getTaskSucceeded = true`
- `authorizedTask.taskState = "completed"`
- `remoteStreaming.sendStreamingSucceeded = true`
- `remoteStreaming.incrementalEventsSupported = true`
- `remoteStreaming.statusEventCount = 2`
- `remoteStreaming.statusEventStates = ["working", "completed"]`
- `failureSemantics.expiredUcanRejected = true`
- `failureSemantics.expiredUcanErrorCode = -32006`
- `failureSemantics.missingTaskRejected = true`
- `failureSemantics.missingTaskErrorCode = -32001`
- `failureSemantics.cancelReadOnlyUcanRejected = true`
- `failureSemantics.cancelReadOnlyUcanErrorCode = -32006`
- `failureSemantics.cancelCompletedTaskRejected = true`
- `failureSemantics.cancelCompletedTaskErrorCode = -32002`
- `restartPersistence.publisherRestarted = true`
- `restartPersistence.getTaskAfterRestartSucceeded = true`
- `restartPersistence.taskStateAfterRestart = "completed"`
- `scope.crossNodeStreamingCompatibility = true`
- `scope.crossNodeIncrementalStreamingEvents = true`
- `scope.crossNodeRestartPersistence = true`
- `scope.crossNodeFailureSemantics = true`
- `scope.crossNodeTaskLifecycle = true`
- `scope.crossNodeDiscovery = true`
- `scope.crossNodeDelegation = true`

## Q4.3 harness parity and artifact stability gate

Run this before calling out adapter parity claims in Q4 release notes:

```bash
cargo test -p agentswarm-runtime --test harness_conformance
agentswarm conformance --release
```

The `runnerEvidence` entries expected for parity status in `agentswarm conformance`
are:

- OpenCode: `opencode.lifecycle`, `opencode.wait`, `opencode.events`,
  `opencode.artifacts`, `opencode.interrupt`
- Codex app-server: `codex_app_server.lifecycle`, `codex_app_server.wait`,
  `codex_app_server.events`, `codex_app_server.artifacts`,
  `codex_app_server.interrupt`
- Pi RPC: `pi.lifecycle`, `pi.wait`, `pi.events`, `pi.artifacts`,
  `pi.interrupt`
- Claude SDK: `claude_sdk.lifecycle`, `claude_sdk.wait`, `claude_sdk.events`,
  `claude_sdk.artifacts`, `claude_sdk.interrupt`
- MCP baseline: `mcp.stdio`, `mcp.restart_resume`

OpenCode/Codex/Pi/Claude SDK live smoke commands remain release-not-required,
but should still be documented in operator environments when their runtimes are
installed:

- `agentswarm opencode run smoke-team --worker smoke-worker ...` (`OPENCODE` live
  smoke)
- `agentswarm codex-app-server run smoke-team --worker smoke-worker ...`
- `agentswarm pi run smoke-team --worker smoke-worker ...`
- `agentswarm claude-sdk run smoke-team --worker smoke-worker ...`

For each partial harness claim (`Codex`, `Pi`, `Claude SDK`, and Codex
artifacts), verify `agentswarm conformance --release` keeps the capability support
at `partial` and does not promote those claims to `stable` until evidence is
explicitly expanded in this section.

## Q4.4 operator and agent UX gate

Run this before marking Q4 operator UX readiness:

```bash
agentswarm conformance --release
(cd docs && pnpm run build:check)
```

Required operator docs and runbooks should be complete and internally consistent:

- [Agent operator guide](../agent-operator-guide/)
- [Troubleshooting](../troubleshooting/)
- [First swarm runbook](../first-swarm/)
- [Key storage](../key-storage/)
- [Role profiles](../role-profiles/)
- [Cloudflare deployment](../cloudflare-deploy/)

Required behavior checks:

- Repeatedly use `agentswarm.list`, `agentswarm.delegate`, `agentswarm.wait`,
  `agentswarm.batchStatus`, `agentswarm.status`, `agentswarm.trace`,
  `agentswarm.artifacts`, and `agentswarm.events` with at least one persistent
  role from the template set.
- Confirm blank-visible outputs still route through `agentswarm.trace`/`transcript`
  and retry only after reading reasoning or transcript evidence.
- Confirm `includeRaw` changes output shape but is not required for primary
  dogfood execution.
- Record recovery decisions for stale, busy, timeout, and not-found states.

Docs are pnpm-only during incubation:

- Keep `docs/package.json` pinned with `packageManager`.
- Keep docs install/build commands under `docs/`.
- Generate or refresh the lockfile with `--lockfile-only --ignore-scripts`.
- Use pnpm with frozen lockfile discipline for installs.
- Keep lifecycle scripts disabled unless a specific dependency build has been
  reviewed and explicitly allowed.
- Keep `docs/.npmrc` supply-chain guardrails enabled before installing:
  `engine-strict`, `package-manager-strict`, `minimumReleaseAge`, and
  `blockExoticSubdeps`.
- Do not use npm or ad-hoc `npx` for docs dependencies.
- Build with `pnpm --config.minimum-release-age=10080
  --config.block-exotic-subdeps=true run build:check` so Starlight route
  generation is verified.
- Keep `src/content.config.ts` present so Starlight loads the `docs` collection
  through `docsLoader()` and `docsSchema()`.
- Treat a Starlight build that emits only `/index.html` as a failed docs build,
  even if the process exits `0`.
- Verify the build output lists each expected docs route, not only a successful
  exit code.
- Run the repository supply-chain policy check before release:

  ```bash
  bash .github/scripts/check-supply-chain-policy.sh
  bash .github/scripts/check-rust-supply-chain-policy.sh
  ```

Optional external package-risk gates:

- If Aikido Safe Chain is installed in a trusted runner image and approved for
  the project, verify the wrapper before dependency work:

  ```bash
  pnpm safe-chain-verify
  ```

- If Socket is configured for the repository or preinstalled in a trusted runner
  image, scan the docs manifest and lockfile:

  ```bash
  socket scan create --repo=agentswarm --branch=<branch> docs/package.json docs/pnpm-lock.yaml
  ```

- Do not introduce `npx socket`, `pnpm dlx socket`, or unconditional
  curl-to-installer scanner bootstraps in pull-request CI.

For live harnesses, mark results explicitly:

- OpenCode smoke requires `opencode serve`.
- Codex app-server smoke requires a socket-backed `codex app-server`.
- Pi RPC smoke requires `pi --mode rpc`.
- Claude SDK smoke requires the Claude SDK sidecar.
- `agentswarm conformance --release` lists these as non-release-required
  `runnerEvidence` gates and includes the exact runnable command in
  `smokeCommands`.

## Dogfood drill

Before calling a quarter complete, run one compact role-based drill through
persistent aliases. Record the aliases, harness bindings, delegate handles,
wait outcomes, and recovery steps.

Suggested role set:

- `runtime-implementer`
- `harness-specialist`
- `conformance-reviewer`
- `docs-operator`
- `security-reviewer`
- `release-manager`

Required observations:

- `agentswarm.list` shows stable role aliases, not model-vendor aliases.
- Handle-first delegation returns `runtimeHandle` without requiring inline
  transcript expansion.
- `agentswarm.wait` or harness-specific wait calls distinguish completed,
  busy, timed-out, stale, and not-found workers.
- Blank `idle` replies are inspected with trace/reasoning before retry.
- Reasoning-only busy workers are recorded as active, not dead.
- Artifact replay works through `agentswarm.artifacts` or
  `agentswarm.batchArtifacts` without raw/provider payload expansion by
  default.
- If `opencode serve` is not durable, record the recovery command and logs.

Known recovery command for a local OpenCode endpoint:

```bash
nohup opencode serve --hostname 127.0.0.1 --port 4096 --print-logs \
  >/tmp/agentswarm-opencode-serve.log 2>&1 &
curl -m 2 -fsS http://127.0.0.1:4096/global/health
```

Codex message-back smoke:

```bash
agentswarm codex-app-server run smoke-team \
  --worker smoke-worker \
  --prompt "Reply with ok" \
  --wait-ms 300000 \
  --artifacts \
  --event-log .agentswarm/codex-smoke-events.jsonl
```

Capture the JSON result and confirm it includes a worker, `messageId`,
`wait.timedOut = false`, and artifact/event evidence when the installed Codex
CLI has a usable model configuration. If the model cannot answer in the current
environment, record the classified error and do not treat it as a release pass.

## Conformance report

- Print the machine-readable report:

  ```bash
  agentswarm conformance --release
  ```

- Or query the same report through MCP:

  ```json
  {
    "name": "agentswarm.conformance",
    "arguments": {
      "includeRelease": true
    }
  }
  ```

- Run the binary-level MCP stdio smoke before cutting release artifacts:

  ```bash
  cargo test -p agentswarm --test mcp_stdio_smoke
  ```

- Release notes must distinguish `stable`, `partial`, `live_only`, and
  `unsupported`.
- Do not call a harness fully supported when the report says `partial` or
  `live_only`.
- Confirm `runnerEvidence` includes required current-release entries for
  `mcp.stdio`, `mcp.restart_resume`, `node.check`, `node.local_smoke`,
  `node.two_node_discovery`, `node.two_node_task_lifecycle`,
  `node.two_node_streaming_events`, `node.two_node_failure_semantics`,
  `node.two_node_restart_persistence`, `node.two_node_smoke`,
  `docs.build_check`, `supply_chain.policy`, and `binary.release_build`.
- Treat `agentswarm conformance --release` as the aggregation surface for
  release evidence; attach command output instead of manually reconstructing
  node, docs, supply-chain, and binary build gates from separate notes.

## Known limitations

- MCP discovery is local persisted state, not network peer discovery.
- Message-back is polling-based today.
- Raw payloads require explicit `includeRaw`.
- Redacted RawFallback entries keep only a bounded shape summary.
- Transcript and trace tools include `artifactEnvelope` metadata. Event and
  artifact stores now have shared trait boundaries with JSONL-backed default
  implementations, but the full registry/redb/DHT migration is still
  in-progress.
- Runnable-node readiness and single-node `agentswarm run --smoke` are not
  cross-node task delegation. `agentswarm run --smoke --two-node` is the bounded
  local proof of one authorized remote `SendMessage`/`GetTask` lifecycle plus
  restart persistence and incremental task-status eventing, not production
  multi-hop scheduling or broad artifact-stream fanout.
- UCAN enforcement is wired for inbound A2A JSON-RPC by default. Remote
  delegation now covers representative auth, token, missing-resource, and
  invalid-state failures via two-node smoke evidence; production breadth still
  needs observability proven across peers.

## Release notes

Attach or cite:

- conformance report
- `runnerEvidence` plus smoke commands and results
- Q3 release evidence page
- Q2 release evidence page, when carrying forward Q2 node/P2P claims
- MCP config entrypoint
- key backend mode
- known limitations
- next-quarter P2P gates
- [Q4 release evidence](../q4-release-evidence/)

For earlier readiness snapshots, cite
[Q1 release evidence](../q1-release-evidence/) and
[Q2 release evidence](../q2-release-evidence/).
