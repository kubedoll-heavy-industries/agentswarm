# Harness Swarm Research

Date: 2026-04-25

## Thesis

The immature part of the ecosystem is not "agents coordinating with agents" in general. The immature part is the public protocol layer. The useful work is happening inside coding harnesses: Claude Code, OpenCode, Codex, Gemini CLI, Cursor, Kiro, Augment, Amp, and related tools are all converging on subagents, isolated contexts, parallel work, permission scoping, and progress aggregation.

For AgentSwarm, this means MCP is not enough. MCP is a tool protocol. We need a harness control plane that presents every supported runtime as if it were a native Claude-style subagent swarm:

- spawn an agent
- address it by stable identity
- send it work
- interrupt or resume it
- inspect status and progress
- collect diffs, logs, reports, and artifacts
- enforce file ownership and permissions
- preserve durable team/task/message state

A2A should be an interop edge, not the internal source of truth. The internal truth should be a runtime control API plus durable coordination state. A2A can be projected from that once the local semantics work.

## Reference Semantics: Claude Code

Claude Code's hidden swarm/team implementation is the best behavioral reference found so far.

Important implementation traits from `codeaashu/claude-code/src/utils/swarm` and adjacent tools:

- Team state lives under `~/.claude/teams/{team}/config.json`.
- Team config records lead, members, session IDs, backend, cwd, worktree path, permission mode, hidden panes, and shared path permissions.
- Task state is coupled to team state: Team = TaskList under `~/.claude/tasks/{team}/`.
- Spawning is integrated through the normal Agent/Task tool using `team_name`, `name`, and `mode`.
- Backends include `in-process`, `tmux`, and `iTerm2`.
- In-process workers use isolated context via AsyncLocalStorage and leader UI permission bridging.
- Pane/process workers use terminal panes and inherited CLI/environment settings.
- Messaging is file-backed mailbox JSON with locks: `~/.claude/teams/{team}/inboxes/{agent}.json`.
- Plain assistant text is not visible to teammates; workers must use `SendMessage`.
- Permission requests can route to the leader UI or fall back through mailbox messages.
- Shutdown is cooperative first, force-kill second.

This is not A2A. It has no AgentCard discovery, no JSON-RPC A2A endpoint, no HTTP/TLS auth model, no DID identity, and no portable task/message/artifact schema. But it is a serious local control plane.

## Claude Agent SDK

The public SDK is now called the Claude Agent SDK. It is much more relevant than a basic headless wrapper because it exposes the same Claude Code agent loop, tools, context management, permissions, hooks, sessions, subagents, checkpointing, and telemetry to Python and TypeScript applications.

Key facts:

