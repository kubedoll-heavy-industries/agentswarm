---
title: Q1 Release Evidence
draft: false
---

This page records the Q1 readiness evidence operators should cite alongside the
release checklist. It distinguishes local readiness from future cross-node
delegation work.

## Local gates

These gates passed against the current workspace and installed
`agentswarm` binary:

```bash
cargo test --workspace
cargo test -p agentswarm-runtime --test harness_conformance
cargo test -p agentswarm-runtime event_store_hydrates_bounded_index_from_existing_jsonl_log
cargo test -p agentswarm opencode
cargo test -p agentswarm codex_
cargo check -p agentswarm-runtime -p agentswarm
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p agentswarm-runtime -p agentswarm --all-targets -- -D warnings
cargo build -p agentswarm --release
```

The full workspace test run passed all non-ignored tests and doctests. Three
OpenCode runtime tests remained ignored because they require explicit loopback
listener binding.

## MCP report smoke

The installed binary served the release report through both CLI and MCP stdio:

```bash
agentswarm conformance --release
```

```bash
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"agentswarm.conformance","arguments":{"includeRelease":true}}}' | agentswarm mcp serve
```

The report listed five harnesses: fake, OpenCode, Codex app-server, Pi RPC, and
Claude SDK. OpenCode and Codex still mark live harness execution as `live_only`;
Pi and Claude SDK remain partial/local-adapter surfaces until their sidecars are
available.

The local MCP configs use a single AgentSwarm entrypoint:

- `.mcp.json` starts `command: "agentswarm"` with args `["mcp", "serve"]`.
- `.codex/config.toml` starts `[mcp_servers.agentswarm]` with
  `command = "agentswarm"` and `args = ["mcp", "serve"]`.
- No per-harness MCP blocks are required for Codex, OpenCode, or model-specific
  helpers; harness selection belongs inside the unified `agentswarm.*` tools.

## Runnable-node check

A temporary fresh config passed bounded node readiness:

```bash
tmpdir=$(mktemp -d)
agentswarm init smoke --dir "$tmpdir"
agentswarm run --check --config "$tmpdir/agent.toml"
```

Observed result:

- `ready: true`
- `mode: local_runnable_node_check`
- `scope.runnableNodeReady: true`
- `scope.crossNodeDelegation: false`
- key backend: file

This proves local config, DID identity, storage, and advertised listen address
loading. It does not claim remote task delegation.

## OpenCode live smoke

OpenCode was available at `/opt/homebrew/bin/opencode`. A no-model live smoke
passed against `opencode serve` version `1.15.5`:

```bash
opencode serve --hostname 127.0.0.1 --port 4496 --pure
agentswarm opencode --base-url http://127.0.0.1:4496 health
agentswarm opencode --base-url http://127.0.0.1:4496 start --state "$state" --workspace "$tmpdir" smoke-team
agentswarm opencode --base-url http://127.0.0.1:4496 spawn --state "$state" smoke-worker
agentswarm opencode --base-url http://127.0.0.1:4496 wait --state "$state" smoke-worker --timeout-ms 5000
agentswarm opencode --base-url http://127.0.0.1:4496 status --state "$state" smoke-worker
```

Observed result:

- health: `healthy: true`, `version: 1.15.5`
- root session created
- worker session created
- wait completed with `finalStatus: idle`, `timedOut: false`
- status returned `idle`

## Codex app-server live smoke

Codex was available at `/opt/homebrew/bin/codex`. A no-model app-server adapter
smoke passed:

```bash
agentswarm codex-app-server run smoke-team \
  --worker smoke-worker \
  --workspace-id "$tmpdir" \
  --wait-ms 0 \
  --event-log "$tmpdir/events.jsonl"
```

Observed result:

- Codex app-server CLI version: `0.132.0`
- team thread created
- worker thread created
- worker wait returned idle and `timed_out: false`
- no model turn was requested

During startup, Codex emitted unrelated MCP OAuth errors for GitHub Copilot and
Asana MCP transports. The app-server adapter smoke still completed
successfully.

## Docs build smoke

The Starlight documentation build passed under the pinned docs package manager
with dependency scripts disabled during install and pnpm supply-chain guardrails
kept enabled.

Dependency locking/install path:

```bash
pnpm install --lockfile-only --ignore-scripts \
  --config.minimum-release-age=10080 \
  --config.block-exotic-subdeps=true

pnpm install --frozen-lockfile --ignore-scripts \
  --config.minimum-release-age=10080 \
  --config.block-exotic-subdeps=true
```

Build path:

```bash
pnpm build \
  --config.minimum-release-age=10080 \
  --config.block-exotic-subdeps=true
```

Observed result:

- `astro@5.13.11` and `@astrojs/starlight@0.34.2` resolved under
  `pnpm@10.26.0`.
- The build emitted the docs routes for `agent-registry`, `key-storage`, `mcp`,
  `q1-release-evidence`, `quarter-roadmap`, `release-checklist`, `roadmap`,
  `supply-chain`, `usage`, `agent-operator-guide`, and the root overview.
- Pagefind indexed 11 docs pages.
- Starlight skipped sitemap generation because `site` is not configured yet.

Two build-shape corrections were required:

- `src/content.config.ts` explicitly configures Starlight's `docs` collection
  with `docsLoader()` and `docsSchema()`.
- Every published docs page marks `draft: false` explicitly so production route
  filtering cannot drop pages when schema defaults are not visible to the route
  predicate.

## Not covered

- Pi RPC live smoke was not run because `pi` was not present on `PATH`.
- Claude SDK live smoke was not run because the sidecar was not part of this
  workspace smoke.
- Socket and Aikido Safe Chain are not yet wired into CI. Use them as additional
  dependency-risk gates once project credentials and runner policy are in place.
- Cross-node task delegation remains out of scope for Q1 readiness.