- TypeScript package: `@anthropic-ai/claude-agent-sdk`; Python package: `claude-agent-sdk`.
- The TypeScript SDK bundles a native Claude Code binary as an optional dependency.
- SDK apps use API-key/provider authentication, not claude.ai login/rate-limit resale.
- Subagents are configured programmatically through the `agents` option, through `.claude/agents/` files, or by using the built-in `general-purpose` subagent.
- Claude invokes subagents through the `Agent` tool, so `Agent` must be in the parent `allowedTools`.
- `AgentDefinition` supports description, prompt, tool allow/deny restrictions, model, skills, memory source, MCP servers, max turns, background execution, effort, and permission mode.
- Subagents run in fresh contexts. They receive their own prompt and the `Agent` tool prompt, not the parent transcript or prior tool results. The parent receives only the final subagent message as the tool result unless streaming/hooks are used for deeper observability.
- Subagents cannot spawn subagents; do not include `Agent` in a subagent tool list.
- Subagent invocation is visible as `Agent`/legacy `Task` tool use, and messages from inside a subagent include a parent tool-use relationship.
- Subagents can be resumed by capturing the parent session ID plus the returned `agentId`, then resuming the same session and asking Claude to resume that agent.
- Subagent transcripts persist separately from the parent conversation and survive parent compaction.
- TypeScript V1 `query()` returns a `Query` object with `interrupt()`, `rewindFiles()`, `setPermissionMode()`, `setModel()`, `streamInput()`, `stopTask()`, and `close()`.
- TypeScript V2 preview has a cleaner session object with `send()`, `stream()`, `close()`, create/resume session calls, but it is explicitly unstable and lacks some V1 features such as session forking.
- Python exposes `ClaudeSDKClient` for continuous conversations with `query()`, `receive_messages()`, `receive_response()`, `interrupt()`, `set_permission_mode()`, `set_model()`, `rewind_files()`, MCP status/control, `stop_task()`, and disconnect.
- Permissions are programmable through modes, allow/deny rules, `canUseTool`, and hooks. Permission evaluation runs hooks first, then deny rules, permission mode, allow rules, then `canUseTool`; `dontAsk` denies unresolved requests instead of prompting.
- User approvals and `AskUserQuestion` pause execution through `canUseTool`. TypeScript can defer some hook decisions for later resume; Python cannot.
- Hooks cover `SubagentStart` and `SubagentStop`, making the SDK useful for observing subagent lifecycles and transcript paths. TypeScript has additional session/team/task/worktree hooks that Python lacks.
- File checkpointing can rewind changes made through built-in `Write`, `Edit`, and `NotebookEdit` tools, but not shell-created changes.
- OpenTelemetry export comes from the child Claude Code CLI process; SDK options/env pass configuration through.

Adapter implication:

The SDK is the right public Claude adapter target, but it has two distinct modes:

- Native-subagent mode: run one SDK parent session per AgentSwarm team, define AgentSwarm workers as Claude SDK `agents`, and let Claude invoke them through the `Agent` tool. Use hooks, partial messages, `parent_tool_use_id`, `SubagentStart`, and `SubagentStop` to map native subagent activity back into AgentSwarm events. This preserves Claude's native context isolation, tool restrictions, permission behavior, checkpointing, and transcript model, but AgentSwarm does not directly own child scheduling unless it prompts the parent or injects Agent tool work through the session.
- Direct-session mode: run one SDK client/session per AgentSwarm worker and treat Claude sessions like external worker processes. This gives AgentSwarm deterministic `spawn/send/wait/interrupt/artifacts` semantics, but it gives up Claude's parent-mediated subagent orchestration unless AgentSwarm recreates it itself.

Best first implementation: build a direct-session `ClaudeSdkAdapter` first because it maps cleanly to `HarnessAdapter`, then add native-subagent mode as an optimization for workflows where preserving Claude's own subagent behavior matters. The SDK's hooks and transcript paths are the bridge that the hidden harness source lacked publicly.

## Harness Matrix

| Harness | Native subagents | Programmatic control | Adapter posture |
|---|---:|---:|---|
| Claude Code | Strong | Strong via Agent SDK/headless, but native teams are internal | Behavioral reference; SDK/headless adapter first, deeper team integration later |
| OpenCode | Strong | Very strong HTTP server and TS SDK | Best first adapter |
| Codex | Strong but moving | Medium to strong; internal multi-agent tool surface exists | Mirror internal control semantics when exposed; CLI/app-server fallback |
| Gemini CLI | Strong | Medium; CLI/headless plus local and remote subagents | Best A2A bridge candidate |
| Cursor CLI | Medium/strong | Medium; CLI/headless/resume, less public child-session control | Process/session adapter |
| Kiro CLI | Strong | Unknown | Watch and maybe process adapter |
| Augment CLI | Medium/strong | Unknown | Process adapter unless API emerges |
| Amp | Medium | unclear | Process adapter |
| Aider | Weak | CLI only | Single-worker runtime |

## OpenCode

OpenCode currently looks like the most practical first-class adapter target.

Key facts:

- `opencode serve` exposes a local HTTP server with OpenAPI.
- The TUI itself is a client of that server, so the API is not a bolt-on; it is the product architecture.
- Server APIs include session create/list/status, child sessions, messages, async prompts, abort, diff, permissions, commands, shell, file status, tools, agents, TUI actions, and events.
- `POST /session/:id/prompt_async` gives the exact "send work and keep going" primitive needed for swarm orchestration.
- `GET /session/:id/children` maps cleanly to subagent relationship tracking.
- `GET /session/:id/diff` maps to artifacts.
- `POST /session/:id/abort` maps to interrupt/terminate.
- `GET /event` provides workspace-scoped SSE events; `GET /global/event` provides a global wrapper stream for monitoring.
- Agents are configurable as primary or subagent. Built-ins include `general` and `explore`; `general` is explicitly for complex multi-step work and parallel units, while `explore` is read-only.
- OpenCode supports subagent invocation through task permissions, hidden subagents, markdown agent files, JSON config, model overrides, and permission scoping.
- OpenCode supports ACP (`opencode acp`) over JSON-RPC stdio for editor integration, but the HTTP server is the better control-plane surface for AgentSwarm.

Adapter implication:

OpenCode can probably implement a high-fidelity `HarnessAdapter` without PTY scraping. AgentSwarm can own team/task/mailbox semantics and use OpenCode sessions as worker execution contexts.

### OpenCode Code-Level Findings

The implementation confirms that OpenCode already has the primitives we need for a serious adapter:

- `GET /session` lists sessions and supports a `roots` filter for root-only sessions.
- `GET /session/status` returns active/idle/completed session status.
- `POST /session` creates a session and accepts `parentID`, `title`, `permission`, and `workspaceID`.
- `GET /session/:sessionID/children` returns sessions whose `parentID` is the target session.
- `POST /session/:sessionID/fork` clones message history into a new session up to an optional message boundary, but it does not set the new session's `parentID`.
- `POST /session/:sessionID/abort` cancels the session prompt runner.
- `GET /session/:sessionID/diff` returns `Snapshot.FileDiff[]` for a whole session or a specific message.
- `POST /session/:sessionID/prompt_async` queues work and returns immediately with `204`.
- `GET /event` is the useful workspace SSE stream for session orchestration. `message.part.delta` carries `sessionID`, `messageID`, `partID`, `field`, and `delta`; `message.part.updated` carries the full part; `session.status` and `session.idle` provide completion signals. `GET /global/event` wraps global monitoring/sync events.
- Session status is intentionally small: `idle`, `busy`, or `retry` with attempt/message/next.

The native `task` tool is the real subagent implementation:

- `task` parameters are `description`, `prompt`, `subagent_type`, optional `task_id`, and optional `command`.
- If `task_id` is provided, OpenCode resumes that prior child session.
- If `task_id` is absent, OpenCode creates a new session with `parentID: ctx.sessionID` and title `"{description} (@{agent} subagent)"`.
- The parent tool part stores metadata including the child `sessionId` and model.
- The task output includes `task_id: {nextSession.id}` so the parent can resume that same subagent later.
- Child permissions are narrowed automatically: if the child agent lacks `task`, recursive task use is denied; if it lacks `todowrite`, todo writes are denied.
- Parent abort propagates to the child session through the task tool's abort listener.
- The LLM request includes `parentSessionID: session.parentID`, so provider-side metadata can preserve parent/child lineage.

This gives us two possible adapter modes:

- Native-child mode: create one root OpenCode session per AgentSwarm team and use OpenCode's `task` tool semantics for child workers where possible.
- External-control mode: create one OpenCode session per AgentSwarm worker and set `parentID` directly through the session creation API, with AgentSwarm owning task IDs, mailboxes, and hierarchy.

External-control mode is probably the better first adapter because it gives AgentSwarm deterministic addressing, cross-harness hierarchy, and consistent artifact collection. Native-child mode is useful for compatibility with workflows already inside OpenCode.

## Codex

Codex has a very relevant internal control shape. Current source has handlers for:

- `spawn_agent`
- `send_input`
- `wait_agent`
- `resume_agent`
- `close_agent`

The internal spawn path accepts role/model/reasoning overrides and can fork context. `send_input` can interrupt before sending. `wait_agent` subscribes to status and waits for final state. `resume_agent` can recover a closed thread from rollout history. `close_agent` releases tracked agent state.

This is almost the exact internal API AgentSwarm wants.

### Codex Code-Level Findings

Codex's current source has two related collaboration surfaces.

The current tool surface is ID-oriented:

- `spawn_agent` accepts `message` or structured `items`, optional `agent_type`, optional `model`, optional `reasoning_effort`, and `fork_context`.
- Spawn builds the child config from the live turn, applies runtime overrides for provider, approval policy, sandbox, cwd, and environments, then calls `agent_control.spawn_agent_with_metadata`.
- Spawn returns `{ agent_id, nickname }`, where `agent_id` is a Codex thread id.
- `send_input` accepts `target`, `message` or `items`, and `interrupt`; if requested, it interrupts the child before queueing input.
- `wait_agent` subscribes to each target's status and returns after the first final status or timeout.
- `resume_agent` can resume a missing/closed thread from rollout history using `resume_agent_from_rollout`.
- `close_agent` returns the previous status, then closes the child through `agent_control.close_agent`.

The newer `multi_agents_v2` surface is path/mailbox-oriented:

- `spawn_agent` requires `task_name` and `message`, returns `task_name`, and can hide nickname metadata.
- `fork_turns` replaces `fork_context`; accepted values are `none`, `all`, or a positive integer string for last-N-turn forks.
- Initial text-only work can be converted into `InterAgentCommunication` from the sender path to the recipient path.
- `list_agents` returns known agents under an optional `path_prefix`.
- `send_message` queues a message without waking the target.
- `followup_task` queues a message and triggers a turn; it can also interrupt first.
- `wait_agent` waits on mailbox sequence changes, not a specific target list.

This is important for AgentSwarm because `multi_agents_v2` is converging toward the same shape as Claude's hidden swarm: stable task names, mailbox messages, and parent/child agent paths instead of only raw thread IDs. If we build a Codex adapter, we should prefer path/task-name addressing where available and map raw thread IDs as implementation details.

Risks:

- Public/docs/product surfaces lag or differ from the source.
- Recent issue reports indicate rough edges around custom subagent role resolution, sandbox inheritance, hook metadata, leaked spawn slots, and long-running child status.
- The tool-backed Codex session surface may not expose the same custom-agent loading behavior as CLI/TUI.

Adapter implication:

Codex should be treated as a high-value but version-sensitive adapter. Prefer using exposed native multi-agent control if available. Fall back to spawning independent `codex exec` or app-server sessions with AgentSwarm-owned mailbox/task state.

## Gemini CLI

Gemini CLI is the biggest protocol surprise.

Key facts:

- Gemini CLI has local subagents with isolated context loops, dedicated prompts, restricted tools, model overrides, max turns, and timeout controls.
- Subagents are exposed to the main agent as tools of the same name.
- Built-ins include `codebase_investigator`, `cli_help`, `generalist`, and an experimental browser agent.
- Custom local agents live in `.gemini/agents/*.md` or `~/.gemini/agents/*.md` with YAML frontmatter.
- Subagents cannot recursively call other subagents, even with wildcard tools.
- Gemini CLI also documents remote subagents over A2A.
- Remote subagents can be configured with `kind: remote`, `agent_card_url` or inline `agent_card_json`, and auth.
- Supported remote auth includes API key, HTTP auth, Google ADC, and OAuth 2.0 authorization code with PKCE.

Adapter implication:

Gemini is probably not the easiest local worker to control, but it is the best current candidate for validating AgentSwarm's A2A facade. If AgentSwarm exposes an A2A AgentCard and task endpoint, Gemini can call it as a remote subagent.

### Gemini Remote-A2A Findings

Gemini's remote subagent support is currently the clearest public example of a mainstream coding harness consuming A2A:

- Remote agents are configured in `.gemini/agents/*.md` or `~/.gemini/agents/*.md`.
- YAML frontmatter uses `kind: remote`, `name`, and either `agent_card_url` or `agent_card_json`.
- A single markdown file can define multiple remote agents, but that list format is remote-only.
- Gemini fetches the Agent Card first without auth, then retries with auth on `401` or `403`.
- Auth config is validated against the Agent Card's `securitySchemes`.
- Supported auth includes API key, HTTP auth, Google credentials, and OAuth 2.0 authorization code with PKCE.
- OAuth metadata can be discovered from the Agent Card's advertised `oauth2` security scheme.
- Tokens are persisted and refreshed automatically.
- Remote agents can be managed with `/agents list`, `/agents reload`, `/agents enable`, and `/agents disable`.

This implies AgentSwarm's first A2A server should be intentionally boring:

- Serve a valid Agent Card at a stable URL, preferably including the conventional `/.well-known/agent-card.json` path.
- Implement JSON-RPC `message/send` and `tasks/get` first.
- Add streaming only after basic task state and artifacts are correct.
- Keep Agent Card auth metadata accurate even for local development, because Gemini validates it.
- Model each AgentSwarm team or role as an A2A skill rather than exposing every local worker as a separate public agent at first.

## Cursor CLI

Cursor has moved into the same subagent space.

Key facts:

- Cursor's January 2026 changelog says subagents run in parallel, use their own context, and can be configured with custom prompts, tool access, and models.
- Cursor includes default subagents for codebase research, terminal command execution, and parallel work streams in editor and CLI.
- Cursor CLI supports headless/non-interactive mode, resume, MCP, service account linkage, hooks, and unified permissions with the editor.
- Public docs show CLI resume and `--print`/structured output, but not a stable OpenCode-like server API for child-session orchestration.
- There are reports that automation subagents have had MCP inheritance problems, so MCP-dependent work may need to stay in the main agent until fixed.

Adapter implication:

Cursor should start as a process/session adapter. Treat each worker as a CLI session, use AgentSwarm-owned durable state for messaging and artifacts, and only use native subagents opportunistically.

## Kiro CLI

Kiro's CLI subagent docs are notably control-plane aware.

Key facts:

- Subagents run independently with their own context, tool access, and decisions.
- Kiro advertises live progress tracking, a dedicated execution monitor, parallel execution, sequential/task-graph dependencies, permission scoping, and result aggregation.
- Available subagent tools include read, write, shell, code intelligence, and MCP tools.
- Some normal chat tools are unavailable in subagents, including web search, web fetch, introspection, todo list, grep, and glob.
- Config supports `availableAgents` and `trustedAgents` with glob patterns.

Adapter implication:

Kiro has promising runtime semantics, but we need a public automation/control API before it can be more than a process adapter.

## Augment CLI

Augment has a conventional custom subagent model.

Key facts:

- Subagents have independent context windows, custom prompts, tool restrictions, parallel execution, and progress summaries in the main thread.
- Agents are configured in markdown with YAML frontmatter under `~/.augment/agents/` or `./.augment/agents/`.
- Frontmatter supports name, description, color, model, `tools` allowlist, and `disabled_tools` denylist.
- Subagents can be invoked by name or auto-suggested when relevant.

Adapter implication:

Augment should start as a process adapter unless a stable programmatic API appears.

## Amp

Amp's public writing is useful for principles but less useful for integration detail.

Key facts:

- Amp treats subagents as tools the main agent can invoke.
- Search agent was an early read-only subagent.
- Generic subagents now have write and terminal access.
- The key stated benefit is fresh context per subagent plus parallel execution.
- Amp intentionally had not over-nudged subagent use as of the referenced note; they were still exploring workflow integration.

Adapter implication:

Use Amp as a conceptual reference for context economics and delegation, but expect process-level integration unless a stable API is found.

## Common Control-Plane Concepts

Across the harnesses, the shared primitive set is clear:

- Independent context per worker.
- Role/prompt/tool/model specialization.
- Parallel execution.
- Parent can delegate and receive a compact result.
- Permission scope is per agent or per tool.
- Some form of progress visibility.
- Some form of resume/history.
- Some form of artifact/diff surface, though quality varies.

The missing common primitive is durable, cross-harness agent addressing and messaging. Each harness builds this differently or not at all.

## Proposed AgentSwarm Internal API

Start with a local runtime API, not A2A and not MCP:

```text
create_team(spec) -> TeamId
spawn_agent(team, spec) -> AgentId
send_message(agent, message, interrupt?) -> MessageId
broadcast(team, message) -> Vec<MessageId>
wait(targets, timeout) -> WaitResult
status(target) -> Status
resume(agent) -> Status
terminate(agent, mode) -> Status
reserve_paths(agent, paths, mode, ttl) -> ReservationId
release_reservation(reservation)
list_artifacts(agent | task) -> Vec<Artifact>
collect_diff(agent | task) -> DiffArtifact
```

`HarnessAdapter` should map this to each harness:

```rust
trait HarnessAdapter {
    async fn spawn(&self, spec: SpawnSpec) -> Result<AgentHandle>;
    async fn send(&self, agent: AgentId, message: Message, opts: SendOptions) -> Result<MessageId>;
    async fn wait(&self, targets: &[AgentId], timeout: Duration) -> Result<WaitResult>;
    async fn status(&self, target: TargetId) -> Result<Status>;
    async fn resume(&self, agent: AgentId) -> Result<Status>;
    async fn terminate(&self, agent: AgentId, mode: TerminationMode) -> Result<Status>;
    async fn artifacts(&self, target: TargetId) -> Result<Vec<Artifact>>;
}
```

## Implementation Bias

1. Implement `agentswarm-runtime` control-plane traits and durable event model first.
2. Build the OpenCode adapter first because its server API already exposes the needed primitives.
3. Expose AgentSwarm as an A2A remote agent early enough to test Gemini remote subagents.
4. Build a Codex adapter next, but keep it version-gated because its public surface is moving.
5. Treat Cursor, Kiro, Augment, Amp, and Aider as process adapters until stable APIs are found.

## Adapter Implementation Status

Date: 2026-04-29

AgentSwarm now has a shared `HarnessAdapter` surface in `agentswarm-runtime` plus four first adapter slices:

- Agent identity: `agentswarm-runtime` now has a harness-neutral `AgentIdentity` and `RuntimeBinding` model. Stable agent identity is DID/PeerId-backed; OpenCode and Codex app-server sessions are replaceable runtime bindings rather than identity sources.
- OpenCode: HTTP-server adapter over `opencode serve`, with team/session creation, child session spawning through `parentID`, persisted `.agentswarm/opencode.json` team/worker aliases backed by local `.agentswarm/keys/*.pem` DID keys, alias-addressed `start`/`attach`/`spawn`/`send`/`stream`/`wait`/`status`/`children`/`diff`/`abort`, async sends, initial SSE response streaming over `GET /event`, `GET /session/:id/message` transcript reads, status fallback, abort, and diff artifacts. `agentswarm opencode delegate` is the first native-subagent-like dogfood command: it can auto-start `opencode serve`, create the root team if needed, create or reuse a named worker alias, send one turn, stream or silently collect the assistant response, and persist the resulting message handles.
- Codex app-server: JSONL JSON-RPC adapter over `codex app-server`, with initialize/initialized handshake, `thread/start`, `thread/resume`, `thread/fork`, `turn/start`, `turn/steer`, `turn/interrupt`, `thread/read`, `review/start`, notification capture, `turn/completed` wait tracking, and raw item/file-change/command artifacts. Persisted root/worker thread aliases now carry DID-backed `AgentIdentity` records and `codex_app_server` `RuntimeBinding` records, with legacy `threadId` state migrated on load. The Codex state file now also stores observation cursors so a caller can `wait` or `catchup` and receive only the delta since the last read, then drill into normalized `transcript` or `trace` output. Official docs confirm app-server is the correct deep-integration surface rather than the TS SDK for this use case; the locally generated app-server schema confirms the request fields currently used by the adapter.
- Pi: JSONL RPC adapter over `pi --mode rpc`, with request-id correlation, preserved raw events, `new_session`, `prompt`, `steer`, `follow_up`, `abort`, `get_state`, `get_messages`, `export_html`, `fork`, and `clone`.
- Claude SDK: direct-session JSONL sidecar adapter for a future Claude Agent SDK bridge, with request-id correlation, raw event/artifact preservation, team/session creation, worker session spawning, send, wait, status, terminate, and artifact collection. The Rust crate intentionally does not depend on npm or the SDK package; it owns the sidecar protocol boundary.
- CLI/MCP debug surface: OpenCode and Codex app-server now both have multi-invocation persisted state paths backed by the same agent identity/runtime binding model. OpenCode persists root/worker sessions in `.agentswarm/opencode.json` and has a single-turn `delegate` path for subagent-like dogfooding; the MCP server exposes `opencode.list`, `opencode.delegate`, `opencode.wait`, `opencode.transcript`, `opencode.trace`, and `opencode.diff` so Codex/Claude/OpenCode can call DeepSeek-style workers through handles instead of inline shell streams. OpenCode MCP results now use progressive disclosure: default structured payloads are compact handle summaries, `includeDetails` adds identity/runtime detail, and `includeRaw` adds persisted/raw payloads. Codex app-server persists root/worker threads in `.agentswarm/codex-app-server.json` plus a Unix-socket proxy path, and exposes the same handle model through `agentswarm mcp codex-app-server` tools: `agents.list`, `agents.spawn`, `agents.send`, `agents.wait`, `agents.catchup`, `agents.transcript`, and `agents.trace`. MCP tool text is compact; heavier payloads require an explicit inspection tool or opt-in flag. Pi and Claude SDK still have one-shot `run` commands that create a team, spawn a worker, optionally send a prompt, optionally wait, optionally collect artifacts, and print a single JSON result.

Current limits:

- Codex app-server server-originated approval/tool requests are captured but not answered yet.
- Codex native multi-agent tools are not exposed through this adapter; team/agent hierarchy is AgentSwarm-owned metadata over Codex threads.
- Pi model/agent specialization is not mapped because the public RPC prompt shape does not expose those fields directly.
- Claude SDK native-subagent mode is not implemented yet; the current slice models deterministic direct worker sessions.
- Pi and Claude SDK one-shot CLI commands do not persist handles across invocations; multi-step parity with `agentswarm opencode` and `agentswarm codex-app-server` still needs a persisted handle store or direct external-session commands.
- Pi, Codex, and Claude SDK live subprocess smoke tests still need to be added behind ignored/manual test gates.

## Shared Storage Substrate

The Lattica fork is relevant for the storage layer we need underneath AgentSwarm identities, runtime bindings, and DHT state. In the current local checkout, `lattica/src/network/store.rs` implements a `MultiStore` for libp2p Kademlia using an in-memory `MemoryStore` plus a persistent `sled::Db`. It persists DHT records, warms memory from disk on startup, lazily rehydrates records on reads, and periodically removes expired records. `lattica/src/network/behaviour.rs` wires that store into `kad::Behaviour::with_config`.

The user-facing direction is redb, but this checkout currently shows the same architectural shape with sled. AgentSwarm should avoid inventing a separate registry database if Lattica becomes the shared substrate between Geodesic and AgentSwarm. The likely path is to factor the Kademlia `RecordStore` persistence shape into a small shared crate, then back AgentSwarm's agent registry, runtime bindings, DID documents, provider records, and local DHT cache with the same redb-backed store.

## Harness-Orchestration Roadmap Track

Track H runs in parallel with the original runnable-node/P2P roadmap. Its goal
is to make AgentSwarm a useful local multi-harness control plane first, then
feed those stable local semantics into graph execution, P2P delegation, A2A,
HTTP, and MCP.

Near-term execution order:

1. H1 Adapter Contract Stabilization: conformance tests over fake stdio/HTTP harnesses, shared artifact/event normalization, permission-routing placeholders, and ignored live-smoke gates.
2. H2 OpenCode Reference Adapter: extend the initial SSE bridge into shared adapter events, keep polling as a fallback, normalize transcripts/diffs, and add a live `opencode serve` smoke test.
3. H3 Codex App-Server: answer server-originated approval/tool/user-input requests, preserve resumable rollout/thread IDs, and verify whether native multi-agent lifecycle is externally exposed.
4. H4 Pi RPC: normalize message history and HTML export artifacts, add live smoke tests, and feature-detect Oh My Pi compatibility.
5. H5 Claude SDK: implement the TypeScript sidecar over `@anthropic-ai/claude-agent-sdk`, add live smoke tests, then research native-subagent mode through `Agent` tool events and hooks.

## Next Research Questions

- OpenCode: exact OpenAPI schemas for session, message, event, permission, and diff objects.
- OpenCode: whether the workspace SSE route plus `prompt_async` is reliable enough to replace polling in the shared adapter, or should remain a silent collection path plus fallback signal.
- Gemini: exact A2A remote subagent request lifecycle and any limits around streaming, task cancellation, and artifacts.
- Gemini: whether remote subagents pass A2A artifacts back into the main transcript distinctly from text output.
- Codex: whether app-server exposes the same multi-agent lifecycle as internal `agent_control`.
- Codex: how hooks and rollout files can be used to recover artifacts and status for externally spawned sessions.
- Codex: whether `multi_agents_v2` is exposed to the CLI/TUI user model by default, gated by config, or only present in source for staged rollout.
- Codex: how AgentSwarm should answer app-server approval, dynamic-tool, and user-input server requests without weakening the parent harness permission model.
- Pi: whether Oh My Pi preserves Pi's core RPC compatibility and can be supported by the same adapter with feature detection.
- Claude: implement the TypeScript sidecar bridge on top of `@anthropic-ai/claude-agent-sdk`, then add ignored live smoke tests.
- Claude: add native-subagent mode by mapping `Agent` tool calls, `parent_tool_use_id`, `agentId`, and `SubagentStart`/`SubagentStop` hooks into AgentSwarm events.
- Cursor/Kiro/Augment: whether there is a local server or SDK equivalent to OpenCode's API.

## Sources Checked

- Claude Code reconstructed swarm source: `codeaashu/claude-code/src/utils/swarm`
- Claude Code subagents, Claude Agent SDK overview/subagents/sessions/permissions/hooks/checkpointing/streaming docs, headless mode docs
- OpenCode agents, server, SDK, commands, and ACP docs
- OpenAI Codex app-server docs and locally generated app-server JSON schema
- OpenAI Codex source: `codex-rs/core/src/tools/handlers/multi_agents`
- OpenAI/Codex GitHub issues around subagent behavior and bugs
- Pi RPC docs and programmatic-usage docs
- Gemini CLI subagents and remote subagents docs
- Cursor CLI docs and Cursor 2.4 changelog
- Kiro CLI subagents docs
- Augment CLI subagents docs
- Amp "Agents for the Agent" note
