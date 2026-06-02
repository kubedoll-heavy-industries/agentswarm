use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agentswarm_did::key_manager::KeyManager;
use agentswarm_did::method::DidMethod;
use agentswarm_runtime::claude_sdk::{ClaudeSdkAdapter, ClaudeSdkConfig};
use agentswarm_runtime::codex_app_server::{
    CodexAppServerAdapter, CodexAppServerClient, CodexAppServerSpawnOptions, CodexThread,
    CodexThreadOpenOptions, CodexThreadStartParams, CodexTurnOverrides,
};
use agentswarm_runtime::cursor::HarnessCursorState;
use agentswarm_runtime::events::{EventStore, HarnessEvent, HarnessEventKind};
use agentswarm_runtime::harness::{
    AgentId, AgentMessage, ArtifactRef, HarnessAdapter, HarnessStatus, ModelRef as HarnessModelRef,
    SendOptions, SpawnSpec, TeamSpec,
};
use agentswarm_runtime::identity::{AgentIdentity, RuntimeBinding, RuntimeBindingKind};
use agentswarm_runtime::opencode::{
    OpenCodeClient, OpenCodeCreateSession, OpenCodeEventStream, OpenCodeModelRef, OpenCodePrompt,
};
use agentswarm_runtime::pi::{PiAdapter, PiConfig};
use agentswarm_did::ucan::{Capability, UcanBuilder};
use agentswarm_net::{MessageRouter, NetEvent, PeerDiscovery};
use anyhow::Context;
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command as TokioCommand;
use tracing::info;

mod config;
mod node;

use config::NodeConfig;

#[derive(Parser)]
#[command(name = "agentswarm", about = "Decentralized A2A protocol over libp2p")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum InitKeyBackend {
    File,
    Keychain,
}

#[derive(Subcommand)]
enum Command {
    /// Initialize a new agent configuration and DID identity
    Init {
        /// Agent name (also used as the configuration directory)
        name: String,
        /// Configuration directory (defaults to the agent name)
        #[arg(short, long)]
        dir: Option<PathBuf>,
        /// Model provider (e.g., "anthropic", "openai")
        #[arg(long)]
        provider: Option<String>,
        /// Model ID (e.g., "claude-sonnet-4")
        #[arg(long)]
        model: Option<String>,
        /// DID key storage backend for the generated identity.
        #[arg(long = "key-backend", value_enum)]
        key_backend: Option<InitKeyBackend>,
    },
    /// Start an agent node
    Run {
        /// Path to agent configuration file
        #[arg(short, long, default_value = "agent.toml")]
        config: PathBuf,
        /// Validate config, key, and advertised listen addresses without starting the node.
        #[arg(long)]
        check: bool,
        /// Start a bounded local node smoke, exercise inbound JSON-RPC, then shut down.
        #[arg(long, conflicts_with = "check")]
        smoke: bool,
        /// In smoke mode, start a verifier peer and prove DHT discovery plus remote auth rejection.
        #[arg(long = "two-node", requires = "smoke")]
        two_node: bool,
    },
    /// Show the agent's DID and peer info
    Identity {
        /// Path to agent configuration file
        #[arg(short, long, default_value = "agent.toml")]
        config: PathBuf,
    },
    /// Debug OpenCode orchestration over an `opencode serve` HTTP endpoint
    Opencode {
        /// OpenCode server base URL
        #[arg(
            long,
            env = "AGENTSWARM_OPENCODE_URL",
            default_value = "http://127.0.0.1:4096"
        )]
        base_url: String,
        #[command(subcommand)]
        command: OpenCodeCommand,
    },
    /// Debug Codex orchestration over `codex app-server`
    CodexAppServer {
        #[command(subcommand)]
        command: CodexAppServerCommand,
    },
    /// Serve MCP adapters for handle-based harness orchestration
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Debug Pi orchestration over a `pi --mode rpc` stdio process
    Pi {
        #[command(subcommand)]
        command: PiCommand,
    },
    /// Debug Claude SDK orchestration over the AgentSwarm sidecar protocol
    ClaudeSdk {
        #[command(subcommand)]
        command: ClaudeSdkCommand,
    },
    /// Manage the persisted agent registry (alias → identity + runtime bindings).
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// Print machine-readable harness conformance and capability metadata.
    Conformance {
        /// Include release-readiness smoke commands and known limitations.
        #[arg(long)]
        release: bool,
    },
}

#[derive(Subcommand)]
enum AgentCommand {
    /// Register a new agent with its first runtime binding.
    Register(AgentRegisterArgs),
    /// List all registered agents.
    List(AgentListArgs),
    /// Show one agent's identity, policy, and bindings.
    Show(AgentShowArgs),
    /// Remove an agent and all its bindings.
    Unregister(AgentUnregisterArgs),
    /// Add a new runtime binding to an existing agent.
    Bind(AgentBindArgs),
    /// Remove a runtime binding by ID.
    Unbind(AgentUnbindArgs),
    /// Replace the binding for a given harness (remove + add).
    Rebind(AgentBindArgs),
    /// Set a single key in a harness's options blob.
    SetOption(AgentSetOptionArgs),
    /// Replace an agent's policy (loaded from a JSON file or built from flags).
    SetPolicy(AgentSetPolicyArgs),
    /// Preview non-destructive registry repair actions for one alias.
    Repair(AgentRepairArgs),
    /// Migrate legacy `.agentswarm/opencode.json` and `.agentswarm/codex-app-server.json`
    /// state into the agent registry. Idempotent on re-run.
    Migrate(AgentMigrateArgs),
}

#[derive(Args, Clone)]
struct AgentRegistryArgs {
    /// State directory holding the registry sled store. Default `.agentswarm/`.
    #[arg(long = "state-dir", default_value = ".agentswarm")]
    state_dir: PathBuf,
}

#[derive(Args)]
struct AgentRegisterArgs {
    #[command(flatten)]
    registry: AgentRegistryArgs,
    /// Stable alias used as the registry key.
    #[arg(long)]
    alias: String,
    /// `did:p2p:...` for the agent. Required — auto-generation lands later.
    #[arg(long)]
    did: String,
    /// Optional human-readable display name.
    #[arg(long = "display-name")]
    display_name: Option<String>,
    /// Harness identifier for the first binding (e.g. `opencode`, `codex_app_server`).
    #[arg(long)]
    harness: String,
    /// Provider/model pair, formatted as `provider/model`.
    #[arg(long)]
    model: Option<String>,
    /// Working directory for this binding.
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Harness-specific session/thread ID. Random UUID if omitted.
    #[arg(long = "external-id")]
    external_id: Option<String>,
    /// Repeatable `key=value` flags merged into the binding's options blob.
    #[arg(long = "option", value_name = "KEY=VALUE")]
    options: Vec<String>,
    /// Optional path to a JSON `AgentPolicy` document.
    #[arg(long = "policy-file")]
    policy_file: Option<PathBuf>,
}

#[derive(Args)]
struct AgentListArgs {
    #[command(flatten)]
    registry: AgentRegistryArgs,
    /// Filter to agents with at least one binding of the given harness.
    #[arg(long)]
    harness: Option<String>,
    /// Print full JSON instead of an alias summary.
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct AgentShowArgs {
    #[command(flatten)]
    registry: AgentRegistryArgs,
    alias: String,
}

#[derive(Args)]
struct AgentUnregisterArgs {
    #[command(flatten)]
    registry: AgentRegistryArgs,
    alias: String,
}

#[derive(Args)]
struct AgentBindArgs {
    #[command(flatten)]
    registry: AgentRegistryArgs,
    alias: String,
    #[arg(long)]
    harness: String,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long = "external-id")]
    external_id: Option<String>,
    #[arg(long = "option", value_name = "KEY=VALUE")]
    options: Vec<String>,
}

#[derive(Args)]
struct AgentUnbindArgs {
    #[command(flatten)]
    registry: AgentRegistryArgs,
    alias: String,
    /// Specific binding ID to remove.
    #[arg(long = "binding-id")]
    binding_id: String,
}

#[derive(Args)]
struct AgentSetOptionArgs {
    #[command(flatten)]
    registry: AgentRegistryArgs,
    alias: String,
    #[arg(long)]
    harness: String,
    #[arg(long)]
    key: String,
    /// JSON value (e.g. `"high"`, `42`, `{"nested": true}`).
    #[arg(long)]
    value: String,
}

#[derive(Args)]
struct AgentSetPolicyArgs {
    #[command(flatten)]
    registry: AgentRegistryArgs,
    alias: String,
    /// Path to a JSON document encoding `AgentPolicy`. If absent, an empty
    /// policy is written (clearing any existing policy fields).
    #[arg(long = "policy-file")]
    policy_file: Option<PathBuf>,
}

#[derive(Args)]
struct AgentRepairArgs {
    #[command(flatten)]
    registry: AgentRegistryArgs,
    alias: String,
    /// Preview repair actions without mutating registry state.
    #[arg(long = "dry-run")]
    dry_run: bool,
}

#[derive(Args)]
struct AgentMigrateArgs {
    #[command(flatten)]
    registry: AgentRegistryArgs,
    /// Path to legacy `.agentswarm/opencode.json`. Defaults under `--state-dir`.
    #[arg(long = "opencode-state")]
    opencode_state: Option<PathBuf>,
    /// Path to legacy `.agentswarm/codex-app-server.json`. Defaults under `--state-dir`.
    #[arg(long = "codex-state")]
    codex_state: Option<PathBuf>,
}

#[derive(Subcommand)]
enum OpenCodeCommand {
    /// Check OpenCode server health
    Health,
    /// Delegate one turn to a persistent OpenCode worker and stream the answer
    Delegate(OpenCodeDelegateArgs),
    /// Create or replace the persisted AgentSwarm root OpenCode session
    Start(OpenCodeStartArgs),
    /// Attach an existing OpenCode session into the persisted AgentSwarm state
    Attach(OpenCodeAttachArgs),
    /// Create a root OpenCode session for an AgentSwarm team
    CreateTeam {
        /// Team name used as the default OpenCode session title
        name: String,
        /// Override OpenCode session title
        #[arg(long)]
        title: Option<String>,
        /// Workspace ID to attach to the session
        #[arg(long)]
        workspace_id: Option<String>,
        /// OpenCode permission ruleset JSON
        #[arg(long)]
        permission: Option<String>,
    },
    /// Create a child OpenCode session for a worker
    Spawn {
        #[command(flatten)]
        state: OpenCodeStateArgs,
        /// Parent/root OpenCode session ID
        #[arg(long)]
        parent_session_id: Option<String>,
        /// Worker name used in the OpenCode session title
        name: String,
        /// OpenCode agent/mode name
        #[arg(long)]
        agent: Option<String>,
        /// Initial prompt to send after creating the worker session
        #[arg(long)]
        prompt: Option<String>,
        /// Queue the initial prompt without requesting a model reply
        #[arg(long)]
        no_reply: bool,
        /// Model provider ID for the initial prompt
        #[arg(long, requires = "model_id")]
        provider_id: Option<String>,
        /// Model ID for the initial prompt
        #[arg(long, requires = "provider_id")]
        model_id: Option<String>,
        /// OpenCode permission ruleset JSON
        #[arg(long)]
        permission: Option<String>,
        /// Stream assistant text from OpenCode events after sending the initial prompt
        #[arg(long, conflicts_with = "no_reply")]
        stream: bool,
        /// Directory query for OpenCode workspace events; defaults to persisted workspace or cwd
        #[arg(long)]
        stream_directory: Option<PathBuf>,
        /// Stream timeout in milliseconds
        #[arg(long, default_value_t = 300_000)]
        stream_timeout_ms: u64,
        /// Print raw OpenCode event JSON instead of extracted assistant text
        #[arg(long)]
        raw_events: bool,
    },
    /// Send an async prompt to an OpenCode session
    Send {
        #[command(flatten)]
        state: OpenCodeStateArgs,
        /// OpenCode session ID or persisted worker name
        #[arg(value_name = "TARGET")]
        session_id: String,
        /// Message text
        message: String,
        /// OpenCode agent/mode name
        #[arg(long)]
        agent: Option<String>,
        /// Abort current work before sending
        #[arg(long)]
        interrupt: bool,
        /// Queue the message without requesting a model reply
        #[arg(long)]
        no_reply: bool,
        /// Model provider ID
        #[arg(long, requires = "model_id")]
        provider_id: Option<String>,
        /// Model ID
        #[arg(long, requires = "provider_id")]
        model_id: Option<String>,
        /// Stream assistant text from OpenCode events after sending
        #[arg(long, conflicts_with = "no_reply")]
        stream: bool,
        /// Directory query for OpenCode workspace events; defaults to persisted workspace or cwd
        #[arg(long)]
        stream_directory: Option<PathBuf>,
        /// Stream timeout in milliseconds
        #[arg(long, default_value_t = 300_000)]
        stream_timeout_ms: u64,
        /// Print raw OpenCode event JSON instead of extracted assistant text
        #[arg(long)]
        raw_events: bool,
    },
    /// Stream assistant text/events for an existing OpenCode session
    Stream {
        #[command(flatten)]
        state: OpenCodeStateArgs,
        /// OpenCode session ID or persisted worker name
        #[arg(value_name = "TARGET")]
        session_id: String,
        /// Directory query for OpenCode workspace events; defaults to persisted workspace or cwd
        #[arg(long)]
        directory: Option<PathBuf>,
        /// Stream timeout in milliseconds
        #[arg(long, default_value_t = 300_000)]
        timeout_ms: u64,
        /// Print raw OpenCode event JSON instead of extracted assistant text
        #[arg(long)]
        raw_events: bool,
    },
    /// Wait until a persisted worker or raw OpenCode session is idle
    Wait {
        #[command(flatten)]
        state: OpenCodeStateArgs,
        /// OpenCode session ID or persisted worker name
        target: String,
        /// Wait timeout in milliseconds
        #[arg(long, default_value_t = 300_000)]
        timeout_ms: u64,
    },
    /// Show OpenCode session status
    Status {
        #[command(flatten)]
        state: OpenCodeStateArgs,
        /// Optional OpenCode session ID or persisted worker name; when omitted, prints persisted aliases or all statuses
        session_id: Option<String>,
    },
    /// List child sessions for a parent session
    Children {
        #[command(flatten)]
        state: OpenCodeStateArgs,
        /// Parent OpenCode session ID or persisted worker name
        session_id: String,
    },
    /// Fetch OpenCode diff artifact for a session
    Diff {
        #[command(flatten)]
        state: OpenCodeStateArgs,
        /// OpenCode session ID or persisted worker name
        session_id: String,
        /// Optional message ID to scope the diff
        #[arg(long)]
        message_id: Option<String>,
    },
    /// Abort current work in an OpenCode session
    Abort {
        #[command(flatten)]
        state: OpenCodeStateArgs,
        /// OpenCode session ID or persisted worker name
        session_id: String,
    },
}

#[derive(Args, Clone)]
struct OpenCodeStateArgs {
    /// Path to the persisted AgentSwarm OpenCode session state
    #[arg(long, default_value = ".agentswarm/opencode.json")]
    state: PathBuf,
}

#[derive(Args)]
struct OpenCodeDelegateArgs {
    #[command(flatten)]
    state: OpenCodeStateArgs,
    /// Worker name to create or reuse
    name: String,
    /// Message text to send to the worker
    message: String,
    /// AgentSwarm team/root session name when state must be created
    #[arg(long, default_value = "agentswarm")]
    team: String,
    /// Workspace/cwd for state creation and event streaming
    #[arg(long, default_value = ".")]
    workspace: PathBuf,
    /// OpenCode agent/mode name to create or remember for this worker
    #[arg(long)]
    agent: Option<String>,
    /// Model provider ID
    #[arg(long, requires = "model_id")]
    provider_id: Option<String>,
    /// Model ID
    #[arg(long, requires = "provider_id")]
    model_id: Option<String>,
    /// OpenCode permission ruleset JSON used when creating sessions
    #[arg(long)]
    permission: Option<String>,
    /// Abort current work before sending
    #[arg(long)]
    interrupt: bool,
    /// Force a fresh OpenCode worker session while reusing the stable agent identity
    #[arg(long)]
    fresh: bool,
    /// Do not auto-start `opencode serve` if the endpoint is unavailable
    #[arg(long)]
    no_start_server: bool,
    /// OpenCode executable used for auto-starting `opencode serve`
    #[arg(long, default_value = "opencode")]
    opencode_bin: String,
    /// Print logs from an auto-started OpenCode server
    #[arg(long)]
    server_logs: bool,
    /// Timeout for auto-starting OpenCode, in milliseconds
    #[arg(long, default_value_t = 10_000)]
    server_timeout_ms: u64,
    /// Stream timeout in milliseconds
    #[arg(long, default_value_t = 300_000)]
    stream_timeout_ms: u64,
    /// Print raw OpenCode event JSON instead of extracted assistant text
    #[arg(long)]
    raw_events: bool,
    /// Print a JSON summary after the streamed response
    #[arg(long)]
    json_summary: bool,
}

#[derive(Args)]
struct OpenCodeStartArgs {
    #[command(flatten)]
    state: OpenCodeStateArgs,
    /// AgentSwarm team name for the root OpenCode session
    name: String,
    /// Workspace/cwd for event streaming and AgentSwarm state
    #[arg(long, default_value = ".")]
    workspace: PathBuf,
    /// Override OpenCode session title
    #[arg(long)]
    title: Option<String>,
    /// Workspace ID to attach to the session
    #[arg(long)]
    workspace_id: Option<String>,
    /// OpenCode permission ruleset JSON
    #[arg(long)]
    permission: Option<String>,
}

#[derive(Args)]
struct OpenCodeAttachArgs {
    #[command(flatten)]
    state: OpenCodeStateArgs,
    /// AgentSwarm handle name to assign to the imported session
    name: String,
    /// Existing OpenCode session ID to store
    #[arg(long)]
    session_id: String,
    /// Store this session as the root team session instead of a worker
    #[arg(long)]
    team: bool,
    /// Workspace/cwd for event streaming when attaching as team
    #[arg(long, default_value = ".")]
    workspace: PathBuf,
    /// Human-readable title stored in AgentSwarm state
    #[arg(long)]
    title: Option<String>,
    /// OpenCode agent/mode name to remember for sends
    #[arg(long)]
    agent: Option<String>,
    /// Model provider ID to remember for sends
    #[arg(long, requires = "model_id")]
    provider_id: Option<String>,
    /// Model ID to remember for sends
    #[arg(long, requires = "provider_id")]
    model_id: Option<String>,
}

#[derive(Subcommand)]
enum CodexAppServerCommand {
    /// Run a foreground Codex app-server on a Unix socket for persistent sessions
    Serve(CodexAppServerServeArgs),
    /// Create or replace the persisted AgentSwarm root thread
    Start(CodexAppServerStartArgs),
    /// Attach a known Codex thread ID into the persisted AgentSwarm state
    Attach(CodexAppServerAttachArgs),
    /// Create a named worker thread in the persisted workspace
    Spawn(CodexAppServerSpawnArgs),
    /// Fork an existing persisted thread into a named worker
    Fork(CodexAppServerForkArgs),
    /// Send a turn to a persisted worker or the root team thread
    Send(CodexAppServerSendArgs),
    /// Steer an active turn on a persisted worker or the root team thread
    Steer(CodexAppServerSteerArgs),
    /// Wait for the last known turn on a persisted worker or the root team thread
    Wait(CodexAppServerWaitArgs),
    /// Summarize thread changes since the last observed cursor
    Catchup(CodexAppServerCatchupArgs),
    /// Read a normalized visible transcript for a persisted thread
    Transcript(CodexAppServerTranscriptArgs),
    /// Read normalized trace/tool/artifact events for a persisted thread
    Trace(CodexAppServerTraceArgs),
    /// Read a persisted worker or root team thread
    Status(CodexAppServerStatusArgs),
    /// Start a Codex review turn on a persisted worker or root team thread
    Review(CodexAppServerReviewArgs),
    /// Run one in-process Codex app-server adapter round trip
    Run(CodexAppServerRunArgs),
}

#[derive(Subcommand)]
enum McpCommand {
    /// Serve a stdio MCP adapter for persisted Codex app-server agents and OpenCode workers.
    Serve(McpCodexAppServerArgs),

    /// Backward-compatible alias for `agentswarm mcp serve`.
    /// Use `serve` going forward.
    #[command(hide = true)]
    CodexAppServer(McpCodexAppServerArgs),
}

#[derive(Args, Clone)]
struct McpCodexAppServerArgs {
    #[command(flatten)]
    registry: AgentRegistryArgs,
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    #[command(flatten)]
    opencode: OpenCodeMcpConfigArgs,
    /// JSONL event log used by agentswarm.events replay
    #[arg(long = "event-log", default_value = ".agentswarm/events.jsonl")]
    event_log: PathBuf,
}

#[derive(Args, Clone)]
struct OpenCodeMcpConfigArgs {
    /// OpenCode server base URL used by MCP OpenCode tools
    #[arg(
        long = "opencode-url",
        env = "AGENTSWARM_OPENCODE_URL",
        default_value = "http://127.0.0.1:4096"
    )]
    base_url: String,
    /// Path to the persisted AgentSwarm OpenCode session state
    #[arg(long = "opencode-state", default_value = ".agentswarm/opencode.json")]
    state_path: PathBuf,
    /// AgentSwarm team/root session name when OpenCode state must be created
    #[arg(long = "opencode-team", default_value = "agentswarm")]
    team: String,
    /// Workspace/cwd for OpenCode state creation and event streaming
    #[arg(long = "opencode-workspace", default_value = ".")]
    workspace: PathBuf,
    /// OpenCode executable used for auto-starting `opencode serve`
    #[arg(long = "opencode-bin", default_value = "opencode")]
    opencode_bin: String,
    /// Do not auto-start `opencode serve` if the endpoint is unavailable
    #[arg(long = "opencode-no-start-server")]
    no_start_server: bool,
    /// Print logs from an auto-started OpenCode server
    #[arg(long = "opencode-server-logs")]
    server_logs: bool,
    /// Timeout for auto-starting OpenCode, in milliseconds
    #[arg(long = "opencode-server-timeout-ms", default_value_t = 10_000)]
    server_timeout_ms: u64,
}

#[derive(Args)]
struct CodexAppServerRunArgs {
    #[command(flatten)]
    harness: HarnessRunArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
}

#[derive(Args, Clone, Default)]
struct CodexAppServerProcessArgs {
    /// Codex binary to execute
    #[arg(long)]
    bin: Option<String>,
    /// Connect to a foreground `codex app-server --listen unix://PATH` through `codex app-server proxy`
    #[arg(long)]
    sock: Option<PathBuf>,
    /// Extra argument passed after `codex app-server`; repeat for multiple args
    #[arg(long = "arg", action = clap::ArgAction::Append)]
    args: Vec<String>,
}

#[derive(Args, Clone)]
struct CodexAppServerStateArgs {
    /// Path to the persisted AgentSwarm Codex session state
    #[arg(long, default_value = ".agentswarm/codex-app-server.json")]
    state: PathBuf,
}

#[derive(Args)]
struct CodexAppServerServeArgs {
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
}

#[derive(Args)]
struct CodexAppServerStartArgs {
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    /// AgentSwarm team name for the root Codex thread
    name: String,
    /// Workspace/cwd for the root thread and worker threads
    #[arg(long, default_value = ".")]
    workspace: PathBuf,
    /// Human-readable root thread title
    #[arg(long)]
    title: Option<String>,
    /// Model provider ID
    #[arg(long, requires = "model_id")]
    provider_id: Option<String>,
    /// Model ID
    #[arg(long, requires = "provider_id")]
    model_id: Option<String>,
    /// Codex app-server permission/config JSON
    #[arg(long)]
    permission: Option<String>,
}

#[derive(Args)]
struct CodexAppServerAttachArgs {
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    /// AgentSwarm handle name to assign to the imported thread
    name: String,
    /// Existing Codex thread/rollout ID to resume and store
    #[arg(long)]
    thread_id: String,
    /// Store this thread as the root team thread instead of a worker
    #[arg(long)]
    team: bool,
    /// Workspace/cwd to use when creating a new root session
    #[arg(long, default_value = ".")]
    workspace: PathBuf,
    /// Human-readable title stored in AgentSwarm state
    #[arg(long)]
    title: Option<String>,
    /// Last active turn ID, if already known
    #[arg(long)]
    last_turn_id: Option<String>,
    /// Include full turn history in the verification payload
    #[arg(long)]
    include_turns: bool,
}

#[derive(Args)]
struct CodexAppServerSpawnArgs {
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    /// Worker name in the persisted AgentSwarm Codex session
    name: String,
    /// Harness-specific agent/system prompt selector
    #[arg(long)]
    agent: Option<String>,
    /// Initial prompt to send after creating the worker thread
    #[arg(long)]
    prompt: Option<String>,
    /// Model provider ID
    #[arg(long, requires = "model_id")]
    provider_id: Option<String>,
    /// Model ID
    #[arg(long, requires = "provider_id")]
    model_id: Option<String>,
    /// Codex app-server permission/config JSON
    #[arg(long)]
    permission: Option<String>,
    /// Wait for the initial prompt, in milliseconds
    #[arg(long)]
    wait_ms: Option<u64>,
}

#[derive(Args)]
struct CodexAppServerForkArgs {
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    /// Worker name for the forked thread
    name: String,
    /// Source worker name; when omitted, forks the root team thread
    #[arg(long)]
    source: Option<String>,
    /// Initial prompt to send after forking
    #[arg(long)]
    prompt: Option<String>,
    /// Model provider ID
    #[arg(long, requires = "model_id")]
    provider_id: Option<String>,
    /// Model ID
    #[arg(long, requires = "provider_id")]
    model_id: Option<String>,
    /// Codex app-server permission/config JSON
    #[arg(long)]
    permission: Option<String>,
    /// Wait for the initial prompt, in milliseconds
    #[arg(long)]
    wait_ms: Option<u64>,
}

#[derive(Args)]
struct CodexAppServerSendArgs {
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    /// Worker name; use `team` for the root team thread
    target: String,
    /// Message text
    message: String,
    /// Interrupt the last known active turn before sending
    #[arg(long)]
    interrupt: bool,
    /// Model provider ID
    #[arg(long, requires = "model_id")]
    provider_id: Option<String>,
    /// Model ID
    #[arg(long, requires = "provider_id")]
    model_id: Option<String>,
    /// Wait for this turn, in milliseconds
    #[arg(long)]
    wait_ms: Option<u64>,
    /// Include raw notifications captured during this command
    #[arg(long)]
    artifacts: bool,
}

#[derive(Args)]
struct CodexAppServerSteerArgs {
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    /// Worker name; use `team` for the root team thread
    target: String,
    /// Message text to append to the active turn
    message: String,
    /// Expected active turn ID; defaults to the last turn recorded in state
    #[arg(long)]
    turn_id: Option<String>,
}

#[derive(Args)]
struct CodexAppServerWaitArgs {
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    /// Worker name; use `team` for the root team thread
    target: String,
    /// Turn ID to wait for; defaults to the last turn recorded in state
    #[arg(long)]
    turn_id: Option<String>,
    /// Wait timeout in milliseconds
    #[arg(long, default_value_t = 300_000)]
    timeout_ms: u64,
}

#[derive(Args)]
struct CodexAppServerCatchupArgs {
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    /// Worker name; when omitted, reads the root team thread
    target: Option<String>,
    /// Leave the persisted observation cursor unchanged
    #[arg(long)]
    no_update: bool,
    /// Include raw turn data in the catchup response
    #[arg(long)]
    raw: bool,
}

#[derive(Args)]
struct CodexAppServerTranscriptArgs {
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    /// Worker name; when omitted, reads the root team thread
    target: Option<String>,
    /// Restrict output to one turn
    #[arg(long)]
    turn_id: Option<String>,
    /// Include raw turn data in the transcript response
    #[arg(long)]
    raw: bool,
}

#[derive(Args)]
struct CodexAppServerTraceArgs {
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    /// Worker name; when omitted, reads the root team thread
    target: Option<String>,
    /// Restrict output to one turn
    #[arg(long)]
    turn_id: Option<String>,
    /// Include raw turn data in the trace response
    #[arg(long)]
    raw: bool,
}

#[derive(Args)]
struct CodexAppServerStatusArgs {
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    /// Worker name; when omitted, reads the root team thread
    target: Option<String>,
    /// Include full turn history in the thread payload
    #[arg(long)]
    include_turns: bool,
}

#[derive(Args)]
struct CodexAppServerReviewArgs {
    #[command(flatten)]
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    /// Worker name; when omitted, runs on the root team thread
    target: Option<String>,
    /// Run review on a detached review thread
    #[arg(long)]
    detached: bool,
    /// Persist a detached review thread under this worker name
    #[arg(long, requires = "detached")]
    save_as: Option<String>,
    /// Review changes against a base branch
    #[arg(long, conflicts_with_all = ["commit", "custom"])]
    base_branch: Option<String>,
    /// Review a specific commit SHA
    #[arg(long, conflicts_with_all = ["base_branch", "custom"])]
    commit: Option<String>,
    /// Human-readable commit title for `--commit`
    #[arg(long, requires = "commit")]
    commit_title: Option<String>,
    /// Free-form custom review instructions
    #[arg(long, conflicts_with_all = ["base_branch", "commit"])]
    custom: Option<String>,
    /// Wait for the review turn, in milliseconds
    #[arg(long)]
    wait_ms: Option<u64>,
}

#[derive(Subcommand)]
enum PiCommand {
    /// Run one in-process Pi RPC adapter round trip
    Run(ProcessHarnessRunArgs),
}

#[derive(Subcommand)]
enum ClaudeSdkCommand {
    /// Run one in-process Claude SDK sidecar adapter round trip
    Run(ProcessHarnessRunArgs),
}

#[derive(Args, Clone)]
struct ProcessHarnessRunArgs {
    #[command(flatten)]
    harness: HarnessRunArgs,
    /// Process binary to execute
    #[arg(long)]
    program: Option<String>,
    /// Replace the adapter default arguments; repeat for multiple args
    #[arg(long = "arg", action = clap::ArgAction::Append)]
    args: Vec<String>,
    /// Process working directory
    #[arg(long)]
    cwd: Option<PathBuf>,
}

#[derive(Args, Clone)]
struct HarnessRunArgs {
    /// AgentSwarm team name for this one-shot run
    name: String,
    /// Human-readable team title
    #[arg(long)]
    title: Option<String>,
    /// Worker name to spawn under the team
    #[arg(long, default_value = "worker")]
    worker: String,
    /// Harness-specific agent/mode/system prompt selector
    #[arg(long)]
    agent: Option<String>,
    /// Message to send after spawning the worker
    #[arg(long)]
    prompt: Option<String>,
    /// Model provider ID
    #[arg(long, requires = "model_id")]
    provider_id: Option<String>,
    /// Model ID
    #[arg(long, requires = "provider_id")]
    model_id: Option<String>,
    /// Adapter permission/config JSON
    #[arg(long)]
    permission: Option<String>,
    /// Workspace ID or cwd-equivalent value passed into the adapter
    #[arg(long)]
    workspace_id: Option<String>,
    /// Wait for the worker after sending, in milliseconds
    #[arg(long)]
    wait_ms: Option<u64>,
    /// Collect adapter artifacts before printing the result
    #[arg(long)]
    artifacts: bool,
    /// Interrupt active work before sending the prompt
    #[arg(long)]
    interrupt: bool,
    /// JSONL event log for adapter event replay
    #[arg(long, default_value = ".agentswarm/events.jsonl")]
    event_log: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexAppServerSession {
    version: u32,
    name: String,
    workspace: PathBuf,
    socket: Option<PathBuf>,
    team: StoredCodexThread,
    agents: BTreeMap<String, StoredCodexThread>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredCodexThread {
    identity: AgentIdentity,
    runtime: RuntimeBinding,
    title: Option<String>,
    last_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "CodexObservationCursor::is_empty")]
    observation: CodexObservationCursor,
    metadata: serde_json::Value,
}

impl StoredCodexThread {
    fn thread_id(&self) -> &str {
        self.runtime.external_id()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexObservationCursor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_observed_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    item_counts: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    turn_statuses: BTreeMap<String, String>,
}

impl CodexObservationCursor {
    fn is_empty(&self) -> bool {
        self.last_observed_turn_id.is_none()
            && self.item_counts.is_empty()
            && self.turn_statuses.is_empty()
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Init {
            name,
            dir,
            provider,
            model,
            key_backend,
        } => {
            let dir = dir.unwrap_or_else(|| PathBuf::from(&name));
            init_agent(
                &name,
                &dir,
                provider,
                model,
                key_backend.unwrap_or_else(default_init_key_backend),
            )
            .await?;
        }
        Command::Run {
            config,
            check,
            smoke,
            two_node,
        } => {
            if check {
                run_node_check(&config).await?;
            } else if smoke && two_node {
                run_node_two_node_smoke(&config).await?;
            } else if smoke {
                run_node_smoke(&config).await?;
            } else {
                run_node(&config).await?;
            }
        }
        Command::Identity { config } => {
            show_identity(&config).await?;
        }
        Command::Opencode { base_url, command } => {
            run_opencode(base_url, command).await?;
        }
        Command::CodexAppServer { command } => {
            run_codex_app_server(command).await?;
        }
        Command::Mcp { command } => {
            run_mcp(command).await?;
        }
        Command::Pi { command } => {
            run_pi(command).await?;
        }
        Command::Agent { command } => {
            run_agent_cli(command).await?;
        }
        Command::ClaudeSdk { command } => {
            run_claude_sdk(command).await?;
        }
        Command::Conformance { release } => {
            run_conformance_report(release)?;
        }
    }

    Ok(())
}

async fn init_agent(
    name: &str,
    dir: &std::path::Path,
    provider: Option<String>,
    model: Option<String>,
    key_backend: InitKeyBackend,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;

    // Generate config.
    let mut config = NodeConfig::default_for(name);
    config.agent.title = Some(format!("{name} Agent"));
    config.agent.description = Some(format!("An AgentSwarm agent named {name}"));
    if let (Some(provider), Some(model)) = (provider, model) {
        config.agent.model = Some(config::ModelConfig {
            provider,
            model,
            api_key: None,
            base_url: None,
        });
    }
    config.storage = init_storage_config(name, key_backend);

    let config_path = dir.join("agent.toml");
    config.to_file(&config_path)?;
    println!("Created configuration: {}", config_path.display());

    let key_storage = init_key_generation_storage(name, dir, key_backend);
    let key_manager = node::load_or_create_key_manager(&key_storage, name).await?;
    let did = agentswarm_did::method::DidP2p::new().create(key_manager.keypair()?)?;
    println!("Generated DID: {did}");
    match key_backend {
        InitKeyBackend::File => {
            let key_path = key_storage.key_path.as_ref().expect("file key path");
            println!("Saved key: {}", key_path.display());
        }
        InitKeyBackend::Keychain => {
            println!(
                "Saved key in keychain: service={}, account={}",
                key_storage
                    .keychain_service
                    .as_deref()
                    .unwrap_or("agentswarm"),
                key_storage
                    .keychain_account
                    .as_deref()
                    .unwrap_or("agentswarm-node")
            );
        }
    }

    println!("\nTo start your agent, run:");
    println!("  agentswarm run --config {}", config_path.display());

    Ok(())
}

fn default_init_key_backend() -> InitKeyBackend {
    if cfg!(target_os = "macos") {
        InitKeyBackend::Keychain
    } else {
        InitKeyBackend::File
    }
}

fn init_storage_config(name: &str, key_backend: InitKeyBackend) -> config::StorageConfig {
    let mut storage = config::StorageConfig {
        db_path: Some(PathBuf::from("data").join("tasks.db")),
        ..Default::default()
    };
    match key_backend {
        InitKeyBackend::File => {
            storage.key_backend = config::KeyBackend::File;
            storage.key_path = Some(PathBuf::from("keys").join("did.pem"));
        }
        InitKeyBackend::Keychain => {
            storage.key_backend = config::KeyBackend::Keychain;
            storage.keychain_service = Some("agentswarm".to_string());
            storage.keychain_account =
                Some(format!("agentswarm-node:{}", safe_agent_key_name(name)));
        }
    }
    storage
}

fn init_key_generation_storage(
    name: &str,
    dir: &std::path::Path,
    key_backend: InitKeyBackend,
) -> config::StorageConfig {
    let mut storage = init_storage_config(name, key_backend);
    if key_backend == InitKeyBackend::File {
        storage.key_path = Some(dir.join("keys").join("did.pem"));
    }
    storage
}

fn run_conformance_report(include_release: bool) -> anyhow::Result<()> {
    let report = if include_release {
        serde_json::to_value(agentswarm_runtime::conformance::release_readiness_report())?
    } else {
        serde_json::to_value(agentswarm_runtime::conformance::harness_capability_matrix())?
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

async fn run_node(config_path: &std::path::Path) -> anyhow::Result<()> {
    // Initialize tracing.
    let config = NodeConfig::from_file(config_path)?;
    validate_node_runtime_config(&config)?;
    let log_level = config.tracing.log_level.clone();
    let json = config.tracing.json;
    let subscriber =
        tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::new(&log_level));
    if json {
        subscriber.json().init();
    } else {
        subscriber.init();
    }

    info!(config = %config_path.display(), "starting agentswarm node");

    // Load DID identity.
    let key_manager = node::load_or_create_key_manager(&config.storage, &config.agent.name).await?;
    let did = agentswarm_did::method::DidP2p::new().create(key_manager.keypair()?)?;
    info!(%did, "loaded identity");

    // Start node.
    let node = node::Node::new(config, &key_manager).await?;
    node.run().await?;

    Ok(())
}

async fn run_node_check(config_path: &std::path::Path) -> anyhow::Result<()> {
    let report = build_node_check_report(config_path).await?;
    print_json(&report)
}

async fn run_node_smoke(config_path: &std::path::Path) -> anyhow::Result<()> {
    let report = build_node_smoke_report(config_path).await?;
    print_json(&report)
}

async fn run_node_two_node_smoke(config_path: &std::path::Path) -> anyhow::Result<()> {
    let report = build_node_two_node_smoke_report(config_path).await?;
    print_json(&report)
}

async fn build_node_check_report(
    config_path: &std::path::Path,
) -> anyhow::Result<serde_json::Value> {
    let config = NodeConfig::from_file(config_path)?;
    validate_node_runtime_config(&config)?;
    let key_manager = node::load_or_create_key_manager(&config.storage, &config.agent.name).await?;
    let did = agentswarm_did::method::DidP2p::new().create(key_manager.keypair()?)?;
    let peer_id = key_manager.peer_id()?.to_string();
    let listen_addrs = config
        .network
        .listen_addrs
        .iter()
        .map(|addr| format!("{addr}/p2p/{peer_id}"))
        .collect::<Vec<_>>();
    let agent_card = node::build_agent_card(&config, &did);
    let publication =
        node::agent_publication_manifest(&did, &agent_card, &config.network.topic_namespace)?;
    let registry_state_dir = node_registry_state_dir(config_path);
    let registry = agentswarm_registry::AgentRegistry::open(&registry_state_dir).await?;
    let registry_records = registry
        .list_agents()
        .await
        .map_err(|error| anyhow::anyhow!("list registry agents: {error}"))?;

    Ok(serde_json::json!({
        "ready": true,
        "mode": "local_runnable_node_check",
        "config": config_path,
        "agent": {
            "name": config.agent.name,
            "title": config.agent.title,
            "skills": config.agent.skills,
            "toolCount": config.agent.tools.len(),
        },
        "identity": {
            "did": did,
            "peerId": peer_id,
            "keyBackend": config.storage.key_backend,
            "keyPath": config.storage.key_path,
            "keychainService": config.storage.keychain_service,
            "keychainAccount": config.storage.keychain_account,
        },
        "storage": {
            "dbPath": config.storage.db_path,
        },
        "auth": {
            "ingressUcanRequired": config.auth.require_ucan,
            "unauthenticatedIngress": !config.auth.require_ucan,
        },
        "registry": {
            "stateDir": registry_state_dir,
            "agentCount": registry_records.len(),
            "aliases": registry_records
                .iter()
                .map(|record| record.identity.name.clone())
                .collect::<Vec<_>>(),
        },
        "publication": {
            "shapeReady": true,
            "dhtEnabled": config.network.enable_dht,
            "gossipTopic": publication.agent_card_topic,
            "didDocumentKey": publication.did_document_key,
            "agentCardKey": publication.agent_card_key,
            "agentCardBytes": publication.agent_card_bytes,
        },
        "network": {
            "listenAddrs": listen_addrs,
            "bootstrapPeers": config.network.bootstrap_peers,
            "enableMdns": config.network.enable_mdns,
            "enableDht": config.network.enable_dht,
            "topicNamespace": config.network.topic_namespace,
            "allowPrivateAddrs": config.network.allow_private_addrs,
        },
        "scope": {
            "runnableNodeReady": true,
            "crossNodeDelegation": false,
            "note": "readiness check validates local config and identity only; it does not claim remote task delegation",
        }
    }))
}

async fn build_node_two_node_smoke_report(
    config_path: &std::path::Path,
) -> anyhow::Result<serde_json::Value> {
    let publisher_config = NodeConfig::from_file(config_path)?;
    validate_node_runtime_config(&publisher_config)?;
    if !publisher_config.network.enable_dht {
        anyhow::bail!("`agentswarm run --smoke --two-node` requires `network.enable_dht = true`");
    }
    if !publisher_config.network.allow_private_addrs {
        anyhow::bail!(
            "`agentswarm run --smoke --two-node` uses loopback peers and requires `network.allow_private_addrs = true`"
        );
    }

    let publisher_key_manager =
        node::load_or_create_key_manager(&publisher_config.storage, &publisher_config.agent.name)
            .await?;
    let publisher_did =
        agentswarm_did::method::DidP2p::new().create(publisher_key_manager.keypair()?)?;
    let publisher = node::Node::new(publisher_config.clone(), &publisher_key_manager).await?;

    let verifier_key_path = two_node_smoke_temp_key_path(&publisher_config.agent.name);
    let verifier_storage = config::StorageConfig {
        key_path: Some(verifier_key_path),
        ..Default::default()
    };
    let verifier_key_manager =
        node::load_or_create_key_manager(&verifier_storage, "two-node-verifier").await?;
    let verifier_did =
        agentswarm_did::method::DidP2p::new().create(verifier_key_manager.keypair()?)?;
    let mut verifier_config = NodeConfig::default_for("two-node-verifier");
    verifier_config.storage = verifier_storage;
    verifier_config.network.listen_addrs = vec!["/ip4/127.0.0.1/tcp/0".to_string()];
    verifier_config.network.enable_mdns = false;
    verifier_config.network.enable_dht = true;
    verifier_config.network.allow_private_addrs = true;
    verifier_config.network.topic_namespace = publisher_config.network.topic_namespace.clone();
    let verifier = node::Node::new(verifier_config, &verifier_key_manager).await?;

    let result = async {
        let publisher_runtime_addrs = wait_for_runtime_listen_addrs(&publisher).await;
        let verifier_runtime_addrs = wait_for_runtime_listen_addrs(&verifier).await;
        let publisher_peer_id = publisher.swarm.local_peer_id();
        let verifier_peer_id = verifier.swarm.local_peer_id();
        let dial_addr = publisher_runtime_addrs
            .first()
            .ok_or_else(|| anyhow::anyhow!("publisher did not bind a listen address"))?;
        let dial_addr = format!("{dial_addr}/p2p/{publisher_peer_id}").parse()?;

        verifier.swarm.dial(dial_addr).await?;
        let connected =
            wait_for_peer_connection(&verifier.swarm, &publisher_peer_id, Duration::from_secs(5))
                .await;

        let publication = publisher.publish_identity_metadata().await?;
        let did_document_bytes = wait_for_dht_record(
            &verifier.swarm,
            publication.did_document_key.as_bytes(),
            Duration::from_secs(5),
        )
        .await?;
        let agent_card_bytes = wait_for_dht_record(
            &verifier.swarm,
            publication.agent_card_key.as_bytes(),
            Duration::from_secs(5),
        )
        .await?;
        let did_document = did_document_bytes
            .as_ref()
            .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes))
            .transpose()?;
        let agent_card = agent_card_bytes
            .as_ref()
            .map(|bytes| serde_json::from_slice::<agentswarm_proto::agent_card::AgentCard>(bytes))
            .transpose()?;

        let remote_response = send_rpc_with_publisher_responder(
            &verifier.swarm,
            publisher_peer_id,
            publisher.swarm.clone(),
            publisher.executor.clone(),
            agentswarm_proto::jsonrpc::JsonRpcRequest::new(
                1_i64,
                agentswarm_proto::method::A2AMethod::GetExtendedAgentCard,
                None,
            ),
        )
        .await?;

        let unauthenticated_error_code = remote_response.error.as_ref().map(|error| error.code);
        let unauthenticated_error_message = remote_response
            .error
            .as_ref()
            .map(|error| error.message.clone());
        let unauthenticated_request_rejected = unauthenticated_error_code
            == Some(agentswarm_proto::jsonrpc::error_codes::AUTH_REQUIRED);
        let task_resource = format!("a2a://{publisher_did}/tasks");
        let wrong_scope_ucan = issue_smoke_ucan(
            &publisher_key_manager,
            &publisher_did,
            &publisher_did,
            vec![task_capability(&publisher_did, "a2a/read")],
        )?;
        let smoke_nonce = two_node_smoke_nonce();
        let task_id = format!("two-node-smoke-task-{smoke_nonce}");
        let wrong_scope_response = send_rpc_with_publisher_responder(
            &verifier.swarm,
            publisher_peer_id,
            publisher.swarm.clone(),
            publisher.executor.clone(),
            agentswarm_proto::jsonrpc::JsonRpcRequest::with_ucan(
                2_i64,
                agentswarm_proto::method::A2AMethod::SendMessage,
                Some(serde_json::to_value(smoke_send_message_request(&task_id)?)?),
                wrong_scope_ucan,
            ),
        )
        .await?;
        let wrong_scope_error_code = wrong_scope_response.error.as_ref().map(|error| error.code);
        let wrong_scope_error_message = wrong_scope_response
            .error
            .as_ref()
            .map(|error| error.message.clone());
        let wrong_scope_rejected =
            wrong_scope_error_code == Some(agentswarm_proto::jsonrpc::error_codes::AUTH_INVALID);

        let task_ucan = issue_smoke_ucan(
            &publisher_key_manager,
            &publisher_did,
            &publisher_did,
            vec![
                task_capability(&publisher_did, "a2a/invoke"),
                task_capability(&publisher_did, "a2a/read"),
            ],
        )?;
        let send_response = send_rpc_with_publisher_responder(
            &verifier.swarm,
            publisher_peer_id,
            publisher.swarm.clone(),
            publisher.executor.clone(),
            agentswarm_proto::jsonrpc::JsonRpcRequest::with_ucan(
                3_i64,
                agentswarm_proto::method::A2AMethod::SendMessage,
                Some(serde_json::to_value(smoke_send_message_request(&task_id)?)?),
                task_ucan.clone(),
            ),
        )
        .await?;
        let send_task = send_response
            .result
            .as_ref()
            .map(|value| serde_json::from_value::<agentswarm_proto::task::Task>(value.clone()))
            .transpose()?;
        let get_response = send_rpc_with_publisher_responder(
            &verifier.swarm,
            publisher_peer_id,
            publisher.swarm.clone(),
            publisher.executor.clone(),
            agentswarm_proto::jsonrpc::JsonRpcRequest::with_ucan(
                4_i64,
                agentswarm_proto::method::A2AMethod::GetTask,
                Some(serde_json::json!({
                    "id": task_id,
                    "historyLength": 10,
                })),
                task_ucan,
            ),
        )
        .await?;
        let get_task = get_response
            .result
            .as_ref()
            .map(|value| serde_json::from_value::<agentswarm_proto::task::Task>(value.clone()))
            .transpose()?;
        let fetched_state = get_task
            .as_ref()
            .map(|task| serde_json::to_value(task.status.state))
            .transpose()?;
        let streaming_task_id = format!("two-node-smoke-streaming-task-{smoke_nonce}");
        let streaming_ucan = issue_smoke_ucan(
            &publisher_key_manager,
            &publisher_did,
            &publisher_did,
            vec![
                task_capability(&publisher_did, "a2a/invoke"),
                task_capability(&publisher_did, "a2a/read"),
            ],
        )?;
        let streaming_response = send_rpc_with_publisher_responder(
            &verifier.swarm,
            publisher_peer_id,
            publisher.swarm.clone(),
            publisher.executor.clone(),
            agentswarm_proto::jsonrpc::JsonRpcRequest::with_ucan(
                6_i64,
                agentswarm_proto::method::A2AMethod::SendStreamingMessage,
                Some(serde_json::to_value(smoke_send_message_request(&streaming_task_id)?)?),
                streaming_ucan,
            ),
        )
        .await?;
        let streaming_task = streaming_response
            .result
            .as_ref()
            .map(|value| serde_json::from_value::<agentswarm_proto::task::Task>(value.clone()))
            .transpose()?;
        let streaming_state = streaming_task
            .as_ref()
            .map(|task| serde_json::to_value(task.status.state))
            .transpose()?;
        let task_events_topic = format!(
            "/{}/{}",
            publisher_config.network.topic_namespace,
            agentswarm_net::behaviour::topics::TASKS
        );
        let streaming_status_events = wait_for_task_status_events(
            &verifier.swarm,
            &task_events_topic,
            &streaming_task_id,
            &[
                agentswarm_proto::task::TaskState::Working,
                agentswarm_proto::task::TaskState::Completed,
            ],
            Duration::from_secs(5),
        )
        .await?;
        let streaming_status_event_states = streaming_status_events
            .iter()
            .map(|event| serde_json::to_value(event.status.state))
            .collect::<Result<Vec<_>, _>>()?;
        let expired_ucan = UcanBuilder::new(&publisher_did, &publisher_did)
            .expires_at(0)
            .capabilities(vec![task_capability(&publisher_did, "a2a/read")])
            .sign(publisher_key_manager.keypair()?)?
            .encode()?;
        let expired_ucan_response = send_rpc_with_publisher_responder(
            &verifier.swarm,
            publisher_peer_id,
            publisher.swarm.clone(),
            publisher.executor.clone(),
            agentswarm_proto::jsonrpc::JsonRpcRequest::with_ucan(
                7_i64,
                agentswarm_proto::method::A2AMethod::GetTask,
                Some(serde_json::json!({
                    "id": task_id,
                    "historyLength": 10,
                })),
                expired_ucan,
            ),
        )
        .await?;
        let expired_ucan_error_code = expired_ucan_response
            .error
            .as_ref()
            .map(|error| error.code);
        let expired_ucan_error_message = expired_ucan_response
            .error
            .as_ref()
            .map(|error| error.message.clone());
        let expired_ucan_rejected =
            expired_ucan_error_code == Some(agentswarm_proto::jsonrpc::error_codes::AUTH_INVALID);
        let missing_task_id = format!("missing-two-node-smoke-task-{smoke_nonce}");
        let missing_task_ucan = issue_smoke_ucan(
            &publisher_key_manager,
            &publisher_did,
            &publisher_did,
            vec![task_capability(&publisher_did, "a2a/read")],
        )?;
        let missing_task_response = send_rpc_with_publisher_responder(
            &verifier.swarm,
            publisher_peer_id,
            publisher.swarm.clone(),
            publisher.executor.clone(),
            agentswarm_proto::jsonrpc::JsonRpcRequest::with_ucan(
                8_i64,
                agentswarm_proto::method::A2AMethod::GetTask,
                Some(serde_json::json!({
                    "id": missing_task_id,
                    "historyLength": 10,
                })),
                missing_task_ucan,
            ),
        )
        .await?;
        let missing_task_error_code = missing_task_response
            .error
            .as_ref()
            .map(|error| error.code);
        let missing_task_error_message = missing_task_response
            .error
            .as_ref()
            .map(|error| error.message.clone());
        let missing_task_rejected =
            missing_task_error_code == Some(agentswarm_proto::jsonrpc::error_codes::TASK_NOT_FOUND);
        let cancel_read_only_ucan = issue_smoke_ucan(
            &publisher_key_manager,
            &publisher_did,
            &publisher_did,
            vec![task_capability(&publisher_did, "a2a/read")],
        )?;
        let cancel_read_only_response = send_rpc_with_publisher_responder(
            &verifier.swarm,
            publisher_peer_id,
            publisher.swarm.clone(),
            publisher.executor.clone(),
            agentswarm_proto::jsonrpc::JsonRpcRequest::with_ucan(
                9_i64,
                agentswarm_proto::method::A2AMethod::CancelTask,
                Some(serde_json::json!({
                    "id": task_id,
                })),
                cancel_read_only_ucan,
            ),
        )
        .await?;
        let cancel_read_only_ucan_error_code = cancel_read_only_response
            .error
            .as_ref()
            .map(|error| error.code);
        let cancel_read_only_ucan_error_message = cancel_read_only_response
            .error
            .as_ref()
            .map(|error| error.message.clone());
        let cancel_read_only_ucan_rejected = cancel_read_only_ucan_error_code
            == Some(agentswarm_proto::jsonrpc::error_codes::AUTH_INVALID);
        let cancel_completed_ucan = issue_smoke_ucan(
            &publisher_key_manager,
            &publisher_did,
            &publisher_did,
            vec![task_capability(&publisher_did, "a2a/invoke")],
        )?;
        let cancel_completed_response = send_rpc_with_publisher_responder(
            &verifier.swarm,
            publisher_peer_id,
            publisher.swarm.clone(),
            publisher.executor.clone(),
            agentswarm_proto::jsonrpc::JsonRpcRequest::with_ucan(
                10_i64,
                agentswarm_proto::method::A2AMethod::CancelTask,
                Some(serde_json::json!({
                    "id": task_id,
                })),
                cancel_completed_ucan,
            ),
        )
        .await?;
        let cancel_completed_task_error_code = cancel_completed_response
            .error
            .as_ref()
            .map(|error| error.code);
        let cancel_completed_task_error_message = cancel_completed_response
            .error
            .as_ref()
            .map(|error| error.message.clone());
        let cancel_completed_task_rejected = cancel_completed_task_error_code
            == Some(agentswarm_proto::jsonrpc::error_codes::INVALID_STATE_TRANSITION);
        publisher.swarm.shutdown().await?;
        let restarted_publisher = node::Node::new(publisher_config.clone(), &publisher_key_manager).await?;
        let restarted_publisher_runtime_addrs =
            wait_for_runtime_listen_addrs(&restarted_publisher).await;
        let restarted_publisher_peer_id = restarted_publisher.swarm.local_peer_id();
        let restarted_dial_addr = restarted_publisher_runtime_addrs
            .first()
            .ok_or_else(|| anyhow::anyhow!("restarted publisher did not bind a listen address"))?;
        let restarted_dial_addr =
            format!("{restarted_dial_addr}/p2p/{restarted_publisher_peer_id}").parse()?;
        verifier.swarm.dial(restarted_dial_addr).await?;
        let restarted_connected = wait_for_peer_connection(
            &verifier.swarm,
            &restarted_publisher_peer_id,
            Duration::from_secs(5),
        )
        .await;
        let restart_read_ucan = issue_smoke_ucan(
            &publisher_key_manager,
            &publisher_did,
            &publisher_did,
            vec![task_capability(&publisher_did, "a2a/read")],
        )?;
        let restarted_get_response = send_rpc_with_publisher_responder(
            &verifier.swarm,
            restarted_publisher_peer_id,
            restarted_publisher.swarm.clone(),
            restarted_publisher.executor.clone(),
            agentswarm_proto::jsonrpc::JsonRpcRequest::with_ucan(
                5_i64,
                agentswarm_proto::method::A2AMethod::GetTask,
                Some(serde_json::json!({
                    "id": task_id,
                    "historyLength": 10,
                })),
                restart_read_ucan,
            ),
        )
        .await?;
        let restarted_get_task = restarted_get_response
            .result
            .as_ref()
            .map(|value| serde_json::from_value::<agentswarm_proto::task::Task>(value.clone()))
            .transpose()?;
        let restarted_fetched_state = restarted_get_task
            .as_ref()
            .map(|task| serde_json::to_value(task.status.state))
            .transpose()?;
        restarted_publisher.swarm.shutdown().await?;

        Ok::<serde_json::Value, anyhow::Error>(serde_json::json!({
            "ready": true,
            "mode": "two_node_discovery_auth_smoke",
            "config": config_path,
            "lifecycle": {
                "publisherStarted": true,
                "verifierStarted": true,
                "publisherStopped": true,
                "publisherRestarted": true,
                "restartedPublisherStopped": true,
                "verifierStopped": true,
            },
            "identity": {
                "publisherDid": publisher_did,
                "publisherPeerId": publisher_peer_id.to_string(),
                "verifierDid": verifier_did,
                "verifierPeerId": verifier_peer_id.to_string(),
            },
            "network": {
                "publisherRuntimeListenAddrs": publisher_runtime_addrs,
                "verifierRuntimeListenAddrs": verifier_runtime_addrs,
                "topicNamespace": publisher_config.network.topic_namespace,
                "allowPrivateAddrs": publisher_config.network.allow_private_addrs,
            },
            "publication": {
                "shapeReady": true,
                "gossipTopic": publication.agent_card_topic,
                "didDocumentKey": publication.did_document_key,
                "agentCardKey": publication.agent_card_key,
                "agentCardBytes": publication.agent_card_bytes,
            },
            "discovery": {
                "connected": connected,
                "didDocumentRetrieved": did_document.is_some(),
                "agentCardRetrieved": agent_card.is_some(),
                "retrievedDidDocumentId": did_document
                    .as_ref()
                    .and_then(|document| document.get("id"))
                    .and_then(serde_json::Value::as_str),
                "retrievedAgentCardDid": agent_card.as_ref().map(|card| card.did.clone()),
            },
            "remoteRpc": {
                "method": "GetExtendedAgentCard",
                "unauthenticatedRequestRejected": unauthenticated_request_rejected,
                "unauthenticatedErrorCode": unauthenticated_error_code,
                "unauthenticatedErrorMessage": unauthenticated_error_message,
                "wrongScopeRejected": wrong_scope_rejected,
                "wrongScopeErrorCode": wrong_scope_error_code,
                "wrongScopeErrorMessage": wrong_scope_error_message,
            },
            "authorizedTask": {
                "resource": task_resource,
                "taskId": task_id,
                "sendMessageSucceeded": send_response.error.is_none() && send_task.is_some(),
                "getTaskSucceeded": get_response.error.is_none() && get_task.is_some(),
                "sendErrorCode": send_response.error.as_ref().map(|error| error.code),
                "getErrorCode": get_response.error.as_ref().map(|error| error.code),
                "taskState": fetched_state,
                "historyLength": get_task.as_ref().map(|task| task.history.len()),
                "issuerDid": publisher_did,
                "audienceDid": publisher_did,
            },
            "remoteStreaming": {
                "method": "SendStreamingMessage",
                "mode": "request_response_compat",
                "taskId": streaming_task_id,
                "sendStreamingSucceeded": streaming_response.error.is_none() && streaming_task.is_some(),
                "sendStreamingErrorCode": streaming_response.error.as_ref().map(|error| error.code),
                "taskState": streaming_state,
                "historyLength": streaming_task.as_ref().map(|task| task.history.len()),
                "eventsTopic": task_events_topic,
                "statusEventCount": streaming_status_events.len(),
                "statusEventStates": streaming_status_event_states,
                "incrementalEventsSupported": streaming_status_events.len() >= 2,
                "note": "message/stream still returns the final Task over request-response, but task status updates are also published as incremental GossipSub events on the task topic",
            },
            "failureSemantics": {
                "expiredUcanRejected": expired_ucan_rejected,
                "expiredUcanErrorCode": expired_ucan_error_code,
                "expiredUcanErrorMessage": expired_ucan_error_message,
                "missingTaskId": missing_task_id,
                "missingTaskRejected": missing_task_rejected,
                "missingTaskErrorCode": missing_task_error_code,
                "missingTaskErrorMessage": missing_task_error_message,
                "cancelReadOnlyUcanRejected": cancel_read_only_ucan_rejected,
                "cancelReadOnlyUcanErrorCode": cancel_read_only_ucan_error_code,
                "cancelReadOnlyUcanErrorMessage": cancel_read_only_ucan_error_message,
                "cancelCompletedTaskRejected": cancel_completed_task_rejected,
                "cancelCompletedTaskErrorCode": cancel_completed_task_error_code,
                "cancelCompletedTaskErrorMessage": cancel_completed_task_error_message,
            },
            "restartPersistence": {
                "publisherRestarted": true,
                "connectedAfterRestart": restarted_connected,
                "publisherPeerIdStable": restarted_publisher_peer_id == publisher_peer_id,
                "runtimeListenAddrsAfterRestart": restarted_publisher_runtime_addrs,
                "getTaskAfterRestartSucceeded": restarted_get_response.error.is_none() && restarted_get_task.is_some(),
                "getTaskAfterRestartErrorCode": restarted_get_response.error.as_ref().map(|error| error.code),
                "taskStateAfterRestart": restarted_fetched_state,
                "historyLengthAfterRestart": restarted_get_task.as_ref().map(|task| task.history.len()),
            },
            "scope": {
                "crossNodeDiscovery": did_document.is_some() && agent_card.is_some(),
                "crossNodeTaskLifecycle": get_task.is_some(),
                "crossNodeStreamingCompatibility": streaming_task.is_some(),
                "crossNodeIncrementalStreamingEvents": streaming_status_events.len() >= 2,
                "crossNodeRestartPersistence": restarted_get_task.is_some(),
                "crossNodeFailureSemantics": expired_ucan_rejected
                    && missing_task_rejected
                    && cancel_read_only_ucan_rejected
                    && cancel_completed_task_rejected,
                "crossNodeDelegation": get_task.is_some(),
                "note": "two-node smoke proves peer dial, DHT DID/AgentCard retrieval, scoped UCAN rejection/acceptance, one authorized remote SendMessage/GetTask lifecycle, SendStreamingMessage plus incremental task status gossip events, expired-token, missing-task, cancel-auth, and invalid-state failure codes, and task retrieval after publisher restart; production failure-matrix breadth still requires separate gates",
            }
        }))
    }
    .await;

    let publisher_shutdown = publisher.swarm.shutdown().await;
    let verifier_shutdown = verifier.swarm.shutdown().await;
    let _ = publisher_shutdown;
    verifier_shutdown?;
    result
}

async fn build_node_smoke_report(
    config_path: &std::path::Path,
) -> anyhow::Result<serde_json::Value> {
    let config = NodeConfig::from_file(config_path)?;
    validate_node_runtime_config(&config)?;
    let key_manager = node::load_or_create_key_manager(&config.storage, &config.agent.name).await?;
    let did = agentswarm_did::method::DidP2p::new().create(key_manager.keypair()?)?;
    let peer_id = key_manager.peer_id()?.to_string();
    let node = node::Node::new(config.clone(), &key_manager).await?;

    let runtime_listen_addrs = wait_for_runtime_listen_addrs(&node).await;
    let advertised_listen_addrs = if runtime_listen_addrs.is_empty() {
        config
            .network
            .listen_addrs
            .iter()
            .map(|addr| format!("{addr}/p2p/{peer_id}"))
            .collect::<Vec<_>>()
    } else {
        runtime_listen_addrs
            .iter()
            .map(|addr| format!("{addr}/p2p/{peer_id}"))
            .collect::<Vec<_>>()
    };
    let publication = node.publish_identity_metadata().await?;
    let unauthenticated_response = node
        .executor
        .handle_request(agentswarm_proto::jsonrpc::JsonRpcRequest::new(
            1_i64,
            agentswarm_proto::method::A2AMethod::GetExtendedAgentCard,
            None,
        ))
        .await;
    let unauthenticated_error_code = unauthenticated_response
        .error
        .as_ref()
        .map(|error| error.code);
    let unauthenticated_error_message = unauthenticated_response
        .error
        .as_ref()
        .map(|error| error.message.clone());
    let unauthenticated_request_rejected = unauthenticated_error_code
        == Some(agentswarm_proto::jsonrpc::error_codes::AUTH_REQUIRED);
    let unauthenticated_request_allowed =
        unauthenticated_response.error.is_none() && unauthenticated_response.result.is_some();

    node.swarm.shutdown().await?;

    Ok(serde_json::json!({
        "ready": true,
        "mode": "local_runnable_node_smoke",
        "config": config_path,
        "lifecycle": {
            "started": true,
            "stopped": true,
        },
        "agent": {
            "name": config.agent.name,
            "title": config.agent.title,
            "skills": config.agent.skills,
            "toolCount": config.agent.tools.len(),
        },
        "identity": {
            "did": did,
            "peerId": peer_id,
            "keyBackend": config.storage.key_backend,
            "keyPath": config.storage.key_path,
            "keychainService": config.storage.keychain_service,
            "keychainAccount": config.storage.keychain_account,
        },
        "storage": {
            "dbPath": config.storage.db_path,
            "taskDbConfigured": config.storage.db_path.is_some(),
        },
        "auth": {
            "ingressUcanRequired": config.auth.require_ucan,
            "unauthenticatedRequestRejected": unauthenticated_request_rejected,
            "unauthenticatedRequestAllowed": unauthenticated_request_allowed,
            "unauthenticatedErrorCode": unauthenticated_error_code,
            "unauthenticatedErrorMessage": unauthenticated_error_message,
        },
        "publication": {
            "shapeReady": true,
            "dhtEnabled": config.network.enable_dht,
            "gossipTopic": publication.agent_card_topic,
            "didDocumentKey": publication.did_document_key,
            "agentCardKey": publication.agent_card_key,
            "agentCardBytes": publication.agent_card_bytes,
        },
        "network": {
            "runtimeListenAddrs": runtime_listen_addrs,
            "advertisedListenAddrs": advertised_listen_addrs,
            "bootstrapPeers": config.network.bootstrap_peers,
            "enableMdns": config.network.enable_mdns,
            "enableDht": config.network.enable_dht,
            "topicNamespace": config.network.topic_namespace,
            "allowPrivateAddrs": config.network.allow_private_addrs,
        },
        "scope": {
            "runnableNodeReady": true,
            "crossNodeDelegation": false,
            "note": "bounded smoke starts one local node, exercises inbound JSON-RPC auth posture, publishes local metadata shape, and shuts down; it does not claim remote task delegation",
        }
    }))
}

async fn wait_for_runtime_listen_addrs(node: &node::Node) -> Vec<String> {
    let started = std::time::Instant::now();
    loop {
        let addrs = node
            .swarm
            .listen_addrs()
            .await
            .into_iter()
            .map(|addr| addr.to_string())
            .collect::<Vec<_>>();
        if !addrs.is_empty() || started.elapsed() >= Duration::from_secs(2) {
            return addrs;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_for_peer_connection(
    swarm: &agentswarm_net::SwarmHandle,
    peer_id: &libp2p::PeerId,
    timeout: Duration,
) -> bool {
    let started = std::time::Instant::now();
    loop {
        if swarm.is_connected(peer_id) {
            return true;
        }
        if started.elapsed() >= timeout {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_for_dht_record(
    swarm: &agentswarm_net::SwarmHandle,
    key: &[u8],
    timeout: Duration,
) -> anyhow::Result<Option<Vec<u8>>> {
    let started = std::time::Instant::now();
    loop {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(None);
        }
        match tokio::time::timeout(remaining.min(Duration::from_secs(1)), swarm.dht_get(key.to_vec()))
            .await
        {
            Ok(Ok(Some(value))) => return Ok(Some(value)),
            Ok(Ok(None)) => {}
            Ok(Err(_)) | Err(_) => {}
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for_task_status_events(
    swarm: &agentswarm_net::SwarmHandle,
    topic: &str,
    task_id: &str,
    expected_states: &[agentswarm_proto::task::TaskState],
    timeout: Duration,
) -> anyhow::Result<Vec<agentswarm_proto::task::TaskStatusUpdateEvent>> {
    let deadline = std::time::Instant::now() + timeout;
    let mut events = Vec::new();
    while events.len() < expected_states.len() {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, swarm.recv_event()).await {
            Ok(Some(NetEvent::GossipMessage {
                topic: event_topic,
                data,
                ..
            })) if event_topic == topic => {
                let envelope: serde_json::Value = serde_json::from_slice(&data)?;
                if envelope.get("kind").and_then(serde_json::Value::as_str)
                    != Some("agentswarm.taskStatusUpdate")
                {
                    continue;
                }
                let Some(event_value) = envelope.get("event") else {
                    continue;
                };
                let event: agentswarm_proto::task::TaskStatusUpdateEvent =
                    serde_json::from_value(event_value.clone())?;
                if event.task_id == task_id
                    && expected_states
                        .get(events.len())
                        .is_some_and(|state| *state == event.status.state)
                {
                    events.push(event);
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => break,
        }
    }
    Ok(events)
}

async fn send_rpc_with_publisher_responder(
    verifier_swarm: &agentswarm_net::SwarmHandle,
    publisher_peer_id: libp2p::PeerId,
    publisher_swarm: std::sync::Arc<agentswarm_net::SwarmHandle>,
    publisher_executor: std::sync::Arc<agentswarm_runtime::executor::TaskExecutor>,
    request: agentswarm_proto::jsonrpc::JsonRpcRequest,
) -> anyhow::Result<agentswarm_proto::jsonrpc::JsonRpcResponse> {
    let responder = tokio::spawn(async move {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                anyhow::bail!("timed out waiting for inbound RPC");
            }
            match tokio::time::timeout(remaining, publisher_swarm.recv_event()).await {
                Ok(Some(NetEvent::InboundRpc {
                    request, channel, ..
                })) => {
                    let response = publisher_executor.handle_request(request).await;
                    publisher_swarm.respond_rpc(channel, response).await?;
                    return Ok::<(), anyhow::Error>(());
                }
                Ok(Some(_)) => {}
                Ok(None) => anyhow::bail!("publisher swarm stopped before inbound RPC"),
                Err(_) => anyhow::bail!("timed out waiting for inbound RPC"),
            }
        }
    });

    let response = tokio::time::timeout(
        Duration::from_secs(5),
        verifier_swarm.send_rpc(publisher_peer_id, request),
    )
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for remote RPC response"))??;
    tokio::time::timeout(Duration::from_secs(5), responder)
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for publisher responder"))???;
    Ok(response)
}

fn task_capability(did: &str, action: &str) -> Capability {
    Capability {
        with: format!("a2a://{did}/tasks"),
        can: action.to_string(),
        nb: None,
    }
}

fn issue_smoke_ucan(
    issuer: &dyn KeyManager,
    issuer_did: &str,
    audience_did: &str,
    capabilities: Vec<Capability>,
) -> anyhow::Result<String> {
    Ok(UcanBuilder::new(issuer_did, audience_did)
        .with_lifetime_hours(1)
        .capabilities(capabilities)
        .sign(issuer.keypair()?)?
        .encode()?)
}

fn smoke_send_message_request(
    task_id: &str,
) -> anyhow::Result<agentswarm_proto::request::SendMessageRequest> {
    let mut message = agentswarm_proto::message::Message::new(
        agentswarm_proto::message::Role::User,
        vec![agentswarm_proto::part::Part::Text {
            text: "AgentSwarm two-node authorized task smoke".to_string(),
            metadata: None,
        }],
    );
    message.task_id = Some(task_id.to_string());
    message.context_id = Some("two-node-smoke".to_string());
    Ok(agentswarm_proto::request::SendMessageRequest {
        message,
        configuration: Some(agentswarm_proto::request::SendMessageConfiguration {
            accepted_output_modes: Some(vec!["text".to_string()]),
            task_push_notification_config: None,
            history_length: Some(10),
            return_immediately: false,
        }),
        metadata: Some(serde_json::json!({
            "kind": "agentswarm.twoNodeAuthorizedTaskSmoke",
        })),
    })
}

fn two_node_smoke_temp_key_path(label: &str) -> PathBuf {
    std::env::temp_dir()
        .join(format!(
            "agentswarm-two-node-smoke-{}-{}",
            safe_agent_key_name(label),
            std::process::id()
        ))
        .join("verifier-did.pem")
}

fn two_node_smoke_nonce() -> String {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    since_epoch.as_nanos().to_string()
}

fn validate_node_runtime_config(config: &NodeConfig) -> anyhow::Result<()> {
    if config.agent.tools.is_empty() {
        return Ok(());
    }
    let names = config
        .agent
        .tools
        .iter()
        .map(configured_tool_name)
        .collect::<Vec<_>>()
        .join(", ");
    anyhow::bail!(
        "unsupported configured tools for `agentswarm run`: {names}. Tool execution from agent.toml is not wired yet; remove these tools or use MCP/harness tools explicitly."
    )
}

fn configured_tool_name(tool: &config::ToolConfig) -> String {
    match tool {
        config::ToolConfig::Shell { name, .. } => format!("shell:{name}"),
        config::ToolConfig::ReadFile { name } => format!("read_file:{name}"),
        config::ToolConfig::Http { name, .. } => format!("http:{name}"),
    }
}

fn node_registry_state_dir(config_path: &std::path::Path) -> PathBuf {
    config_path
        .parent()
        .map(|parent| parent.join(".agentswarm"))
        .unwrap_or_else(|| PathBuf::from(".agentswarm"))
}

async fn show_identity(config_path: &std::path::Path) -> anyhow::Result<()> {
    let config = NodeConfig::from_file(config_path)?;
    let key_manager = node::load_or_create_key_manager(&config.storage, &config.agent.name).await?;
    let did = agentswarm_did::method::DidP2p::new().create(key_manager.keypair()?)?;
    let peer_id = key_manager.peer_id()?;

    println!("DID:      {did}");
    println!("PeerId:   {peer_id}");

    // Print multiaddrs from config.
    for addr in &config.network.listen_addrs {
        println!("Listen:   {addr}/p2p/{peer_id}");
    }

    Ok(())
}

async fn run_opencode(base_url: String, command: OpenCodeCommand) -> anyhow::Result<()> {
    let client = OpenCodeClient::new(&base_url)?;

    match command {
        OpenCodeCommand::Health => print_json(&client.health().await?),
        OpenCodeCommand::Delegate(args) => run_opencode_delegate(&base_url, args).await,
        OpenCodeCommand::Start(args) => {
            let workspace = absolute_path(&args.workspace)?;
            let title = args.title.unwrap_or_else(|| args.name.clone());
            let session = client
                .create_session(OpenCodeCreateSession {
                    parent_id: None,
                    title: Some(title.clone()),
                    permission: parse_json_opt(args.permission)?,
                    workspace_id: args.workspace_id,
                })
                .await?;
            let identity =
                load_or_create_local_agent_identity(&args.state.state, &args.name).await?;
            let runtime = opencode_runtime_binding(
                &identity,
                &session.id,
                &workspace,
                serde_json::json!({
                    "harness": "opencode",
                    "opencode": session,
                }),
            );
            let stored = StoredOpenCodeAgent {
                identity,
                runtime,
                title: Some(title),
                agent: None,
                model: None,
                last_user_message_id: None,
                last_assistant_message_id: None,
                metadata: serde_json::Value::Null,
            };
            let state = OpenCodeSessionState {
                version: 1,
                name: args.name,
                workspace,
                base_url: base_url.clone(),
                team: stored,
                agents: BTreeMap::new(),
            };
            save_opencode_session(&args.state.state, &state)?;
            print_json(&serde_json::json!({
                "state": args.state.state,
                "session": state,
            }))
        }
        OpenCodeCommand::Attach(args) => {
            let existing = load_opencode_session_opt(&args.state.state)?;
            let attach_as_team = args.team || existing.is_none();
            let workspace = if attach_as_team {
                absolute_path(&args.workspace)?
            } else {
                existing
                    .as_ref()
                    .map(|state| state.workspace.clone())
                    .unwrap_or(absolute_path(&args.workspace)?)
            };
            let remote = client.get_session(&args.session_id).await?;
            let identity = if let Some(identity) =
                existing_opencode_identity(existing.as_ref(), &args.name, attach_as_team)
            {
                identity.clone()
            } else {
                load_or_create_local_agent_identity(&args.state.state, &args.name).await?
            };
            let runtime = opencode_runtime_binding(
                &identity,
                &remote.id,
                &workspace,
                serde_json::json!({
                    "harness": "opencode",
                    "attached": true,
                    "opencode": remote,
                }),
            );
            let stored = StoredOpenCodeAgent {
                identity,
                runtime,
                title: args.title.clone().or(Some(remote.title.clone())),
                agent: args.agent.clone(),
                model: model_ref(args.provider_id, args.model_id),
                last_user_message_id: None,
                last_assistant_message_id: None,
                metadata: serde_json::Value::Null,
            };
            let mut state = existing.unwrap_or_else(|| OpenCodeSessionState {
                version: 1,
                name: args.name.clone(),
                workspace: workspace.clone(),
                base_url: base_url.clone(),
                team: stored.clone(),
                agents: BTreeMap::new(),
            });
            state.base_url = base_url.clone();
            if attach_as_team {
                state.name = args.name.clone();
                state.workspace = workspace;
                state.team = stored.clone();
                state.agents.remove(&args.name);
            } else {
                state.agents.insert(args.name.clone(), stored.clone());
            }
            save_opencode_session(&args.state.state, &state)?;
            print_json(&serde_json::json!({
                "state": args.state.state,
                "attachedAs": if attach_as_team { "team" } else { "agent" },
                "name": args.name,
                "session": stored,
            }))
        }
        OpenCodeCommand::CreateTeam {
            name,
            title,
            workspace_id,
            permission,
        } => {
            let session = client
                .create_session(OpenCodeCreateSession {
                    parent_id: None,
                    title: Some(title.unwrap_or(name)),
                    permission: parse_json_opt(permission)?,
                    workspace_id,
                })
                .await?;
            print_json(&session)
        }
        OpenCodeCommand::Spawn {
            state,
            parent_session_id,
            name,
            agent,
            prompt,
            no_reply,
            provider_id,
            model_id,
            permission,
            stream,
            stream_directory,
            stream_timeout_ms,
            raw_events,
        } => {
            let mut persisted = load_opencode_session_opt(&state.state)?;
            let model = model_ref(provider_id.clone(), model_id.clone());
            let parent_session_id = parent_session_id
                .or_else(|| {
                    persisted
                        .as_ref()
                        .map(|session| session.team.session_id().to_string())
                })
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "no parent session supplied; run `agentswarm opencode start <name>` or pass --parent-session-id"
                    )
                })?;
            let session = client
                .create_session(OpenCodeCreateSession {
                    parent_id: Some(parent_session_id.clone()),
                    title: Some(format!("{name} (@opencode worker)")),
                    permission: parse_json_opt(permission)?,
                    workspace_id: None,
                })
                .await?;

            let identity = if let Some(identity) = persisted
                .as_ref()
                .and_then(|state| state.agents.get(&name))
                .map(|agent| agent.identity.clone())
            {
                identity
            } else {
                load_or_create_local_agent_identity(&state.state, &name).await?
            };
            let workspace = persisted
                .as_ref()
                .map(|state| state.workspace.as_path())
                .unwrap_or_else(|| Path::new("."));
            let runtime = opencode_runtime_binding(
                &identity,
                &session.id,
                workspace,
                serde_json::json!({
                    "harness": "opencode",
                    "parentSessionId": parent_session_id,
                    "opencode": session,
                }),
            );
            let mut stored = StoredOpenCodeAgent {
                identity,
                runtime,
                title: Some(format!("{name} (@opencode worker)")),
                agent: agent.clone(),
                model: model.clone(),
                last_user_message_id: None,
                last_assistant_message_id: None,
                metadata: serde_json::Value::Null,
            };
            if let Some(prompt_text) = prompt {
                let stream_directory =
                    opencode_stream_directory(stream_directory, persisted.as_ref())?;
                let stream_result = send_opencode_prompt(
                    &client,
                    stored.session_id(),
                    OpenCodeSendRequest {
                        message: prompt_text,
                        agent,
                        interrupt: false,
                        no_reply,
                        model,
                        stream,
                        stream_directory,
                        stream_timeout: Duration::from_millis(stream_timeout_ms),
                        raw_events,
                        print_stream: true,
                    },
                )
                .await?;
                stored.record_stream_result(stream_result.as_ref());
            }

            if let Some(persisted) = persisted.as_mut() {
                persisted.agents.insert(name.clone(), stored.clone());
                save_opencode_session(&state.state, persisted)?;
            }

            print_json(&serde_json::json!({
                "state": persisted.as_ref().map(|_| state.state),
                "agent": name,
                "session": stored,
            }))
        }
        OpenCodeCommand::Send {
            state,
            session_id,
            message,
            agent,
            interrupt,
            no_reply,
            provider_id,
            model_id,
            stream,
            stream_directory,
            stream_timeout_ms,
            raw_events,
        } => {
            let mut persisted = load_opencode_session_opt(&state.state)?;
            let resolved = resolve_opencode_target_id(persisted.as_ref(), &session_id);
            let defaults = persisted
                .as_ref()
                .and_then(|session| opencode_target_session(session, &session_id));
            let agent = agent.or_else(|| defaults.and_then(|session| session.agent.clone()));
            let model = model_ref(provider_id, model_id)
                .or_else(|| defaults.and_then(|session| session.model.clone()));
            let stream_directory = opencode_stream_directory(stream_directory, persisted.as_ref())?;
            let stream_result = send_opencode_prompt(
                &client,
                &resolved.session_id,
                OpenCodeSendRequest {
                    message,
                    agent,
                    interrupt,
                    no_reply,
                    model,
                    stream,
                    stream_directory,
                    stream_timeout: Duration::from_millis(stream_timeout_ms),
                    raw_events,
                    print_stream: true,
                },
            )
            .await?;
            if let Some(persisted) = persisted.as_mut()
                && let Some(stored) = opencode_target_session_mut(persisted, &session_id)
            {
                stored.record_stream_result(stream_result.as_ref());
                save_opencode_session(&state.state, persisted)?;
            }
            if stream_result.is_some() {
                Ok(())
            } else {
                print_json(&serde_json::json!({
                    "accepted": true,
                    "target": session_id,
                    "sessionID": resolved.session_id,
                }))
            }
        }
        OpenCodeCommand::Stream {
            state,
            session_id,
            directory,
            timeout_ms,
            raw_events,
        } => {
            let persisted = load_opencode_session_opt(&state.state)?;
            let resolved = resolve_opencode_target_id(persisted.as_ref(), &session_id);
            let directory = opencode_stream_directory(directory, persisted.as_ref())?;
            let mut events = client.events(Some(&directory), None).await?;
            stream_opencode_events(
                &mut events,
                &resolved.session_id,
                Duration::from_millis(timeout_ms),
                raw_events,
                true,
            )
            .await?;
            Ok(())
        }
        OpenCodeCommand::Wait {
            state,
            target,
            timeout_ms,
        } => {
            let persisted = load_opencode_session_opt(&state.state)?;
            let resolved = resolve_opencode_target_id(persisted.as_ref(), &target);
            let wait = wait_for_opencode_session(
                &client,
                &resolved.session_id,
                Duration::from_millis(timeout_ms),
            )
            .await?;
            print_json(&serde_json::json!({
                "target": target,
                "sessionID": resolved.session_id,
                "wait": wait,
            }))
        }
        OpenCodeCommand::Status { state, session_id } => {
            let statuses: std::collections::HashMap<
                String,
                agentswarm_runtime::opencode::OpenCodeSessionStatus,
            > = client.status().await?;
            if let Some(session_id) = session_id {
                let persisted = load_opencode_session_opt(&state.state)?;
                let resolved = resolve_opencode_target_id(persisted.as_ref(), &session_id);
                let status =
                    opencode_status_or_idle(&client, &statuses, &resolved.session_id).await?;
                print_json(&serde_json::json!({
                    "target": session_id,
                    "sessionID": resolved.session_id,
                    "status": status,
                }))
            } else if let Some(persisted) = load_opencode_session_opt(&state.state)? {
                print_json(&opencode_persisted_status(&client, &persisted, &statuses).await?)
            } else {
                print_json(&statuses)
            }
        }
        OpenCodeCommand::Children { state, session_id } => {
            let persisted = load_opencode_session_opt(&state.state)?;
            let resolved = resolve_opencode_target_id(persisted.as_ref(), &session_id);
            let children = client.children(&resolved.session_id).await?;
            print_json(&children)
        }
        OpenCodeCommand::Diff {
            state,
            session_id,
            message_id,
        } => {
            let persisted = load_opencode_session_opt(&state.state)?;
            let resolved = resolve_opencode_target_id(persisted.as_ref(), &session_id);
            let diff = client
                .diff(&resolved.session_id, message_id.as_deref())
                .await?;
            print_json(&diff)
        }
        OpenCodeCommand::Abort { state, session_id } => {
            let persisted = load_opencode_session_opt(&state.state)?;
            let resolved = resolve_opencode_target_id(persisted.as_ref(), &session_id);
            let aborted = client.abort(&resolved.session_id).await?;
            print_json(&serde_json::json!({
                "aborted": aborted,
                "target": session_id,
                "sessionID": resolved.session_id,
            }))
        }
    }
}

async fn run_opencode_delegate(base_url: &str, args: OpenCodeDelegateArgs) -> anyhow::Result<()> {
    let json_summary = args.json_summary;
    let result = opencode_delegate_value(base_url, args, true, true).await?;
    if json_summary {
        if result.get("stream").is_some_and(|stream| !stream.is_null()) {
            eprintln!();
        }
        print_json(&result)?;
    }

    Ok(())
}

async fn opencode_delegate_value(
    base_url: &str,
    args: OpenCodeDelegateArgs,
    stream: bool,
    print_stream: bool,
) -> anyhow::Result<serde_json::Value> {
    let client = OpenCodeClient::new(base_url)?;
    let _server =
        ensure_opencode_server(&client, base_url, &OpenCodeServerOptions::from(&args)).await?;
    let client = OpenCodeClient::new(base_url)?;
    let model = model_ref(args.provider_id.clone(), args.model_id.clone());
    let mut state = ensure_opencode_delegate_team(&client, base_url, &args).await?;
    let agent_name = args.name.clone();
    let worker = ensure_opencode_delegate_worker(
        &client,
        &args.state.state,
        &mut state,
        OpenCodeDelegateWorkerSpec {
            name: agent_name.clone(),
            agent: args.agent.clone(),
            model: model.clone(),
            permission: args.permission.clone(),
            fresh: args.fresh,
        },
    )
    .await?;
    let session_id = worker.session_id().to_string();
    let stream_directory = state.workspace.display().to_string();
    let agent = args.agent.or_else(|| worker.agent.clone());
    let model = model.or_else(|| worker.model.clone());
    let stream_result = send_opencode_prompt(
        &client,
        &session_id,
        OpenCodeSendRequest {
            message: args.message,
            agent,
            interrupt: args.interrupt,
            no_reply: false,
            model,
            stream,
            stream_directory,
            stream_timeout: Duration::from_millis(args.stream_timeout_ms),
            raw_events: args.raw_events,
            print_stream,
        },
    )
    .await?;
    if let Some(stored) = state.agents.get_mut(&agent_name) {
        stored.record_stream_result(stream_result.as_ref());
    }
    save_opencode_session(&args.state.state, &state)?;

    let stored = state
        .agents
        .get(&agent_name)
        .cloned()
        .unwrap_or(worker.clone());
    Ok(serde_json::json!({
        "state": args.state.state,
        "team": state.name,
        "target": agent_name,
        "agent": opencode_agent_summary(
            &agent_name,
            &stored,
            opencode_liveness_from_status(stored.session_id(), None, None),
        ),
        "runtimeHandle": opencode_runtime_handle(&session_id),
        "sessionID": session_id,
        "stream": stream_result,
    }))
}

#[derive(Debug, Clone)]
struct OpenCodeServerOptions {
    no_start_server: bool,
    opencode_bin: String,
    server_logs: bool,
    server_timeout_ms: u64,
}

impl From<&OpenCodeDelegateArgs> for OpenCodeServerOptions {
    fn from(args: &OpenCodeDelegateArgs) -> Self {
        Self {
            no_start_server: args.no_start_server,
            opencode_bin: args.opencode_bin.clone(),
            server_logs: args.server_logs,
            server_timeout_ms: args.server_timeout_ms,
        }
    }
}

impl From<&OpenCodeMcpConfigArgs> for OpenCodeServerOptions {
    fn from(args: &OpenCodeMcpConfigArgs) -> Self {
        Self {
            no_start_server: args.no_start_server,
            opencode_bin: args.opencode_bin.clone(),
            server_logs: args.server_logs,
            server_timeout_ms: args.server_timeout_ms,
        }
    }
}

async fn ensure_opencode_server(
    client: &OpenCodeClient,
    base_url: &str,
    args: &OpenCodeServerOptions,
) -> anyhow::Result<Option<tokio::process::Child>> {
    if client.health().await.is_ok() {
        return Ok(None);
    }
    if args.no_start_server {
        anyhow::bail!(
            "OpenCode endpoint {base_url} is unavailable and --no-start-server was supplied"
        );
    }

    let endpoint = parse_opencode_base_url(base_url)?;
    let stdio = if args.server_logs {
        Stdio::inherit()
    } else {
        Stdio::null()
    };
    let mut child = TokioCommand::new(&args.opencode_bin)
        .arg("serve")
        .arg("--port")
        .arg(endpoint.port.to_string())
        .arg("--hostname")
        .arg(&endpoint.host)
        .stdout(stdio)
        .stderr(if args.server_logs {
            Stdio::inherit()
        } else {
            Stdio::null()
        })
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| anyhow::anyhow!("failed to start opencode serve: {error}"))?;

    let deadline = tokio::time::Instant::now() + Duration::from_millis(args.server_timeout_ms);
    loop {
        if OpenCodeClient::new(base_url)?.health().await.is_ok() {
            return Ok(Some(child));
        }
        if let Some(status) = child.try_wait()? {
            anyhow::bail!("opencode serve exited before becoming healthy: {status}");
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("timed out waiting for opencode serve at {base_url}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn ensure_opencode_delegate_team(
    client: &OpenCodeClient,
    base_url: &str,
    args: &OpenCodeDelegateArgs,
) -> anyhow::Result<OpenCodeSessionState> {
    if let Some(mut state) = load_opencode_session_opt(&args.state.state)? {
        state.base_url = base_url.to_string();
        save_opencode_session(&args.state.state, &state)?;
        return Ok(state);
    }

    let workspace = absolute_path(&args.workspace)?;
    let session = client
        .create_session(OpenCodeCreateSession {
            parent_id: None,
            title: Some(args.team.clone()),
            permission: parse_json_opt(args.permission.clone())?,
            workspace_id: None,
        })
        .await?;
    let identity = load_or_create_local_agent_identity(&args.state.state, &args.team).await?;
    let runtime = opencode_runtime_binding(
        &identity,
        &session.id,
        &workspace,
        serde_json::json!({
            "harness": "opencode",
            "opencode": session,
        }),
    );
    let state = OpenCodeSessionState {
        version: 1,
        name: args.team.clone(),
        workspace,
        base_url: base_url.to_string(),
        team: StoredOpenCodeAgent {
            identity,
            runtime,
            title: Some(args.team.clone()),
            agent: None,
            model: None,
            last_user_message_id: None,
            last_assistant_message_id: None,
            metadata: serde_json::Value::Null,
        },
        agents: BTreeMap::new(),
    };
    save_opencode_session(&args.state.state, &state)?;
    Ok(state)
}

async fn ensure_opencode_delegate_worker(
    client: &OpenCodeClient,
    state_path: &Path,
    state: &mut OpenCodeSessionState,
    spec: OpenCodeDelegateWorkerSpec,
) -> anyhow::Result<StoredOpenCodeAgent> {
    if !spec.fresh
        && let Some(existing) = state.agents.get_mut(&spec.name)
    {
        if spec.agent.is_some() {
            existing.agent = spec.agent;
        }
        if spec.model.is_some() {
            existing.model = spec.model;
        }
        let existing = existing.clone();
        save_opencode_session(state_path, state)?;
        return Ok(existing);
    }

    let parent_session_id = state.team.session_id().to_string();
    let session = client
        .create_session(OpenCodeCreateSession {
            parent_id: Some(parent_session_id.clone()),
            title: Some(format!("{} (@opencode worker)", spec.name)),
            permission: parse_json_opt(spec.permission)?,
            workspace_id: None,
        })
        .await?;
    let identity = if let Some(identity) = state
        .agents
        .get(&spec.name)
        .map(|agent| agent.identity.clone())
    {
        identity
    } else {
        load_or_create_local_agent_identity(state_path, &spec.name).await?
    };
    let runtime = opencode_runtime_binding(
        &identity,
        &session.id,
        &state.workspace,
        serde_json::json!({
            "harness": "opencode",
            "parentSessionId": parent_session_id,
            "opencode": session,
        }),
    );
    let stored = StoredOpenCodeAgent {
        identity,
        runtime,
        title: Some(format!("{} (@opencode worker)", spec.name)),
        agent: spec.agent,
        model: spec.model,
        last_user_message_id: None,
        last_assistant_message_id: None,
        metadata: serde_json::Value::Null,
    };
    state.agents.insert(spec.name, stored.clone());
    save_opencode_session(state_path, state)?;
    Ok(stored)
}

#[derive(Debug, Clone)]
struct OpenCodeDelegateWorkerSpec {
    name: String,
    agent: Option<String>,
    model: Option<OpenCodeModelRef>,
    permission: Option<String>,
    fresh: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenCodeSessionState {
    version: u32,
    name: String,
    workspace: PathBuf,
    base_url: String,
    team: StoredOpenCodeAgent,
    agents: BTreeMap<String, StoredOpenCodeAgent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredOpenCodeAgent {
    identity: AgentIdentity,
    runtime: RuntimeBinding,
    title: Option<String>,
    agent: Option<String>,
    model: Option<OpenCodeModelRef>,
    last_user_message_id: Option<String>,
    last_assistant_message_id: Option<String>,
    metadata: serde_json::Value,
}

impl StoredOpenCodeAgent {
    fn session_id(&self) -> &str {
        self.runtime.external_id()
    }

    fn record_stream_result(&mut self, result: Option<&OpenCodeStreamResult>) {
        let Some(result) = result else {
            return;
        };
        if let Some(message_id) = &result.user_message_id {
            self.last_user_message_id = Some(message_id.clone());
        }
        if let Some(message_id) = &result.assistant_message_id {
            self.last_assistant_message_id = Some(message_id.clone());
        }
    }
}

#[derive(Debug, Clone)]
struct ResolvedOpenCodeTarget {
    session_id: String,
}

#[derive(Debug, Clone)]
struct OpenCodeSendRequest {
    message: String,
    agent: Option<String>,
    interrupt: bool,
    no_reply: bool,
    model: Option<OpenCodeModelRef>,
    stream: bool,
    stream_directory: String,
    stream_timeout: Duration,
    raw_events: bool,
    print_stream: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenCodeStreamResult {
    completed: bool,
    user_message_id: Option<String>,
    assistant_message_id: Option<String>,
    assistant_text: Option<String>,
    prompt_response: Option<serde_json::Value>,
    stream_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenCodeWaitResult {
    completed: bool,
    final_status: Option<String>,
    timed_out: bool,
}

async fn send_opencode_prompt(
    client: &OpenCodeClient,
    session_id: &str,
    request: OpenCodeSendRequest,
) -> anyhow::Result<Option<OpenCodeStreamResult>> {
    let mut events = if request.stream {
        Some(client.events(Some(&request.stream_directory), None).await?)
    } else {
        None
    };
    if request.interrupt {
        client.abort(session_id).await?;
    }
    let mut prompt = OpenCodePrompt::text(request.message);
    prompt.agent = request.agent;
    prompt.model = request.model;
    prompt.no_reply = request.no_reply.then_some(true);
    let prompt_response = client.prompt_async(session_id, prompt).await?;
    let prompt_user_message_id = opencode_prompt_response_message_id(&prompt_response, "user");
    let prompt_assistant_message_id =
        opencode_prompt_response_message_id(&prompt_response, "assistant");
    if let Some(events) = events.as_mut() {
        let stream_result = stream_opencode_events(
            events,
            session_id,
            request.stream_timeout,
            request.raw_events,
            request.print_stream,
        )
        .await;
        match stream_result {
            Ok(mut result) => {
                if result.user_message_id.is_none() {
                    result.user_message_id = prompt_user_message_id;
                }
                if result.assistant_message_id.is_none() {
                    result.assistant_message_id = prompt_assistant_message_id;
                }
                result.prompt_response = prompt_response;
                Ok(Some(result))
            }
            Err(error) => Ok(Some(OpenCodeStreamResult {
                completed: false,
                user_message_id: prompt_user_message_id,
                assistant_message_id: prompt_assistant_message_id,
                assistant_text: None,
                prompt_response,
                stream_error: Some(error.to_string()),
            })),
        }
    } else {
        if prompt_response.is_some()
            || prompt_user_message_id.is_some()
            || prompt_assistant_message_id.is_some()
        {
            Ok(Some(OpenCodeStreamResult {
                completed: false,
                user_message_id: prompt_user_message_id,
                assistant_message_id: prompt_assistant_message_id,
                assistant_text: None,
                prompt_response,
                stream_error: None,
            }))
        } else {
            Ok(None)
        }
    }
}

fn opencode_prompt_response_message_id(
    response: &Option<serde_json::Value>,
    role: &str,
) -> Option<String> {
    let response = response.as_ref()?;
    for key in [
        format!("{role}MessageId"),
        format!("{role}MessageID"),
        format!("{role}_message_id"),
    ] {
        if let Some(id) = response.get(&key).and_then(serde_json::Value::as_str) {
            return Some(id.to_string());
        }
    }
    let message = response
        .get(role)
        .or_else(|| response.get(format!("{role}Message")))?;
    message
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
}

async fn stream_opencode_events(
    events: &mut OpenCodeEventStream,
    session_id: &str,
    timeout: Duration,
    raw_events: bool,
    print_stream: bool,
) -> anyhow::Result<OpenCodeStreamResult> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut printer = OpenCodeStreamPrinter::default();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            anyhow::bail!("timed out waiting for OpenCode stream for session {session_id}");
        }

        let event = tokio::time::timeout(remaining, events.next_event()).await??;
        let Some(event) = event else {
            break;
        };
        if raw_events {
            println!("{}", serde_json::to_string(&event)?);
        }
        if printer.handle_event(session_id, &event, print_stream)? {
            printer.completed = true;
            break;
        }
    }
    if print_stream && printer.wrote_text {
        println!();
    }
    Ok(printer.into_result())
}

#[derive(Default)]
struct OpenCodeStreamPrinter {
    message_roles: HashMap<String, String>,
    message_sessions: HashMap<String, String>,
    part_lengths: HashMap<String, usize>,
    user_message_id: Option<String>,
    assistant_message_id: Option<String>,
    assistant_text: String,
    completed: bool,
    wrote_text: bool,
}

impl OpenCodeStreamPrinter {
    fn handle_event(
        &mut self,
        session_id: &str,
        event: &serde_json::Value,
        print_stream: bool,
    ) -> anyhow::Result<bool> {
        let event_type = event
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let properties = event
            .get("properties")
            .cloned()
            .unwrap_or(serde_json::Value::Null);

        match event_type {
            "session.idle" => {
                return Ok(event_session_id(&properties).is_some_and(|id| id == session_id));
            }
            "session.status"
                if event_session_id(&properties) == Some(session_id)
                    && properties
                        .get("status")
                        .and_then(|status| status.get("type").or(Some(status)))
                        .and_then(serde_json::Value::as_str)
                        == Some("idle") =>
            {
                return Ok(true);
            }
            "session.status" => {}
            "message.updated" => self.record_message(session_id, &properties),
            "message.part.delta" => self.print_delta(session_id, &properties, print_stream)?,
            "message.part.updated" => {
                self.print_part_update(session_id, &properties, print_stream)?
            }
            _ => {}
        }
        Ok(false)
    }

    fn record_message(&mut self, session_id: &str, properties: &serde_json::Value) {
        let Some(info) = properties.get("info") else {
            return;
        };
        let Some(message_id) = info.get("id").and_then(serde_json::Value::as_str) else {
            return;
        };
        let seen_session = info.get("sessionID").and_then(serde_json::Value::as_str);
        if let Some(role) = info.get("role").and_then(serde_json::Value::as_str) {
            self.message_roles
                .insert(message_id.to_string(), role.to_string());
            if seen_session == Some(session_id) && role == "user" {
                self.user_message_id = Some(message_id.to_string());
            } else if seen_session == Some(session_id) && role == "assistant" {
                self.assistant_message_id = Some(message_id.to_string());
            }
        }
        if let Some(session_id) = seen_session {
            self.message_sessions
                .insert(message_id.to_string(), session_id.to_string());
        }
    }

    fn print_delta(
        &mut self,
        session_id: &str,
        properties: &serde_json::Value,
        print_stream: bool,
    ) -> anyhow::Result<()> {
        let Some(kind) = properties
            .get("partType")
            .or_else(|| properties.get("type"))
            .and_then(serde_json::Value::as_str)
        else {
            return Ok(());
        };
        if kind != "text" {
            return Ok(());
        }
        if properties
            .get("field")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|field| field != "text")
        {
            return Ok(());
        }
        let Some(message_id) = properties
            .get("messageID")
            .and_then(serde_json::Value::as_str)
        else {
            return Ok(());
        };
        if !self.message_matches(session_id, message_id) {
            return Ok(());
        }
        let Some(part_id) = properties.get("partID").and_then(serde_json::Value::as_str) else {
            return Ok(());
        };
        let Some(delta) = properties.get("delta").and_then(serde_json::Value::as_str) else {
            return Ok(());
        };
        self.part_lengths
            .entry(part_key(message_id, part_id))
            .and_modify(|length| *length += delta.len())
            .or_insert(delta.len());
        self.assistant_text.push_str(delta);
        if print_stream {
            print!("{delta}");
            std::io::stdout().flush()?;
        }
        self.wrote_text = true;
        Ok(())
    }

    fn print_part_update(
        &mut self,
        session_id: &str,
        properties: &serde_json::Value,
        print_stream: bool,
    ) -> anyhow::Result<()> {
        let Some(part) = properties.get("part") else {
            return Ok(());
        };
        if part.get("type").and_then(serde_json::Value::as_str) != Some("text") {
            return Ok(());
        }
        if part.get("sessionID").and_then(serde_json::Value::as_str) != Some(session_id) {
            return Ok(());
        }
        let Some(message_id) = part.get("messageID").and_then(serde_json::Value::as_str) else {
            return Ok(());
        };
        if !self.message_matches(session_id, message_id) {
            return Ok(());
        }
        let Some(part_id) = part.get("id").and_then(serde_json::Value::as_str) else {
            return Ok(());
        };
        let Some(text) = part_text(part) else {
            return Ok(());
        };
        let key = part_key(message_id, part_id);
        let printed = self.part_lengths.entry(key).or_default();
        if *printed >= text.len() {
            return Ok(());
        }
        if let Some(suffix) = text.get(*printed..) {
            self.assistant_text.push_str(suffix);
            if print_stream {
                print!("{suffix}");
                std::io::stdout().flush()?;
            }
            self.wrote_text = true;
            *printed = text.len();
        }
        Ok(())
    }

    fn message_matches(&self, session_id: &str, message_id: &str) -> bool {
        if self
            .message_roles
            .get(message_id)
            .is_some_and(|role| role != "assistant")
        {
            return false;
        }
        self.message_sessions
            .get(message_id)
            .is_none_or(|seen_session| seen_session == session_id)
    }

    fn into_result(self) -> OpenCodeStreamResult {
        let assistant_text =
            (!self.assistant_text.trim().is_empty()).then_some(self.assistant_text);
        OpenCodeStreamResult {
            completed: self.completed,
            user_message_id: self.user_message_id,
            assistant_message_id: self.assistant_message_id,
            assistant_text,
            prompt_response: None,
            stream_error: None,
        }
    }
}

fn event_session_id(properties: &serde_json::Value) -> Option<&str> {
    properties
        .get("sessionID")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            properties
                .get("info")
                .and_then(|info| info.get("sessionID"))
                .and_then(serde_json::Value::as_str)
        })
}

fn part_text(part: &serde_json::Value) -> Option<&str> {
    part.get("text")
        .or_else(|| part.get("content"))
        .or_else(|| part.get("title"))
        .and_then(serde_json::Value::as_str)
}

fn part_key(message_id: &str, part_id: &str) -> String {
    format!("{message_id}:{part_id}")
}

async fn run_codex_app_server(command: CodexAppServerCommand) -> anyhow::Result<()> {
    match command {
        CodexAppServerCommand::Serve(args) => run_codex_app_server_serve(args).await,
        CodexAppServerCommand::Start(args) => run_codex_app_server_start(args).await,
        CodexAppServerCommand::Attach(args) => run_codex_app_server_attach(args).await,
        CodexAppServerCommand::Spawn(args) => run_codex_app_server_spawn(args).await,
        CodexAppServerCommand::Fork(args) => run_codex_app_server_fork(args).await,
        CodexAppServerCommand::Send(args) => run_codex_app_server_send(args).await,
        CodexAppServerCommand::Steer(args) => run_codex_app_server_steer(args).await,
        CodexAppServerCommand::Wait(args) => run_codex_app_server_wait(args).await,
        CodexAppServerCommand::Catchup(args) => run_codex_app_server_catchup(args).await,
        CodexAppServerCommand::Transcript(args) => run_codex_app_server_transcript(args).await,
        CodexAppServerCommand::Trace(args) => run_codex_app_server_trace(args).await,
        CodexAppServerCommand::Status(args) => run_codex_app_server_status(args).await,
        CodexAppServerCommand::Review(args) => run_codex_app_server_review(args).await,
        CodexAppServerCommand::Run(args) => {
            let client = spawn_codex_app_server_client(&args.process, None).await?;
            client.initialize().await?;
            let store = event_store_for_run(&args.harness)?;
            let adapter = CodexAppServerAdapter::new(client).with_event_store(store);
            run_harness_round_trip(&adapter, args.harness, "codex_app_server").await
        }
    }
}

async fn run_mcp(command: McpCommand) -> anyhow::Result<()> {
    match command {
        McpCommand::Serve(args) => run_codex_app_server_mcp(args).await,
        McpCommand::CodexAppServer(args) => {
            eprintln!("agentswarm: 'mcp codex-app-server' is deprecated; use 'mcp serve' instead");
            run_codex_app_server_mcp(args).await
        }
    }
}

// ===== `agentswarm agent` subcommand =====
//
// Thin wrappers around `agentswarm_registry::AgentRegistry`. Each handler:
//   1. opens the registry under `--state-dir`
//   2. parses CLI args into registry types
//   3. calls one or two registry methods
//   4. prints a JSON result on stdout
//
// Migration is the only handler with non-trivial logic — it reads the legacy
// `OpenCodeSessionState` and `CodexAppServerSession` files and rebuilds
// `AgentRecord` + `RuntimeBindingV1` for each stored agent.

async fn run_agent_cli(command: AgentCommand) -> anyhow::Result<()> {
    match command {
        AgentCommand::Register(args) => agent_register(args).await,
        AgentCommand::List(args) => agent_list(args).await,
        AgentCommand::Show(args) => agent_show(args).await,
        AgentCommand::Unregister(args) => agent_unregister(args).await,
        AgentCommand::Bind(args) => agent_bind(args, false).await,
        AgentCommand::Rebind(args) => agent_bind(args, true).await,
        AgentCommand::Unbind(args) => agent_unbind(args).await,
        AgentCommand::SetOption(args) => agent_set_option(args).await,
        AgentCommand::SetPolicy(args) => agent_set_policy(args).await,
        AgentCommand::Repair(args) => agent_repair(args).await,
        AgentCommand::Migrate(args) => agent_migrate(args).await,
    }
}

fn parse_kv_options(items: &[String]) -> anyhow::Result<serde_json::Value> {
    let mut map = serde_json::Map::new();
    for item in items {
        let (key, value) = item
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("--option must be KEY=VALUE, got `{item}`"))?;
        // Try to parse the value as JSON; fall back to string.
        let parsed = serde_json::from_str(value)
            .unwrap_or_else(|_| serde_json::Value::String(value.to_string()));
        map.insert(key.to_string(), parsed);
    }
    Ok(serde_json::Value::Object(map))
}

fn parse_model_ref(s: Option<&str>) -> Option<agentswarm_registry::ModelRef> {
    let s = s?;
    let (provider, model) = s.split_once('/')?;
    Some(agentswarm_registry::ModelRef {
        provider_id: provider.to_string(),
        model_id: model.to_string(),
    })
}

fn read_policy_file(path: &Path) -> anyhow::Result<agentswarm_registry::AgentPolicy> {
    let bytes =
        std::fs::read(path).with_context(|| format!("reading policy file {}", path.display()))?;
    let policy: agentswarm_registry::AgentPolicy = serde_json::from_slice(&bytes)
        .with_context(|| format!("parsing policy file {}", path.display()))?;
    Ok(policy)
}

fn build_binding(
    identity: &AgentIdentity,
    harness: &str,
    external_id: Option<String>,
    model: Option<&str>,
    cwd: Option<&Path>,
    options: &[String],
) -> anyhow::Result<agentswarm_registry::RuntimeBindingV1> {
    Ok(agentswarm_registry::RuntimeBindingV1 {
        id: format!("binding_{}", uuid::Uuid::now_v7()),
        agent_id: identity.id.clone(),
        agent_did: identity.did.clone(),
        harness: harness.to_string(),
        external_id: external_id.unwrap_or_else(|| format!("session_{}", uuid::Uuid::now_v7())),
        model: parse_model_ref(model),
        workspace: cwd.map(|p| p.display().to_string()),
        options: parse_kv_options(options)?,
        last_active: Some(chrono::Utc::now().to_rfc3339()),
        workload: None,
        delegation: None,
        metadata: serde_json::Value::Null,
    })
}

async fn open_registry(
    args: &AgentRegistryArgs,
) -> anyhow::Result<agentswarm_registry::AgentRegistry> {
    agentswarm_registry::AgentRegistry::open(&args.state_dir)
        .await
        .map_err(|e| anyhow::anyhow!("opening registry: {e}"))
}

async fn agent_register(args: AgentRegisterArgs) -> anyhow::Result<()> {
    let registry = open_registry(&args.registry).await?;
    let identity = AgentIdentity::from_did_p2p(&args.alias, &args.did)
        .map_err(|e| anyhow::anyhow!("invalid DID: {e}"))?;
    let policy = match args.policy_file.as_deref() {
        Some(path) => read_policy_file(path)?,
        None => agentswarm_registry::AgentPolicy::default(),
    };
    let binding = build_binding(
        &identity,
        &args.harness,
        args.external_id,
        args.model.as_deref(),
        args.cwd.as_deref(),
        &args.options,
    )?;

    registry
        .register_agent_with_display_name(
            &args.alias,
            identity.clone(),
            policy,
            binding.clone(),
            args.display_name.clone(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("register: {e}"))?;

    print_json(&serde_json::json!({
        "alias": args.alias,
        "displayName": args.display_name,
        "did": identity.did,
        "binding": binding,
    }))?;
    Ok(())
}

async fn agent_list(args: AgentListArgs) -> anyhow::Result<()> {
    let registry = open_registry(&args.registry).await?;
    let mut records = registry
        .list_agents()
        .await
        .map_err(|e| anyhow::anyhow!("list: {e}"))?;
    if let Some(harness) = args.harness.as_deref() {
        records.retain(|r| r.bindings.iter().any(|b| b.harness == harness));
    }

    if args.json {
        print_json(&serde_json::json!({ "agents": records }))?;
    } else {
        for record in &records {
            let harnesses: Vec<&str> = record.bindings.iter().map(|b| b.harness.as_str()).collect();
            println!(
                "{:<24} {} ({} binding(s): {})",
                record.identity.name,
                record.identity.did,
                record.bindings.len(),
                if harnesses.is_empty() {
                    "-".to_string()
                } else {
                    harnesses.join(", ")
                }
            );
        }
        if records.is_empty() {
            println!("(no agents registered)");
        }
    }
    Ok(())
}

async fn agent_show(args: AgentShowArgs) -> anyhow::Result<()> {
    let registry = open_registry(&args.registry).await?;
    let record = registry
        .get_agent(&args.alias)
        .await
        .map_err(|e| anyhow::anyhow!("show: {e}"))?
        .ok_or_else(|| anyhow::anyhow!("agent `{}` not found", args.alias))?;
    print_json(&record)?;
    Ok(())
}

async fn agent_unregister(args: AgentUnregisterArgs) -> anyhow::Result<()> {
    let registry = open_registry(&args.registry).await?;
    let removed = registry
        .unregister_agent(&args.alias)
        .await
        .map_err(|e| anyhow::anyhow!("unregister: {e}"))?;
    print_json(&serde_json::json!({
        "alias": args.alias,
        "removed": removed,
    }))?;
    Ok(())
}

async fn agent_bind(args: AgentBindArgs, replace_existing: bool) -> anyhow::Result<()> {
    let registry = open_registry(&args.registry).await?;
    let record = registry
        .get_agent(&args.alias)
        .await
        .map_err(|e| anyhow::anyhow!("get_agent: {e}"))?
        .ok_or_else(|| anyhow::anyhow!("agent `{}` not found", args.alias))?;

    if replace_existing {
        // `rebind` semantics: remove existing bindings for this harness, then add the new one.
        for binding in &record.bindings {
            if binding.harness == args.harness {
                registry
                    .remove_binding(&args.alias, &binding.id)
                    .await
                    .map_err(|e| anyhow::anyhow!("remove_binding: {e}"))?;
            }
        }
    }

    let binding = build_binding(
        &record.identity,
        &args.harness,
        args.external_id,
        args.model.as_deref(),
        args.cwd.as_deref(),
        &args.options,
    )?;
    registry
        .add_binding(&args.alias, binding.clone())
        .await
        .map_err(|e| anyhow::anyhow!("add_binding: {e}"))?;

    print_json(&serde_json::json!({
        "alias": args.alias,
        "binding": binding,
    }))?;
    Ok(())
}

async fn agent_unbind(args: AgentUnbindArgs) -> anyhow::Result<()> {
    let registry = open_registry(&args.registry).await?;
    let removed = registry
        .remove_binding(&args.alias, &args.binding_id)
        .await
        .map_err(|e| anyhow::anyhow!("unbind: {e}"))?;
    print_json(&serde_json::json!({
        "alias": args.alias,
        "bindingId": args.binding_id,
        "removed": removed,
    }))?;
    Ok(())
}

async fn agent_set_option(args: AgentSetOptionArgs) -> anyhow::Result<()> {
    let registry = open_registry(&args.registry).await?;
    let value: serde_json::Value = serde_json::from_str(&args.value)
        .unwrap_or_else(|_| serde_json::Value::String(args.value.clone()));
    registry
        .set_option(&args.alias, &args.harness, &args.key, value.clone())
        .await
        .map_err(|e| anyhow::anyhow!("set_option: {e}"))?;
    print_json(&serde_json::json!({
        "alias": args.alias,
        "harness": args.harness,
        "key": args.key,
        "value": value,
    }))?;
    Ok(())
}

async fn agent_set_policy(args: AgentSetPolicyArgs) -> anyhow::Result<()> {
    let registry = open_registry(&args.registry).await?;
    let policy = match args.policy_file.as_deref() {
        Some(path) => read_policy_file(path)?,
        None => agentswarm_registry::AgentPolicy::default(),
    };
    registry
        .set_policy(&args.alias, policy.clone())
        .await
        .map_err(|e| anyhow::anyhow!("set_policy: {e}"))?;
    print_json(&serde_json::json!({
        "alias": args.alias,
        "policy": policy,
    }))?;
    Ok(())
}

async fn agent_repair(args: AgentRepairArgs) -> anyhow::Result<()> {
    if !args.dry_run {
        anyhow::bail!("agentswarm agent repair only supports --dry-run in Q4.1");
    }
    let value = agent_repair_preview_value(&args.registry, &args.alias).await?;
    print_json(&value)?;
    Ok(())
}

async fn agent_repair_preview_value(
    registry_args: &AgentRegistryArgs,
    alias: &str,
) -> anyhow::Result<serde_json::Value> {
    let registry = open_registry(registry_args).await?;
    let record = registry
        .get_agent(alias)
        .await
        .map_err(|e| anyhow::anyhow!("repair preview: {e}"))?
        .ok_or_else(|| anyhow::anyhow!("agent `{alias}` not found"))?;
    let expected_agent_id = record.identity.id.clone();
    let expected_agent_did = record.identity.did.clone();
    let mut actions = Vec::new();
    for binding in &record.bindings {
        if binding.agent_id != expected_agent_id || binding.agent_did != expected_agent_did {
            actions.push(serde_json::json!({
                "action": "repairBindingIdentity",
                "bindingId": binding.id,
                "harness": binding.harness,
                "currentAgentId": binding.agent_id,
                "expectedAgentId": expected_agent_id,
                "currentAgentDid": binding.agent_did,
                "expectedAgentDid": expected_agent_did,
            }));
        }
    }
    Ok(serde_json::json!({
        "alias": alias,
        "did": expected_agent_did,
        "actions": actions,
        "actionCount": actions.len(),
        "mutated": false,
    }))
}

async fn agent_migrate(args: AgentMigrateArgs) -> anyhow::Result<()> {
    let registry = open_registry(&args.registry).await?;
    let opencode_path = args
        .opencode_state
        .clone()
        .unwrap_or_else(|| args.registry.state_dir.join("opencode.json"));
    let codex_path = args
        .codex_state
        .clone()
        .unwrap_or_else(|| args.registry.state_dir.join("codex-app-server.json"));

    let mut report = MigrationReport::default();
    migrate_opencode_state(&registry, &opencode_path, &mut report).await?;
    migrate_codex_state(&registry, &codex_path, &mut report).await?;

    print_json(&report)?;
    Ok(())
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct MigrationReport {
    agents_migrated: u32,
    bindings_migrated: u32,
    bindings_skipped_existing_alias: u32,
    agents_skipped_tombstoned: u32,
    files_not_found: Vec<String>,
}

async fn migrate_opencode_state(
    registry: &agentswarm_registry::AgentRegistry,
    path: &Path,
    report: &mut MigrationReport,
) -> anyhow::Result<()> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            report.files_not_found.push(path.display().to_string());
            return Ok(());
        }
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", path.display())),
    };
    let state: OpenCodeSessionState = serde_json::from_slice(&bytes)
        .with_context(|| format!("parsing OpenCode state at {}", path.display()))?;
    let workspace = state.workspace.display().to_string();
    // Migrate the team root agent (state.team) under the team's session name,
    // alongside individual workers. Edge case: a worker named the same as the
    // team will be merged via register_or_attach; that's a pre-existing
    // ambiguity in the legacy state files, not introduced here.
    let team_binding = legacy_binding_from_opencode(&state.team, &workspace);
    register_or_attach(
        registry,
        &state.name,
        &state.team.identity,
        team_binding,
        report,
    )
    .await?;
    for (alias, stored) in &state.agents {
        let binding = legacy_binding_from_opencode(stored, &workspace);
        register_or_attach(registry, alias, &stored.identity, binding, report).await?;
    }
    Ok(())
}

async fn sync_opencode_alias_to_registry(
    registry_args: &AgentRegistryArgs,
    state_path: &Path,
    alias: &str,
) -> anyhow::Result<serde_json::Value> {
    let Some(state) = load_opencode_session_opt(state_path)? else {
        return Ok(serde_json::json!({
            "status": "skipped",
            "reason": "missing_opencode_state",
            "state": state_path,
        }));
    };
    let (registry_alias, stored) = if matches!(alias, "team" | "root")
        || alias == state.name
        || alias == state.team.session_id()
    {
        (state.name.as_str(), &state.team)
    } else if let Some(stored) = state.agents.get(alias) {
        (alias, stored)
    } else if let Some((name, stored)) = state
        .agents
        .iter()
        .find(|(_, stored)| stored.session_id() == alias)
    {
        (name.as_str(), stored)
    } else {
        return Ok(serde_json::json!({
            "status": "skipped",
            "reason": "alias_not_found",
            "alias": alias,
            "state": state_path,
        }));
    };
    let registry = open_registry(registry_args).await?;
    let mut report = MigrationReport::default();
    register_or_attach(
        &registry,
        registry_alias,
        &stored.identity,
        legacy_binding_from_opencode(stored, &state.workspace.display().to_string()),
        &mut report,
    )
    .await?;
    Ok(serde_json::json!({
        "status": "ok",
        "source": "opencode.json",
        "state": state_path,
        "alias": registry_alias,
        "agentsMigrated": report.agents_migrated,
        "bindingsMigrated": report.bindings_migrated,
        "bindingsSkippedExistingAlias": report.bindings_skipped_existing_alias,
    }))
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct RegistrySyncReport {
    status: String,
    source: String,
    state: String,
    agents_migrated: u32,
    bindings_migrated: u32,
    bindings_skipped_existing_alias: u32,
    agents_skipped_tombstoned: u32,
    errors: Vec<String>,
}

async fn sync_opencode_session_to_registry(
    registry_args: &AgentRegistryArgs,
    state_path: &Path,
    state: &OpenCodeSessionState,
) -> anyhow::Result<serde_json::Value> {
    let registry = open_registry(registry_args).await?;
    let workspace = state.workspace.display().to_string();
    let mut report = MigrationReport::default();
    let mut errors = Vec::new();

    let team_binding = legacy_binding_from_opencode(&state.team, &workspace);
    if let Err(error) = register_or_attach(
        &registry,
        &state.name,
        &state.team.identity,
        team_binding,
        &mut report,
    )
    .await
    {
        errors.push(format!("{}: {error}", state.name));
    }

    for (alias, stored) in &state.agents {
        let binding = legacy_binding_from_opencode(stored, &workspace);
        if let Err(error) =
            register_or_attach(&registry, alias, &stored.identity, binding, &mut report).await
        {
            errors.push(format!("{alias}: {error}"));
        }
    }

    let sync = RegistrySyncReport {
        status: if errors.is_empty() {
            "ok".to_string()
        } else {
            "partial".to_string()
        },
        source: "opencode.json".to_string(),
        state: state_path.display().to_string(),
        agents_migrated: report.agents_migrated,
        bindings_migrated: report.bindings_migrated,
        bindings_skipped_existing_alias: report.bindings_skipped_existing_alias,
        agents_skipped_tombstoned: report.agents_skipped_tombstoned,
        errors,
    };
    Ok(serde_json::to_value(sync)?)
}

async fn migrate_codex_state(
    registry: &agentswarm_registry::AgentRegistry,
    path: &Path,
    report: &mut MigrationReport,
) -> anyhow::Result<()> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            report.files_not_found.push(path.display().to_string());
            return Ok(());
        }
        Err(e) => return Err(anyhow::anyhow!("read {}: {e}", path.display())),
    };
    let state: CodexAppServerSession = serde_json::from_slice(&bytes)
        .with_context(|| format!("parsing Codex state at {}", path.display()))?;
    let workspace = state.workspace.display().to_string();
    // Migrate the team root agent (state.team) under the team's session name,
    // alongside individual workers. Edge case: a worker named the same as the
    // team will be merged via register_or_attach; that's a pre-existing
    // ambiguity in the legacy state files, not introduced here.
    let team_binding = legacy_binding_from_codex(&state.team, &workspace);
    register_or_attach(
        registry,
        &state.name,
        &state.team.identity,
        team_binding,
        report,
    )
    .await?;
    for (alias, stored) in &state.agents {
        let binding = legacy_binding_from_codex(stored, &workspace);
        register_or_attach(registry, alias, &stored.identity, binding, report).await?;
    }
    Ok(())
}

async fn sync_codex_alias_to_registry(
    registry_args: &AgentRegistryArgs,
    state_path: &Path,
    alias: &str,
) -> anyhow::Result<serde_json::Value> {
    let Some(state) = load_codex_session_opt(state_path).await? else {
        return Ok(serde_json::json!({
            "status": "skipped",
            "reason": "missing_codex_state",
            "state": state_path,
        }));
    };
    let (registry_alias, stored) = if matches!(alias, "team" | "root")
        || alias == state.name
        || alias == state.team.thread_id()
    {
        (state.name.as_str(), &state.team)
    } else if let Some(stored) = state.agents.get(alias) {
        (alias, stored)
    } else if let Some((name, stored)) = state
        .agents
        .iter()
        .find(|(_, stored)| stored.thread_id() == alias)
    {
        (name.as_str(), stored)
    } else {
        return Ok(serde_json::json!({
            "status": "skipped",
            "reason": "alias_not_found",
            "alias": alias,
            "state": state_path,
        }));
    };
    let registry = open_registry(registry_args).await?;
    let mut report = MigrationReport::default();
    register_or_attach(
        &registry,
        registry_alias,
        &stored.identity,
        legacy_binding_from_codex(stored, &state.workspace.display().to_string()),
        &mut report,
    )
    .await?;
    Ok(serde_json::json!({
        "status": "ok",
        "source": "codex-app-server.json",
        "state": state_path,
        "alias": registry_alias,
        "agentsMigrated": report.agents_migrated,
        "bindingsMigrated": report.bindings_migrated,
        "bindingsSkippedExistingAlias": report.bindings_skipped_existing_alias,
    }))
}

async fn sync_known_harness_state_to_registry(
    registry_args: &AgentRegistryArgs,
    codex_state_path: &Path,
    opencode_config: &OpenCodeMcpConfigArgs,
) -> serde_json::Value {
    let opencode = match load_opencode_session_opt(&opencode_config.state_path) {
        Ok(Some(state)) => {
            match sync_opencode_session_to_registry(
                registry_args,
                &opencode_config.state_path,
                &state,
            )
            .await
            {
                Ok(status) => status,
                Err(error) => serde_json::json!({
                    "status": "error",
                    "source": "opencode.json",
                    "message": error.to_string(),
                }),
            }
        }
        Ok(None) => serde_json::json!({
            "status": "skipped",
            "source": "opencode.json",
            "reason": "missing_state",
            "state": &opencode_config.state_path,
        }),
        Err(error) => serde_json::json!({
            "status": "error",
            "source": "opencode.json",
            "message": error.to_string(),
        }),
    };

    let codex = match load_codex_session_opt(codex_state_path).await {
        Ok(Some(state)) => {
            match sync_codex_session_to_registry(registry_args, codex_state_path, &state).await {
                Ok(status) => status,
                Err(error) => serde_json::json!({
                    "status": "error",
                    "source": "codex-app-server.json",
                    "message": error.to_string(),
                }),
            }
        }
        Ok(None) => serde_json::json!({
            "status": "skipped",
            "source": "codex-app-server.json",
            "reason": "missing_state",
            "state": codex_state_path,
        }),
        Err(error) => serde_json::json!({
            "status": "error",
            "source": "codex-app-server.json",
            "message": error.to_string(),
        }),
    };

    serde_json::json!({
        "opencode": opencode,
        "codex": codex,
    })
}

async fn sync_codex_session_to_registry(
    registry_args: &AgentRegistryArgs,
    state_path: &Path,
    state: &CodexAppServerSession,
) -> anyhow::Result<serde_json::Value> {
    let registry = open_registry(registry_args).await?;
    let workspace = state.workspace.display().to_string();
    let mut report = MigrationReport::default();
    let mut errors = Vec::new();

    let team_binding = legacy_binding_from_codex(&state.team, &workspace);
    if let Err(error) = register_or_attach(
        &registry,
        &state.name,
        &state.team.identity,
        team_binding,
        &mut report,
    )
    .await
    {
        errors.push(format!("{}: {error}", state.name));
    }

    for (alias, stored) in &state.agents {
        let binding = legacy_binding_from_codex(stored, &workspace);
        if let Err(error) =
            register_or_attach(&registry, alias, &stored.identity, binding, &mut report).await
        {
            errors.push(format!("{alias}: {error}"));
        }
    }

    let sync = RegistrySyncReport {
        status: if errors.is_empty() {
            "ok".to_string()
        } else {
            "partial".to_string()
        },
        source: "codex-app-server.json".to_string(),
        state: state_path.display().to_string(),
        agents_migrated: report.agents_migrated,
        bindings_migrated: report.bindings_migrated,
        bindings_skipped_existing_alias: report.bindings_skipped_existing_alias,
        agents_skipped_tombstoned: report.agents_skipped_tombstoned,
        errors,
    };
    Ok(serde_json::to_value(sync)?)
}

fn legacy_binding_from_opencode(
    stored: &StoredOpenCodeAgent,
    workspace: &str,
) -> agentswarm_registry::RuntimeBindingV1 {
    let model = stored
        .model
        .as_ref()
        .map(|m| agentswarm_registry::ModelRef {
            provider_id: m.provider_id.clone(),
            model_id: m.model_id.clone(),
        });
    agentswarm_registry::RuntimeBindingV1 {
        id: stored.runtime.id.clone(),
        agent_id: stored.runtime.agent_id.clone(),
        agent_did: stored.runtime.agent_did.clone(),
        harness: "opencode".to_string(),
        external_id: stored.runtime.external_id().to_string(),
        model,
        workspace: Some(workspace.to_string()),
        options: serde_json::json!({
            "agent": stored.agent,
            "title": stored.title,
            "lastUserMessageId": stored.last_user_message_id,
            "lastAssistantMessageId": stored.last_assistant_message_id,
        }),
        last_active: Some(chrono::Utc::now().to_rfc3339()),
        workload: stored.runtime.workload.clone(),
        delegation: stored.runtime.delegation.clone(),
        metadata: stored.metadata.clone(),
    }
}

fn legacy_binding_from_codex(
    stored: &StoredCodexThread,
    workspace: &str,
) -> agentswarm_registry::RuntimeBindingV1 {
    agentswarm_registry::RuntimeBindingV1 {
        id: stored.runtime.id.clone(),
        agent_id: stored.runtime.agent_id.clone(),
        agent_did: stored.runtime.agent_did.clone(),
        harness: "codex_app_server".to_string(),
        external_id: stored.runtime.external_id().to_string(),
        model: None,
        workspace: Some(workspace.to_string()),
        options: serde_json::json!({
            "title": stored.title,
            "lastTurnId": stored.last_turn_id,
        }),
        last_active: Some(chrono::Utc::now().to_rfc3339()),
        workload: stored.runtime.workload.clone(),
        delegation: stored.runtime.delegation.clone(),
        metadata: stored.metadata.clone(),
    }
}

async fn register_or_attach(
    registry: &agentswarm_registry::AgentRegistry,
    alias: &str,
    identity: &AgentIdentity,
    binding: agentswarm_registry::RuntimeBindingV1,
    report: &mut MigrationReport,
) -> anyhow::Result<()> {
    if registry
        .is_tombstoned(alias)
        .await
        .map_err(|e| anyhow::anyhow!("is_tombstoned: {e}"))?
    {
        report.agents_skipped_tombstoned += 1;
        return Ok(());
    }

    match registry.get_agent(alias).await {
        Ok(Some(existing)) => {
            if existing.identity.did != identity.did {
                anyhow::bail!(
                    "alias `{alias}` is already registered to DID {}, refusing to attach binding for DID {}",
                    existing.identity.did,
                    identity.did
                );
            }
            // Already migrated. Skip if a binding with this id (or matching
            // harness+external_id) is already there — keeps the migration
            // idempotent on re-run.
            let already = existing.bindings.iter().any(|b| {
                b.id == binding.id
                    || (b.harness == binding.harness && b.external_id == binding.external_id)
            });
            if already {
                report.bindings_skipped_existing_alias += 1;
                return Ok(());
            }
            registry
                .add_binding(alias, binding)
                .await
                .map_err(|e| anyhow::anyhow!("add_binding: {e}"))?;
            report.bindings_migrated += 1;
            Ok(())
        }
        Ok(None) => {
            registry
                .register_agent(
                    alias,
                    identity.clone(),
                    agentswarm_registry::AgentPolicy::default(),
                    binding,
                )
                .await
                .map_err(|e| anyhow::anyhow!("register_agent: {e}"))?;
            report.agents_migrated += 1;
            report.bindings_migrated += 1;
            Ok(())
        }
        Err(e) => Err(anyhow::anyhow!("get_agent: {e}")),
    }
}

#[derive(Debug, Deserialize)]
struct McpJsonRpcRequest {
    #[serde(default)]
    id: Option<serde_json::Value>,
    method: String,
    #[serde(default)]
    params: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct McpToolCallParams {
    name: String,
    #[serde(default)]
    arguments: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum McpStdioMode {
    Line,
    Header,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexMcpSpawnArgs {
    name: String,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    permission: Option<serde_json::Value>,
    #[serde(default)]
    wait_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexMcpSendArgs {
    target: String,
    message: String,
    #[serde(default)]
    interrupt: bool,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    wait_ms: Option<u64>,
    #[serde(default = "default_true")]
    update_cursor: bool,
    #[serde(default)]
    include_raw: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexMcpWaitArgs {
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default = "default_mcp_wait_timeout_seconds")]
    timeout_seconds: u64,
    #[serde(default = "default_true")]
    update_cursor: bool,
    #[serde(default)]
    include_raw: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexMcpCatchupArgs {
    #[serde(default)]
    target: Option<String>,
    #[serde(default = "default_true")]
    update_cursor: bool,
    #[serde(default)]
    include_raw: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexMcpReadArgs {
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default)]
    include_raw: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwarmMcpDelegateArgs {
    #[serde(default)]
    harness: Option<String>,
    name: String,
    #[serde(default)]
    target: Option<String>,
    message: String,
    #[serde(default)]
    team: Option<String>,
    #[serde(default)]
    workspace: Option<PathBuf>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    permission: Option<serde_json::Value>,
    #[serde(default)]
    interrupt: bool,
    #[serde(default)]
    fresh: bool,
    #[serde(default)]
    wait_ms: Option<u64>,
    #[serde(default = "default_true")]
    update_cursor: bool,
    #[serde(default)]
    include_details: bool,
    #[serde(default)]
    include_raw: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwarmMcpRetryArgs {
    #[serde(default)]
    harness: Option<String>,
    target: String,
    message: String,
    #[serde(default)]
    team: Option<String>,
    #[serde(default)]
    workspace: Option<PathBuf>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    permission: Option<serde_json::Value>,
    #[serde(default)]
    wait_ms: Option<u64>,
    #[serde(default)]
    include_details: bool,
    #[serde(default)]
    include_raw: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwarmMcpSteerArgs {
    #[serde(default)]
    harness: Option<String>,
    target: String,
    message: String,
    #[serde(default)]
    turn_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwarmMcpTargetArgs {
    #[serde(default)]
    harness: Option<String>,
    target: String,
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default = "default_mcp_wait_timeout_seconds")]
    timeout_seconds: u64,
    #[serde(default)]
    include_transcript: bool,
    #[serde(default)]
    include_raw: bool,
    #[serde(default = "default_true")]
    update_cursor: bool,
    #[serde(default)]
    limit: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwarmMcpBatchStatusArgs {
    targets: Vec<String>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default = "default_batch_status_event_limit")]
    event_limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwarmMcpStatusArgs {
    target: String,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default = "default_batch_status_event_limit")]
    event_limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwarmMcpBatchArtifactsArgs {
    targets: Vec<String>,
    #[serde(default)]
    artifact_log: Option<PathBuf>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    include_raw: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwarmMcpReadArgs {
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default)]
    include_reasoning: bool,
    #[serde(default)]
    include_raw: bool,
    #[serde(default)]
    limit: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwarmMcpDiffArgs {
    #[serde(default)]
    harness: Option<String>,
    target: String,
    #[serde(default)]
    message_id: Option<String>,
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default)]
    include_raw: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwarmMcpArtifactsArgs {
    target: String,
    #[serde(default)]
    artifact_log: Option<PathBuf>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    include_raw: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwarmMcpEventsArgs {
    target: String,
    #[serde(default)]
    event_log: Option<PathBuf>,
    #[serde(default)]
    after_cursor: Option<String>,
    #[serde(default)]
    cursor_key: Option<String>,
    #[serde(default)]
    use_stored_cursor: bool,
    #[serde(default)]
    update_stored_cursor: bool,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    include_raw: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwarmMcpConformanceArgs {
    #[serde(default)]
    include_release: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenCodeMcpDelegateArgs {
    name: String,
    message: String,
    #[serde(default)]
    team: Option<String>,
    #[serde(default)]
    workspace: Option<PathBuf>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    permission: Option<serde_json::Value>,
    #[serde(default)]
    interrupt: bool,
    #[serde(default)]
    fresh: bool,
    #[serde(default)]
    wait_ms: Option<u64>,
    #[serde(default)]
    include_details: bool,
    #[serde(default)]
    include_raw: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenCodeMcpListArgs {
    #[serde(default)]
    include_details: bool,
    #[serde(default)]
    include_raw: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenCodeMcpTargetArgs {
    target: String,
    #[serde(default = "default_mcp_wait_timeout_seconds")]
    timeout_seconds: u64,
    #[serde(default)]
    include_transcript: bool,
    #[serde(default)]
    include_raw: bool,
    #[serde(default)]
    limit: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenCodeMcpReadArgs {
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    include_reasoning: bool,
    #[serde(default)]
    include_raw: bool,
    #[serde(default)]
    limit: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenCodeMcpDiffArgs {
    target: String,
    #[serde(default)]
    message_id: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_batch_status_event_limit() -> usize {
    1
}

/// Default wait timeout for MCP wait calls, in seconds.
///
/// Aligns with Claude Code's MCP client default of 30s. Orchestrators that
/// need to block longer should poll wait repeatedly rather than passing a
/// huge timeout — see `MAX_MCP_WAIT_TIMEOUT_SECONDS`.
fn default_mcp_wait_timeout_seconds() -> u64 {
    30
}

/// Hard cap on MCP wait timeouts. Callers can request up to this much, but
/// not more — anything larger is silently clamped. Five minutes matches the
/// typical upper bound for "I'll wait inline" semantics in MCP clients.
const MAX_MCP_WAIT_TIMEOUT_SECONDS: u64 = 300;
const MAX_OPENCODE_LIST_LIVENESS_PROBES: usize = 16;

async fn run_codex_app_server_mcp(args: McpCodexAppServerArgs) -> anyhow::Result<()> {
    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut stdout = tokio::io::stdout();
    let mut mode = None;

    while let Some((message_mode, message)) = read_mcp_stdio_message(&mut reader, &mut mode).await?
    {
        if message.trim().is_empty() {
            continue;
        }

        let request = match serde_json::from_str::<McpJsonRpcRequest>(&message) {
            Ok(request) => request,
            Err(error) => {
                let response = mcp_error_response(serde_json::Value::Null, -32700, error);
                write_mcp_response(&mut stdout, message_mode, &response).await?;
                continue;
            }
        };

        let Some(id) = request.id.clone() else {
            if request.method == "notifications/initialized" {
                continue;
            }
            continue;
        };

        let response = match handle_codex_mcp_request(&args, request).await {
            Ok(result) => serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result,
            }),
            Err(error) => mcp_error_response(id, -32000, error),
        };
        write_mcp_response(&mut stdout, message_mode, &response).await?;
    }

    Ok(())
}

async fn read_mcp_stdio_message(
    reader: &mut BufReader<tokio::io::Stdin>,
    mode: &mut Option<McpStdioMode>,
) -> anyhow::Result<Option<(McpStdioMode, String)>> {
    let mut first_line = String::new();
    loop {
        first_line.clear();
        if reader.read_line(&mut first_line).await? == 0 {
            return Ok(None);
        }
        if !first_line.trim().is_empty() {
            break;
        }
    }

    let detected_mode = *mode.get_or_insert_with(|| {
        if first_line
            .trim_ascii_start()
            .to_ascii_lowercase()
            .starts_with("content-length:")
        {
            McpStdioMode::Header
        } else {
            McpStdioMode::Line
        }
    });

    match detected_mode {
        McpStdioMode::Line => Ok(Some((McpStdioMode::Line, first_line))),
        McpStdioMode::Header => {
            let mut content_length = parse_mcp_content_length(&first_line)?;
            let mut header_line = String::new();
            loop {
                header_line.clear();
                if reader.read_line(&mut header_line).await? == 0 {
                    anyhow::bail!("unexpected EOF while reading MCP stdio headers");
                }
                let trimmed = header_line.trim_ascii();
                if trimmed.is_empty() {
                    break;
                }
                if trimmed.to_ascii_lowercase().starts_with("content-length:") {
                    content_length = parse_mcp_content_length(&header_line)?;
                }
            }

            let mut body = vec![0; content_length];
            reader.read_exact(&mut body).await?;
            Ok(Some((McpStdioMode::Header, String::from_utf8(body)?)))
        }
    }
}

fn parse_mcp_content_length(line: &str) -> anyhow::Result<usize> {
    let (_, length) = line
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("invalid MCP Content-Length header"))?;
    Ok(length.trim_ascii().parse()?)
}

async fn write_mcp_response(
    stdout: &mut tokio::io::Stdout,
    mode: McpStdioMode,
    response: &serde_json::Value,
) -> anyhow::Result<()> {
    let body = serde_json::to_string(response)?;
    match mode {
        McpStdioMode::Line => {
            stdout.write_all(body.as_bytes()).await?;
            stdout.write_all(b"\n").await?;
        }
        McpStdioMode::Header => {
            stdout
                .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
                .await?;
            stdout.write_all(body.as_bytes()).await?;
        }
    }
    stdout.flush().await?;
    Ok(())
}

fn mcp_error_response(
    id: serde_json::Value,
    code: i64,
    error: impl std::fmt::Display,
) -> serde_json::Value {
    let message = error.to_string();
    let data = mcp_error_data(&message);
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
            "data": data,
        },
    })
}

fn mcp_error_data(message: &str) -> serde_json::Value {
    let category = if message.contains("codex app-server binary")
        && message.contains("was not found")
    {
        Some("missing_codex_binary")
    } else if message.contains("no persisted Codex app-server state") {
        Some("missing_codex_state")
    } else if message.contains("ephemeral app-server workers do not have a resumable rollout") {
        Some("non_resumable_codex_worker")
    } else if message.contains("requires a persisted --sock app-server") {
        Some("missing_codex_socket")
    } else if message.contains("unsupported MCP method") || message.contains("unsupported harness")
    {
        Some("unsupported")
    } else {
        None
    };

    category.map_or(
        serde_json::Value::Null,
        |category| serde_json::json!({ "category": category }),
    )
}

async fn handle_codex_mcp_request(
    args: &McpCodexAppServerArgs,
    request: McpJsonRpcRequest,
) -> anyhow::Result<serde_json::Value> {
    match request.method.as_str() {
        "initialize" => {
            let protocol_version = request
                .params
                .as_ref()
                .and_then(|params| params.get("protocolVersion"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("2025-06-18");
            Ok(serde_json::json!({
                "protocolVersion": protocol_version,
                "serverInfo": {
                    "name": "agentswarm-mcp",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": {
                    "tools": {},
                },
            }))
        }
        "ping" => Ok(serde_json::json!({})),
        "tools/list" => Ok(serde_json::json!({
            "tools": codex_mcp_tool_descriptors(),
        })),
        "tools/call" => {
            let params = serde_json::from_value::<McpToolCallParams>(
                request.params.unwrap_or(serde_json::Value::Null),
            )?;
            let arguments = params.arguments.unwrap_or(serde_json::Value::Null);
            let result = call_codex_mcp_tool(args, &params.name, arguments).await?;
            Ok(mcp_tool_result(result))
        }
        method => anyhow::bail!("unsupported MCP method: {method}"),
    }
}

async fn call_codex_mcp_tool(
    args: &McpCodexAppServerArgs,
    name: &str,
    arguments: serde_json::Value,
) -> anyhow::Result<serde_json::Value> {
    match name {
        "agentswarm.list" => {
            agents_mcp_list_value(&args.registry, &args.state.state, &args.opencode).await
        }
        "agentswarm.delegate" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpDelegateArgs>(arguments)?;
            agentswarm_mcp_delegate_value(args, tool_args).await
        }
        "agentswarm.abort" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpTargetArgs>(arguments)?;
            agentswarm_mcp_abort_value(args, tool_args).await
        }
        "agentswarm.steer" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpSteerArgs>(arguments)?;
            agentswarm_mcp_steer_value(args, tool_args).await
        }
        "agentswarm.retry" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpRetryArgs>(arguments)?;
            agentswarm_mcp_retry_value(args, tool_args).await
        }
        "agentswarm.wait" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpTargetArgs>(arguments)?;
            agentswarm_mcp_wait_value(args, tool_args).await
        }
        "agentswarm.status" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpStatusArgs>(arguments)?;
            agentswarm_mcp_status_value(args, tool_args).await
        }
        "agentswarm.batchStatus" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpBatchStatusArgs>(arguments)?;
            agentswarm_mcp_batch_status_value(args, tool_args).await
        }
        "agentswarm.batchArtifacts" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpBatchArtifactsArgs>(arguments)?;
            agentswarm_mcp_batch_artifacts_value(args, tool_args).await
        }
        "agentswarm.transcript" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpReadArgs>(arguments)?;
            agentswarm_mcp_transcript_value(args, tool_args).await
        }
        "agentswarm.trace" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpReadArgs>(arguments)?;
            agentswarm_mcp_trace_value(args, tool_args).await
        }
        "agentswarm.artifacts" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpArtifactsArgs>(arguments)?;
            agentswarm_mcp_artifacts_value(args, tool_args).await
        }
        "agentswarm.diff" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpDiffArgs>(arguments)?;
            agentswarm_mcp_diff_value(args, tool_args).await
        }
        "agentswarm.events" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpEventsArgs>(arguments)?;
            agentswarm_mcp_events_value(args, tool_args).await
        }
        "agentswarm.conformance" => {
            let tool_args = serde_json::from_value::<AgentSwarmMcpConformanceArgs>(arguments)?;
            Ok(agentswarm_mcp_conformance_value(tool_args))
        }
        "agents.list" => {
            agents_mcp_list_value(&args.registry, &args.state.state, &args.opencode).await
        }
        "agents.spawn" => {
            let tool_args = serde_json::from_value::<CodexMcpSpawnArgs>(arguments)?;
            codex_spawn_value(&args.registry, &args.state.state, &args.process, tool_args).await
        }
        "agents.send" => {
            let tool_args = serde_json::from_value::<CodexMcpSendArgs>(arguments)?;
            codex_send_value(&args.registry, &args.state.state, &args.process, tool_args).await
        }
        "agents.wait" => {
            let tool_args = serde_json::from_value::<CodexMcpWaitArgs>(arguments)?;
            codex_wait_value(&args.registry, &args.state.state, &args.process, tool_args).await
        }
        "agents.catchup" => {
            let tool_args = serde_json::from_value::<CodexMcpCatchupArgs>(arguments)?;
            codex_catchup_value(
                &args.registry,
                &args.state.state,
                &args.process,
                tool_args.target.as_deref(),
                tool_args.update_cursor,
                tool_args.include_raw,
            )
            .await
        }
        "agents.transcript" => {
            let tool_args = serde_json::from_value::<CodexMcpReadArgs>(arguments)?;
            codex_transcript_value(
                &args.registry,
                &args.state.state,
                &args.process,
                tool_args.target.as_deref(),
                tool_args.turn_id.as_deref(),
                tool_args.include_raw,
            )
            .await
        }
        "agents.trace" => {
            let tool_args = serde_json::from_value::<CodexMcpReadArgs>(arguments)?;
            codex_trace_value(
                &args.registry,
                &args.state.state,
                &args.process,
                tool_args.target.as_deref(),
                tool_args.turn_id.as_deref(),
                tool_args.include_raw,
            )
            .await
        }
        "opencode.list" => {
            let tool_args = serde_json::from_value::<OpenCodeMcpListArgs>(arguments)?;
            opencode_mcp_list_value(&args.registry, &args.opencode, tool_args).await
        }
        "opencode.delegate" => {
            let tool_args = serde_json::from_value::<OpenCodeMcpDelegateArgs>(arguments)?;
            opencode_mcp_delegate_value(&args.registry, &args.opencode, tool_args).await
        }
        "opencode.wait" => {
            let tool_args = serde_json::from_value::<OpenCodeMcpTargetArgs>(arguments)?;
            opencode_mcp_wait_value(&args.registry, &args.opencode, tool_args).await
        }
        "opencode.transcript" => {
            let tool_args = serde_json::from_value::<OpenCodeMcpReadArgs>(arguments)?;
            opencode_mcp_transcript_value(&args.registry, &args.opencode, tool_args).await
        }
        "opencode.trace" => {
            let tool_args = serde_json::from_value::<OpenCodeMcpReadArgs>(arguments)?;
            opencode_mcp_trace_value(&args.registry, &args.opencode, tool_args).await
        }
        "opencode.diff" => {
            let tool_args = serde_json::from_value::<OpenCodeMcpDiffArgs>(arguments)?;
            opencode_mcp_diff_value(&args.registry, &args.opencode, tool_args).await
        }
        _ => anyhow::bail!("unknown Codex MCP tool: {name}"),
    }
}

fn mcp_tool_result(structured: serde_json::Value) -> serde_json::Value {
    let text = mcp_tool_text(&structured);
    serde_json::json!({
        "content": [
            {
                "type": "text",
                "text": text,
            }
        ],
        "structuredContent": structured,
    })
}

fn mcp_tool_text(structured: &serde_json::Value) -> String {
    if let Some(text) = structured
        .get("mcpText")
        .and_then(serde_json::Value::as_str)
    {
        return text.to_string();
    }

    if let Some(agents) = structured
        .get("agents")
        .and_then(serde_json::Value::as_array)
    {
        let names = agents
            .iter()
            .filter_map(|agent| agent.get("alias").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>();
        if !names.is_empty() {
            return format!("{} agent(s): {}", names.len(), names.join(", "));
        }
    }

    if let Some(catchup) = structured.get("catchup").or(Some(structured))
        && let Some(count) = catchup
            .get("changedTurnCount")
            .and_then(serde_json::Value::as_u64)
    {
        let target = catchup
            .get("target")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("agent");
        return format!("{target}: {count} changed turn(s). Full data is in structuredContent.");
    }

    if let Some(turn_handle) = structured
        .get("turnHandle")
        .and_then(serde_json::Value::as_str)
    {
        return format!("Turn handle: {turn_handle}. Full data is in structuredContent.");
    }

    let text = serde_json::to_string_pretty(structured).unwrap_or_else(|_| structured.to_string());
    truncate_text(&text, 4_000)
}

fn codex_mcp_tool_descriptors() -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "name": "agentswarm.list",
            "description": "List persisted AgentSwarm agents and runtime bindings across supported harnesses.",
            "inputSchema": {
                "type": "object",
                "properties": {},
            },
        }),
        serde_json::json!({
            "name": "agentswarm.delegate",
            "description": "Create/reuse a persistent worker and send work through one unified AgentSwarm surface. Defaults to OpenCode; pass harness=codex_app_server for Codex.",
            "inputSchema": {
                "type": "object",
                "required": ["name", "message"],
                "properties": {
                    "harness": {"type": "string", "enum": ["opencode", "codex_app_server"]},
                    "name": {"type": "string"},
                    "target": {"type": "string"},
                    "message": {"type": "string"},
                    "team": {"type": "string"},
                    "workspace": {"type": "string"},
                    "agent": {"type": "string"},
                    "providerId": {"type": "string"},
                    "modelId": {"type": "string"},
                    "permission": {"type": "object"},
                    "interrupt": {"type": "boolean"},
                    "fresh": {"type": "boolean"},
                    "waitMs": {"type": "integer", "minimum": 0},
                    "updateCursor": {"type": "boolean"},
                    "includeDetails": {"type": "boolean"},
                    "includeRaw": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "agentswarm.abort",
            "description": "Abort in-flight work for a persisted worker through the unified AgentSwarm surface. OpenCode session abort and Codex app-server turn interrupt are supported.",
            "inputSchema": {
                "type": "object",
                "required": ["target"],
                "properties": {
                    "harness": {"type": "string", "enum": ["opencode", "codex_app_server"]},
                    "target": {"type": "string"},
                    "turnId": {"type": "string"}
                },
            },
        }),
        serde_json::json!({
            "name": "agentswarm.steer",
            "description": "Append steering text to an in-flight Codex app-server turn through the unified AgentSwarm surface.",
            "inputSchema": {
                "type": "object",
                "required": ["target", "message"],
                "properties": {
                    "harness": {"type": "string", "enum": ["codex_app_server"]},
                    "target": {"type": "string"},
                    "message": {"type": "string"},
                    "turnId": {"type": "string"}
                },
            },
        }),
        serde_json::json!({
            "name": "agentswarm.retry",
            "description": "Create a fresh OpenCode binding for a persisted alias and send a replacement prompt through the unified AgentSwarm surface.",
            "inputSchema": {
                "type": "object",
                "required": ["target", "message"],
                "properties": {
                    "harness": {"type": "string", "enum": ["opencode"]},
                    "target": {"type": "string"},
                    "message": {"type": "string"},
                    "team": {"type": "string"},
                    "workspace": {"type": "string"},
                    "agent": {"type": "string"},
                    "providerId": {"type": "string"},
                    "modelId": {"type": "string"},
                    "permission": {"type": "object"},
                    "waitMs": {"type": "integer", "minimum": 0},
                    "includeDetails": {"type": "boolean"},
                    "includeRaw": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "agentswarm.wait",
            "description": "Wait for a persisted worker through the unified AgentSwarm surface. Defaults to OpenCode; pass harness=codex_app_server for Codex.",
            "inputSchema": {
                "type": "object",
                "required": ["target"],
                "properties": {
                    "harness": {"type": "string", "enum": ["opencode", "codex_app_server"]},
                    "target": {"type": "string"},
                    "turnId": {"type": "string"},
                    "timeoutSeconds": {"type": "integer", "minimum": 0, "maximum": 300, "default": 30},
                    "includeTranscript": {"type": "boolean"},
                    "includeRaw": {"type": "boolean"},
                    "updateCursor": {"type": "boolean"},
                    "limit": {"type": "integer", "minimum": 1}
                },
            },
        }),
        serde_json::json!({
            "name": "agentswarm.status",
            "description": "Return one compact status summary for a persistent alias and refresh the selected registry binding's lastActive timestamp.",
            "inputSchema": {
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": {"type": "string"},
                    "harness": {"type": "string", "enum": ["opencode", "codex_app_server"]},
                    "eventLimit": {"type": "integer", "minimum": 0, "maximum": 5, "default": 1}
                },
            },
        }),
        serde_json::json!({
            "name": "agentswarm.batchStatus",
            "description": "Return compact status summaries for multiple persistent aliases without fetching transcripts, traces, or raw payloads.",
            "inputSchema": {
                "type": "object",
                "required": ["targets"],
                "properties": {
                    "targets": {
                        "type": "array",
                        "items": {"type": "string"},
                        "minItems": 1,
                        "maxItems": 16
                    },
                    "harness": {"type": "string", "enum": ["opencode", "codex_app_server"]},
                    "eventLimit": {"type": "integer", "minimum": 0, "maximum": 5, "default": 1}
                },
            },
        }),
        serde_json::json!({
            "name": "agentswarm.batchArtifacts",
            "title": "Batch AgentSwarm artifacts",
            "description": "Replay compact persisted artifact envelopes for multiple registry aliases without transcripts or raw provider payloads by default.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targets": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": 16
                    },
                    "artifactLog": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 0 },
                    "includeRaw": { "type": "boolean" }
                },
                "required": ["targets"]
            }
        }),
        serde_json::json!({
            "name": "agentswarm.transcript",
            "description": "Return a visible transcript through the unified AgentSwarm surface.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "harness": {"type": "string", "enum": ["opencode", "codex_app_server"]},
                    "target": {"type": "string"},
                    "turnId": {"type": "string"},
                    "includeReasoning": {"type": "boolean"},
                    "includeRaw": {"type": "boolean"},
                    "limit": {"type": "integer", "minimum": 1}
                },
            },
        }),
        serde_json::json!({
            "name": "agentswarm.trace",
            "description": "Return normalized trace events through the unified AgentSwarm surface.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "harness": {"type": "string", "enum": ["opencode", "codex_app_server"]},
                    "target": {"type": "string"},
                    "turnId": {"type": "string"},
                    "includeReasoning": {"type": "boolean"},
                    "includeRaw": {"type": "boolean"},
                    "limit": {"type": "integer", "minimum": 1}
                },
            },
        }),
        serde_json::json!({
            "name": "agentswarm.diff",
            "description": "Fetch diff artifacts through the unified AgentSwarm surface. OpenCode uses the harness diff endpoint; Codex app-server projects diff/file-change items from thread state.",
            "inputSchema": {
                "type": "object",
                "required": ["target"],
                "properties": {
                    "harness": {"type": "string", "enum": ["opencode", "codex_app_server"]},
                    "target": {"type": "string"},
                    "messageId": {"type": "string"},
                    "turnId": {"type": "string"},
                    "includeRaw": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "agentswarm.artifacts",
            "description": "Replay persisted artifact envelopes from the JSONL artifact index for an alias or raw agent ID.",
            "inputSchema": {
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": {"type": "string"},
                    "artifactLog": {"type": "string"},
                    "limit": {"type": "integer", "minimum": 1},
                    "includeRaw": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "agentswarm.events",
            "description": "Replay normalized AgentSwarm runtime events from the JSONL event log for an alias or raw agent ID.",
            "inputSchema": {
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": {"type": "string"},
                    "eventLog": {"type": "string"},
                    "afterCursor": {"type": "string"},
                    "cursorKey": {"type": "string"},
                    "useStoredCursor": {"type": "boolean"},
                    "updateStoredCursor": {"type": "boolean"},
                    "limit": {"type": "integer", "minimum": 1},
                    "includeRaw": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "agentswarm.conformance",
            "description": "Return the machine-readable harness conformance and capability matrix.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "includeRelease": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "agents.list",
            "description": "List persisted AgentSwarm registry agents and harness runtime bindings across harnesses. Use harness-specific send/delegate tools for messaging.",
            "inputSchema": {
                "type": "object",
                "properties": {},
            },
        }),
        serde_json::json!({
            "name": "agents.spawn",
            "description": "Create a persisted Codex worker thread and optionally send initial work.",
            "inputSchema": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": {"type": "string"},
                    "agent": {"type": "string"},
                    "prompt": {"type": "string"},
                    "providerId": {"type": "string"},
                    "modelId": {"type": "string"},
                    "permission": {"type": "object"},
                    "waitMs": {"type": "integer", "minimum": 0}
                },
            },
        }),
        serde_json::json!({
            "name": "agents.send",
            "description": "Send a turn to a persisted Codex agent and return a turn handle.",
            "inputSchema": {
                "type": "object",
                "required": ["target", "message"],
                "properties": {
                    "target": {"type": "string"},
                    "message": {"type": "string"},
                    "interrupt": {"type": "boolean"},
                    "providerId": {"type": "string"},
                    "modelId": {"type": "string"},
                    "waitMs": {"type": "integer", "minimum": 0},
                    "updateCursor": {"type": "boolean"},
                    "includeRaw": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "agents.wait",
            "description": "Wait for a Codex turn handle and return the catchup delta since the saved cursor. timeoutSeconds defaults to 30s and is capped at 300s — poll repeatedly for longer waits.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {"type": "string"},
                    "turnId": {"type": "string"},
                    "timeoutSeconds": {"type": "integer", "minimum": 0, "maximum": 300, "default": 30},
                    "updateCursor": {"type": "boolean"},
                    "includeRaw": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "agents.catchup",
            "description": "Return a summary of thread changes since the saved observation cursor.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {"type": "string"},
                    "updateCursor": {"type": "boolean"},
                    "includeRaw": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "agents.transcript",
            "description": "Return the visible text transcript for a Codex agent thread.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {"type": "string"},
                    "turnId": {"type": "string"},
                    "includeRaw": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "agents.trace",
            "description": "Return normalized trace/tool/artifact events for a Codex agent thread.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {"type": "string"},
                    "turnId": {"type": "string"},
                    "includeRaw": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "opencode.list",
            "description": "List persisted AgentSwarm OpenCode agents and their runtime handles.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "includeDetails": {"type": "boolean"},
                    "includeRaw": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "opencode.delegate",
            "description": "Create or reuse a persistent OpenCode worker, send it a message, and return handles without inline streaming.",
            "inputSchema": {
                "type": "object",
                "required": ["name", "message"],
                "properties": {
                    "name": {"type": "string"},
                    "message": {"type": "string"},
                    "team": {"type": "string"},
                    "workspace": {"type": "string"},
                    "agent": {"type": "string"},
                    "providerId": {"type": "string"},
                    "modelId": {"type": "string"},
                    "permission": {"type": "object"},
                    "interrupt": {"type": "boolean"},
                    "fresh": {"type": "boolean"},
                    "waitMs": {"type": "integer", "minimum": 0},
                    "includeDetails": {"type": "boolean"},
                    "includeRaw": {"type": "boolean"}
                },
            },
        }),
        serde_json::json!({
            "name": "opencode.wait",
            "description": "Wait for a persisted OpenCode worker or raw session ID and optionally include the latest transcript. timeoutSeconds defaults to 30s and is capped at 300s — poll repeatedly for longer waits.",
            "inputSchema": {
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": {"type": "string"},
                    "timeoutSeconds": {"type": "integer", "minimum": 0, "maximum": 300, "default": 30},
                    "includeTranscript": {"type": "boolean"},
                    "includeRaw": {"type": "boolean"},
                    "limit": {"type": "integer", "minimum": 1}
                },
            },
        }),
        serde_json::json!({
            "name": "opencode.transcript",
            "description": "Return the visible text transcript for a persisted OpenCode worker or raw session ID.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {"type": "string"},
                    "includeRaw": {"type": "boolean"},
                    "limit": {"type": "integer", "minimum": 1}
                },
            },
        }),
        serde_json::json!({
            "name": "opencode.trace",
            "description": "Return normalized OpenCode message parts including reasoning and tool calls.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {"type": "string"},
                    "includeReasoning": {"type": "boolean"},
                    "includeRaw": {"type": "boolean"},
                    "limit": {"type": "integer", "minimum": 1}
                },
            },
        }),
        serde_json::json!({
            "name": "opencode.diff",
            "description": "Fetch OpenCode diff artifacts for a persisted worker or raw session ID.",
            "inputSchema": {
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": {"type": "string"},
                    "messageId": {"type": "string"}
                },
            },
        }),
    ]
}

async fn run_codex_app_server_serve(args: CodexAppServerServeArgs) -> anyhow::Result<()> {
    let sock = if let Some(sock) = args.process.sock.as_deref() {
        absolute_path(sock)?
    } else {
        absolute_path(default_codex_app_server_sock_path())?
    };
    if let Some(parent) = sock.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let listen = format!("unix://{}", sock.display());
    println!("Starting codex app-server on {listen}");
    let mut command = tokio::process::Command::new(args.process.bin.as_deref().unwrap_or("codex"));
    command
        .arg("app-server")
        .arg("--listen")
        .arg(&listen)
        .args(args.process.args)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let status = command.status().await?;
    if !status.success() {
        anyhow::bail!("codex app-server exited with {status}");
    }
    Ok(())
}

async fn run_codex_app_server_start(args: CodexAppServerStartArgs) -> anyhow::Result<()> {
    let workspace = absolute_path(&args.workspace)?;
    let socket = args
        .process
        .sock
        .as_deref()
        .map(absolute_path)
        .transpose()?;
    let client = spawn_codex_app_server_client(&args.process, socket.as_ref()).await?;
    client.initialize().await?;

    let model = harness_model_ref(args.provider_id, args.model_id);
    let title = args.title.unwrap_or_else(|| args.name.clone());
    let thread = client
        .thread_start(CodexThreadStartParams {
            cwd: Some(workspace.display().to_string()),
            model: model.as_ref().map(|model| model.model_id.clone()),
            model_provider: model.as_ref().map(|model| model.provider_id.clone()),
            service_name: Some(title.clone()),
            developer_instructions: Some(format!(
                "This is the AgentSwarm root team thread for workspace {}.",
                workspace.display()
            )),
            config: parse_json_opt(args.permission)?,
            ..CodexThreadStartParams::default()
        })
        .await?;

    let identity = load_or_create_local_agent_identity(&args.state.state, &args.name).await?;
    let runtime = codex_runtime_binding(
        &identity,
        &thread.id,
        &workspace,
        serde_json::json!({
            "harness": "codex_app_server",
            "codex": compact_codex_thread_raw(thread.raw),
        }),
    );
    let session = CodexAppServerSession {
        version: 1,
        name: args.name,
        workspace,
        socket,
        team: StoredCodexThread {
            identity,
            runtime,
            title: Some(title),
            last_turn_id: None,
            observation: CodexObservationCursor::default(),
            metadata: serde_json::Value::Null,
        },
        agents: BTreeMap::new(),
    };
    save_codex_session(&args.state.state, &session)?;
    print_json(&serde_json::json!({
        "state": args.state.state,
        "session": session,
    }))
}

async fn run_codex_app_server_attach(args: CodexAppServerAttachArgs) -> anyhow::Result<()> {
    let existing = load_codex_session_opt(&args.state.state).await?;
    let attach_as_team = args.team || existing.is_none();
    let socket = args
        .process
        .sock
        .as_deref()
        .map(absolute_path)
        .transpose()?
        .or_else(|| existing.as_ref().and_then(|session| session.socket.clone()));
    let workspace = if attach_as_team {
        absolute_path(&args.workspace)?
    } else if let Some(session) = existing.as_ref() {
        session.workspace.clone()
    } else {
        absolute_path(&args.workspace)?
    };
    let client = spawn_codex_app_server_client(&args.process, socket.as_ref()).await?;
    client.initialize().await?;
    let thread = client
        .thread_resume(
            &args.thread_id,
            CodexThreadOpenOptions {
                cwd: Some(workspace.display().to_string()),
                exclude_turns: Some(!args.include_turns),
                ..CodexThreadOpenOptions::default()
            },
        )
        .await?;

    let identity = if let Some(identity) =
        existing_codex_identity(existing.as_ref(), &args.name, attach_as_team)
    {
        identity.clone()
    } else {
        load_or_create_local_agent_identity(&args.state.state, &args.name).await?
    };
    let runtime = codex_runtime_binding(
        &identity,
        &thread.id,
        &workspace,
        serde_json::json!({
            "harness": "codex_app_server",
            "attached": true,
            "codex": compact_codex_thread_raw(thread.raw),
        }),
    );
    let stored = StoredCodexThread {
        identity,
        runtime,
        title: args.title.clone().or_else(|| Some(args.name.clone())),
        last_turn_id: args.last_turn_id,
        observation: CodexObservationCursor::default(),
        metadata: serde_json::Value::Null,
    };

    let mut session = existing.unwrap_or_else(|| CodexAppServerSession {
        version: 1,
        name: args.name.clone(),
        workspace: workspace.clone(),
        socket: socket.clone(),
        team: stored.clone(),
        agents: BTreeMap::new(),
    });
    if attach_as_team {
        session.name = args.name.clone();
        session.workspace = workspace;
        session.socket = socket;
        session.team = stored.clone();
        session.agents.remove(&args.name);
    } else {
        if args.process.sock.is_some() {
            session.socket = socket;
        }
        session.agents.insert(args.name.clone(), stored.clone());
    }
    save_codex_session(&args.state.state, &session)?;
    print_json(&serde_json::json!({
        "state": args.state.state,
        "attachedAs": if attach_as_team { "team" } else { "agent" },
        "name": args.name,
        "thread": stored,
        "status": thread.status,
    }))
}

async fn run_codex_app_server_spawn(args: CodexAppServerSpawnArgs) -> anyhow::Result<()> {
    let mut session = load_codex_session(&args.state.state).await?;
    ensure_worker_creation_resumable(&args.process, &session, args.prompt.is_some(), args.wait_ms)?;
    let client = spawn_codex_session_client(&args.process, &session).await?;
    client.initialize().await?;

    let model = harness_model_ref(args.provider_id, args.model_id);
    let parent_thread_id = session.team.thread_id().to_string();
    let thread = client
        .thread_start(CodexThreadStartParams {
            cwd: Some(session.workspace.display().to_string()),
            model: model.as_ref().map(|model| model.model_id.clone()),
            model_provider: model.as_ref().map(|model| model.provider_id.clone()),
            service_name: Some(args.name.clone()),
            base_instructions: args.agent.clone(),
            developer_instructions: Some(format!(
                "You are AgentSwarm worker `{}`. Parent team thread: {}. Workspace: {}.",
                args.name,
                parent_thread_id,
                session.workspace.display()
            )),
            config: parse_json_opt(args.permission)?,
        })
        .await?;

    let identity = if let Some(identity) = session
        .agents
        .get(&args.name)
        .map(|agent| agent.identity.clone())
    {
        identity
    } else {
        load_or_create_local_agent_identity(&args.state.state, &args.name).await?
    };
    let runtime = codex_runtime_binding(
        &identity,
        &thread.id,
        &session.workspace,
        serde_json::json!({
            "harness": "codex_app_server",
            "agent": args.agent,
            "parentThreadId": parent_thread_id,
            "codex": compact_codex_thread_raw(thread.raw),
        }),
    );
    let mut stored = StoredCodexThread {
        identity,
        runtime,
        title: Some(args.name.clone()),
        last_turn_id: None,
        observation: CodexObservationCursor::default(),
        metadata: serde_json::Value::Null,
    };
    let send = if let Some(prompt) = args.prompt {
        let result = send_codex_text_turn(&client, &thread.id, prompt, model, args.wait_ms).await?;
        stored.last_turn_id = Some(result.turn_id.clone());
        Some(result)
    } else {
        None
    };

    session.agents.insert(args.name.clone(), stored.clone());
    save_codex_session(&args.state.state, &session)?;
    print_json(&serde_json::json!({
        "state": args.state.state,
        "agent": args.name,
        "thread": stored,
        "send": send,
    }))
}

async fn run_codex_app_server_fork(args: CodexAppServerForkArgs) -> anyhow::Result<()> {
    let mut session = load_codex_session(&args.state.state).await?;
    ensure_worker_creation_resumable(&args.process, &session, args.prompt.is_some(), args.wait_ms)?;
    let source = codex_target_thread(&session, args.source.as_deref())?;
    let source_thread_id = source.thread_id().to_string();
    let client = spawn_codex_session_client(&args.process, &session).await?;
    client.initialize().await?;

    let model = harness_model_ref(args.provider_id, args.model_id);
    let thread = client
        .thread_fork(
            &source_thread_id,
            CodexThreadOpenOptions {
                cwd: Some(session.workspace.display().to_string()),
                model: model.as_ref().map(|model| model.model_id.clone()),
                model_provider: model.as_ref().map(|model| model.provider_id.clone()),
                developer_instructions: Some(format!(
                    "You are AgentSwarm forked worker `{}`. Source thread: {}. Workspace: {}.",
                    args.name,
                    source_thread_id,
                    session.workspace.display()
                )),
                config: parse_json_opt(args.permission)?,
                exclude_turns: Some(false),
                ephemeral: Some(false),
                ..CodexThreadOpenOptions::default()
            },
        )
        .await?;

    let identity = if let Some(identity) = session
        .agents
        .get(&args.name)
        .map(|agent| agent.identity.clone())
    {
        identity
    } else {
        load_or_create_local_agent_identity(&args.state.state, &args.name).await?
    };
    let runtime = codex_runtime_binding(
        &identity,
        &thread.id,
        &session.workspace,
        serde_json::json!({
            "harness": "codex_app_server",
            "sourceThreadId": source_thread_id,
            "codex": compact_codex_thread_raw(thread.raw),
        }),
    );
    let mut stored = StoredCodexThread {
        identity,
        runtime,
        title: Some(args.name.clone()),
        last_turn_id: None,
        observation: CodexObservationCursor::default(),
        metadata: serde_json::Value::Null,
    };
    let send = if let Some(prompt) = args.prompt {
        let result = send_codex_text_turn(&client, &thread.id, prompt, model, args.wait_ms).await?;
        stored.last_turn_id = Some(result.turn_id.clone());
        Some(result)
    } else {
        None
    };

    session.agents.insert(args.name.clone(), stored.clone());
    save_codex_session(&args.state.state, &session)?;
    print_json(&serde_json::json!({
        "state": args.state.state,
        "agent": args.name,
        "thread": stored,
        "send": send,
    }))
}

async fn run_codex_app_server_send(args: CodexAppServerSendArgs) -> anyhow::Result<()> {
    let mut session = load_codex_session(&args.state.state).await?;
    if !has_persistent_codex_socket(&args.process, &session) && args.wait_ms.is_none() {
        anyhow::bail!(
            "send without --wait-ms requires a persisted --sock app-server; run `agentswarm codex-app-server serve --sock <path>` and `start --sock <path>` first"
        );
    }

    let thread_id = codex_target_thread(&session, Some(&args.target))?
        .thread_id()
        .to_string();
    let previous_turn_id = codex_target_thread(&session, Some(&args.target))?
        .last_turn_id
        .clone();
    let client = spawn_codex_session_client(&args.process, &session).await?;
    client.initialize().await?;
    client
        .thread_resume(
            &thread_id,
            CodexThreadOpenOptions {
                cwd: Some(session.workspace.display().to_string()),
                exclude_turns: Some(true),
                ..CodexThreadOpenOptions::default()
            },
        )
        .await?;

    if args.interrupt
        && let Some(turn_id) = previous_turn_id.as_deref()
    {
        let _ = client.turn_interrupt(&thread_id, turn_id).await;
    }

    let model = harness_model_ref(args.provider_id, args.model_id);
    let result =
        send_codex_text_turn(&client, &thread_id, args.message, model, args.wait_ms).await?;
    codex_target_thread_mut(&mut session, &args.target)?.last_turn_id =
        Some(result.turn_id.clone());
    save_codex_session(&args.state.state, &session)?;

    let artifacts = if args.artifacts {
        Some(client.raw_notifications().await)
    } else {
        None
    };
    print_json(&serde_json::json!({
        "state": args.state.state,
        "target": args.target,
        "threadId": thread_id,
        "send": result,
        "artifacts": artifacts,
    }))
}

async fn run_codex_app_server_steer(args: CodexAppServerSteerArgs) -> anyhow::Result<()> {
    let session = load_codex_session(&args.state.state).await?;
    if !has_persistent_codex_socket(&args.process, &session) {
        anyhow::bail!("turn/steer requires a persisted --sock app-server connection");
    }

    let thread = codex_target_thread(&session, Some(&args.target))?;
    let expected_turn_id = args
        .turn_id
        .or_else(|| thread.last_turn_id.clone())
        .ok_or_else(|| anyhow::anyhow!("no turn id supplied and target has no lastTurnId"))?;
    let thread_id = thread.thread_id().to_string();
    let client = spawn_codex_session_client(&args.process, &session).await?;
    client.initialize().await?;
    let turn_id = client
        .turn_steer(&thread_id, &expected_turn_id, args.message)
        .await?;
    print_json(&serde_json::json!({
        "target": args.target,
        "threadId": thread_id,
        "turnId": turn_id,
    }))
}

async fn run_codex_app_server_wait(args: CodexAppServerWaitArgs) -> anyhow::Result<()> {
    let session = load_codex_session(&args.state.state).await?;
    let thread = codex_target_thread(&session, Some(&args.target))?;
    let turn_id = args
        .turn_id
        .or_else(|| thread.last_turn_id.clone())
        .ok_or_else(|| anyhow::anyhow!("no turn id supplied and target has no lastTurnId"))?;
    let thread_id = thread.thread_id().to_string();
    let client = spawn_codex_session_client(&args.process, &session).await?;
    client.initialize().await?;
    client
        .thread_resume(
            &thread_id,
            CodexThreadOpenOptions {
                cwd: Some(session.workspace.display().to_string()),
                exclude_turns: Some(true),
                ..CodexThreadOpenOptions::default()
            },
        )
        .await?;
    let wait = wait_for_codex_turn(
        &client,
        &thread_id,
        &turn_id,
        Duration::from_millis(args.timeout_ms),
    )
    .await?;
    print_json(&serde_json::json!({
        "target": args.target,
        "threadId": thread_id,
        "turnId": turn_id,
        "wait": wait,
    }))
}

async fn run_codex_app_server_catchup(args: CodexAppServerCatchupArgs) -> anyhow::Result<()> {
    let registry = AgentRegistryArgs {
        state_dir: PathBuf::from(".agentswarm"),
    };
    let catchup = codex_catchup_value(
        &registry,
        &args.state.state,
        &args.process,
        args.target.as_deref(),
        !args.no_update,
        args.raw,
    )
    .await?;
    print_json(&catchup)
}

async fn run_codex_app_server_transcript(args: CodexAppServerTranscriptArgs) -> anyhow::Result<()> {
    let registry = AgentRegistryArgs {
        state_dir: PathBuf::from(".agentswarm"),
    };
    let transcript = codex_transcript_value(
        &registry,
        &args.state.state,
        &args.process,
        args.target.as_deref(),
        args.turn_id.as_deref(),
        args.raw,
    )
    .await?;
    print_json(&transcript)
}

async fn run_codex_app_server_trace(args: CodexAppServerTraceArgs) -> anyhow::Result<()> {
    let registry = AgentRegistryArgs {
        state_dir: PathBuf::from(".agentswarm"),
    };
    let trace = codex_trace_value(
        &registry,
        &args.state.state,
        &args.process,
        args.target.as_deref(),
        args.turn_id.as_deref(),
        args.raw,
    )
    .await?;
    print_json(&trace)
}

async fn run_codex_app_server_status(args: CodexAppServerStatusArgs) -> anyhow::Result<()> {
    let session = load_codex_session(&args.state.state).await?;
    let target = codex_target_thread(&session, args.target.as_deref())?;
    let thread_id = target.thread_id().to_string();
    let client = spawn_codex_session_client(&args.process, &session).await?;
    client.initialize().await?;
    client
        .thread_resume(
            &thread_id,
            CodexThreadOpenOptions {
                cwd: Some(session.workspace.display().to_string()),
                exclude_turns: Some(!args.include_turns),
                ..CodexThreadOpenOptions::default()
            },
        )
        .await?;
    let thread = client.thread_read(&thread_id, args.include_turns).await?;
    print_json(&serde_json::json!({
        "target": args.target.unwrap_or_else(|| "team".to_string()),
        "threadId": thread_id,
        "status": thread.status,
        "thread": thread.raw,
    }))
}

async fn run_codex_app_server_review(args: CodexAppServerReviewArgs) -> anyhow::Result<()> {
    let mut session = load_codex_session(&args.state.state).await?;
    ensure_persistent_or_wait(&args.process, &session, true, args.wait_ms)?;
    let target_thread = codex_target_thread(&session, args.target.as_deref())?;
    let thread_id = target_thread.thread_id().to_string();
    let client = spawn_codex_session_client(&args.process, &session).await?;
    client.initialize().await?;
    client
        .thread_resume(
            &thread_id,
            CodexThreadOpenOptions {
                cwd: Some(session.workspace.display().to_string()),
                exclude_turns: Some(true),
                ..CodexThreadOpenOptions::default()
            },
        )
        .await?;

    let review = client
        .review_start(
            &thread_id,
            codex_review_target(&args),
            args.detached.then_some("detached"),
        )
        .await?;
    let wait = if let Some(wait_ms) = args.wait_ms {
        Some(
            wait_for_codex_turn(
                &client,
                &review.review_thread_id,
                &review.turn.id,
                Duration::from_millis(wait_ms),
            )
            .await?,
        )
    } else {
        None
    };
    let saved_as = if args.detached {
        if let Some(save_as) = args.save_as.clone() {
            let identity = if let Some(identity) = session
                .agents
                .get(&save_as)
                .map(|agent| agent.identity.clone())
            {
                identity
            } else {
                load_or_create_local_agent_identity(&args.state.state, &save_as).await?
            };
            let runtime = codex_runtime_binding(
                &identity,
                &review.review_thread_id,
                &session.workspace,
                serde_json::json!({
                    "harness": "codex_app_server",
                    "reviewOfThreadId": thread_id.clone(),
                    "codex": review.raw.clone(),
                }),
            );
            session.agents.insert(
                save_as.clone(),
                StoredCodexThread {
                    identity,
                    runtime,
                    title: Some(save_as.clone()),
                    last_turn_id: Some(review.turn.id.clone()),
                    observation: CodexObservationCursor::default(),
                    metadata: serde_json::Value::Null,
                },
            );
            save_codex_session(&args.state.state, &session)?;
            Some(save_as)
        } else {
            None
        }
    } else {
        if let Some(name) = args.target.as_deref() {
            codex_target_thread_mut(&mut session, name)?.last_turn_id =
                Some(review.turn.id.clone());
        } else {
            session.team.last_turn_id = Some(review.turn.id.clone());
        }
        save_codex_session(&args.state.state, &session)?;
        None
    };
    print_json(&serde_json::json!({
        "target": args.target.unwrap_or_else(|| "team".to_string()),
        "threadId": thread_id,
        "reviewThreadId": review.review_thread_id,
        "turnId": review.turn.id,
        "savedAs": saved_as,
        "wait": wait,
        "review": review.raw,
    }))
}

async fn run_pi(command: PiCommand) -> anyhow::Result<()> {
    match command {
        PiCommand::Run(args) => {
            let ProcessHarnessRunArgs {
                harness,
                program,
                args,
                cwd,
            } = args;
            let mut config = PiConfig::default();
            if let Some(program) = program {
                config.program = program;
            }
            if !args.is_empty() {
                config.args = args;
            }
            config.current_dir = cwd;

            let store = event_store_for_run(&harness)?;
            let adapter = PiAdapter::new(config).with_event_store(store);
            run_harness_round_trip(&adapter, harness, "pi").await
        }
    }
}

async fn run_claude_sdk(command: ClaudeSdkCommand) -> anyhow::Result<()> {
    match command {
        ClaudeSdkCommand::Run(args) => {
            let ProcessHarnessRunArgs {
                harness,
                program,
                args,
                cwd,
            } = args;
            let mut config = ClaudeSdkConfig::default();
            if let Some(program) = program {
                config.program = program;
            }
            if !args.is_empty() {
                config.args = args;
            }
            config.current_dir = cwd;

            let store = event_store_for_run(&harness)?;
            let adapter = ClaudeSdkAdapter::spawn(config)
                .await?
                .with_event_store(store);
            run_harness_round_trip(&adapter, harness, "claude_sdk").await
        }
    }
}

fn event_store_for_run(args: &HarnessRunArgs) -> anyhow::Result<EventStore> {
    Ok(EventStore::with_jsonl_log(&args.event_log, 1024)?)
}

async fn run_harness_round_trip<A>(
    adapter: &A,
    args: HarnessRunArgs,
    harness: &str,
) -> anyhow::Result<()>
where
    A: HarnessAdapter + ?Sized,
{
    let permission = parse_json_opt(args.permission)?;
    let model = harness_model_ref(args.provider_id, args.model_id);
    let team = adapter
        .create_team(TeamSpec {
            name: args.name.clone(),
            title: args.title,
            permission: permission.clone(),
            workspace_id: args.workspace_id,
        })
        .await?;
    let agent = adapter
        .spawn_agent(SpawnSpec {
            team_id: team.id.clone(),
            name: args.worker,
            agent: args.agent.clone(),
            model: model.clone(),
            prompt: None,
            permission,
        })
        .await?;

    let message_id = if let Some(prompt) = args.prompt {
        Some(
            adapter
                .send_message(
                    &agent.id,
                    AgentMessage {
                        text: prompt,
                        agent: args.agent,
                        model,
                        no_reply: false,
                    },
                    SendOptions {
                        interrupt: args.interrupt,
                    },
                )
                .await?,
        )
    } else {
        None
    };

    let wait = if let Some(wait_ms) = args.wait_ms {
        Some(
            adapter
                .wait(
                    std::slice::from_ref(&agent.id),
                    Duration::from_millis(wait_ms),
                )
                .await?,
        )
    } else {
        None
    };
    let status = adapter.status(&agent.id).await?;
    let artifacts = if args.artifacts {
        Some(adapter.artifacts(&agent.id).await?)
    } else {
        None
    };

    print_json(&serde_json::json!({
        "harness": harness,
        "team": team,
        "agent": agent,
        "messageId": message_id,
        "wait": wait,
        "status": status,
        "artifacts": artifacts,
    }))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CodexSendResult {
    turn_id: String,
    wait: Option<CodexWaitResult>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CodexWaitResult {
    completed: bool,
    final_status: Option<String>,
    timed_out: bool,
}

async fn spawn_codex_session_client(
    process: &CodexAppServerProcessArgs,
    session: &CodexAppServerSession,
) -> anyhow::Result<CodexAppServerClient> {
    spawn_codex_app_server_client(process, session.socket.as_ref()).await
}

async fn spawn_codex_app_server_client(
    process: &CodexAppServerProcessArgs,
    session_socket: Option<&PathBuf>,
) -> anyhow::Result<CodexAppServerClient> {
    let socket = process
        .sock
        .as_deref()
        .map(absolute_path)
        .transpose()?
        .or_else(|| session_socket.cloned());
    let args = if let Some(socket) = socket {
        let mut args = vec![
            "proxy".to_string(),
            "--sock".to_string(),
            socket.display().to_string(),
        ];
        args.extend(process.args.clone());
        args
    } else {
        process.args.clone()
    };
    Ok(
        CodexAppServerClient::spawn_with_options(CodexAppServerSpawnOptions {
            bin: process.bin.clone(),
            args,
        })
        .await?,
    )
}

async fn send_codex_text_turn(
    client: &CodexAppServerClient,
    thread_id: &str,
    text: String,
    model: Option<HarnessModelRef>,
    wait_ms: Option<u64>,
) -> anyhow::Result<CodexSendResult> {
    let turn = client
        .turn_start(
            thread_id,
            text,
            CodexTurnOverrides {
                model: model.map(|model| model.model_id),
            },
        )
        .await?;
    let wait = if let Some(wait_ms) = wait_ms {
        Some(
            wait_for_codex_turn(client, thread_id, &turn.id, Duration::from_millis(wait_ms))
                .await?,
        )
    } else {
        None
    };
    Ok(CodexSendResult {
        turn_id: turn.id,
        wait,
    })
}

async fn wait_for_codex_turn(
    client: &CodexAppServerClient,
    thread_id: &str,
    turn_id: &str,
    timeout: Duration,
) -> anyhow::Result<CodexWaitResult> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if client
            .wait_for_completed_turn(thread_id, turn_id, Duration::from_millis(0))
            .await?
        {
            return Ok(CodexWaitResult {
                completed: true,
                final_status: Some("completed".to_string()),
                timed_out: false,
            });
        }

        if let Ok(thread) = client.thread_read(thread_id, true).await
            && let Some(status) = codex_turn_status(&thread.raw, turn_id)
            && codex_turn_status_is_final(&status)
        {
            return Ok(CodexWaitResult {
                completed: status == "completed",
                final_status: Some(status),
                timed_out: false,
            });
        }

        if tokio::time::Instant::now() >= deadline {
            return Ok(CodexWaitResult {
                completed: false,
                final_status: None,
                timed_out: true,
            });
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        tokio::time::sleep(remaining.min(Duration::from_millis(500))).await;
    }
}

async fn agents_mcp_list_value(
    registry_args: &AgentRegistryArgs,
    codex_state_path: &Path,
    opencode_config: &OpenCodeMcpConfigArgs,
) -> anyhow::Result<serde_json::Value> {
    let legacy_sync =
        sync_known_harness_state_to_registry(registry_args, codex_state_path, opencode_config)
            .await;
    let registry = open_registry(registry_args).await?;
    let records = registry
        .list_agents()
        .await
        .map_err(|e| anyhow::anyhow!("list registry agents: {e}"))?;
    let opencode_liveness = opencode_liveness_by_registry_records(opencode_config, &records)
        .await
        .unwrap_or_default();
    let agents = records
        .iter()
        .map(|record| registry_agent_summary(record, &opencode_liveness))
        .collect::<Vec<_>>();
    let codex_ready = load_codex_session_opt(codex_state_path).await?.is_some();
    let aliases = agents
        .iter()
        .filter_map(|agent| agent.get("alias").and_then(serde_json::Value::as_str))
        .collect::<Vec<_>>();
    let mcp_text = if aliases.is_empty() {
        format!(
            "No registry agents in {}. Legacy Codex app-server state ready: {}. Use `agentswarm agent migrate` to import legacy harness JSON state into the registry.",
            registry_args.state_dir.display(),
            codex_ready
        )
    } else {
        format!(
            "{} registry agent(s): {}. Legacy Codex app-server state ready: {}.",
            aliases.len(),
            aliases.join(", "),
            codex_ready
        )
    };

    Ok(serde_json::json!({
        "mcpText": mcp_text,
        "source": "registry.sled",
        "state": &registry_args.state_dir,
        "agents": agents,
        "codex": {
            "source": "codex-app-server.json",
            "state": codex_state_path,
            "ready": codex_ready,
        },
        "legacySync": legacy_sync,
        "migrateHint": "Run `agentswarm agent migrate --state-dir .agentswarm` when legacy per-harness state should become registry-discoverable.",
    }))
}

fn registry_agent_summary(
    record: &agentswarm_registry::AgentRecord,
    opencode_liveness: &HashMap<String, serde_json::Value>,
) -> serde_json::Value {
    let bindings = record
        .bindings
        .iter()
        .map(|binding| registry_binding_summary(binding, opencode_liveness))
        .collect::<Vec<_>>();
    serde_json::json!({
        "alias": &record.identity.name,
        "displayName": &record.display_name,
        "agentHandle": &record.identity.did,
        "identity": &record.identity,
        "bindingCount": bindings.len(),
        "bindings": bindings,
        "policy": &record.policy,
        "scope": record.scope,
        "createdAt": &record.created_at,
        "updatedAt": &record.updated_at,
    })
}

fn registry_binding_summary(
    binding: &agentswarm_registry::RuntimeBindingV1,
    opencode_liveness: &HashMap<String, serde_json::Value>,
) -> serde_json::Value {
    let mut summary = serde_json::json!({
        "id": &binding.id,
        "harness": &binding.harness,
        "externalId": &binding.external_id,
        "runtimeHandle": registry_runtime_handle(binding),
        "messagingTool": registry_messaging_tool(binding),
        "model": &binding.model,
        "workspace": &binding.workspace,
        "lastActive": &binding.last_active,
        "workload": &binding.workload,
        "delegation": &binding.delegation,
        "metadata": &binding.metadata,
        "options": &binding.options,
    });
    if let Some(object) = summary.as_object_mut() {
        let binding_liveness = if binding.harness == "opencode" {
            opencode_liveness
                .get(&binding.external_id)
                .cloned()
                .unwrap_or_else(|| opencode_liveness_from_status(&binding.external_id, None, None))
        } else {
            serde_json::json!({
                "status": "unverified",
                "detail": "liveness_unsupported",
                "harness": &binding.harness,
            })
        };
        object.insert("bindingLiveness".to_string(), binding_liveness);
    }
    summary
}

fn registry_runtime_handle(binding: &agentswarm_registry::RuntimeBindingV1) -> String {
    match binding.harness.as_str() {
        "opencode" => opencode_runtime_handle(&binding.external_id),
        "codex_app_server" => codex_runtime_handle(&binding.external_id),
        harness => format!("{harness}:{}", binding.external_id),
    }
}

fn registry_messaging_tool(
    binding: &agentswarm_registry::RuntimeBindingV1,
) -> Option<&'static str> {
    match binding.harness.as_str() {
        "opencode" | "codex_app_server" => Some("agentswarm.delegate"),
        _ => None,
    }
}

async fn codex_spawn_value(
    registry_args: &AgentRegistryArgs,
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    args: CodexMcpSpawnArgs,
) -> anyhow::Result<serde_json::Value> {
    let mut session = load_codex_session(state_path).await?;
    ensure_worker_creation_resumable(process, &session, args.prompt.is_some(), args.wait_ms)?;
    let client = spawn_codex_session_client(process, &session).await?;
    client.initialize().await?;

    let model = harness_model_ref(args.provider_id, args.model_id);
    let parent_thread_id = session.team.thread_id().to_string();
    let thread = client
        .thread_start(CodexThreadStartParams {
            cwd: Some(session.workspace.display().to_string()),
            model: model.as_ref().map(|model| model.model_id.clone()),
            model_provider: model.as_ref().map(|model| model.provider_id.clone()),
            service_name: Some(args.name.clone()),
            base_instructions: args.agent.clone(),
            developer_instructions: Some(format!(
                "You are AgentSwarm worker `{}`. Parent team thread: {}. Workspace: {}.",
                args.name,
                parent_thread_id,
                session.workspace.display()
            )),
            config: args.permission,
        })
        .await?;

    let identity = if let Some(identity) = session
        .agents
        .get(&args.name)
        .map(|agent| agent.identity.clone())
    {
        identity
    } else {
        load_or_create_local_agent_identity(state_path, &args.name).await?
    };
    let runtime = codex_runtime_binding(
        &identity,
        &thread.id,
        &session.workspace,
        serde_json::json!({
            "harness": "codex_app_server",
            "agent": args.agent,
            "parentThreadId": parent_thread_id,
            "codex": compact_codex_thread_raw(thread.raw),
        }),
    );
    let mut stored = StoredCodexThread {
        identity,
        runtime,
        title: Some(args.name.clone()),
        last_turn_id: None,
        observation: CodexObservationCursor::default(),
        metadata: serde_json::Value::Null,
    };

    let send = if let Some(prompt) = args.prompt {
        let result = send_codex_text_turn(&client, &thread.id, prompt, model, args.wait_ms).await?;
        stored.last_turn_id = Some(result.turn_id.clone());
        Some(result)
    } else {
        None
    };

    let catchup = if send.is_some() {
        let thread = client.thread_read(&thread.id, true).await?;
        let (catchup, cursor) =
            codex_build_catchup_result(&args.name, &thread.id, &thread, &stored.observation, false);
        stored.observation = cursor;
        Some(catchup)
    } else {
        None
    };

    let summary = codex_agent_summary(&args.name, &stored);
    session.agents.insert(args.name.clone(), stored);
    save_codex_session(state_path, &session)?;
    let registry_write =
        match sync_codex_alias_to_registry(registry_args, state_path, &args.name).await {
            Ok(status) => status,
            Err(error) => serde_json::json!({
                "status": "error",
                "message": error.to_string(),
            }),
        };
    Ok(serde_json::json!({
        "state": state_path,
        "agent": summary,
        "turnHandle": send.as_ref().map(|send| codex_turn_handle(&args.name, &send.turn_id)),
        "send": send,
        "catchup": catchup,
        "registryWrite": registry_write,
    }))
}

async fn codex_send_value(
    registry_args: &AgentRegistryArgs,
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    args: CodexMcpSendArgs,
) -> anyhow::Result<serde_json::Value> {
    let mut session = load_codex_session(state_path).await?;
    if !has_persistent_codex_socket(process, &session) && args.wait_ms.is_none() {
        anyhow::bail!("send without waitMs requires a persisted sock app-server connection");
    }

    let target = codex_resolve_mcp_thread_target(registry_args, &session, &args.target).await?;
    let target_label = target.label;
    let thread_id = target.thread_id;
    let previous_turn_id = target.previous_turn_id;
    let cursor_before = target.observation;
    let legacy_update_target = target.legacy_update_target;
    let registry_resolved = target.registry_resolved;

    let client = spawn_codex_session_client(process, &session).await?;
    client.initialize().await?;
    client
        .thread_resume(
            &thread_id,
            CodexThreadOpenOptions {
                cwd: Some(session.workspace.display().to_string()),
                exclude_turns: Some(true),
                ..CodexThreadOpenOptions::default()
            },
        )
        .await?;

    if args.interrupt
        && let Some(turn_id) = previous_turn_id.as_deref()
    {
        let _ = client.turn_interrupt(&thread_id, turn_id).await;
    }

    let model = harness_model_ref(args.provider_id, args.model_id);
    let send = send_codex_text_turn(&client, &thread_id, args.message, model, args.wait_ms).await?;
    if let Some(update_target) = legacy_update_target.as_deref() {
        codex_target_thread_mut(&mut session, update_target)?.last_turn_id =
            Some(send.turn_id.clone());
    }
    if let Some(registry_target) = target.registry_update_target.as_deref() {
        persist_codex_registry_last_turn_id(registry_args, registry_target, &send.turn_id).await?;
    }

    let thread = client.thread_read(&thread_id, true).await?;
    let (catchup, cursor_after) = codex_build_catchup_result(
        &target_label,
        &thread_id,
        &thread,
        &cursor_before,
        args.include_raw,
    );
    if args.update_cursor
        && let Some(update_target) = legacy_update_target.as_deref()
    {
        codex_target_thread_mut(&mut session, update_target)?.observation = cursor_after;
    }
    save_codex_session(state_path, &session)?;

    Ok(serde_json::json!({
        "state": state_path,
        "target": target_label,
        "threadId": thread_id,
        "runtimeHandle": codex_runtime_handle(&thread_id),
        "registryResolved": registry_resolved,
        "turnId": send.turn_id,
        "turnHandle": codex_turn_handle(&target_label, &send.turn_id),
        "send": send,
        "catchup": catchup,
    }))
}

#[derive(Debug, Clone)]
struct CodexMcpResolvedThreadTarget {
    label: String,
    thread_id: String,
    previous_turn_id: Option<String>,
    observation: CodexObservationCursor,
    legacy_update_target: Option<String>,
    registry_update_target: Option<String>,
    registry_resolved: bool,
}

async fn codex_resolve_mcp_thread_target(
    registry_args: &AgentRegistryArgs,
    session: &CodexAppServerSession,
    target: &str,
) -> anyhow::Result<CodexMcpResolvedThreadTarget> {
    let target_label = codex_normalize_target(Some(target));
    if !matches!(target_label.as_str(), "team" | "root")
        && let Some(thread_id) =
            codex_resolve_mcp_registry_thread_id(registry_args, &target_label).await?
    {
        let legacy = codex_target_thread(session, Some(&thread_id)).ok();
        let registry_last_turn_id =
            codex_registry_last_turn_id(registry_args, &target_label).await?;
        let registry_update_target =
            (!is_raw_unified_runtime_target(&target_label, "codex_app_server"))
                .then(|| target_label.clone());
        return Ok(CodexMcpResolvedThreadTarget {
            label: target_label,
            thread_id: thread_id.clone(),
            previous_turn_id: legacy
                .and_then(|target| target.last_turn_id.clone())
                .or(registry_last_turn_id),
            observation: legacy
                .map(|target| target.observation.clone())
                .unwrap_or_default(),
            legacy_update_target: legacy.map(|_| thread_id),
            registry_update_target,
            registry_resolved: true,
        });
    }

    let legacy = codex_target_thread(session, Some(&target_label))?;
    Ok(CodexMcpResolvedThreadTarget {
        label: target_label,
        thread_id: legacy.thread_id().to_string(),
        previous_turn_id: legacy.last_turn_id.clone(),
        observation: legacy.observation.clone(),
        legacy_update_target: Some(legacy.thread_id().to_string()),
        registry_update_target: None,
        registry_resolved: false,
    })
}

async fn codex_resolve_mcp_registry_thread_id(
    registry_args: &AgentRegistryArgs,
    target: &str,
) -> anyhow::Result<Option<String>> {
    match resolve_unified_existing_target(registry_args, target, Some("codex_app_server")).await {
        Ok(resolution) => Ok(resolution.external_id),
        Err(error) => {
            let message = error.to_string();
            if message.contains("not registered for inspection")
                || message.contains("no binding for harness")
                || message.contains("opening registry")
            {
                return Ok(raw_unified_runtime_external_id(target, "codex_app_server"));
            }
            Err(error)
        }
    }
}

async fn codex_registry_last_turn_id(
    registry_args: &AgentRegistryArgs,
    target: &str,
) -> anyhow::Result<Option<String>> {
    let registry = match open_registry(registry_args).await {
        Ok(registry) => registry,
        Err(_) => return Ok(None),
    };
    let resolved = match registry
        .resolve_target(target, Some("codex_app_server"))
        .await
    {
        Ok(resolved) => resolved,
        Err(agentswarm_registry::RegistryError::NotFound { .. })
        | Err(agentswarm_registry::RegistryError::NoBindingForHarness { .. }) => return Ok(None),
        Err(error) => return Err(anyhow::anyhow!(error)),
    };
    Ok(HarnessCursorState::from_options(&resolved.binding.options).last_turn_id)
}

async fn persist_codex_registry_last_turn_id(
    registry_args: &AgentRegistryArgs,
    target: &str,
    turn_id: &str,
) -> anyhow::Result<()> {
    let registry = match open_registry(registry_args).await {
        Ok(registry) => registry,
        Err(_) => return Ok(()),
    };
    let cursor = registry
        .resolve_target(target, Some("codex_app_server"))
        .await
        .ok()
        .map(|resolved| HarnessCursorState::from_options(&resolved.binding.options))
        .unwrap_or_default()
        .with_last_turn_id(turn_id);
    let result = registry
        .set_option(
            target,
            "codex_app_server",
            "cursor",
            cursor.to_options_value(),
        )
        .await;
    if let Err(agentswarm_registry::RegistryError::NotFound { .. })
    | Err(agentswarm_registry::RegistryError::NoBindingForHarness { .. }) = result
    {
        return Ok(());
    }
    result.map_err(|error| anyhow::anyhow!(error))?;

    match registry
        .set_option(
            target,
            "codex_app_server",
            "lastTurnId",
            serde_json::Value::String(turn_id.to_string()),
        )
        .await
    {
        Ok(()) => Ok(()),
        Err(agentswarm_registry::RegistryError::NotFound { .. })
        | Err(agentswarm_registry::RegistryError::NoBindingForHarness { .. }) => Ok(()),
        Err(error) => Err(anyhow::anyhow!(error)),
    }
}

async fn codex_wait_value(
    registry_args: &AgentRegistryArgs,
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    args: CodexMcpWaitArgs,
) -> anyhow::Result<serde_json::Value> {
    let mut session = load_codex_session(state_path).await?;
    let target = codex_resolve_mcp_thread_target(
        registry_args,
        &session,
        args.target.as_deref().unwrap_or("team"),
    )
    .await?;
    let target_label = target.label;
    let turn_id = args
        .turn_id
        .clone()
        .or(target.previous_turn_id)
        .ok_or_else(|| anyhow::anyhow!("no turnId supplied and target has no lastTurnId"))?;
    let thread_id = target.thread_id;
    let cursor_before = target.observation;
    let legacy_update_target = target.legacy_update_target;
    let registry_resolved = target.registry_resolved;

    let client = spawn_codex_session_client(process, &session).await?;
    client.initialize().await?;
    client
        .thread_resume(
            &thread_id,
            CodexThreadOpenOptions {
                cwd: Some(session.workspace.display().to_string()),
                exclude_turns: Some(true),
                ..CodexThreadOpenOptions::default()
            },
        )
        .await?;
    let wait = wait_for_codex_turn(
        &client,
        &thread_id,
        &turn_id,
        Duration::from_secs(args.timeout_seconds.min(MAX_MCP_WAIT_TIMEOUT_SECONDS)),
    )
    .await?;
    let thread = client.thread_read(&thread_id, true).await?;
    let (catchup, cursor_after) = codex_build_catchup_result(
        &target_label,
        &thread_id,
        &thread,
        &cursor_before,
        args.include_raw,
    );
    if args.update_cursor
        && let Some(update_target) = legacy_update_target.as_deref()
    {
        codex_target_thread_mut(&mut session, update_target)?.observation = cursor_after;
    }
    save_codex_session(state_path, &session)?;

    Ok(serde_json::json!({
        "state": state_path,
        "target": target_label,
        "threadId": thread_id,
        "runtimeHandle": codex_runtime_handle(&thread_id),
        "registryResolved": registry_resolved,
        "turnId": turn_id,
        "turnHandle": codex_turn_handle(&target_label, &turn_id),
        "wait": wait,
        "catchup": catchup,
    }))
}

async fn codex_catchup_value(
    registry_args: &AgentRegistryArgs,
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    target: Option<&str>,
    update_cursor: bool,
    include_raw: bool,
) -> anyhow::Result<serde_json::Value> {
    let mut session = load_codex_session(state_path).await?;
    let target =
        codex_resolve_mcp_thread_target(registry_args, &session, target.unwrap_or("team")).await?;
    let target_label = target.label;
    let thread_id = target.thread_id;
    let cursor_before = target.observation;
    let legacy_update_target = target.legacy_update_target;

    let client = spawn_codex_session_client(process, &session).await?;
    client.initialize().await?;
    client
        .thread_resume(
            &thread_id,
            CodexThreadOpenOptions {
                cwd: Some(session.workspace.display().to_string()),
                exclude_turns: Some(false),
                ..CodexThreadOpenOptions::default()
            },
        )
        .await?;
    let thread = client.thread_read(&thread_id, true).await?;
    let (catchup, cursor_after) = codex_build_catchup_result(
        &target_label,
        &thread_id,
        &thread,
        &cursor_before,
        include_raw,
    );
    if update_cursor && let Some(update_target) = legacy_update_target.as_deref() {
        codex_target_thread_mut(&mut session, update_target)?.observation = cursor_after;
        save_codex_session(state_path, &session)?;
    }
    Ok(catchup)
}

async fn codex_transcript_value(
    registry_args: &AgentRegistryArgs,
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    target: Option<&str>,
    turn_id: Option<&str>,
    include_raw: bool,
) -> anyhow::Result<serde_json::Value> {
    let (_session, target_label, thread_id, thread) =
        codex_read_target_thread(registry_args, state_path, process, target, true).await?;
    Ok(codex_build_transcript(
        &target_label,
        &thread_id,
        &thread,
        turn_id,
        include_raw,
    ))
}

async fn codex_trace_value(
    registry_args: &AgentRegistryArgs,
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    target: Option<&str>,
    turn_id: Option<&str>,
    include_raw: bool,
) -> anyhow::Result<serde_json::Value> {
    let (_session, target_label, thread_id, thread) =
        codex_read_target_thread(registry_args, state_path, process, target, true).await?;
    Ok(codex_build_trace(
        &target_label,
        &thread_id,
        &thread,
        turn_id,
        include_raw,
    ))
}

async fn codex_diff_value(
    registry_args: &AgentRegistryArgs,
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    target: Option<&str>,
    turn_id: Option<&str>,
    include_raw: bool,
) -> anyhow::Result<serde_json::Value> {
    let (_session, target_label, thread_id, thread) =
        codex_read_target_thread(registry_args, state_path, process, target, true).await?;
    Ok(codex_build_diff(
        &target_label,
        &thread_id,
        &thread,
        turn_id,
        include_raw,
    ))
}

async fn agentswarm_mcp_delegate_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpDelegateArgs,
) -> anyhow::Result<serde_json::Value> {
    if tool_args.name.trim().is_empty() {
        anyhow::bail!("agentswarm.delegate requires a non-empty name");
    }
    if tool_args.message.trim().is_empty() {
        anyhow::bail!("agentswarm.delegate requires a non-empty message");
    }
    let target_alias = tool_args
        .target
        .clone()
        .unwrap_or_else(|| tool_args.name.clone());
    let route = resolve_unified_delegate_route(
        &args.registry,
        &tool_args.name,
        tool_args.target.as_deref(),
        tool_args.harness.as_deref(),
        tool_args.fresh,
    )
    .await?;
    let harness = route.harness.clone();
    let mut result = match route.harness.as_str() {
        "opencode" => {
            if let Some(session_id) = route.target {
                opencode_mcp_send_existing_value(
                    &args.registry,
                    &args.opencode,
                    &target_alias,
                    &session_id,
                    tool_args,
                )
                .await
            } else {
                opencode_mcp_delegate_value(
                    &args.registry,
                    &args.opencode,
                    OpenCodeMcpDelegateArgs {
                        name: tool_args.name,
                        message: tool_args.message,
                        team: tool_args.team,
                        workspace: tool_args.workspace,
                        agent: tool_args.agent,
                        provider_id: tool_args.provider_id,
                        model_id: tool_args.model_id,
                        permission: tool_args.permission,
                        interrupt: tool_args.interrupt,
                        fresh: tool_args.fresh,
                        wait_ms: tool_args.wait_ms,
                        include_details: tool_args.include_details,
                        include_raw: tool_args.include_raw,
                    },
                )
                .await
            }
        }
        "codex_app_server" => {
            if let Some(external_id) = route.target {
                codex_send_value(
                    &args.registry,
                    &args.state.state,
                    &args.process,
                    CodexMcpSendArgs {
                        target: external_id,
                        message: tool_args.message,
                        interrupt: tool_args.interrupt,
                        provider_id: tool_args.provider_id,
                        model_id: tool_args.model_id,
                        wait_ms: tool_args.wait_ms,
                        update_cursor: tool_args.update_cursor,
                        include_raw: tool_args.include_raw,
                    },
                )
                .await
            } else if let Some(target) = tool_args.target {
                codex_send_value(
                    &args.registry,
                    &args.state.state,
                    &args.process,
                    CodexMcpSendArgs {
                        target,
                        message: tool_args.message,
                        interrupt: tool_args.interrupt,
                        provider_id: tool_args.provider_id,
                        model_id: tool_args.model_id,
                        wait_ms: tool_args.wait_ms,
                        update_cursor: tool_args.update_cursor,
                        include_raw: tool_args.include_raw,
                    },
                )
                .await
            } else {
                codex_spawn_value(
                    &args.registry,
                    &args.state.state,
                    &args.process,
                    CodexMcpSpawnArgs {
                        name: tool_args.name,
                        agent: tool_args.agent,
                        prompt: Some(tool_args.message),
                        provider_id: tool_args.provider_id,
                        model_id: tool_args.model_id,
                        permission: tool_args.permission,
                        wait_ms: tool_args.wait_ms,
                    },
                )
                .await
            }
        }
        harness => anyhow::bail!("unsupported agentswarm.delegate harness: {harness}"),
    }?;
    if let Err(error) =
        append_agentswarm_delegate_event(args, &target_alias, &harness, &result).await
    {
        attach_mcp_sidecar_warning(&mut result, "eventLogWarning", error);
    }
    Ok(result)
}

async fn append_agentswarm_delegate_event(
    args: &McpCodexAppServerArgs,
    alias: &str,
    harness: &str,
    result: &serde_json::Value,
) -> anyhow::Result<()> {
    let (agent_id, resolved_from_registry) = resolve_event_agent_id(&args.registry, alias).await;
    if !resolved_from_registry {
        return Ok(());
    }
    let completed = result
        .get("stream")
        .and_then(|stream| stream.get("completed"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let kind = if completed {
        HarnessEventKind::Completion {
            status: HarnessStatus::Idle,
        }
    } else {
        HarnessEventKind::StatusChange {
            previous: None,
            current: HarnessStatus::Busy,
        }
    };
    let event = HarnessEvent {
        timestamp: chrono::Utc::now().to_rfc3339(),
        kind,
        source: harness.to_string(),
        agent_id: AgentId(agent_id),
        payload: serde_json::json!({
            "mcp": {
                "tool": "agentswarm.delegate",
                "alias": alias,
                "harness": harness,
                "runtimeHandle": result.get("runtimeHandle").cloned().unwrap_or(serde_json::Value::Null),
                "sessionID": result.get("sessionID").cloned().unwrap_or(serde_json::Value::Null),
                "threadID": result.get("threadId").cloned().unwrap_or(serde_json::Value::Null),
                "stream": result.get("stream").cloned().unwrap_or(serde_json::Value::Null),
                "submission": result.get("submission").cloned().unwrap_or(serde_json::Value::Null),
            }
        }),
    };
    let store = EventStore::with_jsonl_log(&args.event_log, 1)?;
    let agent_id = event.agent_id.clone();
    store.append(&agent_id, event);
    Ok(())
}

async fn agentswarm_mcp_retry_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpRetryArgs,
) -> anyhow::Result<serde_json::Value> {
    if tool_args.target.trim().is_empty() {
        anyhow::bail!("agentswarm.retry requires a non-empty target");
    }
    if tool_args.message.trim().is_empty() {
        anyhow::bail!("agentswarm.retry requires a non-empty message");
    }
    let harness = unified_harness(tool_args.harness.as_deref())?;
    if harness != "opencode" {
        anyhow::bail!("agentswarm.retry does not support harness: {harness}");
    }
    let retry_target = tool_args.target;
    let mut result = agentswarm_mcp_delegate_value(
        args,
        AgentSwarmMcpDelegateArgs {
            harness: Some("opencode".to_string()),
            name: retry_target.clone(),
            target: None,
            message: tool_args.message,
            team: tool_args.team,
            workspace: tool_args.workspace,
            agent: tool_args.agent,
            provider_id: tool_args.provider_id,
            model_id: tool_args.model_id,
            permission: tool_args.permission,
            interrupt: false,
            fresh: true,
            wait_ms: tool_args.wait_ms,
            update_cursor: true,
            include_details: tool_args.include_details,
            include_raw: tool_args.include_raw,
        },
    )
    .await?;
    if let Some(object) = result.as_object_mut() {
        object.insert("retryOf".to_string(), serde_json::json!(retry_target));
        object.insert("fresh".to_string(), serde_json::json!(true));
        if let Some(text) = object
            .get("mcpText")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned)
        {
            object.insert(
                "mcpText".to_string(),
                serde_json::Value::String(format!("Retry requested. {text}")),
            );
        }
    }
    Ok(result)
}

async fn agentswarm_mcp_abort_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpTargetArgs,
) -> anyhow::Result<serde_json::Value> {
    let harness = unified_harness(tool_args.harness.as_deref())?;
    match harness {
        "opencode" => {
            opencode_mcp_abort_value(
                &args.registry,
                &args.opencode,
                OpenCodeMcpTargetArgs {
                    target: tool_args.target,
                    timeout_seconds: tool_args.timeout_seconds,
                    include_transcript: false,
                    include_raw: false,
                    limit: None,
                },
            )
            .await
        }
        "codex_app_server" => codex_mcp_abort_value(args, tool_args).await,
        harness => anyhow::bail!("agentswarm.abort does not support harness: {harness}"),
    }
}

async fn codex_mcp_abort_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpTargetArgs,
) -> anyhow::Result<serde_json::Value> {
    let target = tool_args.target;
    if target.trim().is_empty() {
        anyhow::bail!("agentswarm.abort requires a non-empty Codex target");
    }
    let session = load_codex_session(&args.state.state).await?;
    let resolved = codex_resolve_mcp_thread_target(&args.registry, &session, &target).await?;
    let turn_id = tool_args
        .turn_id
        .or(resolved.previous_turn_id.clone())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "agentswarm.abort for Codex requires turnId or a stored last Codex turn for `{target}`"
            )
        })?;
    let client = spawn_codex_session_client(&args.process, &session).await?;
    client.initialize().await?;
    let raw = client.turn_interrupt(&resolved.thread_id, &turn_id).await?;
    Ok(serde_json::json!({
        "mcpText": format!(
            "Codex app-server `{target}` abort requested for turn `{turn_id}`."
        ),
        "target": target,
        "harness": "codex_app_server",
        "threadId": resolved.thread_id,
        "turnId": turn_id,
        "runtimeHandle": codex_runtime_handle(&resolved.thread_id),
        "turnHandle": codex_turn_handle(&resolved.label, &turn_id),
        "registryResolved": resolved.registry_resolved,
        "aborted": true,
        "raw": raw,
    }))
}

async fn agentswarm_mcp_steer_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpSteerArgs,
) -> anyhow::Result<serde_json::Value> {
    if tool_args.target.trim().is_empty() {
        anyhow::bail!("agentswarm.steer requires a non-empty Codex target");
    }
    if tool_args.message.trim().is_empty() {
        anyhow::bail!("agentswarm.steer requires a non-empty message");
    }

    let harness = if let Some(harness) = tool_args.harness.as_deref() {
        unified_harness(Some(harness))?.to_string()
    } else {
        resolve_unified_existing_target(&args.registry, &tool_args.target, None)
            .await
            .map(|target| target.harness)
            .unwrap_or_else(|_| "opencode".to_string())
    };
    match harness.as_str() {
        "codex_app_server" => codex_mcp_steer_value(args, tool_args).await,
        harness => anyhow::bail!("agentswarm.steer does not support harness: {harness}"),
    }
}

async fn codex_mcp_steer_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpSteerArgs,
) -> anyhow::Result<serde_json::Value> {
    let mut session = load_codex_session(&args.state.state).await?;
    let target = tool_args.target;
    let resolved = codex_resolve_mcp_thread_target(&args.registry, &session, &target).await?;
    let expected_turn_id = tool_args
        .turn_id
        .or(resolved.previous_turn_id.clone())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "agentswarm.steer for Codex requires turnId or a stored last Codex turn for `{target}`"
            )
        })?;

    let client = spawn_codex_session_client(&args.process, &session).await?;
    client.initialize().await?;
    let turn_id = client
        .turn_steer(&resolved.thread_id, &expected_turn_id, tool_args.message)
        .await?;

    if let Some(update_target) = resolved.legacy_update_target.as_deref() {
        codex_target_thread_mut(&mut session, update_target)?.last_turn_id = Some(turn_id.clone());
    }
    if let Some(registry_target) = resolved.registry_update_target.as_deref() {
        persist_codex_registry_last_turn_id(&args.registry, registry_target, &turn_id).await?;
    }
    save_codex_session(&args.state.state, &session)?;

    Ok(serde_json::json!({
        "mcpText": format!(
            "Codex app-server `{target}` steered turn `{expected_turn_id}`; new turn `{turn_id}`."
        ),
        "target": target,
        "harness": "codex_app_server",
        "threadId": resolved.thread_id,
        "expectedTurnId": expected_turn_id,
        "turnId": turn_id,
        "runtimeHandle": codex_runtime_handle(&resolved.thread_id),
        "turnHandle": codex_turn_handle(&resolved.label, &turn_id),
        "registryResolved": resolved.registry_resolved,
        "steered": true,
    }))
}

async fn agentswarm_mcp_wait_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpTargetArgs,
) -> anyhow::Result<serde_json::Value> {
    let alias = tool_args.target.clone();
    let target = resolve_unified_existing_target(
        &args.registry,
        &tool_args.target,
        tool_args.harness.as_deref(),
    )
    .await?;
    let harness = target.harness.clone();
    let mut result = match target.harness.as_str() {
        "opencode" => {
            opencode_mcp_wait_value(
                &args.registry,
                &args.opencode,
                OpenCodeMcpTargetArgs {
                    target: target.external_id.unwrap_or(tool_args.target),
                    timeout_seconds: tool_args.timeout_seconds,
                    include_transcript: tool_args.include_transcript,
                    include_raw: tool_args.include_raw,
                    limit: tool_args.limit,
                },
            )
            .await
        }
        "codex_app_server" => {
            codex_wait_value(
                &args.registry,
                &args.state.state,
                &args.process,
                CodexMcpWaitArgs {
                    target: Some(target.external_id.unwrap_or(tool_args.target)),
                    turn_id: tool_args.turn_id,
                    timeout_seconds: tool_args.timeout_seconds,
                    update_cursor: tool_args.update_cursor,
                    include_raw: tool_args.include_raw,
                },
            )
            .await
        }
        harness => anyhow::bail!("unsupported agentswarm.wait harness: {harness}"),
    }?;
    if let Err(error) = append_agentswarm_wait_event(args, &alias, &harness, &result).await {
        attach_mcp_sidecar_warning(&mut result, "eventLogWarning", error);
    }
    Ok(result)
}

async fn agentswarm_mcp_batch_status_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpBatchStatusArgs,
) -> anyhow::Result<serde_json::Value> {
    if tool_args.targets.is_empty() {
        anyhow::bail!("agentswarm.batchStatus requires at least one target");
    }
    if tool_args.targets.len() > 16 {
        anyhow::bail!("agentswarm.batchStatus accepts at most 16 targets");
    }
    let harness = tool_args
        .harness
        .as_deref()
        .map(|harness| unified_harness(Some(harness)))
        .transpose()?
        .map(str::to_string);
    let event_limit = tool_args.event_limit.min(5);
    let registry = open_registry(&args.registry).await?;
    let records = registry
        .list_agents()
        .await
        .map_err(|error| anyhow::anyhow!("list registry agents: {error}"))?;
    let opencode_liveness = opencode_liveness_by_registry_records(&args.opencode, &records)
        .await
        .unwrap_or_default();
    let mut results = Vec::new();
    for target in &tool_args.targets {
        let Some(record) = records
            .iter()
            .find(|record| record.identity.name == *target)
        else {
            results.push(serde_json::json!({
                "target": target,
                "resolved": false,
                "error": format!("agent alias `{target}` is not registered for batch status"),
            }));
            continue;
        };
        let binding = if let Some(harness) = harness.as_deref() {
            record.most_recent_binding_for(harness)
        } else {
            record.most_recent_binding()
        };
        let Some(binding) = binding else {
            results.push(serde_json::json!({
                "target": target,
                "resolved": false,
                "agentId": record.identity.id,
                "error": format!(
                    "agent alias `{target}` has no {} binding",
                    harness.as_deref().unwrap_or("runtime")
                ),
            }));
            continue;
        };
        let binding_id = binding.id.clone();
        let mut binding_summary = registry_binding_summary(binding, &opencode_liveness);
        let touched_at = registry
            .touch_binding(&record.identity.name, &binding_id)
            .await
            .ok();
        if let Some(summary) = binding_summary.as_object_mut() {
            summary.insert(
                "lastActiveWasUpdated".to_string(),
                serde_json::Value::Bool(touched_at.is_some()),
            );
            if let Some(touched_at) = touched_at.clone() {
                summary.insert("lastActive".to_string(), serde_json::json!(touched_at));
            }
        }
        let latest_events = batch_status_latest_events(
            &args.event_log,
            &agentswarm_runtime::harness::AgentId(record.identity.id.clone()),
            event_limit,
        )?;
        results.push(serde_json::json!({
            "target": target,
            "resolved": true,
            "agentId": record.identity.id,
            "harness": binding.harness,
            "externalId": binding.external_id,
            "runtimeHandle": binding_summary["runtimeHandle"].clone(),
            "bindingLiveness": binding_summary["bindingLiveness"].clone(),
            "lastActive": binding_summary["lastActive"].clone(),
            "lastActiveWasUpdated": binding_summary["lastActiveWasUpdated"].clone(),
            "latestEventCount": latest_events.len(),
            "latestEvents": latest_events,
        }));
    }
    let resolved_count = results
        .iter()
        .filter(|result| {
            result
                .get("resolved")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        })
        .count();
    let error_count = results.len().saturating_sub(resolved_count);
    Ok(serde_json::json!({
        "mcpText": format!(
            "AgentSwarm batch status: {} target(s), {} resolved, {} error(s).",
            results.len(),
            resolved_count,
            error_count
        ),
        "targetCount": results.len(),
        "resolvedCount": resolved_count,
        "errorCount": error_count,
        "eventLimit": event_limit,
        "results": results,
    }))
}

async fn agentswarm_mcp_status_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpStatusArgs,
) -> anyhow::Result<serde_json::Value> {
    if tool_args.target.trim().is_empty() {
        anyhow::bail!("agentswarm.status requires a non-empty target");
    }
    let mut batch = agentswarm_mcp_batch_status_value(
        args,
        AgentSwarmMcpBatchStatusArgs {
            targets: vec![tool_args.target.clone()],
            harness: tool_args.harness,
            event_limit: tool_args.event_limit,
        },
    )
    .await?;
    let result = batch
        .get_mut("results")
        .and_then(serde_json::Value::as_array_mut)
        .and_then(|results| {
            if results.is_empty() {
                None
            } else {
                Some(results.remove(0))
            }
        })
        .unwrap_or_else(|| {
            serde_json::json!({
                "target": tool_args.target,
                "resolved": false,
                "error": "agentswarm.status produced no result"
            })
        });
    let resolved = result
        .get("resolved")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let mut result = result;
    if let Some(object) = result.as_object_mut() {
        object.insert(
            "mcpText".to_string(),
            serde_json::Value::String(if resolved {
            format!("AgentSwarm status: `{}` resolved.", tool_args.target)
        } else {
            format!("AgentSwarm status: `{}` did not resolve.", tool_args.target)
        }),
        );
    }
    Ok(result)
}

fn batch_status_latest_events(
    event_log: &Path,
    agent_id: &agentswarm_runtime::harness::AgentId,
    limit: usize,
) -> anyhow::Result<Vec<serde_json::Value>> {
    if limit == 0 || !event_log.exists() {
        return Ok(Vec::new());
    }
    let events = EventStore::replay_jsonl_for_agent_limited(event_log, agent_id, Some(limit))?;
    Ok(events
        .into_iter()
        .map(|event| {
            serde_json::json!({
                "timestamp": event.timestamp,
                "source": event.source,
                "kind": event.kind,
                "payloadSummary": summarize_raw_payload_shape(&event.payload),
            })
        })
        .collect())
}

fn attach_mcp_sidecar_warning(
    result: &mut serde_json::Value,
    key: &str,
    error: impl std::fmt::Display,
) {
    if let Some(object) = result.as_object_mut() {
        object.insert(
            key.to_string(),
            serde_json::Value::String(error.to_string()),
        );
    }
}

async fn append_agentswarm_wait_event(
    args: &McpCodexAppServerArgs,
    alias: &str,
    harness: &str,
    result: &serde_json::Value,
) -> anyhow::Result<()> {
    let (agent_id, resolved_from_registry) = resolve_event_agent_id(&args.registry, alias).await;
    if !resolved_from_registry {
        return Ok(());
    }
    let wait = result.get("wait").unwrap_or(&serde_json::Value::Null);
    let completed = wait
        .get("completed")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let timed_out = wait
        .get("timedOut")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let final_status = wait
        .get("finalStatus")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let status = match final_status {
        "idle" => HarnessStatus::Idle,
        "not_found" => HarnessStatus::NotFound,
        other if completed => HarnessStatus::Unknown(other.to_string()),
        _ => HarnessStatus::Busy,
    };
    let kind = if !timed_out && (completed || status.is_final_for_wait()) {
        HarnessEventKind::Completion {
            status: status.clone(),
        }
    } else {
        HarnessEventKind::StatusChange {
            previous: None,
            current: status.clone(),
        }
    };
    let event = HarnessEvent {
        timestamp: chrono::Utc::now().to_rfc3339(),
        kind,
        source: harness.to_string(),
        agent_id: AgentId(agent_id),
        payload: serde_json::json!({
            "mcp": {
                "tool": "agentswarm.wait",
                "alias": alias,
                "harness": harness,
                "runtimeHandle": result.get("runtimeHandle").cloned().unwrap_or(serde_json::Value::Null),
                "sessionID": result.get("sessionID").cloned().unwrap_or(serde_json::Value::Null),
                "threadID": result.get("threadId").cloned().unwrap_or(serde_json::Value::Null),
                "completed": completed,
                "timedOut": timed_out,
                "finalStatus": final_status,
            }
        }),
    };
    let store = EventStore::with_jsonl_log(&args.event_log, 1)?;
    let agent_id = event.agent_id.clone();
    store.append(&agent_id, event);
    Ok(())
}

async fn agentswarm_mcp_transcript_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpReadArgs,
) -> anyhow::Result<serde_json::Value> {
    let target_alias = tool_args
        .target
        .clone()
        .unwrap_or_else(|| "team".to_string());
    let target = resolve_unified_existing_target(
        &args.registry,
        &target_alias,
        tool_args.harness.as_deref(),
    )
    .await?;
    match target.harness.as_str() {
        "opencode" => {
            opencode_mcp_transcript_value(
                &args.registry,
                &args.opencode,
                OpenCodeMcpReadArgs {
                    target: Some(target.external_id.unwrap_or(target_alias)),
                    include_reasoning: tool_args.include_reasoning,
                    include_raw: tool_args.include_raw,
                    limit: tool_args.limit,
                },
            )
            .await
        }
        "codex_app_server" => {
            codex_transcript_value(
                &args.registry,
                &args.state.state,
                &args.process,
                Some(target.external_id.as_deref().unwrap_or(&target_alias)),
                tool_args.turn_id.as_deref(),
                tool_args.include_raw,
            )
            .await
        }
        harness => anyhow::bail!("unsupported agentswarm.transcript harness: {harness}"),
    }
}

async fn agentswarm_mcp_trace_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpReadArgs,
) -> anyhow::Result<serde_json::Value> {
    let target_alias = tool_args
        .target
        .clone()
        .unwrap_or_else(|| "team".to_string());
    let target = resolve_unified_existing_target(
        &args.registry,
        &target_alias,
        tool_args.harness.as_deref(),
    )
    .await?;
    match target.harness.as_str() {
        "opencode" => {
            opencode_mcp_trace_value(
                &args.registry,
                &args.opencode,
                OpenCodeMcpReadArgs {
                    target: Some(target.external_id.unwrap_or(target_alias)),
                    include_reasoning: tool_args.include_reasoning,
                    include_raw: tool_args.include_raw,
                    limit: tool_args.limit,
                },
            )
            .await
        }
        "codex_app_server" => {
            codex_trace_value(
                &args.registry,
                &args.state.state,
                &args.process,
                Some(target.external_id.as_deref().unwrap_or(&target_alias)),
                tool_args.turn_id.as_deref(),
                tool_args.include_raw,
            )
            .await
        }
        harness => anyhow::bail!("unsupported agentswarm.trace harness: {harness}"),
    }
}

async fn agentswarm_mcp_artifacts_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpArtifactsArgs,
) -> anyhow::Result<serde_json::Value> {
    let artifact_log = tool_args
        .artifact_log
        .unwrap_or_else(|| default_artifact_log_path(&args.event_log));
    let target = resolve_artifact_agent_id_for_replay(&args.registry, &tool_args.target).await?;
    let artifacts = if artifact_log.exists() {
        let capacity = tool_args.limit.filter(|limit| *limit > 0).unwrap_or(1024);
        agentswarm_runtime::harness::ArtifactStore::with_jsonl_log(&artifact_log, capacity)?
            .envelopes(&agentswarm_runtime::harness::AgentId(
                target.agent_id.clone(),
            ))
    } else {
        Vec::new()
    };
    let mut raw_payloads_redacted = false;
    let mut artifacts = artifacts;
    if !tool_args.include_raw {
        for artifact in &mut artifacts {
            raw_payloads_redacted |= redact_artifact_envelope_raw_payload(artifact);
        }
    }
    let artifact_count = artifacts.len();
    Ok(serde_json::json!({
        "mcpText": format!(
            "AgentSwarm artifacts for `{}`: {} artifact(s) from {}.",
            tool_args.target,
            artifact_count,
            artifact_log.display()
        ),
        "target": tool_args.target,
        "agentId": target.agent_id,
        "resolvedFromRegistry": target.resolved_from_registry,
        "artifactLog": artifact_log,
        "artifactCount": artifact_count,
        "rawPayloadsRedacted": raw_payloads_redacted,
        "artifacts": artifacts,
    }))
}

async fn agentswarm_mcp_batch_artifacts_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpBatchArtifactsArgs,
) -> anyhow::Result<serde_json::Value> {
    if tool_args.targets.is_empty() {
        anyhow::bail!("agentswarm.batchArtifacts requires at least one target");
    }
    if tool_args.targets.len() > 16 {
        anyhow::bail!("agentswarm.batchArtifacts accepts at most 16 targets");
    }
    let artifact_log = tool_args
        .artifact_log
        .unwrap_or_else(|| default_artifact_log_path(&args.event_log));
    let capacity = tool_args.limit.filter(|limit| *limit > 0).unwrap_or(1024);
    let artifact_store = if artifact_log.exists() {
        Some(agentswarm_runtime::harness::ArtifactStore::with_jsonl_log(
            &artifact_log,
            capacity,
        )?)
    } else {
        None
    };
    let registry = open_registry(&args.registry).await?;
    let records = registry
        .list_agents()
        .await
        .map_err(|error| anyhow::anyhow!("list registry agents: {error}"))?;
    let mut results = Vec::new();
    for target in &tool_args.targets {
        let Some(record) = records
            .iter()
            .find(|record| record.identity.name == *target)
        else {
            results.push(serde_json::json!({
                "target": target,
                "resolved": false,
                "error": format!("agent alias `{target}` is not registered for batch artifacts"),
            }));
            continue;
        };
        let binding = record.most_recent_binding();
        let mut artifacts = artifact_store
            .as_ref()
            .map(|store| {
                store.envelopes(&agentswarm_runtime::harness::AgentId(
                    record.identity.id.clone(),
                ))
            })
            .unwrap_or_default();
        if let Some(limit) = tool_args.limit
            && artifacts.len() > limit
        {
            artifacts = artifacts.split_off(artifacts.len() - limit);
        }
        let mut raw_payloads_redacted = false;
        if !tool_args.include_raw {
            for artifact in &mut artifacts {
                raw_payloads_redacted |= redact_artifact_envelope_raw_payload(artifact);
            }
        }
        let artifact_count = artifacts.len();
        results.push(serde_json::json!({
            "target": target,
            "resolved": true,
            "agentId": record.identity.id,
            "harness": binding.map(|binding| binding.harness.as_str()),
            "externalId": binding.map(|binding| binding.external_id.as_str()),
            "runtimeHandle": binding.map(registry_runtime_handle),
            "artifactCount": artifact_count,
            "rawPayloadsRedacted": raw_payloads_redacted,
            "artifacts": artifacts,
        }));
    }
    let resolved_count = results
        .iter()
        .filter(|result| {
            result
                .get("resolved")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        })
        .count();
    let error_count = results.len().saturating_sub(resolved_count);
    let artifact_count: usize = results
        .iter()
        .filter_map(|result| {
            result
                .get("artifactCount")
                .and_then(serde_json::Value::as_u64)
        })
        .map(|count| count as usize)
        .sum();
    Ok(serde_json::json!({
        "mcpText": format!(
            "AgentSwarm batch artifacts: {} resolved, {} missing/error, {} artifact(s) from {}.",
            resolved_count,
            error_count,
            artifact_count,
            artifact_log.display()
        ),
        "targetCount": tool_args.targets.len(),
        "resolvedCount": resolved_count,
        "errorCount": error_count,
        "artifactLog": artifact_log,
        "artifactCount": artifact_count,
        "rawPayloadsRedacted": !tool_args.include_raw,
        "results": results,
    }))
}

fn default_artifact_log_path(event_log: &Path) -> PathBuf {
    event_log
        .parent()
        .map(|parent| parent.join("artifacts.jsonl"))
        .unwrap_or_else(|| PathBuf::from(".agentswarm/artifacts.jsonl"))
}

async fn agentswarm_mcp_diff_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpDiffArgs,
) -> anyhow::Result<serde_json::Value> {
    let target = resolve_unified_existing_target(
        &args.registry,
        &tool_args.target,
        tool_args.harness.as_deref(),
    )
    .await?;
    match target.harness.as_str() {
        "opencode" => {
            opencode_mcp_diff_value(
                &args.registry,
                &args.opencode,
                OpenCodeMcpDiffArgs {
                    target: target.external_id.unwrap_or(tool_args.target),
                    message_id: tool_args.message_id,
                },
            )
            .await
        }
        "codex_app_server" => {
            codex_diff_value(
                &args.registry,
                &args.state.state,
                &args.process,
                Some(&tool_args.target),
                tool_args.turn_id.as_deref(),
                tool_args.include_raw,
            )
            .await
        }
        harness => anyhow::bail!("agentswarm.diff is not supported for harness: {harness}"),
    }
}

async fn agentswarm_mcp_events_value(
    args: &McpCodexAppServerArgs,
    tool_args: AgentSwarmMcpEventsArgs,
) -> anyhow::Result<serde_json::Value> {
    let event_log = tool_args
        .event_log
        .unwrap_or_else(|| args.event_log.clone());
    let target = resolve_event_agent_id_for_replay(&args.registry, &tool_args.target).await?;
    if (tool_args.use_stored_cursor || tool_args.update_stored_cursor)
        && !target.resolved_from_registry
    {
        anyhow::bail!(
            "stored event cursors require a registered alias target; raw agent IDs only support explicit afterCursor"
        );
    }
    let cursor_key = normalize_event_cursor_key(tool_args.cursor_key.as_deref())?;
    let stored_cursor_before = if target.resolved_from_registry {
        target
            .binding_options
            .as_ref()
            .and_then(|options| read_stored_event_cursor(options, &cursor_key))
    } else {
        None
    };
    let effective_after_cursor = tool_args.after_cursor.as_deref().or({
        if tool_args.use_stored_cursor {
            stored_cursor_before.as_deref()
        } else {
            None
        }
    });
    let mut replay = if event_log.exists() {
        EventStore::replay_jsonl_for_agent_after_cursor_limited(
            &event_log,
            &agentswarm_runtime::harness::AgentId(target.agent_id.clone()),
            effective_after_cursor,
            tool_args.limit,
        )?
    } else {
        agentswarm_runtime::events::EventReplay {
            cursor_before: effective_after_cursor.map(str::to_string),
            next_cursor: "0".to_string(),
            entries: Vec::new(),
        }
    };
    let next_cursor = replay.next_cursor.clone();
    let mut raw_payloads_redacted = false;
    if !tool_args.include_raw {
        for entry in &mut replay.entries {
            raw_payloads_redacted |= redact_mcp_event_raw_payloads(&mut entry.event);
        }
    }
    let events: Vec<serde_json::Value> = replay
        .entries
        .into_iter()
        .map(|entry| {
            let mut event = serde_json::to_value(entry.event)?;
            if let serde_json::Value::Object(object) = &mut event {
                object.insert(
                    "cursor".to_string(),
                    serde_json::Value::String(entry.cursor),
                );
            }
            Ok::<serde_json::Value, serde_json::Error>(event)
        })
        .collect::<Result<_, _>>()?;
    let event_count = events.len();
    let stored_cursor_updated = if tool_args.update_stored_cursor {
        persist_stored_event_cursor(
            &args.registry,
            target.alias.as_deref(),
            target.harness.as_deref(),
            &cursor_key,
            &next_cursor,
        )
        .await?
    } else {
        false
    };
    let stored_cursor_after = if stored_cursor_updated {
        Some(next_cursor.clone())
    } else {
        stored_cursor_before.clone()
    };
    Ok(serde_json::json!({
        "mcpText": format!(
            "AgentSwarm events for `{}`: {} event(s) from {}.",
            tool_args.target,
            event_count,
            event_log.display()
        ),
        "target": tool_args.target,
        "agentId": target.agent_id,
        "resolvedFromRegistry": target.resolved_from_registry,
        "eventLog": event_log,
        "eventCount": event_count,
        "cursorKey": cursor_key,
        "cursorBefore": replay.cursor_before,
        "nextCursor": next_cursor,
        "storedCursorBefore": stored_cursor_before,
        "storedCursorUpdated": stored_cursor_updated,
        "storedCursorAfter": stored_cursor_after,
        "rawPayloadsRedacted": raw_payloads_redacted,
        "events": events,
    }))
}

fn agentswarm_mcp_conformance_value(args: AgentSwarmMcpConformanceArgs) -> serde_json::Value {
    if args.include_release {
        let report = agentswarm_runtime::conformance::release_readiness_report();
        serde_json::json!({
            "mcpText": format!(
                "AgentSwarm release readiness report: {} harness(es), {} smoke command(s).",
                report.conformance.len(),
                report.smoke_commands.len()
            ),
            "release": report,
        })
    } else {
        let reports = agentswarm_runtime::conformance::harness_capability_matrix();
        serde_json::json!({
            "mcpText": format!(
                "AgentSwarm conformance capability report: {} harness(es).",
                reports.len()
            ),
            "reports": reports,
        })
    }
}

fn redact_mcp_event_raw_payloads(event: &mut HarnessEvent) -> bool {
    if matches!(event.kind, HarnessEventKind::RawFallback) {
        let summary = summarize_raw_payload_shape(&event.payload);
        event.payload = serde_json::json!({
            "redacted": true,
            "reason": "RawFallback payload requires includeRaw=true",
            "summary": summary,
        });
        return true;
    }
    redact_raw_payload_value(&mut event.payload)
}

fn redact_artifact_envelope_raw_payload(
    artifact: &mut agentswarm_runtime::harness::ArtifactEnvelope,
) -> bool {
    if !artifact.raw_payload {
        return false;
    }
    let summary = summarize_raw_payload_shape(&artifact.payload);
    artifact.payload = serde_json::json!({
        "redacted": true,
        "reason": "artifact rawPayload requires includeRaw=true",
        "summary": summary,
    });
    true
}

fn summarize_raw_payload_shape(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(object) => {
            let mut keys = object.keys().take(16).cloned().collect::<Vec<_>>();
            keys.sort();
            let event_type = ["type", "eventType", "event_type", "event", "kind"]
                .into_iter()
                .find_map(|key| object.get(key).and_then(serde_json::Value::as_str))
                .map(|value| value.chars().take(128).collect::<String>());
            serde_json::json!({
                "valueType": "object",
                "topLevelKeys": keys,
                "eventType": event_type,
            })
        }
        serde_json::Value::Array(items) => serde_json::json!({
            "valueType": "array",
            "length": items.len(),
        }),
        serde_json::Value::String(value) => serde_json::json!({
            "valueType": "string",
            "length": value.chars().count(),
        }),
        serde_json::Value::Number(_) => serde_json::json!({
            "valueType": "number",
        }),
        serde_json::Value::Bool(_) => serde_json::json!({
            "valueType": "boolean",
        }),
        serde_json::Value::Null => serde_json::json!({
            "valueType": "null",
        }),
    }
}

fn redact_raw_payload_value(value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(object) => {
            let mut redacted = false;
            for (key, child) in object.iter_mut() {
                if matches!(
                    key.as_str(),
                    "raw" | "rawPayload" | "raw_payload" | "providerPayload" | "provider_payload"
                ) {
                    *child = serde_json::json!({
                        "redacted": true,
                        "reason": "raw payload requires includeRaw=true"
                    });
                    redacted = true;
                } else {
                    redacted |= redact_raw_payload_value(child);
                }
            }
            redacted
        }
        serde_json::Value::Array(items) => items.iter_mut().fold(false, |redacted, child| {
            redact_raw_payload_value(child) || redacted
        }),
        _ => false,
    }
}

async fn resolve_event_agent_id(registry_args: &AgentRegistryArgs, target: &str) -> (String, bool) {
    if let Ok(registry) = open_registry(registry_args).await
        && let Ok(resolved) = registry.resolve_target(target, None).await
    {
        return (resolved.identity.id, true);
    }
    (target.to_string(), false)
}

async fn resolve_event_agent_id_for_replay(
    registry_args: &AgentRegistryArgs,
    target: &str,
) -> anyhow::Result<ResolvedEventReplayTarget> {
    if let Ok(registry) = open_registry(registry_args).await
        && let Ok(resolved) = registry.resolve_target(target, None).await
    {
        return Ok(ResolvedEventReplayTarget {
            agent_id: resolved.identity.id,
            resolved_from_registry: true,
            alias: Some(target.to_string()),
            harness: Some(resolved.binding.harness),
            binding_options: Some(resolved.binding.options),
        });
    }
    if target.starts_with("agent_") {
        return Ok(ResolvedEventReplayTarget {
            agent_id: target.to_string(),
            resolved_from_registry: false,
            alias: None,
            harness: None,
            binding_options: None,
        });
    }
    anyhow::bail!(
        "agent alias `{target}` is not registered for event replay; pass a raw agent_* ID or create/bind the agent first"
    )
}

async fn resolve_artifact_agent_id_for_replay(
    registry_args: &AgentRegistryArgs,
    target: &str,
) -> anyhow::Result<ResolvedEventReplayTarget> {
    if let Ok(registry) = open_registry(registry_args).await
        && let Ok(resolved) = registry.resolve_target(target, None).await
    {
        return Ok(ResolvedEventReplayTarget {
            agent_id: resolved.identity.id,
            resolved_from_registry: true,
            alias: Some(target.to_string()),
            harness: Some(resolved.binding.harness),
            binding_options: Some(resolved.binding.options),
        });
    }
    if target.starts_with("agent_") {
        return Ok(ResolvedEventReplayTarget {
            agent_id: target.to_string(),
            resolved_from_registry: false,
            alias: None,
            harness: None,
            binding_options: None,
        });
    }
    anyhow::bail!(
        "agent alias `{target}` is not registered for replay; pass a raw agent_* ID or create/bind the agent first"
    )
}

#[derive(Debug, Clone)]
struct ResolvedEventReplayTarget {
    agent_id: String,
    resolved_from_registry: bool,
    alias: Option<String>,
    harness: Option<String>,
    binding_options: Option<serde_json::Value>,
}

fn normalize_event_cursor_key(cursor_key: Option<&str>) -> anyhow::Result<String> {
    let cursor_key = cursor_key.unwrap_or("default").trim();
    if cursor_key.is_empty() {
        anyhow::bail!("event cursorKey cannot be empty");
    }
    Ok(cursor_key.to_string())
}

fn read_stored_event_cursor(options: &serde_json::Value, cursor_key: &str) -> Option<String> {
    options
        .get("eventCursors")
        .and_then(serde_json::Value::as_object)
        .and_then(|cursors| cursors.get(cursor_key))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

async fn persist_stored_event_cursor(
    registry_args: &AgentRegistryArgs,
    alias: Option<&str>,
    harness: Option<&str>,
    cursor_key: &str,
    cursor: &str,
) -> anyhow::Result<bool> {
    let (Some(alias), Some(harness)) = (alias, harness) else {
        return Ok(false);
    };
    let registry = open_registry(registry_args).await?;
    let mut event_cursors = registry
        .resolve_target(alias, Some(harness))
        .await
        .ok()
        .and_then(|resolved| {
            resolved
                .binding
                .options
                .get("eventCursors")
                .and_then(serde_json::Value::as_object)
                .cloned()
        })
        .unwrap_or_default();
    event_cursors.insert(
        cursor_key.to_string(),
        serde_json::Value::String(cursor.to_string()),
    );
    registry
        .set_option(
            alias,
            harness,
            "eventCursors",
            serde_json::Value::Object(event_cursors),
        )
        .await
        .map_err(|error| anyhow::anyhow!(error))?;
    Ok(true)
}

fn unified_harness(harness: Option<&str>) -> anyhow::Result<&str> {
    match harness.unwrap_or("opencode") {
        "opencode" => Ok("opencode"),
        "codex" | "codex_app_server" => Ok("codex_app_server"),
        other => anyhow::bail!("unsupported harness: {other}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UnifiedTargetResolution {
    harness: String,
    external_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UnifiedDelegateRoute {
    harness: String,
    target: Option<String>,
    create_new: bool,
}

async fn resolve_unified_delegate_route(
    registry_args: &AgentRegistryArgs,
    alias: &str,
    target: Option<&str>,
    harness: Option<&str>,
    fresh: bool,
) -> anyhow::Result<UnifiedDelegateRoute> {
    let resolved = if let Some(target) = target {
        resolve_unified_existing_target(registry_args, target, harness).await?
    } else {
        resolve_unified_target(registry_args, alias, harness).await?
    };
    let has_external_id = resolved.external_id.is_some();
    Ok(UnifiedDelegateRoute {
        harness: resolved.harness,
        target: if fresh { None } else { resolved.external_id },
        create_new: fresh || !has_external_id,
    })
}

async fn resolve_unified_target(
    registry_args: &AgentRegistryArgs,
    alias: &str,
    harness: Option<&str>,
) -> anyhow::Result<UnifiedTargetResolution> {
    if let Some(harness) = harness {
        let preferred = unified_harness(Some(harness))?;
        if let Ok(registry) = open_registry(registry_args).await
            && let Ok(target) = registry.resolve_target(alias, Some(preferred)).await
        {
            return Ok(UnifiedTargetResolution {
                harness: preferred.to_string(),
                external_id: Some(target.binding.external_id),
            });
        }
        return Ok(UnifiedTargetResolution {
            harness: preferred.to_string(),
            external_id: raw_unified_runtime_external_id(alias, preferred),
        });
    }

    if let Ok(registry) = open_registry(registry_args).await
        && let Ok(target) = registry.resolve_target(alias, None).await
    {
        return Ok(UnifiedTargetResolution {
            harness: unified_harness(Some(target.binding.harness.as_str()))?.to_string(),
            external_id: Some(target.binding.external_id),
        });
    }

    Ok(UnifiedTargetResolution {
        harness: unified_harness(None)?.to_string(),
        external_id: None,
    })
}

async fn resolve_unified_existing_target(
    registry_args: &AgentRegistryArgs,
    alias: &str,
    harness: Option<&str>,
) -> anyhow::Result<UnifiedTargetResolution> {
    if let Some(harness) = harness {
        let preferred = unified_harness(Some(harness))?;
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .map_err(|error| anyhow::anyhow!("opening registry: {error}"))?;
        match registry.resolve_target(alias, Some(preferred)).await {
            Ok(target) => {
                return Ok(UnifiedTargetResolution {
                    harness: preferred.to_string(),
                    external_id: Some(target.binding.external_id),
                });
            }
            Err(agentswarm_registry::RegistryError::NotFound { .. }) => {
                if !is_raw_unified_runtime_target(alias, preferred) {
                    anyhow::bail!(
                        "agent alias `{alias}` is not registered for inspection; pass a raw {preferred} runtime ID or create/bind the agent first"
                    );
                }
            }
            Err(error) => return Err(anyhow::anyhow!(error)),
        }
        return Ok(UnifiedTargetResolution {
            harness: preferred.to_string(),
            external_id: raw_unified_runtime_external_id(alias, preferred),
        });
    }

    let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
        .await
        .map_err(|error| anyhow::anyhow!("opening registry: {error}"))?;
    match registry.resolve_target(alias, None).await {
        Ok(target) => {
            return Ok(UnifiedTargetResolution {
                harness: unified_harness(Some(target.binding.harness.as_str()))?.to_string(),
                external_id: Some(target.binding.external_id),
            });
        }
        Err(agentswarm_registry::RegistryError::NotFound { .. }) => {
            if !is_raw_unified_runtime_target(alias, "opencode") {
                anyhow::bail!(
                    "agent alias `{alias}` is not registered for inspection; pass a raw opencode runtime ID or create/bind the agent first"
                );
            }
        }
        Err(error) => return Err(anyhow::anyhow!(error)),
    }

    Ok(UnifiedTargetResolution {
        harness: unified_harness(None)?.to_string(),
        external_id: raw_unified_runtime_external_id(alias, "opencode"),
    })
}

fn is_raw_unified_runtime_target(target: &str, harness: &str) -> bool {
    raw_unified_runtime_external_id(target, harness).is_some()
}

fn raw_unified_runtime_external_id(target: &str, harness: &str) -> Option<String> {
    match harness {
        "opencode" => target
            .strip_prefix("opencode:")
            .or_else(|| target.strip_prefix("opencode://"))
            .filter(|stripped| stripped.starts_with("ses_"))
            .or_else(|| target.starts_with("ses_").then_some(target))
            .map(ToOwned::to_owned),
        "codex_app_server" => target
            .strip_prefix("codex-app-server:")
            .or_else(|| target.strip_prefix("codex-app-server://"))
            .filter(|stripped| stripped.starts_with("thread_"))
            .or_else(|| target.starts_with("thread_").then_some(target))
            .map(ToOwned::to_owned),
        _ => None,
    }
}

async fn opencode_mcp_list_value(
    registry_args: &AgentRegistryArgs,
    config: &OpenCodeMcpConfigArgs,
    args: OpenCodeMcpListArgs,
) -> anyhow::Result<serde_json::Value> {
    let Some(session) = load_opencode_session_opt(&config.state_path)? else {
        return Ok(serde_json::json!({
            "mcpText": format!("No persisted OpenCode state at {}.", config.state_path.display()),
            "state": &config.state_path,
            "agents": [],
        }));
    };
    let client = OpenCodeClient::new(&config.base_url)?;
    let liveness_by_session = opencode_liveness_by_session_with_client(&client, &session).await;
    let registry_sync = match sync_opencode_session_to_registry(
        registry_args,
        &config.state_path,
        &session,
    )
    .await
    {
        Ok(status) => status,
        Err(error) => serde_json::json!({
            "status": "error",
            "message": error.to_string(),
        }),
    };
    let agents = std::iter::once(("team", &session.team))
        .chain(
            session
                .agents
                .iter()
                .map(|(name, stored)| (name.as_str(), stored)),
        )
        .map(|(alias, stored)| {
            let liveness = liveness_by_session
                .get(stored.session_id())
                .cloned()
                .unwrap_or_else(|| opencode_liveness_from_status(stored.session_id(), None, None));
            if args.include_details {
                opencode_agent_summary(alias, stored, liveness)
            } else {
                opencode_agent_brief(alias, stored, liveness)
            }
        })
        .collect::<Vec<_>>();
    let mut result = serde_json::json!({
        "mcpText": format!("{} OpenCode agent(s): {}.", agents.len(), agents.iter().filter_map(|agent| agent.get("alias").and_then(serde_json::Value::as_str)).collect::<Vec<_>>().join(", ")),
        "source": "opencode.json",
        "state": &config.state_path,
        "session": {
            "name": session.name,
            "workspace": session.workspace,
            "baseUrl": session.base_url,
        },
        "agents": agents,
        "registrySync": registry_sync,
    });
    if args.include_raw
        && let Some(object) = result.as_object_mut()
    {
        object.insert("rawSession".to_string(), serde_json::to_value(&session)?);
    }
    Ok(result)
}

async fn opencode_liveness_by_registry_records(
    config: &OpenCodeMcpConfigArgs,
    records: &[agentswarm_registry::AgentRecord],
) -> anyhow::Result<HashMap<String, serde_json::Value>> {
    let session_ids = records
        .iter()
        .flat_map(|record| record.bindings.iter())
        .filter(|binding| binding.harness == "opencode")
        .map(|binding| binding.external_id.clone())
        .collect::<Vec<_>>();
    let client = OpenCodeClient::new(&config.base_url)?;
    Ok(opencode_liveness_by_session_ids_with_client(&client, session_ids).await)
}

async fn opencode_liveness_by_session_with_client(
    client: &OpenCodeClient,
    session: &OpenCodeSessionState,
) -> HashMap<String, serde_json::Value> {
    let session_ids = std::iter::once(&session.team)
        .chain(session.agents.values())
        .map(|stored| stored.session_id().to_string())
        .collect::<Vec<_>>();
    opencode_liveness_by_session_ids_with_client(client, session_ids).await
}

async fn opencode_liveness_by_session_ids_with_client(
    client: &OpenCodeClient,
    session_ids: Vec<String>,
) -> HashMap<String, serde_json::Value> {
    let statuses = if client.health().await.is_ok() {
        client.status().await.ok()
    } else {
        None
    };
    let mut liveness_by_session = HashMap::new();
    let mut liveness_probes = 0_usize;
    for session_id in session_ids {
        let liveness = if statuses
            .as_ref()
            .is_some_and(|statuses| statuses.contains_key(&session_id))
        {
            opencode_liveness_from_status(&session_id, statuses.as_ref(), None)
        } else if statuses.is_some() {
            if liveness_probes < MAX_OPENCODE_LIST_LIVENESS_PROBES {
                liveness_probes += 1;
                opencode_liveness_from_status(
                    &session_id,
                    statuses.as_ref(),
                    Some(client.get_session(&session_id).await.is_ok()),
                )
            } else {
                opencode_liveness_probe_limit_exceeded()
            }
        } else {
            opencode_liveness_from_status(&session_id, statuses.as_ref(), None)
        };
        liveness_by_session.insert(session_id, liveness);
    }
    liveness_by_session
}

fn opencode_liveness_from_status(
    session_id: &str,
    statuses: Option<&HashMap<String, agentswarm_runtime::opencode::OpenCodeSessionStatus>>,
    session_exists: Option<bool>,
) -> serde_json::Value {
    if let Some(statuses) = statuses
        && let Some(status) = statuses.get(session_id)
    {
        return serde_json::json!({
            "status": "live",
            "detail": opencode_status_name(status),
        });
    }
    match session_exists {
        Some(true) => serde_json::json!({
            "status": "live",
            "detail": "idle",
        }),
        Some(false) => serde_json::json!({
            "status": "stale",
            "detail": "session_not_found",
        }),
        None => serde_json::json!({
            "status": "unverified",
            "detail": "endpoint_unchecked",
        }),
    }
}

fn opencode_liveness_probe_limit_exceeded() -> serde_json::Value {
    serde_json::json!({
        "status": "unverified",
        "detail": "probe_limit_exceeded",
    })
}

async fn opencode_mcp_delegate_value(
    registry_args: &AgentRegistryArgs,
    config: &OpenCodeMcpConfigArgs,
    args: OpenCodeMcpDelegateArgs,
) -> anyhow::Result<serde_json::Value> {
    ensure_model_pair(args.provider_id.as_ref(), args.model_id.as_ref())?;
    let wait_ms = args.wait_ms;
    let include_details = args.include_details;
    let include_raw = args.include_raw;
    let permission = args
        .permission
        .map(|permission| serde_json::to_string(&permission))
        .transpose()?;
    let target_name = args.name.clone();
    let delegate_args = OpenCodeDelegateArgs {
        state: OpenCodeStateArgs {
            state: config.state_path.clone(),
        },
        name: target_name.clone(),
        message: args.message,
        team: args.team.unwrap_or_else(|| config.team.clone()),
        workspace: args.workspace.unwrap_or_else(|| config.workspace.clone()),
        agent: args.agent,
        provider_id: args.provider_id,
        model_id: args.model_id,
        permission,
        interrupt: args.interrupt,
        fresh: args.fresh,
        no_start_server: config.no_start_server,
        opencode_bin: config.opencode_bin.clone(),
        server_logs: config.server_logs,
        server_timeout_ms: config.server_timeout_ms,
        stream_timeout_ms: wait_ms.unwrap_or(0),
        raw_events: false,
        json_summary: false,
    };
    let waits = wait_ms.is_some_and(|timeout| timeout > 0);
    let result = opencode_delegate_value(&config.base_url, delegate_args, waits, false).await?;
    let assistant_text = result
        .get("stream")
        .and_then(|stream| stream.get("assistantText"))
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned);
    let stream = result
        .get("stream")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let stream_completed = stream
        .get("completed")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let user_message_id = stream
        .get("userMessageId")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let assistant_message_id = stream
        .get("assistantMessageId")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let stream_error = stream
        .get("streamError")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let submitted_without_turn_handle = user_message_id.is_null() && assistant_message_id.is_null();
    let submission_reason = if stream_error.as_str().is_some() {
        "stream_observation_failed_without_message_ids"
    } else if !waits {
        "fire_and_forget_delegate_has_no_streamed_message_ids"
    } else {
        "no_streamed_message_ids"
    };
    let mcp_text = if let Some(text) = assistant_text.as_deref() {
        format!(
            "OpenCode delegate `{}` completed with {} assistant char(s). Session: {}. Use opencode.transcript for the full transcript.",
            target_name,
            text.chars().count(),
            result
                .get("sessionID")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
        )
    } else if waits && stream_completed {
        format!(
            "OpenCode delegate `{}` completed but produced no visible assistant text. Session: {}. Use opencode.trace or opencode.transcript with includeReasoning to inspect reasoning-only provider output.",
            target_name,
            result
                .get("sessionID")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
        )
    } else if let Some(error) = stream_error.as_str() {
        let session = result
            .get("sessionID")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        if submitted_without_turn_handle {
            format!(
                "OpenCode delegate `{target_name}` submitted without a recorded turn handle; stream observation failed: {error}. Session: {session}. Use opencode.wait or opencode.transcript with target `{target_name}`."
            )
        } else {
            format!(
                "OpenCode delegate `{target_name}` submitted and recorded a turn handle, but stream observation failed: {error}. Session: {session}. Use opencode.wait or opencode.transcript with target `{target_name}`."
            )
        }
    } else {
        let session = result
            .get("sessionID")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        if submitted_without_turn_handle {
            format!(
                "OpenCode delegate `{target_name}` submitted without a recorded turn handle. Session: {session}. Use opencode.wait, opencode.transcript, or opencode.trace with target `{target_name}`; if the session is idle with no transcript, the prompt likely was not processed before OpenCode became unavailable."
            )
        } else {
            format!(
                "OpenCode delegate `{target_name}` queued. Session: {session}. Use opencode.wait or opencode.transcript with target `{target_name}`."
            )
        }
    };
    let agent = result
        .get("agent")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let session_id = result
        .get("sessionID")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let runtime_handle = result
        .get("runtimeHandle")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let registry_write = match sync_opencode_alias_to_registry(
        registry_args,
        &config.state_path,
        &target_name,
    )
    .await
    {
        Ok(status) => status,
        Err(error) => serde_json::json!({
            "status": "error",
            "message": error.to_string(),
        }),
    };
    let registry_status = registry_write
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let mcp_text = if registry_status == "error" {
        format!(
            "{} Registry write failed: {}.",
            mcp_text,
            registry_write
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown error")
        )
    } else {
        mcp_text
    };
    let mut compact = serde_json::json!({
        "mcpText": mcp_text,
        "state": result.get("state").cloned().unwrap_or(serde_json::Value::Null),
        "team": result.get("team").cloned().unwrap_or(serde_json::Value::Null),
        "target": target_name,
        "agent": if include_details { agent.clone() } else { opencode_agent_brief_from_summary(&agent) },
        "sessionID": session_id,
        "runtimeHandle": runtime_handle,
        "assistantText": assistant_text,
        "waited": waits,
        "submission": if submitted_without_turn_handle {
            serde_json::json!({
                "status": "submitted_without_turn_handle",
                "reason": submission_reason,
            })
        } else {
            serde_json::json!({
                "status": "tracked",
            })
        },
        "stream": {
            "completed": stream.get("completed").cloned().unwrap_or(serde_json::Value::Null),
            "userMessageId": user_message_id,
            "assistantMessageId": assistant_message_id,
            "streamError": stream_error,
        },
        "registryWrite": registry_write,
    });
    if include_raw && let Some(object) = compact.as_object_mut() {
        object.insert("rawDelegate".to_string(), result);
    }
    Ok(compact)
}

async fn opencode_mcp_send_existing_value(
    registry_args: &AgentRegistryArgs,
    config: &OpenCodeMcpConfigArgs,
    target: &str,
    session_id: &str,
    args: AgentSwarmMcpDelegateArgs,
) -> anyhow::Result<serde_json::Value> {
    ensure_model_pair(args.provider_id.as_ref(), args.model_id.as_ref())?;
    let client = OpenCodeClient::new(&config.base_url)?;
    let _server = ensure_opencode_server(
        &client,
        &config.base_url,
        &OpenCodeServerOptions::from(config),
    )
    .await?;
    let client = OpenCodeClient::new(&config.base_url)?;
    let worker_status = opencode_delegate_worker_status(&client, session_id).await;
    let session = load_opencode_session_opt(&config.state_path)?;
    let directory = opencode_stream_directory(args.workspace, session.as_ref())?;
    let waits = args.wait_ms.is_some_and(|timeout| timeout > 0);
    let stream = send_opencode_prompt(
        &client,
        session_id,
        OpenCodeSendRequest {
            message: args.message,
            agent: args.agent,
            interrupt: args.interrupt,
            no_reply: false,
            model: harness_model_ref(args.provider_id, args.model_id).map(|model| {
                OpenCodeModelRef {
                    provider_id: model.provider_id,
                    model_id: model.model_id,
                }
            }),
            stream: waits,
            stream_directory: directory,
            stream_timeout: Duration::from_millis(args.wait_ms.unwrap_or(0)),
            raw_events: false,
            print_stream: false,
        },
    )
    .await?;
    let registry_write =
        match persist_opencode_registry_message_ids(registry_args, target, stream.as_ref()).await {
            Ok(status) => status,
            Err(error) => serde_json::json!({
                "status": "error",
                "message": error.to_string(),
            }),
        };
    let assistant_text = stream
        .as_ref()
        .and_then(|stream| stream.assistant_text.clone());
    let stream_error = stream.as_ref().and_then(|stream| stream.stream_error.as_deref());
    let has_turn_handle = stream.as_ref().is_some_and(|stream| {
        stream.user_message_id.is_some() || stream.assistant_message_id.is_some()
    });
    let submitted_without_turn_handle = !has_turn_handle;
    let submission_reason = if stream_error.is_some() {
        "stream_observation_failed_without_message_ids"
    } else if !waits {
        "fire_and_forget_delegate_has_no_streamed_message_ids"
    } else {
        "no_streamed_message_ids"
    };
    let mut mcp_text = if let Some(text) = assistant_text.as_deref() {
        format!(
            "AgentSwarm delegate `{target}` completed with {} assistant char(s). Session: {session_id}.",
            text.chars().count()
        )
    } else if waits && stream.as_ref().is_some_and(|stream| stream.completed) {
        format!(
            "AgentSwarm delegate `{target}` completed but produced no visible assistant text. Session: {session_id}."
        )
    } else if let Some(error) = stream_error {
        if submitted_without_turn_handle {
            format!(
                "AgentSwarm delegate `{target}` submitted without a recorded turn handle; stream observation failed: {error}. Session: {session_id}."
            )
        } else {
            format!(
                "AgentSwarm delegate `{target}` submitted and recorded a turn handle, but stream observation failed: {error}. Session: {session_id}."
            )
        }
    } else if submitted_without_turn_handle {
        format!(
            "AgentSwarm delegate `{target}` submitted without a recorded turn handle. Session: {session_id}. Use agentswarm.wait, agentswarm.transcript, or agentswarm.trace; if the session is idle with no transcript, the prompt likely was not processed before OpenCode became unavailable."
        )
    } else {
        format!("AgentSwarm delegate `{target}` queued. Session: {session_id}.")
    };
    let worker_is_busy = worker_status.as_ref().is_some_and(|status| {
        status
            .get("detail")
            .and_then(serde_json::Value::as_str)
            == Some("busy")
    });
    let busy_suggestion = "Worker is already busy. Use agentswarm.abort first to stop in-flight OpenCode work, or agentswarm.wait if a turn is still in progress.";
    if worker_is_busy {
        mcp_text = format!("{mcp_text} The worker is currently busy; use agentswarm.abort or agentswarm.wait before assuming this turn is active.");
    }
    let registry_status = registry_write
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let mcp_text = if registry_status == "error" {
        format!(
            "{} Registry write failed: {}.",
            mcp_text,
            registry_write
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown error")
        )
    } else {
        mcp_text
    };
    Ok(serde_json::json!({
        "mcpText": mcp_text,
        "state": &config.state_path,
        "target": target,
        "sessionID": session_id,
        "runtimeHandle": opencode_runtime_handle(session_id),
        "assistantText": assistant_text,
        "waited": waits,
        "submission": if submitted_without_turn_handle {
            serde_json::json!({
                "status": "submitted_without_turn_handle",
                "reason": submission_reason,
            })
        } else {
            serde_json::json!({
                "status": "tracked",
            })
        },
        "stream": stream,
        "registryWrite": registry_write,
        "registryResolved": true,
        "workerIsBusy": worker_is_busy,
        "workerStatus": worker_status,
        "suggestion": if worker_is_busy {
            serde_json::Value::String(busy_suggestion.to_string())
        } else {
            serde_json::Value::Null
        },
    }))
}

async fn opencode_delegate_worker_status(
    client: &OpenCodeClient,
    session_id: &str,
) -> Option<serde_json::Value> {
    let statuses = client.status().await.ok()?;
    Some(opencode_liveness_from_status(
        session_id,
        Some(&statuses),
        None,
    ))
}

async fn persist_opencode_registry_message_ids(
    registry_args: &AgentRegistryArgs,
    target: &str,
    stream: Option<&OpenCodeStreamResult>,
) -> anyhow::Result<serde_json::Value> {
    let Some(stream) = stream else {
        return Ok(serde_json::json!({
            "status": "skipped",
            "reason": "no_stream_result",
        }));
    };
    let registry = open_registry(registry_args).await?;
    let mut updated = Vec::new();
    if let Some(message_id) = &stream.user_message_id {
        registry
            .set_option(
                target,
                "opencode",
                "lastUserMessageId",
                serde_json::Value::String(message_id.clone()),
            )
            .await
            .map_err(|error| anyhow::anyhow!(error))?;
        updated.push("lastUserMessageId");
    }
    if let Some(message_id) = &stream.assistant_message_id {
        registry
            .set_option(
                target,
                "opencode",
                "lastAssistantMessageId",
                serde_json::Value::String(message_id.clone()),
            )
            .await
            .map_err(|error| anyhow::anyhow!(error))?;
        updated.push("lastAssistantMessageId");
    }
    Ok(if updated.is_empty() {
        serde_json::json!({
            "status": "skipped",
            "reason": "no_message_ids",
        })
    } else {
        serde_json::json!({
            "status": "ok",
            "updated": updated,
        })
    })
}

async fn opencode_mcp_abort_value(
    registry_args: &AgentRegistryArgs,
    config: &OpenCodeMcpConfigArgs,
    args: OpenCodeMcpTargetArgs,
) -> anyhow::Result<serde_json::Value> {
    let client = OpenCodeClient::new(&config.base_url)?;
    let _server = ensure_opencode_server(
        &client,
        &config.base_url,
        &OpenCodeServerOptions::from(config),
    )
    .await?;
    let client = OpenCodeClient::new(&config.base_url)?;
    let session = load_opencode_session_opt(&config.state_path)?;
    let (target, session_id, registry_resolved) =
        opencode_resolve_mcp_runtime_target(registry_args, session.as_ref(), Some(&args.target))
            .await?;
    let aborted = client.abort(&session_id).await?;
    Ok(serde_json::json!({
        "mcpText": format!("OpenCode `{target}` abort requested: aborted={aborted}."),
        "state": &config.state_path,
        "target": target,
        "sessionID": session_id,
        "runtimeHandle": opencode_runtime_handle(&session_id),
        "registryResolved": registry_resolved,
        "aborted": aborted,
    }))
}

async fn opencode_mcp_wait_value(
    registry_args: &AgentRegistryArgs,
    config: &OpenCodeMcpConfigArgs,
    args: OpenCodeMcpTargetArgs,
) -> anyhow::Result<serde_json::Value> {
    let client = OpenCodeClient::new(&config.base_url)?;
    let _server = ensure_opencode_server(
        &client,
        &config.base_url,
        &OpenCodeServerOptions::from(config),
    )
    .await?;
    let client = OpenCodeClient::new(&config.base_url)?;
    let session = load_opencode_session_opt(&config.state_path)?;
    let (target, session_id, registry_resolved) =
        opencode_resolve_mcp_runtime_target(registry_args, session.as_ref(), Some(&args.target))
            .await?;
    let wait = wait_for_opencode_session(
        &client,
        &session_id,
        Duration::from_secs(args.timeout_seconds.min(MAX_MCP_WAIT_TIMEOUT_SECONDS)),
    )
    .await?;
    let transcript = if args.include_transcript {
        let messages = client.messages(&session_id, None, args.limit).await?;
        Some(opencode_build_transcript(
            &target,
            &session_id,
            &messages,
            false,
            args.include_raw,
        ))
    } else {
        None
    };
    Ok(serde_json::json!({
        "mcpText": format!("OpenCode `{target}` wait finished: completed={}, timedOut={}.", wait.completed, wait.timed_out),
        "state": &config.state_path,
        "target": target,
        "sessionID": session_id,
        "runtimeHandle": opencode_runtime_handle(&session_id),
        "registryResolved": registry_resolved,
        "wait": wait,
        "transcript": transcript,
    }))
}

async fn opencode_mcp_transcript_value(
    registry_args: &AgentRegistryArgs,
    config: &OpenCodeMcpConfigArgs,
    args: OpenCodeMcpReadArgs,
) -> anyhow::Result<serde_json::Value> {
    let client = OpenCodeClient::new(&config.base_url)?;
    let _server = ensure_opencode_server(
        &client,
        &config.base_url,
        &OpenCodeServerOptions::from(config),
    )
    .await?;
    let client = OpenCodeClient::new(&config.base_url)?;
    let session = load_opencode_session_opt(&config.state_path)?;
    let (target, session_id, _registry_resolved) = opencode_resolve_mcp_runtime_target(
        registry_args,
        session.as_ref(),
        args.target.as_deref(),
    )
    .await?;
    let messages = client.messages(&session_id, None, args.limit).await?;
    Ok(opencode_build_transcript(
        &target,
        &session_id,
        &messages,
        args.include_reasoning,
        args.include_raw,
    ))
}

async fn opencode_mcp_trace_value(
    registry_args: &AgentRegistryArgs,
    config: &OpenCodeMcpConfigArgs,
    args: OpenCodeMcpReadArgs,
) -> anyhow::Result<serde_json::Value> {
    let client = OpenCodeClient::new(&config.base_url)?;
    let _server = ensure_opencode_server(
        &client,
        &config.base_url,
        &OpenCodeServerOptions::from(config),
    )
    .await?;
    let client = OpenCodeClient::new(&config.base_url)?;
    let session = load_opencode_session_opt(&config.state_path)?;
    let (target, session_id, _registry_resolved) = opencode_resolve_mcp_runtime_target(
        registry_args,
        session.as_ref(),
        args.target.as_deref(),
    )
    .await?;
    let messages = client.messages(&session_id, None, args.limit).await?;
    Ok(opencode_build_trace(
        &target,
        &session_id,
        &messages,
        args.include_raw,
    ))
}

async fn opencode_mcp_diff_value(
    registry_args: &AgentRegistryArgs,
    config: &OpenCodeMcpConfigArgs,
    args: OpenCodeMcpDiffArgs,
) -> anyhow::Result<serde_json::Value> {
    let client = OpenCodeClient::new(&config.base_url)?;
    let _server = ensure_opencode_server(
        &client,
        &config.base_url,
        &OpenCodeServerOptions::from(config),
    )
    .await?;
    let client = OpenCodeClient::new(&config.base_url)?;
    let session = load_opencode_session_opt(&config.state_path)?;
    let (target, session_id, registry_resolved) =
        opencode_resolve_mcp_runtime_target(registry_args, session.as_ref(), Some(&args.target))
            .await?;
    let diff = client.diff(&session_id, args.message_id.as_deref()).await?;
    Ok(serde_json::json!({
        "mcpText": format!("Fetched OpenCode diff for `{target}`. Full diff is in structuredContent."),
        "state": &config.state_path,
        "target": target,
        "sessionID": session_id,
        "runtimeHandle": opencode_runtime_handle(&session_id),
        "registryResolved": registry_resolved,
        "diff": diff,
    }))
}

async fn codex_read_target_thread(
    registry_args: &AgentRegistryArgs,
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    target: Option<&str>,
    include_turns: bool,
) -> anyhow::Result<(CodexAppServerSession, String, String, CodexThread)> {
    let session = load_codex_session(state_path).await?;
    let target =
        codex_resolve_mcp_thread_target(registry_args, &session, target.unwrap_or("team")).await?;
    let target_label = target.label;
    let thread_id = target.thread_id;
    let client = spawn_codex_session_client(process, &session).await?;
    client.initialize().await?;
    client
        .thread_resume(
            &thread_id,
            CodexThreadOpenOptions {
                cwd: Some(session.workspace.display().to_string()),
                exclude_turns: Some(!include_turns),
                ..CodexThreadOpenOptions::default()
            },
        )
        .await?;
    let thread = client.thread_read(&thread_id, include_turns).await?;
    Ok((session, target_label, thread_id, thread))
}

fn codex_agent_summary(alias: &str, stored: &StoredCodexThread) -> serde_json::Value {
    let thread_id = stored.thread_id();
    serde_json::json!({
        "alias": alias,
        "agentHandle": stored.identity.did,
        "identity": stored.identity,
        "runtimeHandle": codex_runtime_handle(thread_id),
        "runtime": stored.runtime,
        "threadId": thread_id,
        "title": stored.title,
        "lastTurnId": stored.last_turn_id,
        "lastTurnHandle": stored.last_turn_id.as_ref().map(|turn_id| codex_turn_handle(alias, turn_id)),
        "observation": stored.observation,
    })
}

fn opencode_agent_brief(
    alias: &str,
    stored: &StoredOpenCodeAgent,
    binding_liveness: serde_json::Value,
) -> serde_json::Value {
    let session_id = stored.session_id();
    serde_json::json!({
        "alias": alias,
        "agentHandle": stored.identity.did,
        "runtimeHandle": opencode_runtime_handle(session_id),
        "sessionID": session_id,
        "title": stored.title,
        "agent": stored.agent,
        "model": stored.model,
        "keyRef": stored.identity.key_ref,
        "identityBackend": stored.identity.metadata.get("identityBackend").cloned().unwrap_or(serde_json::Value::Null),
        "parentSessionID": opencode_parent_session_id(stored),
        "lastUserMessageId": stored.last_user_message_id,
        "lastUserMessageHandle": stored.last_user_message_id.as_ref().map(|message_id| opencode_message_handle(alias, message_id)),
        "lastAssistantMessageId": stored.last_assistant_message_id,
        "lastAssistantMessageHandle": stored.last_assistant_message_id.as_ref().map(|message_id| opencode_message_handle(alias, message_id)),
        "bindingLiveness": binding_liveness,
    })
}

fn opencode_agent_brief_from_summary(summary: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "alias": summary.get("alias").cloned().unwrap_or(serde_json::Value::Null),
        "agentHandle": summary.get("agentHandle").cloned().unwrap_or(serde_json::Value::Null),
        "runtimeHandle": summary.get("runtimeHandle").cloned().unwrap_or(serde_json::Value::Null),
        "sessionID": summary.get("sessionID").cloned().unwrap_or(serde_json::Value::Null),
        "title": summary.get("title").cloned().unwrap_or(serde_json::Value::Null),
        "agent": summary.get("agent").cloned().unwrap_or(serde_json::Value::Null),
        "model": summary.get("model").cloned().unwrap_or(serde_json::Value::Null),
        "keyRef": summary.get("keyRef").cloned().unwrap_or(serde_json::Value::Null),
        "identityBackend": summary.get("identityBackend").cloned().unwrap_or(serde_json::Value::Null),
        "parentSessionID": summary.get("parentSessionID").cloned().unwrap_or(serde_json::Value::Null),
        "lastUserMessageId": summary.get("lastUserMessageId").cloned().unwrap_or(serde_json::Value::Null),
        "lastUserMessageHandle": summary.get("lastUserMessageHandle").cloned().unwrap_or(serde_json::Value::Null),
        "lastAssistantMessageId": summary.get("lastAssistantMessageId").cloned().unwrap_or(serde_json::Value::Null),
        "lastAssistantMessageHandle": summary.get("lastAssistantMessageHandle").cloned().unwrap_or(serde_json::Value::Null),
        "bindingLiveness": summary.get("bindingLiveness").cloned().unwrap_or(serde_json::Value::Null),
    })
}

fn opencode_agent_summary(
    alias: &str,
    stored: &StoredOpenCodeAgent,
    binding_liveness: serde_json::Value,
) -> serde_json::Value {
    let session_id = stored.session_id();
    serde_json::json!({
        "alias": alias,
        "agentHandle": stored.identity.did,
        "identity": stored.identity,
        "runtimeHandle": opencode_runtime_handle(session_id),
        "runtime": stored.runtime,
        "sessionID": session_id,
        "title": stored.title,
        "agent": stored.agent,
        "model": stored.model,
        "keyRef": stored.identity.key_ref,
        "identityBackend": stored.identity.metadata.get("identityBackend").cloned().unwrap_or(serde_json::Value::Null),
        "parentSessionID": opencode_parent_session_id(stored),
        "lastUserMessageId": stored.last_user_message_id,
        "lastUserMessageHandle": stored.last_user_message_id.as_ref().map(|message_id| opencode_message_handle(alias, message_id)),
        "lastAssistantMessageId": stored.last_assistant_message_id,
        "lastAssistantMessageHandle": stored.last_assistant_message_id.as_ref().map(|message_id| opencode_message_handle(alias, message_id)),
        "bindingLiveness": binding_liveness,
    })
}

fn opencode_parent_session_id(stored: &StoredOpenCodeAgent) -> Option<String> {
    stored
        .metadata
        .get("parentSessionId")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            stored
                .metadata
                .get("opencode")
                .and_then(|opencode| opencode.get("parentID"))
                .and_then(serde_json::Value::as_str)
        })
        .map(ToOwned::to_owned)
}

fn codex_runtime_handle(thread_id: &str) -> String {
    format!("codex-app-server:{thread_id}")
}

fn codex_turn_handle(target: &str, turn_id: &str) -> String {
    format!("codex-app-server:{target}:{turn_id}")
}

fn codex_normalize_target(target: Option<&str>) -> String {
    match target.filter(|target| !target.trim().is_empty()) {
        None | Some("team") | Some("root") => "team".to_string(),
        Some(target) => target.to_string(),
    }
}

fn opencode_runtime_handle(session_id: &str) -> String {
    format!("opencode:{session_id}")
}

fn opencode_message_handle(target: &str, message_id: &str) -> String {
    format!("opencode:{target}:{message_id}")
}

fn opencode_normalize_target(target: Option<&str>) -> String {
    match target.filter(|target| !target.trim().is_empty()) {
        None | Some("team") | Some("root") => "team".to_string(),
        Some(target) => target.to_string(),
    }
}

fn opencode_resolve_mcp_target(
    session: Option<&OpenCodeSessionState>,
    target: Option<&str>,
) -> anyhow::Result<(String, String)> {
    if session.is_none() && target.is_none_or(|target| target.trim().is_empty()) {
        anyhow::bail!("no OpenCode state found and no target supplied");
    }
    let target_label = opencode_normalize_target(target);
    let resolved = resolve_opencode_target_id(session, &target_label);
    Ok((target_label, resolved.session_id))
}

async fn opencode_resolve_mcp_runtime_target(
    registry_args: &AgentRegistryArgs,
    session: Option<&OpenCodeSessionState>,
    target: Option<&str>,
) -> anyhow::Result<(String, String, bool)> {
    let target_label = opencode_normalize_target(target);
    if !matches!(target_label.as_str(), "team" | "root") {
        match resolve_unified_existing_target(registry_args, &target_label, Some("opencode")).await
        {
            Ok(resolution) => {
                if let Some(session_id) = resolution.external_id {
                    return Ok((target_label, session_id, true));
                }
            }
            Err(error) => {
                let message = error.to_string();
                if !(message.contains("not registered for inspection")
                    || message.contains("no binding for harness")
                    || message.contains("opening registry"))
                {
                    return Err(error);
                }
            }
        }
    }
    let (target, session_id) = opencode_resolve_mcp_target(session, target)?;
    Ok((target, session_id, false))
}

fn ensure_model_pair(
    provider_id: Option<&String>,
    model_id: Option<&String>,
) -> anyhow::Result<()> {
    if provider_id.is_some() == model_id.is_some() {
        return Ok(());
    }
    anyhow::bail!("providerId and modelId must be supplied together")
}

fn opencode_build_transcript(
    target: &str,
    session_id: &str,
    messages: &serde_json::Value,
    include_reasoning: bool,
    include_raw: bool,
) -> serde_json::Value {
    let message_entries = messages
        .get("items")
        .and_then(serde_json::Value::as_array)
        .or_else(|| messages.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .enumerate()
        .filter_map(|(message_index, message)| {
            let info = opencode_message_info(message);
            let message_id = opencode_message_id(info, message_index);
            let role = info
                .get("role")
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned);
            let parts = message
                .get("parts")
                .and_then(serde_json::Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .enumerate()
                        .filter_map(|(part_index, part)| {
                            let kind = opencode_part_kind(part);
                            if kind != "text" && !(include_reasoning && kind == "reasoning") {
                                return None;
                            }
                            let text = part_text(part)?;
                            Some(serde_json::json!({
                                "index": part_index,
                                "partId": part.get("id").and_then(serde_json::Value::as_str),
                                "kind": kind,
                                "text": text,
                            }))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if parts.is_empty() {
                return None;
            }

            let mut object = serde_json::Map::new();
            object.insert("index".to_string(), message_index.into());
            object.insert("messageId".to_string(), message_id.clone().into());
            object.insert(
                "messageHandle".to_string(),
                opencode_message_handle(target, &message_id).into(),
            );
            object.insert(
                "role".to_string(),
                role.map_or(serde_json::Value::Null, Into::into),
            );
            object.insert("parts".to_string(), parts.into());
            if include_raw {
                object.insert("raw".to_string(), message.clone());
            }
            Some(serde_json::Value::Object(object))
        })
        .collect::<Vec<_>>();
    let latest_assistant_text = opencode_latest_assistant_text(messages);
    let latest_assistant_reasoning_text =
        opencode_latest_assistant_part_text(messages, "reasoning");
    let latest_assistant_reasoning_chars = latest_assistant_reasoning_text
        .as_ref()
        .map(|text| text.chars().count())
        .unwrap_or(0);
    let latest_assistant_has_reasoning_only =
        latest_assistant_text.is_none() && latest_assistant_reasoning_chars > 0;
    serde_json::json!({
        "mcpText": format!(
            "OpenCode `{target}` transcript: {} visible message(s), latest assistant text {} char(s), latest assistant reasoning {} char(s).",
            message_entries.len(),
            latest_assistant_text.as_ref().map(|text| text.chars().count()).unwrap_or(0),
            latest_assistant_reasoning_chars
        ),
        "target": target,
        "sessionID": session_id,
        "runtimeHandle": opencode_runtime_handle(session_id),
        "artifactEnvelope": artifact_envelope_metadata("opencode.transcript", target),
        "latestAssistantText": latest_assistant_text,
        "latestAssistantReasoningText": if include_reasoning { latest_assistant_reasoning_text.clone().map(serde_json::Value::String).unwrap_or(serde_json::Value::Null) } else { serde_json::Value::Null },
        "latestAssistantReasoningChars": latest_assistant_reasoning_chars,
        "latestAssistantHasReasoningOnly": latest_assistant_has_reasoning_only,
        "messages": message_entries,
    })
}

fn opencode_build_trace(
    target: &str,
    session_id: &str,
    messages: &serde_json::Value,
    include_raw: bool,
) -> serde_json::Value {
    let message_entries = messages
        .get("items")
        .and_then(serde_json::Value::as_array)
        .or_else(|| messages.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .enumerate()
        .map(|(message_index, message)| {
            let info = opencode_message_info(message);
            let message_id = opencode_message_id(info, message_index);
            let parts = message
                .get("parts")
                .and_then(serde_json::Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .enumerate()
                        .map(|(part_index, part)| {
                            opencode_summarize_part(part, part_index, include_raw)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let mut object = serde_json::Map::new();
            object.insert("index".to_string(), message_index.into());
            object.insert("messageId".to_string(), message_id.clone().into());
            object.insert(
                "messageHandle".to_string(),
                opencode_message_handle(target, &message_id).into(),
            );
            object.insert(
                "role".to_string(),
                info.get("role")
                    .and_then(serde_json::Value::as_str)
                    .map_or(serde_json::Value::Null, Into::into),
            );
            object.insert("parts".to_string(), parts.into());
            if include_raw {
                object.insert("raw".to_string(), message.clone());
            }
            serde_json::Value::Object(object)
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "mcpText": format!("OpenCode `{target}` trace: {} message(s).", message_entries.len()),
        "target": target,
        "sessionID": session_id,
        "runtimeHandle": opencode_runtime_handle(session_id),
        "artifactEnvelope": artifact_envelope_metadata("opencode.trace", target),
        "messages": message_entries,
    })
}

fn artifact_envelope_metadata(source_kind: &str, target: &str) -> serde_json::Value {
    let envelope = ArtifactRef {
        kind: source_kind.to_string(),
        target_id: AgentId(target.to_string()),
        payload: serde_json::Value::Null,
    }
    .envelope();
    serde_json::json!({
        "schemaVersion": envelope.schema_version,
        "kind": envelope.kind,
        "sourceKind": envelope.source_kind,
        "targetId": envelope.target_id.0,
        "rawPayload": envelope.raw_payload,
    })
}

fn opencode_message_info(message: &serde_json::Value) -> &serde_json::Value {
    message.get("info").unwrap_or(message)
}

fn opencode_message_id(info: &serde_json::Value, index: usize) -> String {
    info.get("id")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("message[{index}]"))
}

fn opencode_part_kind(part: &serde_json::Value) -> String {
    part.get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown")
        .to_string()
}

fn opencode_summarize_part(
    part: &serde_json::Value,
    index: usize,
    include_raw: bool,
) -> serde_json::Value {
    let mut object = serde_json::Map::new();
    object.insert("index".to_string(), index.into());
    object.insert("kind".to_string(), opencode_part_kind(part).into());
    insert_optional_string(
        &mut object,
        "id",
        part.get("id")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned),
    );
    insert_optional_string(
        &mut object,
        "tool",
        part.get("tool")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned),
    );
    insert_optional_string(&mut object, "status", opencode_part_state_name(part));
    if let Some(text) = part_text(part) {
        object.insert("text".to_string(), truncate_text(text, 1_200).into());
    }
    if include_raw {
        object.insert("raw".to_string(), part.clone());
    }
    serde_json::Value::Object(object)
}

fn opencode_part_state_name(part: &serde_json::Value) -> Option<String> {
    let state = part.get("state")?;
    state.as_str().map(ToOwned::to_owned).or_else(|| {
        state
            .get("status")
            .or_else(|| state.get("type"))
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned)
    })
}

fn opencode_latest_assistant_text(messages: &serde_json::Value) -> Option<String> {
    opencode_latest_assistant_part_text(messages, "text")
}

fn opencode_latest_assistant_part_text(messages: &serde_json::Value, kind: &str) -> Option<String> {
    messages
        .get("items")
        .and_then(serde_json::Value::as_array)
        .or_else(|| messages.as_array())?
        .iter()
        .rev()
        .find_map(|message| {
            let info = opencode_message_info(message);
            if info.get("role").and_then(serde_json::Value::as_str) != Some("assistant") {
                return None;
            }
            let text = message
                .get("parts")
                .and_then(serde_json::Value::as_array)?
                .iter()
                .filter(|part| opencode_part_kind(part) == kind)
                .filter_map(part_text)
                .collect::<Vec<_>>()
                .join("");
            (!text.trim().is_empty()).then_some(text)
        })
}

fn codex_build_catchup_result(
    target: &str,
    thread_id: &str,
    thread: &CodexThread,
    cursor_before: &CodexObservationCursor,
    include_raw: bool,
) -> (serde_json::Value, CodexObservationCursor) {
    let mut cursor_after = cursor_before.clone();
    let turns = codex_turns(&thread.raw);
    let mut changed_turns = Vec::new();

    for (turn_index, turn) in turns.iter().enumerate() {
        let turn_id = codex_turn_id(turn, turn_index);
        let items = codex_turn_items(turn);
        let item_count = items.map_or(0, Vec::len);
        let status = codex_turn_status_from_turn(turn);
        let previous_item_count = cursor_before
            .item_counts
            .get(&turn_id)
            .copied()
            .unwrap_or(0);
        let previous_status = cursor_before.turn_statuses.get(&turn_id).cloned();
        let observed_before = cursor_before.item_counts.contains_key(&turn_id)
            || cursor_before.turn_statuses.contains_key(&turn_id);
        let status_changed = status != previous_status;
        let item_count_changed = item_count != previous_item_count;

        if !observed_before || status_changed || item_count_changed {
            let mut object = serde_json::Map::new();
            object.insert("turnId".to_string(), turn_id.clone().into());
            object.insert(
                "turnHandle".to_string(),
                codex_turn_handle(target, &turn_id).into(),
            );
            object.insert(
                "status".to_string(),
                status.clone().map_or(serde_json::Value::Null, Into::into),
            );
            object.insert(
                "previousStatus".to_string(),
                previous_status
                    .clone()
                    .map_or(serde_json::Value::Null, Into::into),
            );
            object.insert("itemCount".to_string(), item_count.into());
            object.insert("previousItemCount".to_string(), previous_item_count.into());
            object.insert("newTurn".to_string(), (!observed_before).into());
            object.insert("statusChanged".to_string(), status_changed.into());

            let new_item_start = previous_item_count.min(item_count);
            let new_items = items
                .map(|items| {
                    items
                        .iter()
                        .enumerate()
                        .skip(new_item_start)
                        .map(|(index, item)| codex_summarize_item(item, index, include_raw))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            object.insert("newItems".to_string(), new_items.into());
            if include_raw {
                object.insert("raw".to_string(), (*turn).clone());
            }
            changed_turns.push(serde_json::Value::Object(object));
        }

        cursor_after.item_counts.insert(turn_id.clone(), item_count);
        if let Some(status) = status {
            cursor_after.turn_statuses.insert(turn_id.clone(), status);
        }
        cursor_after.last_observed_turn_id = Some(turn_id);
    }

    let result = serde_json::json!({
        "target": target,
        "threadId": thread_id,
        "runtimeHandle": codex_runtime_handle(thread_id),
        "threadStatus": thread.raw.get("status").cloned().unwrap_or(serde_json::Value::Null),
        "cursorBefore": cursor_before,
        "cursorAfter": cursor_after,
        "changedTurnCount": changed_turns.len(),
        "turns": changed_turns,
    });
    (result, cursor_after)
}

fn codex_build_transcript(
    target: &str,
    thread_id: &str,
    thread: &CodexThread,
    turn_id_filter: Option<&str>,
    include_raw: bool,
) -> serde_json::Value {
    let turns = codex_turns(&thread.raw)
        .iter()
        .enumerate()
        .filter_map(|(turn_index, turn)| {
            let turn_id = codex_turn_id(turn, turn_index);
            if turn_id_filter.is_some_and(|filter| filter != turn_id) {
                return None;
            }
            let entries = codex_turn_items(turn)
                .map(|items| {
                    items
                        .iter()
                        .enumerate()
                        .filter_map(|(index, item)| {
                            let text = codex_text_preview(item)?;
                            Some(serde_json::json!({
                                "index": index,
                                "kind": codex_item_kind(item),
                                "role": codex_find_string(item, &["role"]),
                                "text": text,
                            }))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();

            let mut object = serde_json::Map::new();
            object.insert("turnId".to_string(), turn_id.clone().into());
            object.insert(
                "turnHandle".to_string(),
                codex_turn_handle(target, &turn_id).into(),
            );
            object.insert(
                "status".to_string(),
                codex_turn_status_from_turn(turn).map_or(serde_json::Value::Null, Into::into),
            );
            object.insert("entries".to_string(), entries.into());
            if include_raw {
                object.insert("raw".to_string(), (*turn).clone());
            }
            Some(serde_json::Value::Object(object))
        })
        .collect::<Vec<_>>();

    serde_json::json!({
        "target": target,
        "threadId": thread_id,
        "runtimeHandle": codex_runtime_handle(thread_id),
        "artifactEnvelope": artifact_envelope_metadata("codex_app_server.transcript", target),
        "turnId": turn_id_filter,
        "turns": turns,
    })
}

fn codex_build_trace(
    target: &str,
    thread_id: &str,
    thread: &CodexThread,
    turn_id_filter: Option<&str>,
    include_raw: bool,
) -> serde_json::Value {
    let turns = codex_turns(&thread.raw)
        .iter()
        .enumerate()
        .filter_map(|(turn_index, turn)| {
            let turn_id = codex_turn_id(turn, turn_index);
            if turn_id_filter.is_some_and(|filter| filter != turn_id) {
                return None;
            }
            let items = codex_turn_items(turn)
                .map(|items| {
                    items
                        .iter()
                        .enumerate()
                        .map(|(index, item)| codex_summarize_item(item, index, include_raw))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();

            let mut object = serde_json::Map::new();
            object.insert("turnId".to_string(), turn_id.clone().into());
            object.insert(
                "turnHandle".to_string(),
                codex_turn_handle(target, &turn_id).into(),
            );
            object.insert(
                "status".to_string(),
                codex_turn_status_from_turn(turn).map_or(serde_json::Value::Null, Into::into),
            );
            object.insert("items".to_string(), items.into());
            if include_raw {
                object.insert("raw".to_string(), (*turn).clone());
            }
            Some(serde_json::Value::Object(object))
        })
        .collect::<Vec<_>>();

    serde_json::json!({
        "target": target,
        "threadId": thread_id,
        "runtimeHandle": codex_runtime_handle(thread_id),
        "artifactEnvelope": artifact_envelope_metadata("codex_app_server.trace", target),
        "turnId": turn_id_filter,
        "threadStatus": thread.raw.get("status").cloned().unwrap_or(serde_json::Value::Null),
        "turns": turns,
    })
}

fn codex_build_diff(
    target: &str,
    thread_id: &str,
    thread: &CodexThread,
    turn_id_filter: Option<&str>,
    include_raw: bool,
) -> serde_json::Value {
    let items = codex_turns(&thread.raw)
        .iter()
        .enumerate()
        .flat_map(|(turn_index, turn)| {
            let turn_id = codex_turn_id(turn, turn_index);
            if turn_id_filter.is_some_and(|filter| filter != turn_id) {
                return Vec::new();
            }
            codex_turn_items(turn)
                .map(|items| {
                    items
                        .iter()
                        .enumerate()
                        .filter(|(_, item)| codex_item_is_diff_like(item))
                        .map(|(index, item)| {
                            codex_summarize_diff_item(target, &turn_id, item, index, include_raw)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .collect::<Vec<_>>();

    serde_json::json!({
        "mcpText": format!(
            "Fetched Codex app-server diff projection for `{target}`: {} item(s).",
            items.len()
        ),
        "target": target,
        "harness": "codex_app_server",
        "threadId": thread_id,
        "runtimeHandle": codex_runtime_handle(thread_id),
        "artifactEnvelope": artifact_envelope_metadata("codex_app_server.diff", target),
        "turnId": turn_id_filter,
        "diff": {
            "itemCount": items.len(),
            "items": items,
        },
    })
}

fn codex_turns(thread: &serde_json::Value) -> Vec<&serde_json::Value> {
    thread
        .get("turns")
        .and_then(serde_json::Value::as_array)
        .map(|turns| turns.iter().collect())
        .unwrap_or_default()
}

fn codex_turn_id(turn: &serde_json::Value, index: usize) -> String {
    turn.get("id")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("turn[{index}]"))
}

fn codex_turn_status_from_turn(turn: &serde_json::Value) -> Option<String> {
    turn.get("status")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
}

fn codex_turn_items(turn: &serde_json::Value) -> Option<&Vec<serde_json::Value>> {
    turn.get("items").and_then(serde_json::Value::as_array)
}

fn codex_summarize_item(
    item: &serde_json::Value,
    index: usize,
    include_raw: bool,
) -> serde_json::Value {
    let mut object = serde_json::Map::new();
    object.insert("index".to_string(), index.into());
    object.insert("kind".to_string(), codex_item_kind(item).into());
    insert_optional_string(
        &mut object,
        "id",
        codex_find_string(item, &["id", "itemId"]),
    );
    insert_optional_string(&mut object, "role", codex_find_string(item, &["role"]));
    insert_optional_string(
        &mut object,
        "status",
        codex_find_string(item, &["status", "state"]),
    );
    insert_optional_string(
        &mut object,
        "name",
        codex_find_string(item, &["name", "toolName", "tool_name"]),
    );
    insert_optional_string(
        &mut object,
        "command",
        codex_find_string(item, &["command", "cmd"]),
    );
    insert_optional_string(
        &mut object,
        "path",
        codex_find_string(item, &["path", "file", "filePath"]),
    );
    if let Some(text) = codex_text_preview(item) {
        object.insert("text".to_string(), text.into());
    }
    if include_raw {
        object.insert("raw".to_string(), item.clone());
    }
    serde_json::Value::Object(object)
}

fn codex_summarize_diff_item(
    target: &str,
    turn_id: &str,
    item: &serde_json::Value,
    index: usize,
    include_raw: bool,
) -> serde_json::Value {
    let mut summary = codex_summarize_item(item, index, include_raw);
    if let serde_json::Value::Object(object) = &mut summary {
        object.insert("turnId".to_string(), turn_id.into());
        object.insert("turnHandle".to_string(), codex_turn_handle(target, turn_id).into());
        if let Some(diff) = codex_find_string(item, &["diff", "patch"]) {
            object.insert("diff".to_string(), diff.into());
        }
        if let Some(changes) = codex_find_value(item, &["changes"]) {
            object.insert("changes".to_string(), changes);
        }
    }
    summary
}

fn insert_optional_string(
    object: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    value: Option<String>,
) {
    if let Some(value) = value {
        object.insert(key.to_string(), value.into());
    }
}

fn codex_item_kind(item: &serde_json::Value) -> String {
    if let Some(kind) = item
        .get("type")
        .or_else(|| item.get("kind"))
        .and_then(serde_json::Value::as_str)
    {
        return kind.to_string();
    }
    if item.get("collabAgentToolCall").is_some() {
        return "collabAgentToolCall".to_string();
    }
    if item.get("toolCall").is_some() {
        return "toolCall".to_string();
    }
    if item.get("diff").is_some() {
        return "diff".to_string();
    }
    "unknown".to_string()
}

fn codex_item_is_diff_like(item: &serde_json::Value) -> bool {
    let kind = codex_item_kind(item);
    kind == "diff"
        || kind == "fileChange"
        || kind == "file_change"
        || kind.contains("fileChange")
        || item.get("diff").is_some()
        || item.get("changes").is_some()
        || codex_find_string(item, &["path", "file", "filePath"]).is_some()
}

fn codex_find_string(item: &serde_json::Value, keys: &[&str]) -> Option<String> {
    codex_find_string_inner(item, keys, 0)
}

fn codex_find_value(value: &serde_json::Value, keys: &[&str]) -> Option<serde_json::Value> {
    codex_find_value_inner(value, keys, 0)
}

fn codex_find_value_inner(
    value: &serde_json::Value,
    keys: &[&str],
    depth: usize,
) -> Option<serde_json::Value> {
    if depth > 4 {
        return None;
    }
    match value {
        serde_json::Value::Object(object) => {
            for key in keys {
                if let Some(value) = object.get(*key) {
                    return Some(value.clone());
                }
            }
            object
                .values()
                .find_map(|value| codex_find_value_inner(value, keys, depth + 1))
        }
        serde_json::Value::Array(values) => values
            .iter()
            .find_map(|value| codex_find_value_inner(value, keys, depth + 1)),
        _ => None,
    }
}

fn codex_find_string_inner(
    value: &serde_json::Value,
    keys: &[&str],
    depth: usize,
) -> Option<String> {
    if depth > 4 {
        return None;
    }
    match value {
        serde_json::Value::Object(object) => {
            for key in keys {
                if let Some(value) = object.get(*key)
                    && let Some(text) = value.as_str()
                {
                    return Some(text.to_string());
                }
            }
            object
                .values()
                .find_map(|value| codex_find_string_inner(value, keys, depth + 1))
        }
        serde_json::Value::Array(values) => values
            .iter()
            .find_map(|value| codex_find_string_inner(value, keys, depth + 1)),
        _ => None,
    }
}

fn codex_text_preview(value: &serde_json::Value) -> Option<String> {
    let mut fragments = Vec::new();
    codex_collect_text(value, 0, &mut fragments);
    if fragments.is_empty() {
        None
    } else {
        Some(truncate_text(&fragments.join("\n"), 1_200))
    }
}

fn codex_collect_text(value: &serde_json::Value, depth: usize, fragments: &mut Vec<String>) {
    if depth > 5 || fragments.len() >= 12 {
        return;
    }
    match value {
        serde_json::Value::String(text) if depth == 0 => fragments.push(text.clone()),
        serde_json::Value::Array(values) => {
            for value in values {
                codex_collect_text(value, depth + 1, fragments);
            }
        }
        serde_json::Value::Object(object) => {
            let text_keys = [
                "text", "content", "message", "summary", "output", "stdout", "stderr", "delta",
            ];
            for key in text_keys {
                if let Some(value) = object.get(key) {
                    match value {
                        serde_json::Value::String(text) => fragments.push(text.clone()),
                        serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
                            codex_collect_text(value, depth + 1, fragments);
                        }
                        _ => {}
                    }
                }
            }
            for (key, value) in object {
                if !text_keys.contains(&key.as_str()) {
                    codex_collect_text(value, depth + 1, fragments);
                }
            }
        }
        _ => {}
    }
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated = text.chars().take(max_chars).collect::<String>();
    truncated.push_str("...");
    truncated
}

fn codex_turn_status(thread: &serde_json::Value, turn_id: &str) -> Option<String> {
    thread
        .get("turns")
        .and_then(serde_json::Value::as_array)?
        .iter()
        .find(|turn| turn.get("id").and_then(serde_json::Value::as_str) == Some(turn_id))
        .and_then(|turn| turn.get("status"))
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
}

fn codex_turn_status_is_final(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "interrupted")
}

fn compact_codex_thread_raw(raw: serde_json::Value) -> serde_json::Value {
    let serde_json::Value::Object(mut object) = raw else {
        return raw;
    };
    object.remove("turns");
    serde_json::Value::Object(object)
}

fn codex_review_target(args: &CodexAppServerReviewArgs) -> serde_json::Value {
    if let Some(branch) = &args.base_branch {
        serde_json::json!({
            "type": "baseBranch",
            "branch": branch,
        })
    } else if let Some(sha) = &args.commit {
        let mut target = serde_json::json!({
            "type": "commit",
            "sha": sha,
        });
        if let Some(title) = &args.commit_title {
            target["title"] = title.clone().into();
        }
        target
    } else if let Some(instructions) = &args.custom {
        serde_json::json!({
            "type": "custom",
            "instructions": instructions,
        })
    } else {
        serde_json::json!({
            "type": "uncommittedChanges",
        })
    }
}

fn load_opencode_session_opt(path: &Path) -> anyhow::Result<Option<OpenCodeSessionState>> {
    match std::fs::read_to_string(path) {
        Ok(raw) => Ok(Some(serde_json::from_str(&raw)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn save_opencode_session(path: &Path, session: &OpenCodeSessionState) -> anyhow::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_vec_pretty(session)?)?;
    Ok(())
}

async fn load_or_create_local_agent_identity(
    state_path: &Path,
    name: &str,
) -> anyhow::Result<AgentIdentity> {
    let key_path = agent_identity_key_path(state_path, name);
    let key_manager = node::load_or_create_key_manager(
        &config::StorageConfig {
            key_path: Some(key_path.clone()),
            ..Default::default()
        },
        &safe_agent_key_name(name),
    )
    .await?;
    let did = agentswarm_did::method::DidP2p::new().create(key_manager.keypair()?)?;
    let peer_id = key_manager.peer_id()?.to_string();
    let mut identity = AgentIdentity::new(name.to_string(), did, peer_id)
        .with_key_ref(key_path.display().to_string());
    identity.metadata = serde_json::json!({
        "identityBackend": "local-libp2p-protobuf-key",
    });
    Ok(identity)
}

fn agent_identity_key_path(state_path: &Path, name: &str) -> PathBuf {
    let base = state_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new(".agentswarm"));
    base.join("keys")
        .join(format!("{}.pem", safe_agent_key_name(name)))
}

fn safe_agent_key_name(name: &str) -> String {
    let safe = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if safe.is_empty() {
        "agent".to_string()
    } else {
        safe
    }
}

fn existing_opencode_identity<'a>(
    session: Option<&'a OpenCodeSessionState>,
    name: &str,
    team: bool,
) -> Option<&'a AgentIdentity> {
    let session = session?;
    if team {
        return Some(&session.team.identity);
    }
    session.agents.get(name).map(|agent| &agent.identity)
}

fn existing_codex_identity<'a>(
    session: Option<&'a CodexAppServerSession>,
    name: &str,
    team: bool,
) -> Option<&'a AgentIdentity> {
    let session = session?;
    if team {
        return Some(&session.team.identity);
    }
    session.agents.get(name).map(|agent| &agent.identity)
}

fn opencode_runtime_binding(
    identity: &AgentIdentity,
    session_id: &str,
    workspace: &Path,
    metadata: serde_json::Value,
) -> RuntimeBinding {
    RuntimeBinding::new(
        identity,
        RuntimeBindingKind::OpenCode {
            session_id: session_id.to_string(),
        },
    )
    .with_workspace(workspace.display().to_string())
    .with_metadata(metadata)
}

fn codex_runtime_binding(
    identity: &AgentIdentity,
    thread_id: &str,
    workspace: &Path,
    metadata: serde_json::Value,
) -> RuntimeBinding {
    RuntimeBinding::new(
        identity,
        RuntimeBindingKind::CodexAppServer {
            thread_id: thread_id.to_string(),
        },
    )
    .with_workspace(workspace.display().to_string())
    .with_metadata(metadata)
}

fn resolve_opencode_target_id(
    session: Option<&OpenCodeSessionState>,
    target: &str,
) -> ResolvedOpenCodeTarget {
    if let Some(session) = session {
        if matches!(target, "team" | "root") || target == session.team.session_id() {
            return ResolvedOpenCodeTarget {
                session_id: session.team.session_id().to_string(),
            };
        }
        if let Some(agent) = session.agents.get(target) {
            return ResolvedOpenCodeTarget {
                session_id: agent.session_id().to_string(),
            };
        }
        if let Some(agent) = session
            .agents
            .values()
            .find(|agent| agent.session_id() == target)
        {
            return ResolvedOpenCodeTarget {
                session_id: agent.session_id().to_string(),
            };
        }
    }
    ResolvedOpenCodeTarget {
        session_id: target.to_string(),
    }
}

fn opencode_target_session<'a>(
    session: &'a OpenCodeSessionState,
    target: &str,
) -> Option<&'a StoredOpenCodeAgent> {
    if matches!(target, "team" | "root") || target == session.team.session_id() {
        return Some(&session.team);
    }
    session.agents.get(target).or_else(|| {
        session
            .agents
            .values()
            .find(|agent| agent.session_id() == target)
    })
}

fn opencode_target_session_mut<'a>(
    session: &'a mut OpenCodeSessionState,
    target: &str,
) -> Option<&'a mut StoredOpenCodeAgent> {
    if matches!(target, "team" | "root") || target == session.team.session_id() {
        return Some(&mut session.team);
    }
    if session.agents.contains_key(target) {
        return session.agents.get_mut(target);
    }
    session
        .agents
        .values_mut()
        .find(|agent| agent.session_id() == target)
}

fn opencode_stream_directory(
    directory: Option<PathBuf>,
    session: Option<&OpenCodeSessionState>,
) -> anyhow::Result<String> {
    let path = if let Some(directory) = directory {
        absolute_path(&directory)?
    } else if let Some(session) = session {
        session.workspace.clone()
    } else {
        absolute_path(Path::new("."))?
    };
    Ok(path.display().to_string())
}

async fn opencode_persisted_status(
    client: &OpenCodeClient,
    session: &OpenCodeSessionState,
    statuses: &HashMap<String, agentswarm_runtime::opencode::OpenCodeSessionStatus>,
) -> anyhow::Result<serde_json::Value> {
    let mut agents = BTreeMap::new();
    for (name, agent) in &session.agents {
        let status = opencode_status_or_idle(client, statuses, agent.session_id()).await?;
        agents.insert(
            name.clone(),
            serde_json::json!({
                "sessionID": agent.session_id(),
                "status": status,
                "session": agent,
            }),
        );
    }
    let team_status = opencode_status_or_idle(client, statuses, session.team.session_id()).await?;
    Ok(serde_json::json!({
        "team": {
            "name": session.name,
            "sessionID": session.team.session_id(),
            "status": team_status,
            "session": session.team,
        },
        "agents": agents,
    }))
}

async fn wait_for_opencode_session(
    client: &OpenCodeClient,
    session_id: &str,
    timeout: Duration,
) -> anyhow::Result<OpenCodeWaitResult> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let statuses = client.status().await?;
        match statuses.get(session_id) {
            Some(agentswarm_runtime::opencode::OpenCodeSessionStatus::Idle) => {
                return Ok(OpenCodeWaitResult {
                    completed: true,
                    final_status: Some("idle".to_string()),
                    timed_out: false,
                });
            }
            Some(status) => {
                if tokio::time::Instant::now() >= deadline {
                    return Ok(OpenCodeWaitResult {
                        completed: false,
                        final_status: Some(opencode_status_name(status)),
                        timed_out: true,
                    });
                }
            }
            None => {
                return if client.get_session(session_id).await.is_ok() {
                    Ok(OpenCodeWaitResult {
                        completed: true,
                        final_status: Some("idle".to_string()),
                        timed_out: false,
                    })
                } else {
                    Ok(OpenCodeWaitResult {
                        completed: false,
                        final_status: Some("not_found".to_string()),
                        timed_out: false,
                    })
                };
            }
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        tokio::time::sleep(remaining.min(Duration::from_millis(500))).await;
    }
}

async fn opencode_status_or_idle(
    client: &OpenCodeClient,
    statuses: &HashMap<String, agentswarm_runtime::opencode::OpenCodeSessionStatus>,
    session_id: &str,
) -> anyhow::Result<String> {
    if let Some(status) = statuses.get(session_id) {
        return Ok(opencode_status_name(status));
    }
    if client.get_session(session_id).await.is_ok() {
        Ok("idle".to_string())
    } else {
        Ok("not_found".to_string())
    }
}

fn opencode_status_name(status: &agentswarm_runtime::opencode::OpenCodeSessionStatus) -> String {
    match status {
        agentswarm_runtime::opencode::OpenCodeSessionStatus::Idle => "idle".to_string(),
        agentswarm_runtime::opencode::OpenCodeSessionStatus::Busy => "busy".to_string(),
        agentswarm_runtime::opencode::OpenCodeSessionStatus::Retry { .. } => "retry".to_string(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexAppServerSessionFile {
    version: u32,
    name: String,
    workspace: PathBuf,
    socket: Option<PathBuf>,
    team: StoredCodexThreadFile,
    agents: BTreeMap<String, StoredCodexThreadFile>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredCodexThreadFile {
    #[serde(default)]
    identity: Option<AgentIdentity>,
    #[serde(default)]
    runtime: Option<RuntimeBinding>,
    #[serde(default)]
    thread_id: Option<String>,
    title: Option<String>,
    last_turn_id: Option<String>,
    #[serde(default)]
    observation: CodexObservationCursor,
    #[serde(default)]
    metadata: serde_json::Value,
}

async fn load_codex_session(path: &Path) -> anyhow::Result<CodexAppServerSession> {
    load_codex_session_opt(path).await?.ok_or_else(|| {
        anyhow::anyhow!(
            "no persisted Codex app-server state at {}; run `agentswarm codex-app-server serve --sock <path>` and `agentswarm codex-app-server start --sock <path>` before using agents.* tools, or use opencode.* for OpenCode-backed agents",
            path.display()
        )
    })
}

async fn load_codex_session_opt(path: &Path) -> anyhow::Result<Option<CodexAppServerSession>> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            let file: CodexAppServerSessionFile = serde_json::from_str(&raw)?;
            Ok(Some(codex_session_from_file(path, file).await?))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn codex_session_from_file(
    state_path: &Path,
    file: CodexAppServerSessionFile,
) -> anyhow::Result<CodexAppServerSession> {
    let team = codex_thread_from_file(state_path, &file.name, &file.workspace, file.team).await?;
    let mut agents = BTreeMap::new();
    for (name, stored) in file.agents {
        let thread = codex_thread_from_file(state_path, &name, &file.workspace, stored).await?;
        agents.insert(name, thread);
    }
    Ok(CodexAppServerSession {
        version: file.version,
        name: file.name,
        workspace: file.workspace,
        socket: file.socket,
        team,
        agents,
    })
}

async fn codex_thread_from_file(
    state_path: &Path,
    name: &str,
    workspace: &Path,
    stored: StoredCodexThreadFile,
) -> anyhow::Result<StoredCodexThread> {
    let identity = if let Some(identity) = stored.identity {
        identity
    } else {
        load_or_create_local_agent_identity(state_path, name).await?
    };
    let runtime = if let Some(runtime) = stored.runtime {
        runtime
    } else {
        let thread_id = stored.thread_id.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "Codex app-server state for `{name}` has neither runtime binding nor legacy threadId"
            )
        })?;
        codex_runtime_binding(&identity, thread_id, workspace, stored.metadata.clone())
    };
    Ok(StoredCodexThread {
        identity,
        runtime,
        title: stored.title,
        last_turn_id: stored.last_turn_id,
        observation: stored.observation,
        metadata: serde_json::Value::Null,
    })
}

fn save_codex_session(path: &Path, session: &CodexAppServerSession) -> anyhow::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_vec_pretty(session)?)?;
    Ok(())
}

fn codex_target_thread<'a>(
    session: &'a CodexAppServerSession,
    target: Option<&str>,
) -> anyhow::Result<&'a StoredCodexThread> {
    match target {
        None | Some("team") | Some("root") => Ok(&session.team),
        Some(name) => session
            .agents
            .get(name)
            .or_else(|| {
                session
                    .agents
                    .values()
                    .find(|agent| agent.thread_id() == name)
            })
            .or_else(|| (session.team.thread_id() == name).then_some(&session.team))
            .ok_or_else(|| anyhow::anyhow!("unknown Codex app-server agent: {name}")),
    }
}

fn codex_target_thread_mut<'a>(
    session: &'a mut CodexAppServerSession,
    target: &str,
) -> anyhow::Result<&'a mut StoredCodexThread> {
    if matches!(target, "team" | "root") {
        return Ok(&mut session.team);
    }
    if session.team.thread_id() == target {
        return Ok(&mut session.team);
    }
    if session.agents.contains_key(target) {
        return session
            .agents
            .get_mut(target)
            .ok_or_else(|| anyhow::anyhow!("unknown Codex app-server agent: {target}"));
    }
    session
        .agents
        .values_mut()
        .find(|agent| agent.thread_id() == target)
        .ok_or_else(|| anyhow::anyhow!("unknown Codex app-server agent: {target}"))
}

fn has_persistent_codex_socket(
    process: &CodexAppServerProcessArgs,
    session: &CodexAppServerSession,
) -> bool {
    process.sock.is_some() || session.socket.is_some()
}

fn ensure_persistent_or_wait(
    process: &CodexAppServerProcessArgs,
    session: &CodexAppServerSession,
    starts_turn: bool,
    wait_ms: Option<u64>,
) -> anyhow::Result<()> {
    if starts_turn && wait_ms.is_none() && !has_persistent_codex_socket(process, session) {
        anyhow::bail!(
            "starting a turn without --wait-ms requires a persisted --sock app-server; run `agentswarm codex-app-server serve --sock <path>` and `start --sock <path>` first"
        );
    }
    Ok(())
}

fn ensure_worker_creation_resumable(
    process: &CodexAppServerProcessArgs,
    session: &CodexAppServerSession,
    has_initial_prompt: bool,
    wait_ms: Option<u64>,
) -> anyhow::Result<()> {
    if has_persistent_codex_socket(process, session) || (has_initial_prompt && wait_ms.is_some()) {
        return Ok(());
    }

    if has_initial_prompt {
        anyhow::bail!(
            "creating a worker with an initial prompt without --wait-ms requires a persisted --sock app-server; run `agentswarm codex-app-server serve --sock <path>` and `start --sock <path>` first"
        );
    }

    anyhow::bail!(
        "creating a worker without an initial prompt requires a persisted --sock app-server; ephemeral app-server workers do not have a resumable rollout until a turn is recorded"
    );
}

fn absolute_path(path: &Path) -> anyhow::Result<PathBuf> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    Ok(path.canonicalize().unwrap_or(path))
}

fn default_codex_app_server_sock_path() -> &'static Path {
    Path::new(".agentswarm/codex-app-server.sock")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedOpenCodeBaseUrl {
    host: String,
    port: u16,
}

fn parse_opencode_base_url(base_url: &str) -> anyhow::Result<ParsedOpenCodeBaseUrl> {
    let (scheme, rest) = base_url
        .split_once("://")
        .ok_or_else(|| anyhow::anyhow!("OpenCode base URL must include a scheme: {base_url}"))?;
    if scheme != "http" {
        anyhow::bail!("auto-starting opencode serve requires an http:// base URL");
    }
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port) = authority
        .rsplit_once(':')
        .ok_or_else(|| anyhow::anyhow!("OpenCode base URL must include a port: {base_url}"))?;
    if host.is_empty() {
        anyhow::bail!("OpenCode base URL host is empty: {base_url}");
    }
    Ok(ParsedOpenCodeBaseUrl {
        host: host.trim_matches(&['[', ']'][..]).to_string(),
        port: port.parse()?,
    })
}

fn parse_json_opt(input: Option<String>) -> anyhow::Result<Option<serde_json::Value>> {
    input
        .map(|raw| serde_json::from_str(&raw).map_err(Into::into))
        .transpose()
}

fn harness_model_ref(
    provider_id: Option<String>,
    model_id: Option<String>,
) -> Option<HarnessModelRef> {
    Some(HarnessModelRef {
        provider_id: provider_id?,
        model_id: model_id?,
    })
}

fn model_ref(provider_id: Option<String>, model_id: Option<String>) -> Option<OpenCodeModelRef> {
    Some(OpenCodeModelRef {
        provider_id: provider_id?,
        model_id: model_id?,
    })
}

fn print_json<T: serde::Serialize>(value: &T) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_tool_descriptors_include_unified_agentswarm_surface() {
        let descriptors = codex_mcp_tool_descriptors();
        let names = descriptors
            .iter()
            .filter_map(|descriptor| descriptor.get("name").and_then(serde_json::Value::as_str))
            .collect::<std::collections::HashSet<_>>();

        for expected in [
            "agentswarm.list",
            "agentswarm.delegate",
            "agentswarm.wait",
            "agentswarm.transcript",
            "agentswarm.trace",
            "agentswarm.diff",
            "agentswarm.events",
        ] {
            assert!(names.contains(expected), "missing MCP tool {expected}");
        }
        let diff = descriptors
            .iter()
            .find(|descriptor| {
                descriptor.get("name").and_then(serde_json::Value::as_str)
                    == Some("agentswarm.diff")
            })
            .unwrap();
        assert_eq!(
            diff["inputSchema"]["properties"]["harness"]["enum"],
            serde_json::json!(["opencode", "codex_app_server"])
        );
    }

    #[test]
    fn unified_agentswarm_delegate_descriptor_requires_name_and_message() {
        let descriptors = codex_mcp_tool_descriptors();
        let delegate = descriptors
            .iter()
            .find(|descriptor| {
                descriptor.get("name").and_then(serde_json::Value::as_str)
                    == Some("agentswarm.delegate")
            })
            .expect("agentswarm.delegate descriptor should exist");

        let required = delegate["inputSchema"]["required"]
            .as_array()
            .expect("required should be an array")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect::<std::collections::HashSet<_>>();
        assert!(required.contains("name"));
        assert!(required.contains("message"));
        assert_eq!(
            delegate["inputSchema"]["properties"]["harness"]["enum"],
            serde_json::json!(["opencode", "codex_app_server"])
        );
    }

    #[test]
    fn unified_harness_defaults_to_opencode_and_accepts_codex_alias() {
        assert_eq!(unified_harness(None).unwrap(), "opencode");
        assert_eq!(unified_harness(Some("opencode")).unwrap(), "opencode");
        assert_eq!(unified_harness(Some("codex")).unwrap(), "codex_app_server");
        assert_eq!(
            unified_harness(Some("codex_app_server")).unwrap(),
            "codex_app_server"
        );
        assert!(unified_harness(Some("unknown")).is_err());
    }

    #[test]
    fn init_keychain_storage_keeps_private_key_material_out_of_config_path() {
        let storage = init_storage_config("local operator", InitKeyBackend::Keychain);

        assert_eq!(storage.key_backend, config::KeyBackend::Keychain);
        assert!(storage.key_path.is_none());
        assert_eq!(storage.keychain_service.as_deref(), Some("agentswarm"));
        assert_eq!(
            storage.keychain_account.as_deref(),
            Some("agentswarm-node:local_operator")
        );
        assert_eq!(
            storage.db_path,
            Some(PathBuf::from("data").join("tasks.db"))
        );
    }

    #[test]
    fn init_file_storage_requires_explicit_local_key_path() {
        let dir = tempfile::tempdir().unwrap();
        let storage =
            init_key_generation_storage("local operator", dir.path(), InitKeyBackend::File);

        assert_eq!(storage.key_backend, config::KeyBackend::File);
        assert_eq!(
            storage.key_path,
            Some(dir.path().join("keys").join("did.pem"))
        );
        assert!(storage.keychain_service.is_none());
        assert!(storage.keychain_account.is_none());
    }

    #[test]
    fn init_cli_accepts_explicit_file_key_backend() {
        let cli = Cli::try_parse_from([
            "agentswarm",
            "init",
            "local-operator",
            "--key-backend",
            "file",
        ])
        .unwrap();

        let Command::Init { key_backend, .. } = cli.command else {
            panic!("expected init command");
        };
        assert_eq!(key_backend, Some(InitKeyBackend::File));
    }

    #[tokio::test]
    async fn run_node_check_rejects_unsupported_tool_config() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("agent.toml");
        std::fs::write(
            &config_path,
            r#"
[agent]
name = "tool-node"

[[agent.tools]]
type = "shell"
name = "cargo-check"
command = "cargo check"
"#,
        )
        .unwrap();

        let error = build_node_check_report(&config_path).await.unwrap_err();
        let message = error.to_string();
        assert!(message.contains("unsupported configured tools"));
        assert!(message.contains("shell:cargo-check"));
    }

    #[tokio::test]
    async fn run_node_check_reports_registry_visibility() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("agent.toml");
        std::fs::write(
            &config_path,
            r#"
[agent]
name = "registry-node"

[storage]
key_path = "keys/did.pem"
"#,
        )
        .unwrap();
        let registry_dir = dir.path().join(".agentswarm");
        let registry = agentswarm_registry::AgentRegistry::open(&registry_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new(
            "runtime-implementer",
            "did:p2p:runtime-implementer",
            "runtime-peer",
        );
        registry
            .register_agent(
                "runtime-implementer",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_runtime".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: None,
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let report = build_node_check_report(&config_path).await.unwrap();
        assert_eq!(report["ready"], true);
        assert_eq!(
            report["registry"]["stateDir"],
            registry_dir.display().to_string()
        );
        assert_eq!(report["registry"]["agentCount"], 1);
        assert_eq!(report["registry"]["aliases"][0], "runtime-implementer");
        assert_eq!(report["auth"]["ingressUcanRequired"], true);
        assert_eq!(report["auth"]["unauthenticatedIngress"], false);
        assert_eq!(report["publication"]["shapeReady"], true);
        assert_eq!(
            report["publication"]["gossipTopic"],
            "/agentswarm/agent-cards"
        );
        assert_eq!(
            report["publication"]["didDocumentKey"],
            report["identity"]["did"]
        );
        assert!(
            report["publication"]["agentCardKey"]
                .as_str()
                .unwrap()
                .starts_with("agent-card:did:p2p:")
        );
    }

    #[tokio::test]
    async fn run_node_check_reports_explicit_auth_bypass() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("agent.toml");
        std::fs::write(
            &config_path,
            r#"
[agent]
name = "dev-node"

[auth]
require_ucan = false

[storage]
key_path = "keys/did.pem"
"#,
        )
        .unwrap();

        let report = build_node_check_report(&config_path).await.unwrap();
        assert_eq!(report["auth"]["ingressUcanRequired"], false);
        assert_eq!(report["auth"]["unauthenticatedIngress"], true);
        assert_eq!(report["scope"]["crossNodeDelegation"], false);
    }

    #[tokio::test]
    async fn run_node_smoke_reports_fail_closed_auth_and_clean_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("agent.toml");
        std::fs::write(
            &config_path,
            r#"
[agent]
name = "smoke-node"

[storage]
key_path = "keys/did.pem"
db_path = "data/tasks.db"

[network]
listen_addrs = ["/ip4/127.0.0.1/tcp/0"]
enable_mdns = false
enable_dht = false
"#,
        )
        .unwrap();

        let report = build_node_smoke_report(&config_path).await.unwrap();
        assert_eq!(report["ready"], true);
        assert_eq!(report["mode"], "local_runnable_node_smoke");
        assert_eq!(report["lifecycle"]["started"], true);
        assert_eq!(report["lifecycle"]["stopped"], true);
        assert_eq!(report["auth"]["ingressUcanRequired"], true);
        assert_eq!(report["auth"]["unauthenticatedRequestRejected"], true);
        assert_eq!(report["publication"]["shapeReady"], true);
        assert_eq!(report["storage"]["taskDbConfigured"], true);
        assert!(!report["network"]["runtimeListenAddrs"]
            .as_array()
            .unwrap()
            .is_empty());
        assert_eq!(report["scope"]["runnableNodeReady"], true);
        assert_eq!(report["scope"]["crossNodeDelegation"], false);
    }

    #[tokio::test]
    async fn run_node_smoke_reports_explicit_auth_bypass() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("agent.toml");
        std::fs::write(
            &config_path,
            r#"
[agent]
name = "dev-smoke-node"

[auth]
require_ucan = false

[storage]
key_path = "keys/did.pem"
db_path = "data/tasks.db"

[network]
listen_addrs = ["/ip4/127.0.0.1/tcp/0"]
enable_mdns = false
enable_dht = false
"#,
        )
        .unwrap();

        let report = build_node_smoke_report(&config_path).await.unwrap();
        assert_eq!(report["auth"]["ingressUcanRequired"], false);
        assert_eq!(report["auth"]["unauthenticatedRequestRejected"], false);
        assert_eq!(report["auth"]["unauthenticatedRequestAllowed"], true);
        assert_eq!(report["scope"]["crossNodeDelegation"], false);
    }

    #[test]
    fn run_cli_accepts_two_node_smoke_only_with_smoke_mode() {
        let cli = Cli::try_parse_from([
            "agentswarm",
            "run",
            "--smoke",
            "--two-node",
            "--config",
            "agent.toml",
        ])
        .unwrap();

        let Command::Run {
            smoke: true,
            two_node: true,
            ..
        } = cli.command
        else {
            panic!("expected two-node run smoke command");
        };

        assert!(Cli::try_parse_from(["agentswarm", "run", "--two-node"]).is_err());
    }

    #[tokio::test]
    async fn run_node_two_node_smoke_reports_authorized_remote_task_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("agent.toml");
        std::fs::write(
            &config_path,
            r#"
[agent]
name = "publisher-node"

[storage]
key_path = "keys/did.pem"
db_path = "data/tasks.db"

[network]
listen_addrs = ["/ip4/127.0.0.1/tcp/0"]
enable_mdns = false
enable_dht = true
allow_private_addrs = true
"#,
        )
        .unwrap();

        let report = build_node_two_node_smoke_report(&config_path).await.unwrap();
        assert_eq!(report["ready"], true);
        assert_eq!(report["mode"], "two_node_discovery_auth_smoke");
        assert_eq!(report["lifecycle"]["publisherStarted"], true);
        assert_eq!(report["lifecycle"]["verifierStarted"], true);
        assert_eq!(report["lifecycle"]["publisherStopped"], true);
        assert_eq!(report["lifecycle"]["verifierStopped"], true);
        assert_eq!(report["discovery"]["connected"], true);
        assert_eq!(report["discovery"]["didDocumentRetrieved"], true);
        assert_eq!(report["discovery"]["agentCardRetrieved"], true);
        assert_eq!(
            report["discovery"]["retrievedAgentCardDid"],
            report["identity"]["publisherDid"]
        );
        assert_eq!(report["remoteRpc"]["unauthenticatedRequestRejected"], true);
        assert_eq!(
            report["remoteRpc"]["unauthenticatedErrorCode"],
            agentswarm_proto::jsonrpc::error_codes::AUTH_REQUIRED
        );
        assert_eq!(report["remoteRpc"]["wrongScopeRejected"], true);
        assert_eq!(
            report["remoteRpc"]["wrongScopeErrorCode"],
            agentswarm_proto::jsonrpc::error_codes::AUTH_INVALID
        );
        assert_eq!(report["authorizedTask"]["sendMessageSucceeded"], true);
        assert_eq!(report["authorizedTask"]["getTaskSucceeded"], true);
        assert_eq!(report["authorizedTask"]["taskState"], "completed");
        assert_eq!(report["authorizedTask"]["historyLength"], 2);
        assert_eq!(report["remoteStreaming"]["sendStreamingSucceeded"], true);
        assert_eq!(report["remoteStreaming"]["taskState"], "completed");
        assert_eq!(report["remoteStreaming"]["historyLength"], 2);
        assert_eq!(report["remoteStreaming"]["incrementalEventsSupported"], true);
        assert_eq!(report["remoteStreaming"]["statusEventCount"], 2);
        assert_eq!(
            report["remoteStreaming"]["statusEventStates"],
            serde_json::json!(["working", "completed"])
        );
        assert_eq!(report["scope"]["crossNodeIncrementalStreamingEvents"], true);
        assert_eq!(report["failureSemantics"]["expiredUcanRejected"], true);
        assert_eq!(
            report["failureSemantics"]["expiredUcanErrorCode"],
            agentswarm_proto::jsonrpc::error_codes::AUTH_INVALID
        );
        assert_eq!(report["failureSemantics"]["missingTaskRejected"], true);
        assert_eq!(
            report["failureSemantics"]["missingTaskErrorCode"],
            agentswarm_proto::jsonrpc::error_codes::TASK_NOT_FOUND
        );
        assert_eq!(report["failureSemantics"]["cancelReadOnlyUcanRejected"], true);
        assert_eq!(
            report["failureSemantics"]["cancelReadOnlyUcanErrorCode"],
            agentswarm_proto::jsonrpc::error_codes::AUTH_INVALID
        );
        assert_eq!(
            report["failureSemantics"]["cancelCompletedTaskRejected"],
            true
        );
        assert_eq!(
            report["failureSemantics"]["cancelCompletedTaskErrorCode"],
            agentswarm_proto::jsonrpc::error_codes::INVALID_STATE_TRANSITION
        );
        assert_eq!(report["restartPersistence"]["publisherRestarted"], true);
        assert_eq!(report["restartPersistence"]["getTaskAfterRestartSucceeded"], true);
        assert_eq!(
            report["restartPersistence"]["taskStateAfterRestart"],
            "completed"
        );
        assert_eq!(report["restartPersistence"]["historyLengthAfterRestart"], 2);
        assert_eq!(report["scope"]["crossNodeDiscovery"], true);
        assert_eq!(report["scope"]["crossNodeTaskLifecycle"], true);
        assert_eq!(report["scope"]["crossNodeStreamingCompatibility"], true);
        assert_eq!(report["scope"]["crossNodeRestartPersistence"], true);
        assert_eq!(report["scope"]["crossNodeFailureSemantics"], true);
        assert_eq!(report["scope"]["crossNodeDelegation"], true);
    }

    #[tokio::test]
    async fn unified_harness_resolution_prefers_registry_binding_when_harness_omitted() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().to_path_buf(),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("reviewer", "did:p2p:reviewer", "reviewer-peer");
        registry
            .register_agent(
                "reviewer",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_codex".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "codex_app_server".to_string(),
                    external_id: "thread_123".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::json!({
                        "lastTurnId": "turn_registry",
                    }),
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        assert_eq!(
            resolve_unified_target(&registry_args, "reviewer", None)
                .await
                .unwrap(),
            UnifiedTargetResolution {
                harness: "codex_app_server".to_string(),
                external_id: Some("thread_123".to_string()),
            }
        );
        assert_eq!(
            resolve_unified_target(&registry_args, "reviewer", Some("opencode"))
                .await
                .unwrap()
                .harness,
            "opencode"
        );
        assert_eq!(
            resolve_unified_target(&registry_args, "missing", None)
                .await
                .unwrap()
                .harness,
            "opencode"
        );
    }

    #[tokio::test]
    async fn unified_harness_resolution_errors_when_explicit_binding_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().to_path_buf(),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("reviewer", "did:p2p:reviewer", "reviewer-peer");
        registry
            .register_agent(
                "reviewer",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_123".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::json!({
                        "lastTurnId": "turn_registry",
                    }),
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let error =
            resolve_unified_existing_target(&registry_args, "reviewer", Some("codex_app_server"))
                .await
                .unwrap_err();
        assert!(
            error.to_string().contains("no binding for harness"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn unified_existing_target_rejects_missing_alias_but_allows_raw_ids() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().to_path_buf(),
        };

        let error = resolve_unified_existing_target(&registry_args, "coder", None)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("not registered for inspection"),
            "unexpected error: {error}"
        );
        assert_eq!(
            resolve_unified_existing_target(&registry_args, "ses_raw123", None)
                .await
                .unwrap(),
            UnifiedTargetResolution {
                harness: "opencode".to_string(),
                external_id: Some("ses_raw123".to_string()),
            }
        );
        assert_eq!(
            resolve_unified_existing_target(&registry_args, "opencode:ses_raw123", None)
                .await
                .unwrap(),
            UnifiedTargetResolution {
                harness: "opencode".to_string(),
                external_id: Some("ses_raw123".to_string()),
            }
        );
        assert_eq!(
            resolve_unified_existing_target(
                &registry_args,
                "thread_raw123",
                Some("codex_app_server"),
            )
            .await
            .unwrap(),
            UnifiedTargetResolution {
                harness: "codex_app_server".to_string(),
                external_id: Some("thread_raw123".to_string()),
            }
        );
        assert_eq!(
            resolve_unified_existing_target(
                &registry_args,
                "codex-app-server:thread_raw123",
                Some("codex_app_server"),
            )
            .await
            .unwrap(),
            UnifiedTargetResolution {
                harness: "codex_app_server".to_string(),
                external_id: Some("thread_raw123".to_string()),
            }
        );

        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("ses_test", "did:p2p:ses-test", "ses-test-peer");
        registry
            .register_agent(
                "ses_test",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_registry".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);
        assert_eq!(
            resolve_unified_existing_target(&registry_args, "ses_test", None)
                .await
                .unwrap(),
            UnifiedTargetResolution {
                harness: "opencode".to_string(),
                external_id: Some("ses_registry".to_string()),
            }
        );
    }

    #[tokio::test]
    async fn codex_mcp_send_target_prefers_registry_binding_before_legacy_state() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let worker_identity = AgentIdentity::new("worker", "did:p2p:worker", "worker-peer");
        registry
            .register_agent(
                "worker",
                worker_identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_codex".to_string(),
                    agent_id: worker_identity.id.clone(),
                    agent_did: worker_identity.did.clone(),
                    harness: "codex_app_server".to_string(),
                    external_id: "thread_registry".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::json!({
                        "lastTurnId": "turn_registry",
                    }),
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let team_identity = AgentIdentity::new("team", "did:p2p:team", "team-peer");
        let stale_worker_identity =
            AgentIdentity::new("worker", "did:p2p:worker-stale", "worker-stale-peer");
        let session = CodexAppServerSession {
            version: 1,
            name: "team".to_string(),
            workspace: dir.path().to_path_buf(),
            socket: None,
            team: StoredCodexThread {
                identity: team_identity.clone(),
                runtime: codex_runtime_binding(
                    &team_identity,
                    "thread_team",
                    dir.path(),
                    serde_json::Value::Null,
                ),
                title: Some("team".to_string()),
                last_turn_id: None,
                observation: CodexObservationCursor::default(),
                metadata: serde_json::Value::Null,
            },
            agents: BTreeMap::from([(
                "worker".to_string(),
                StoredCodexThread {
                    identity: stale_worker_identity.clone(),
                    runtime: codex_runtime_binding(
                        &stale_worker_identity,
                        "thread_legacy",
                        dir.path(),
                        serde_json::Value::Null,
                    ),
                    title: Some("worker".to_string()),
                    last_turn_id: Some("turn_legacy".to_string()),
                    observation: CodexObservationCursor::default(),
                    metadata: serde_json::Value::Null,
                },
            )]),
        };

        let resolved = codex_resolve_mcp_thread_target(&registry_args, &session, "worker")
            .await
            .unwrap();
        assert_eq!(resolved.label, "worker");
        assert_eq!(resolved.thread_id, "thread_registry");
        assert_eq!(resolved.previous_turn_id, Some("turn_registry".to_string()));
        assert_eq!(resolved.legacy_update_target, None);
        assert_eq!(resolved.registry_update_target, Some("worker".to_string()));
        assert!(resolved.registry_resolved);

        let raw = codex_resolve_mcp_thread_target(
            &AgentRegistryArgs {
                state_dir: dir.path().join("missing-registry"),
            },
            &session,
            "codex-app-server:thread_raw",
        )
        .await
        .unwrap();
        assert_eq!(raw.thread_id, "thread_raw");
        assert!(raw.registry_resolved);

        let legacy = codex_resolve_mcp_thread_target(
            &AgentRegistryArgs {
                state_dir: dir.path().join("missing-registry"),
            },
            &session,
            "worker",
        )
        .await
        .unwrap();
        assert_eq!(legacy.thread_id, "thread_legacy");
        assert_eq!(legacy.previous_turn_id, Some("turn_legacy".to_string()));
        assert_eq!(
            legacy.legacy_update_target,
            Some("thread_legacy".to_string())
        );
        assert_eq!(legacy.registry_update_target, None);
        assert!(!legacy.registry_resolved);
    }

    #[tokio::test]
    async fn codex_registry_last_turn_id_persists_for_registry_only_targets() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("worker", "did:p2p:worker", "worker-peer");
        registry
            .register_agent(
                "worker",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_codex".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "codex_app_server".to_string(),
                    external_id: "thread_registry".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        assert_eq!(
            codex_registry_last_turn_id(&registry_args, "worker")
                .await
                .unwrap(),
            None
        );
        persist_codex_registry_last_turn_id(&registry_args, "worker", "turn_new")
            .await
            .unwrap();
        assert_eq!(
            codex_registry_last_turn_id(&registry_args, "worker")
                .await
                .unwrap(),
            Some("turn_new".to_string())
        );
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let record = registry.get_agent("worker").await.unwrap().unwrap();
        let binding = record
            .bindings
            .iter()
            .find(|binding| binding.harness == "codex_app_server")
            .unwrap();
        assert_eq!(binding.options["cursor"]["lastTurnId"], "turn_new");
        assert_eq!(binding.options["lastTurnId"], "turn_new");
    }

    #[tokio::test]
    async fn codex_registry_last_turn_id_reads_shared_cursor_options() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("worker", "did:p2p:worker", "worker-peer");
        registry
            .register_agent(
                "worker",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_codex".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "codex_app_server".to_string(),
                    external_id: "thread_registry".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::json!({
                        "cursor": {
                            "lastTurnId": "turn_cursor"
                        }
                    }),
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        assert_eq!(
            codex_registry_last_turn_id(&registry_args, "worker")
                .await
                .unwrap(),
            Some("turn_cursor".to_string())
        );
    }

    #[tokio::test]
    async fn opencode_mcp_runtime_target_prefers_registry_binding_before_legacy_state() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let worker_identity = AgentIdentity::new("worker", "did:p2p:worker", "worker-peer");
        registry
            .register_agent(
                "worker",
                worker_identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: worker_identity.id.clone(),
                    agent_did: worker_identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_registry".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let team_identity = AgentIdentity::new("team", "did:p2p:team", "team-peer");
        let stale_worker_identity =
            AgentIdentity::new("worker", "did:p2p:worker-stale", "worker-stale-peer");
        let session = OpenCodeSessionState {
            version: 1,
            name: "team".to_string(),
            workspace: dir.path().to_path_buf(),
            base_url: "http://127.0.0.1:1".to_string(),
            team: StoredOpenCodeAgent {
                identity: team_identity.clone(),
                runtime: opencode_runtime_binding(
                    &team_identity,
                    "ses_team",
                    dir.path(),
                    serde_json::Value::Null,
                ),
                title: Some("team".to_string()),
                agent: None,
                model: None,
                last_user_message_id: None,
                last_assistant_message_id: None,
                metadata: serde_json::Value::Null,
            },
            agents: BTreeMap::from([(
                "worker".to_string(),
                StoredOpenCodeAgent {
                    identity: stale_worker_identity.clone(),
                    runtime: opencode_runtime_binding(
                        &stale_worker_identity,
                        "ses_legacy",
                        dir.path(),
                        serde_json::Value::Null,
                    ),
                    title: Some("worker".to_string()),
                    agent: None,
                    model: None,
                    last_user_message_id: None,
                    last_assistant_message_id: None,
                    metadata: serde_json::Value::Null,
                },
            )]),
        };

        assert_eq!(
            opencode_resolve_mcp_runtime_target(&registry_args, Some(&session), Some("worker"))
                .await
                .unwrap(),
            ("worker".to_string(), "ses_registry".to_string(), true)
        );
        assert_eq!(
            opencode_resolve_mcp_runtime_target(
                &AgentRegistryArgs {
                    state_dir: dir.path().join("missing-registry"),
                },
                Some(&session),
                Some("opencode:ses_raw"),
            )
            .await
            .unwrap(),
            ("opencode:ses_raw".to_string(), "ses_raw".to_string(), true)
        );
        assert_eq!(
            opencode_resolve_mcp_runtime_target(
                &AgentRegistryArgs {
                    state_dir: dir.path().join("missing-registry"),
                },
                Some(&session),
                Some("worker"),
            )
            .await
            .unwrap(),
            ("worker".to_string(), "ses_legacy".to_string(), false)
        );
    }

    #[tokio::test]
    async fn unified_delegate_route_uses_registry_external_id_for_existing_alias() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().to_path_buf(),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("coder", "did:p2p:coder", "coder-peer");
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_123".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        assert_eq!(
            resolve_unified_delegate_route(&registry_args, "coder", None, None, false)
                .await
                .unwrap(),
            UnifiedDelegateRoute {
                harness: "opencode".to_string(),
                target: Some("ses_123".to_string()),
                create_new: false,
            }
        );
        assert_eq!(
            resolve_unified_delegate_route(&registry_args, "coder", None, None, true)
                .await
                .unwrap(),
            UnifiedDelegateRoute {
                harness: "opencode".to_string(),
                target: None,
                create_new: true,
            }
        );
    }

    #[tokio::test]
    async fn unified_delegate_route_requires_explicit_target_to_exist_or_be_raw() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().to_path_buf(),
        };

        let error =
            resolve_unified_delegate_route(&registry_args, "coder", Some("codre"), None, false)
                .await
                .unwrap_err();
        assert!(
            error.to_string().contains("not registered for inspection"),
            "unexpected error: {error}"
        );

        assert_eq!(
            resolve_unified_delegate_route(
                &registry_args,
                "coder",
                Some("opencode:ses_raw123"),
                None,
                false,
            )
            .await
            .unwrap(),
            UnifiedDelegateRoute {
                harness: "opencode".to_string(),
                target: Some("ses_raw123".to_string()),
                create_new: false,
            }
        );
    }

    #[test]
    fn opencode_liveness_marks_missing_persisted_session_stale() {
        let statuses = HashMap::new();
        assert_eq!(
            opencode_liveness_from_status("ses_missing", Some(&statuses), Some(false))["status"],
            "stale"
        );
        assert_eq!(
            opencode_liveness_from_status("ses_busy", Some(&statuses), Some(true))["status"],
            "live"
        );
        assert_eq!(
            opencode_liveness_from_status("ses_unknown", None, None)["status"],
            "unverified"
        );
        assert_eq!(
            opencode_liveness_probe_limit_exceeded()["detail"],
            "probe_limit_exceeded"
        );
    }

    #[test]
    fn registry_binding_summary_reports_unverified_liveness_for_non_opencode() {
        let binding = agentswarm_registry::RuntimeBindingV1 {
            id: "binding_codex".to_string(),
            agent_id: "agent_codex".to_string(),
            agent_did: "did:p2p:codex".to_string(),
            harness: "codex_app_server".to_string(),
            external_id: "thread_123".to_string(),
            model: None,
            workspace: None,
            options: serde_json::Value::Null,
            last_active: None,
            workload: None,
            delegation: None,
            metadata: serde_json::Value::Null,
        };

        let summary = registry_binding_summary(&binding, &HashMap::new());
        assert_eq!(summary["bindingLiveness"]["status"], "unverified");
        assert_eq!(summary["bindingLiveness"]["detail"], "liveness_unsupported");
        assert_eq!(summary["bindingLiveness"]["harness"], "codex_app_server");
    }

    #[tokio::test]
    async fn agentswarm_delegate_event_appends_registry_backed_lifecycle_event() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("coder", "did:p2p:delegate-events", "coder-peer");
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_delegate".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let event_log = dir.path().join("events.jsonl");
        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: "http://127.0.0.1:1".to_string(),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: event_log.clone(),
        };

        append_agentswarm_delegate_event(
            &args,
            "coder",
            "opencode",
            &serde_json::json!({
                "runtimeHandle": "opencode:ses_delegate",
                "sessionID": "ses_delegate",
                "stream": {
                    "completed": true
                }
            }),
        )
        .await
        .unwrap();

        let events =
            EventStore::replay_jsonl_for_agent(&event_log, &AgentId(identity.id.clone())).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source, "opencode");
        assert!(matches!(
            events[0].kind,
            HarnessEventKind::Completion {
                status: HarnessStatus::Idle
            }
        ));
        assert_eq!(events[0].payload["mcp"]["alias"], "coder");

        let bad_args = McpCodexAppServerArgs {
            registry: args.registry.clone(),
            state: args.state.clone(),
            process: args.process.clone(),
            opencode: args.opencode.clone(),
            event_log: dir.path().to_path_buf(),
        };
        let mut result = serde_json::json!({
            "mcpText": "delegate succeeded",
            "stream": {
                "completed": false
            }
        });
        if let Err(error) =
            append_agentswarm_delegate_event(&bad_args, "coder", "opencode", &result).await
        {
            attach_mcp_sidecar_warning(&mut result, "eventLogWarning", error);
        }
        assert_eq!(result["mcpText"], "delegate succeeded");
        assert!(result["eventLogWarning"].as_str().is_some_and(|warning| {
            warning.contains("Is a directory") || warning.contains("directory")
        }));
    }

    #[tokio::test]
    async fn mcp_agentswarm_delegate_appends_replayable_event_log_entry() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 4096];
                let bytes = stream
                    .readable()
                    .await
                    .and_then(|_| stream.try_read(&mut buffer));
                let request = String::from_utf8_lossy(&buffer[..bytes.unwrap_or(0)]);
                let first_line = request.lines().next().unwrap_or_default();
                let (status, body) = if first_line.starts_with("GET /global/health ") {
                    ("200 OK", r#"{"healthy":true,"version":"test"}"#)
                } else if first_line.starts_with("GET /session/status ")
                    || first_line.starts_with("POST /session/ses_delegate/prompt_async ")
                {
                    ("200 OK", "{}")
                } else {
                    (
                        "500 Internal Server Error",
                        r#"{"error":"unexpected request"}"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.writable().await.unwrap();
                stream.try_write(response.as_bytes()).unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let event_log = dir.path().join("events.jsonl");
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("coder", "did:p2p:mcp-delegate-events", "coder-peer");
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_delegate".to_string(),
                    model: None,
                    workspace: Some(dir.path().display().to_string()),
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: format!("http://{addr}"),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: event_log.clone(),
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.delegate",
                    "arguments": {
                        "name": "coder",
                        "message": "hello",
                        "workspace": dir.path()
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            result["structuredContent"]["runtimeHandle"],
            "opencode:ses_delegate"
        );
        assert_eq!(
            result["structuredContent"]["submission"]["status"],
            "submitted_without_turn_handle"
        );
        assert!(
            result["structuredContent"]["mcpText"]
                .as_str()
                .unwrap()
                .contains("submitted without a recorded turn handle")
        );

        let replay = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(2)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "coder"
                    }
                })),
            },
        )
        .await
        .unwrap();
        let events = replay["structuredContent"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0]["kind"],
            serde_json::json!({
                "kind": "status_change",
                "previous": null,
                "current": "busy"
            })
        );
        assert_eq!(events[0]["payload"]["mcp"]["tool"], "agentswarm.delegate");
        assert_eq!(
            events[0]["payload"]["mcp"]["runtimeHandle"],
            "opencode:ses_delegate"
        );
        assert_eq!(
            events[0]["payload"]["mcp"]["submission"]["status"],
            "submitted_without_turn_handle"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn mcp_agentswarm_abort_stops_registry_backed_opencode_worker() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 4096];
                let bytes = stream
                    .readable()
                    .await
                    .and_then(|_| stream.try_read(&mut buffer));
                let request = String::from_utf8_lossy(&buffer[..bytes.unwrap_or(0)]);
                let first_line = request.lines().next().unwrap_or_default();
                let (status, body) = if first_line.starts_with("GET /global/health ") {
                    ("200 OK", r#"{"healthy":true,"version":"test"}"#)
                } else if first_line.starts_with("POST /session/ses_abort/abort ") {
                    ("200 OK", "true")
                } else {
                    (
                        "500 Internal Server Error",
                        r#"{"error":"unexpected request"}"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.writable().await.unwrap();
                stream.try_write(response.as_bytes()).unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("coder", "did:p2p:mcp-abort", "coder-peer");
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_abort".to_string(),
                    model: None,
                    workspace: Some(dir.path().display().to_string()),
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: format!("http://{addr}"),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: dir.path().join("events.jsonl"),
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.abort",
                    "arguments": {
                        "target": "coder"
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(result["structuredContent"]["aborted"], true);
        assert_eq!(result["structuredContent"]["target"], "coder");
        assert_eq!(result["structuredContent"]["sessionID"], "ses_abort");
        assert_eq!(
            result["structuredContent"]["runtimeHandle"],
            "opencode:ses_abort"
        );
        assert_eq!(result["structuredContent"]["registryResolved"], true);
        assert!(
            result["structuredContent"]["mcpText"]
                .as_str()
                .is_some_and(|text| text.contains("aborted=true"))
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn mcp_agentswarm_abort_interrupts_registry_backed_codex_turn() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let dir = tempfile::tempdir().unwrap();
            let fake_codex = dir.path().join("fake-codex-app-server.sh");
            std::fs::write(
                &fake_codex,
                r#"#!/bin/sh
read line
id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
printf '{"id":"%s","result":{"userAgent":"fake","codexHome":"/tmp/codex","platformFamily":"unix","platformOs":"linux"}}\n' "$id"
read line
read line
id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
thread=$(printf '%s' "$line" | sed -n 's/.*"threadId":"\([^"]*\)".*/\1/p')
turn=$(printf '%s' "$line" | sed -n 's/.*"turnId":"\([^"]*\)".*/\1/p')
if [ "$method" = "turn/interrupt" ] && [ "$thread" = "thread_codex_abort" ] && [ "$turn" = "turn_codex_abort" ]; then
  printf '{"id":"%s","result":{"interrupted":true}}\n' "$id"
else
  printf '{"id":"%s","error":{"message":"unexpected request"}}\n' "$id"
fi
"#,
            )
            .unwrap();
            let mut perms = std::fs::metadata(&fake_codex).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fake_codex, perms).unwrap();

            let registry_args = AgentRegistryArgs {
                state_dir: dir.path().join("registry"),
            };
            let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
                .await
                .unwrap();
            let identity = AgentIdentity::new(
                "codex-coder",
                "did:p2p:mcp-codex-abort",
                "codex-peer",
            );
            registry
                .register_agent(
                    "codex-coder",
                    identity.clone(),
                    agentswarm_registry::AgentPolicy::default(),
                    agentswarm_registry::RuntimeBindingV1 {
                        id: "binding_codex".to_string(),
                        agent_id: identity.id.clone(),
                        agent_did: identity.did.clone(),
                        harness: "codex_app_server".to_string(),
                        external_id: "thread_codex_abort".to_string(),
                        model: None,
                        workspace: Some(dir.path().display().to_string()),
                        options: serde_json::json!({
                            "cursor": {
                                "lastTurnId": "turn_codex_abort"
                            }
                        }),
                        last_active: Some("2026-05-20T00:00:00Z".to_string()),
                        workload: None,
                        delegation: None,
                        metadata: serde_json::Value::Null,
                    },
                )
                .await
                .unwrap();
            drop(registry);

            let team_identity =
                AgentIdentity::new("team", "did:p2p:mcp-codex-team", "team-peer");
            save_codex_session(
                &dir.path().join("codex-app-server.json"),
                &CodexAppServerSession {
                    version: 1,
                    name: "agentswarm".to_string(),
                    workspace: dir.path().to_path_buf(),
                    socket: None,
                    team: StoredCodexThread {
                        identity: team_identity.clone(),
                        runtime: codex_runtime_binding(
                            &team_identity,
                            "thread_team",
                            dir.path(),
                            serde_json::Value::Null,
                        ),
                        title: None,
                        last_turn_id: None,
                        observation: CodexObservationCursor::default(),
                        metadata: serde_json::Value::Null,
                    },
                    agents: BTreeMap::new(),
                },
            )
            .unwrap();

            let args = McpCodexAppServerArgs {
                registry: registry_args,
                state: CodexAppServerStateArgs {
                    state: dir.path().join("codex-app-server.json"),
                },
                process: CodexAppServerProcessArgs {
                    bin: Some(fake_codex.display().to_string()),
                    sock: None,
                    args: Vec::new(),
                },
                opencode: OpenCodeMcpConfigArgs {
                    base_url: "http://127.0.0.1:1".to_string(),
                    state_path: dir.path().join("opencode.json"),
                    team: "agentswarm".to_string(),
                    workspace: dir.path().to_path_buf(),
                    opencode_bin: "opencode".to_string(),
                    no_start_server: true,
                    server_logs: false,
                    server_timeout_ms: 1,
                },
                event_log: dir.path().join("events.jsonl"),
            };

            let result = handle_codex_mcp_request(
                &args,
                McpJsonRpcRequest {
                    id: Some(serde_json::json!(1)),
                    method: "tools/call".to_string(),
                    params: Some(serde_json::json!({
                        "name": "agentswarm.abort",
                        "arguments": {
                            "harness": "codex_app_server",
                            "target": "codex-coder",
                            "turnId": "turn_codex_abort"
                        }
                    })),
                },
            )
            .await
            .unwrap();
            assert_eq!(result["structuredContent"]["aborted"], true);
            assert_eq!(result["structuredContent"]["target"], "codex-coder");
            assert_eq!(result["structuredContent"]["threadId"], "thread_codex_abort");
            assert_eq!(result["structuredContent"]["turnId"], "turn_codex_abort");
            assert_eq!(
                result["structuredContent"]["runtimeHandle"],
                "codex-app-server:thread_codex_abort"
            );
            assert_eq!(result["structuredContent"]["registryResolved"], true);
        }
    }

    #[tokio::test]
    async fn mcp_agentswarm_steer_sends_registry_backed_codex_turn() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let dir = tempfile::tempdir().unwrap();
            let fake_codex = dir.path().join("fake-codex-app-server.sh");
            std::fs::write(
                &fake_codex,
                r#"#!/bin/sh
read line
id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
printf '{"id":"%s","result":{"userAgent":"fake","codexHome":"/tmp/codex","platformFamily":"unix","platformOs":"linux"}}\n' "$id"
read line
read line
id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
thread=$(printf '%s' "$line" | sed -n 's/.*"threadId":"\([^"]*\)".*/\1/p')
turn=$(printf '%s' "$line" | sed -n 's/.*"expectedTurnId":"\([^"]*\)".*/\1/p')
text=$(printf '%s' "$line" | sed -n 's/.*"text":"\([^"]*\)".*/\1/p')
if [ "$method" = "turn/steer" ] && [ "$thread" = "thread_codex_steer" ] && [ "$turn" = "turn_before_steer" ] && [ "$text" = "more context" ]; then
  printf '{"id":"%s","result":{"turnId":"turn_after_steer"}}\n' "$id"
else
  printf '{"id":"%s","error":{"message":"unexpected request"}}\n' "$id"
fi
"#,
            )
            .unwrap();
            let mut perms = std::fs::metadata(&fake_codex).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fake_codex, perms).unwrap();

            let registry_args = AgentRegistryArgs {
                state_dir: dir.path().join("registry"),
            };
            let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
                .await
                .unwrap();
            let identity = AgentIdentity::new(
                "codex-coder",
                "did:p2p:mcp-codex-steer",
                "codex-peer",
            );
            registry
                .register_agent(
                    "codex-coder",
                    identity.clone(),
                    agentswarm_registry::AgentPolicy::default(),
                    agentswarm_registry::RuntimeBindingV1 {
                        id: "binding_codex".to_string(),
                        agent_id: identity.id.clone(),
                        agent_did: identity.did.clone(),
                        harness: "codex_app_server".to_string(),
                        external_id: "thread_codex_steer".to_string(),
                        model: None,
                        workspace: Some(dir.path().display().to_string()),
                        options: serde_json::json!({
                            "cursor": {
                                "lastTurnId": "turn_before_steer"
                            }
                        }),
                        last_active: Some("2026-05-20T00:00:00Z".to_string()),
                        workload: None,
                        delegation: None,
                        metadata: serde_json::Value::Null,
                    },
                )
                .await
                .unwrap();
            drop(registry);

            let team_identity =
                AgentIdentity::new("team", "did:p2p:mcp-codex-team", "team-peer");
            save_codex_session(
                &dir.path().join("codex-app-server.json"),
                &CodexAppServerSession {
                    version: 1,
                    name: "agentswarm".to_string(),
                    workspace: dir.path().to_path_buf(),
                    socket: None,
                    team: StoredCodexThread {
                        identity: team_identity.clone(),
                        runtime: codex_runtime_binding(
                            &team_identity,
                            "thread_team",
                            dir.path(),
                            serde_json::Value::Null,
                        ),
                        title: None,
                        last_turn_id: None,
                        observation: CodexObservationCursor::default(),
                        metadata: serde_json::Value::Null,
                    },
                    agents: BTreeMap::new(),
                },
            )
            .unwrap();

            let args = McpCodexAppServerArgs {
                registry: registry_args.clone(),
                state: CodexAppServerStateArgs {
                    state: dir.path().join("codex-app-server.json"),
                },
                process: CodexAppServerProcessArgs {
                    bin: Some(fake_codex.display().to_string()),
                    sock: None,
                    args: Vec::new(),
                },
                opencode: OpenCodeMcpConfigArgs {
                    base_url: "http://127.0.0.1:1".to_string(),
                    state_path: dir.path().join("opencode.json"),
                    team: "agentswarm".to_string(),
                    workspace: dir.path().to_path_buf(),
                    opencode_bin: "opencode".to_string(),
                    no_start_server: true,
                    server_logs: false,
                    server_timeout_ms: 1,
                },
                event_log: dir.path().join("events.jsonl"),
            };

            let result = handle_codex_mcp_request(
                &args,
                McpJsonRpcRequest {
                    id: Some(serde_json::json!(1)),
                    method: "tools/call".to_string(),
                    params: Some(serde_json::json!({
                        "name": "agentswarm.steer",
                        "arguments": {
                            "target": "codex-coder",
                            "message": "more context"
                        }
                    })),
                },
            )
            .await
            .unwrap();
            assert_eq!(result["structuredContent"]["steered"], true);
            assert_eq!(result["structuredContent"]["target"], "codex-coder");
            assert_eq!(result["structuredContent"]["threadId"], "thread_codex_steer");
            assert_eq!(
                result["structuredContent"]["expectedTurnId"],
                "turn_before_steer"
            );
            assert_eq!(result["structuredContent"]["turnId"], "turn_after_steer");
            assert_eq!(
                result["structuredContent"]["turnHandle"],
                "codex-app-server:codex-coder:turn_after_steer"
            );
            assert_eq!(result["structuredContent"]["registryResolved"], true);

            let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
                .await
                .unwrap();
            let resolved = registry
                .resolve_target("codex-coder", Some("codex_app_server"))
                .await
                .unwrap();
            assert_eq!(
                HarnessCursorState::from_options(&resolved.binding.options).last_turn_id,
                Some("turn_after_steer".to_string())
            );
        }
    }

    #[tokio::test]
    async fn mcp_agentswarm_delegate_tracks_prompt_async_message_ids() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 4096];
                let bytes = stream
                    .readable()
                    .await
                    .and_then(|_| stream.try_read(&mut buffer));
                let request = String::from_utf8_lossy(&buffer[..bytes.unwrap_or(0)]);
                let first_line = request.lines().next().unwrap_or_default();
                let (status, body) = if first_line.starts_with("GET /global/health ") {
                    ("200 OK", r#"{"healthy":true,"version":"test"}"#)
                } else if first_line.starts_with("GET /session/status ") {
                    ("200 OK", "{}")
                } else if first_line.starts_with("POST /session/ses_delegate/prompt_async ") {
                    (
                        "200 OK",
                        r#"{"userMessageID":"msg_user","assistantMessageID":"msg_assistant"}"#,
                    )
                } else {
                    (
                        "500 Internal Server Error",
                        r#"{"error":"unexpected request"}"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.writable().await.unwrap();
                stream.try_write(response.as_bytes()).unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let event_log = dir.path().join("events.jsonl");
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("coder", "did:p2p:mcp-delegate-tracked", "coder-peer");
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_delegate".to_string(),
                    model: None,
                    workspace: Some(dir.path().display().to_string()),
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: format!("http://{addr}"),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: event_log.clone(),
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.delegate",
                    "arguments": {
                        "name": "coder",
                        "message": "hello",
                        "workspace": dir.path()
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            result["structuredContent"]["submission"]["status"],
            "tracked"
        );
        assert_eq!(
            result["structuredContent"]["stream"]["userMessageId"],
            "msg_user"
        );
        assert_eq!(
            result["structuredContent"]["stream"]["assistantMessageId"],
            "msg_assistant"
        );
        let registry = agentswarm_registry::AgentRegistry::open(&args.registry.state_dir)
            .await
            .unwrap();
        let record = registry.get_agent("coder").await.unwrap().unwrap();
        let binding = record.most_recent_binding_for("opencode").unwrap();
        assert_eq!(binding.options["lastUserMessageId"], "msg_user");
        assert_eq!(
            binding.options["lastAssistantMessageId"],
            "msg_assistant"
        );
        drop(registry);

        let replay = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(2)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "coder"
                    }
                })),
            },
        )
        .await
        .unwrap();
        let events = replay["structuredContent"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0]["payload"]["mcp"]["submission"]["status"],
            "tracked"
        );
        assert_eq!(
            events[0]["payload"]["mcp"]["stream"]["assistantMessageId"],
            "msg_assistant"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn mcp_agentswarm_delegate_reports_busy_worker_preflight() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 4096];
                let bytes = stream
                    .readable()
                    .await
                    .and_then(|_| stream.try_read(&mut buffer));
                let request = String::from_utf8_lossy(&buffer[..bytes.unwrap_or(0)]);
                let first_line = request.lines().next().unwrap_or_default();
                let (status, body) = if first_line.starts_with("GET /global/health ") {
                    ("200 OK", r#"{"healthy":true,"version":"test"}"#)
                } else if first_line.starts_with("GET /session/status ") {
                    ("200 OK", r#"{"ses_busy":{"type":"busy"}}"#)
                } else if first_line.starts_with("POST /session/ses_busy/prompt_async ") {
                    ("200 OK", "{}")
                } else {
                    (
                        "500 Internal Server Error",
                        r#"{"error":"unexpected request"}"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.writable().await.unwrap();
                stream.try_write(response.as_bytes()).unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let event_log = dir.path().join("events.jsonl");
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("coder", "did:p2p:mcp-delegate-busy", "coder-peer");
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_busy".to_string(),
                    model: None,
                    workspace: Some(dir.path().display().to_string()),
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: format!("http://{addr}"),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: event_log.clone(),
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.delegate",
                    "arguments": {
                        "name": "coder",
                        "message": "hello",
                        "workspace": dir.path()
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(result["structuredContent"]["workerIsBusy"], true);
        assert_eq!(result["structuredContent"]["workerStatus"]["detail"], "busy");
        assert!(
            result["structuredContent"]["suggestion"]
                .as_str()
                .is_some_and(|suggestion| suggestion.contains("agentswarm.abort"))
        );
        assert!(
            result["structuredContent"]["mcpText"]
                .as_str()
                .is_some_and(|text| text.contains("worker is currently busy"))
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn mcp_agentswarm_retry_creates_fresh_opencode_binding_for_registered_alias() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 4096];
                let bytes = stream
                    .readable()
                    .await
                    .and_then(|_| stream.try_read(&mut buffer));
                let request = String::from_utf8_lossy(&buffer[..bytes.unwrap_or(0)]);
                let first_line = request.lines().next().unwrap_or_default();
                let (status, body) = if first_line.starts_with("GET /global/health ") {
                    ("200 OK", r#"{"healthy":true,"version":"test"}"#)
                } else if first_line.starts_with("POST /session ") {
                    (
                        "200 OK",
                        r#"{"id":"ses_new","parentID":"ses_team","title":"coder (@opencode worker)"}"#,
                    )
                } else if first_line.starts_with("POST /session/ses_new/prompt_async ") {
                    ("200 OK", r#"{"userMessageID":"msg_retry_user"}"#)
                } else {
                    (
                        "500 Internal Server Error",
                        r#"{"error":"unexpected request"}"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.writable().await.unwrap();
                stream.try_write(response.as_bytes()).unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let opencode_state = dir.path().join("opencode.json");
        let identity = AgentIdentity::new("coder", "did:p2p:mcp-retry", "coder-peer");
        let team_identity = AgentIdentity::new("agentswarm", "did:p2p:mcp-retry-team", "team-peer");
        let workspace = dir.path().to_path_buf();
        let team_runtime = opencode_runtime_binding(
            &team_identity,
            "ses_team",
            &workspace,
            serde_json::json!({"harness": "opencode"}),
        );
        let worker_runtime = opencode_runtime_binding(
            &identity,
            "ses_old",
            &workspace,
            serde_json::json!({"harness": "opencode"}),
        );
        let old_worker = StoredOpenCodeAgent {
            identity: identity.clone(),
            runtime: worker_runtime.clone(),
            title: Some("coder (@opencode worker)".to_string()),
            agent: None,
            model: None,
            last_user_message_id: None,
            last_assistant_message_id: None,
            metadata: serde_json::Value::Null,
        };
        let mut agents = BTreeMap::new();
        agents.insert("coder".to_string(), old_worker.clone());
        save_opencode_session(
            &opencode_state,
            &OpenCodeSessionState {
                version: 1,
                name: "agentswarm".to_string(),
                workspace: workspace.clone(),
                base_url: format!("http://{addr}"),
                team: StoredOpenCodeAgent {
                    identity: team_identity,
                    runtime: team_runtime,
                    title: Some("agentswarm".to_string()),
                    agent: None,
                    model: None,
                    last_user_message_id: None,
                    last_assistant_message_id: None,
                    metadata: serde_json::Value::Null,
                },
                agents,
            },
        )
        .unwrap();

        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        registry
            .register_agent(
                "coder",
                identity,
                agentswarm_registry::AgentPolicy::default(),
                legacy_binding_from_opencode(&old_worker, &workspace.display().to_string()),
            )
            .await
            .unwrap();
        drop(registry);

        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: format!("http://{addr}"),
                state_path: opencode_state,
                team: "agentswarm".to_string(),
                workspace,
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: dir.path().join("events.jsonl"),
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.retry",
                    "arguments": {
                        "target": "coder",
                        "message": "recover"
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(result["structuredContent"]["target"], "coder");
        assert_eq!(result["structuredContent"]["sessionID"], "ses_new");
        assert_eq!(
            result["structuredContent"]["runtimeHandle"],
            "opencode:ses_new"
        );
        assert_eq!(result["structuredContent"]["fresh"], true);
        assert_eq!(result["structuredContent"]["retryOf"], "coder");
        assert_eq!(
            result["structuredContent"]["stream"]["userMessageId"],
            "msg_retry_user"
        );

        let registry = agentswarm_registry::AgentRegistry::open(&args.registry.state_dir)
            .await
            .unwrap();
        let record = registry.get_agent("coder").await.unwrap().unwrap();
        assert_eq!(
            record
                .most_recent_binding_for("opencode")
                .unwrap()
                .external_id,
            "ses_new"
        );
        assert!(record
            .bindings
            .iter()
            .any(|binding| binding.external_id == "ses_old"));
        assert!(record
            .bindings
            .iter()
            .any(|binding| binding.external_id == "ses_new"));
        drop(registry);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn mcp_agentswarm_delegate_preserves_prompt_async_message_ids_when_stream_times_out() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut event_stream_guard = None;
            for _ in 0..4 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 4096];
                let bytes = stream
                    .readable()
                    .await
                    .and_then(|_| stream.try_read(&mut buffer));
                let request = String::from_utf8_lossy(&buffer[..bytes.unwrap_or(0)]);
                let first_line = request.lines().next().unwrap_or_default();
                let (status, body) = if first_line.starts_with("GET /global/health ") {
                    ("200 OK", r#"{"healthy":true,"version":"test"}"#)
                } else if first_line.starts_with("GET /session/status ") {
                    ("200 OK", "{}")
                } else if first_line.starts_with("GET /event?") {
                    let response =
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: keep-alive\r\n\r\n";
                    stream.writable().await.unwrap();
                    stream.try_write(response.as_bytes()).unwrap();
                    event_stream_guard = Some(stream);
                    continue;
                } else if first_line.starts_with("POST /session/ses_delegate/prompt_async ") {
                    (
                        "200 OK",
                        r#"{"userMessageID":"msg_user","assistantMessageID":"msg_assistant"}"#,
                    )
                } else {
                    (
                        "500 Internal Server Error",
                        r#"{"error":"unexpected request"}"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.writable().await.unwrap();
                stream.try_write(response.as_bytes()).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(event_stream_guard);
        });

        let dir = tempfile::tempdir().unwrap();
        let event_log = dir.path().join("events.jsonl");
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new(
            "coder",
            "did:p2p:mcp-delegate-stream-timeout",
            "coder-peer",
        );
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_delegate".to_string(),
                    model: None,
                    workspace: Some(dir.path().display().to_string()),
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: format!("http://{addr}"),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: event_log.clone(),
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.delegate",
                    "arguments": {
                        "name": "coder",
                        "message": "hello",
                        "workspace": dir.path(),
                        "waitMs": 1
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            result["structuredContent"]["submission"]["status"],
            "tracked"
        );
        assert_eq!(
            result["structuredContent"]["stream"]["completed"],
            serde_json::json!(false)
        );
        assert_eq!(
            result["structuredContent"]["stream"]["userMessageId"],
            "msg_user"
        );
        assert_eq!(
            result["structuredContent"]["stream"]["assistantMessageId"],
            "msg_assistant"
        );
        assert!(
            result["structuredContent"]["stream"]["streamError"]
                .as_str()
                .is_some_and(|error| error.contains("deadline has elapsed")
                    || error.contains("timed out waiting for OpenCode stream"))
        );
        assert!(
            result["structuredContent"]["mcpText"]
                .as_str()
                .is_some_and(|text| text.contains("stream observation failed"))
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn mcp_agentswarm_delegate_does_not_claim_tracked_when_stream_times_out_without_message_ids(
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut event_stream_guard = None;
            for _ in 0..4 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 4096];
                let bytes = stream
                    .readable()
                    .await
                    .and_then(|_| stream.try_read(&mut buffer));
                let request = String::from_utf8_lossy(&buffer[..bytes.unwrap_or(0)]);
                let first_line = request.lines().next().unwrap_or_default();
                let (status, body) = if first_line.starts_with("GET /global/health ") {
                    ("200 OK", r#"{"healthy":true,"version":"test"}"#)
                } else if first_line.starts_with("GET /session/status ") {
                    ("200 OK", "{}")
                } else if first_line.starts_with("GET /event?") {
                    let response =
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: keep-alive\r\n\r\n";
                    stream.writable().await.unwrap();
                    stream.try_write(response.as_bytes()).unwrap();
                    event_stream_guard = Some(stream);
                    continue;
                } else if first_line.starts_with("POST /session/ses_delegate/prompt_async ") {
                    ("200 OK", "{}")
                } else {
                    (
                        "500 Internal Server Error",
                        r#"{"error":"unexpected request"}"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.writable().await.unwrap();
                stream.try_write(response.as_bytes()).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(event_stream_guard);
        });

        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new(
            "coder",
            "did:p2p:mcp-delegate-stream-timeout-no-ids",
            "coder-peer",
        );
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_delegate".to_string(),
                    model: None,
                    workspace: Some(dir.path().display().to_string()),
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: format!("http://{addr}"),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: dir.path().join("events.jsonl"),
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.delegate",
                    "arguments": {
                        "name": "coder",
                        "message": "hello",
                        "workspace": dir.path(),
                        "waitMs": 1
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            result["structuredContent"]["submission"]["status"],
            "submitted_without_turn_handle"
        );
        assert_eq!(
            result["structuredContent"]["submission"]["reason"],
            "stream_observation_failed_without_message_ids"
        );
        assert!(
            result["structuredContent"]["mcpText"]
                .as_str()
                .is_some_and(|text| !text.contains("recorded a turn handle"))
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn agentswarm_wait_event_appends_registry_backed_completion_event() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("coder", "did:p2p:wait-events", "coder-peer");
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_wait".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let event_log = dir.path().join("events.jsonl");
        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: "http://127.0.0.1:1".to_string(),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: event_log.clone(),
        };

        append_agentswarm_wait_event(
            &args,
            "coder",
            "opencode",
            &serde_json::json!({
                "runtimeHandle": "opencode:ses_wait",
                "sessionID": "ses_wait",
                "wait": {
                    "completed": true,
                    "finalStatus": "idle",
                    "timedOut": false
                }
            }),
        )
        .await
        .unwrap();

        let events =
            EventStore::replay_jsonl_for_agent(&event_log, &AgentId(identity.id.clone())).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0].kind,
            HarnessEventKind::Completion {
                status: HarnessStatus::Idle
            }
        ));
        assert_eq!(events[0].payload["mcp"]["tool"], "agentswarm.wait");
    }

    #[tokio::test]
    async fn agentswarm_wait_event_treats_not_found_as_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("coder", "did:p2p:wait-not-found", "coder-peer");
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_missing".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let event_log = dir.path().join("events.jsonl");
        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: "http://127.0.0.1:1".to_string(),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: event_log.clone(),
        };

        append_agentswarm_wait_event(
            &args,
            "coder",
            "opencode",
            &serde_json::json!({
                "runtimeHandle": "opencode:ses_missing",
                "sessionID": "ses_missing",
                "wait": {
                    "completed": false,
                    "finalStatus": "not_found",
                    "timedOut": false
                }
            }),
        )
        .await
        .unwrap();

        let events =
            EventStore::replay_jsonl_for_agent(&event_log, &AgentId(identity.id.clone())).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0].kind,
            HarnessEventKind::Completion {
                status: HarnessStatus::NotFound
            }
        ));
    }

    #[tokio::test]
    async fn mcp_agentswarm_wait_appends_replayable_event_log_entry() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 4096];
                let bytes = stream
                    .readable()
                    .await
                    .and_then(|_| stream.try_read(&mut buffer));
                let request = String::from_utf8_lossy(&buffer[..bytes.unwrap_or(0)]);
                let first_line = request.lines().next().unwrap_or_default();
                let (status, body) = if first_line.starts_with("GET /global/health ") {
                    ("200 OK", r#"{"healthy":true,"version":"test"}"#)
                } else if first_line.starts_with("GET /session/status ") {
                    ("200 OK", r#"{"ses_wait":{"type":"idle"}}"#)
                } else {
                    (
                        "500 Internal Server Error",
                        r#"{"error":"unexpected request"}"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.writable().await.unwrap();
                stream.try_write(response.as_bytes()).unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let event_log = dir.path().join("events.jsonl");
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("coder", "did:p2p:mcp-wait-events", "coder-peer");
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_wait".to_string(),
                    model: None,
                    workspace: Some(dir.path().display().to_string()),
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: format!("http://{addr}"),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: event_log.clone(),
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.wait",
                    "arguments": {
                        "target": "coder",
                        "timeoutSeconds": 1
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(result["structuredContent"]["wait"]["completed"], true);

        let replay = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(2)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "coder"
                    }
                })),
            },
        )
        .await
        .unwrap();
        let events = replay["structuredContent"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0]["kind"],
            serde_json::json!({
                "kind": "completion",
                "status": "idle"
            })
        );
        assert_eq!(events[0]["payload"]["mcp"]["tool"], "agentswarm.wait");
        assert_eq!(events[0]["payload"]["mcp"]["sessionID"], "ses_wait");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn opencode_mcp_list_marks_missing_persisted_session_stale() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 2048];
                let bytes = stream
                    .readable()
                    .await
                    .and_then(|_| stream.try_read(&mut buffer));
                let request = String::from_utf8_lossy(&buffer[..bytes.unwrap_or(0)]);
                let first_line = request.lines().next().unwrap_or_default();
                let (status, body) = if first_line.starts_with("GET /global/health ") {
                    ("200 OK", r#"{"healthy":true,"version":"test"}"#)
                } else if first_line.starts_with("GET /session/status ") {
                    ("200 OK", "{}")
                } else if first_line.starts_with("GET /session/ses_missing ") {
                    ("404 Not Found", r#"{"error":"not found"}"#)
                } else {
                    (
                        "500 Internal Server Error",
                        r#"{"error":"unexpected request"}"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.writable().await.unwrap();
                stream.try_write(response.as_bytes()).unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("opencode.json");
        let identity = AgentIdentity::new("team", "did:p2p:team-stale", "team-peer");
        let runtime = opencode_runtime_binding(
            &identity,
            "ses_missing",
            dir.path(),
            serde_json::json!({
                "harness": "opencode",
                "opencode": {
                    "id": "ses_missing"
                }
            }),
        );
        save_opencode_session(
            &state_path,
            &OpenCodeSessionState {
                version: 1,
                name: "team".to_string(),
                workspace: dir.path().to_path_buf(),
                base_url: format!("http://{addr}"),
                team: StoredOpenCodeAgent {
                    identity,
                    runtime,
                    title: Some("team".to_string()),
                    agent: None,
                    model: None,
                    last_user_message_id: None,
                    last_assistant_message_id: None,
                    metadata: serde_json::Value::Null,
                },
                agents: BTreeMap::new(),
            },
        )
        .unwrap();

        let result = opencode_mcp_list_value(
            &AgentRegistryArgs {
                state_dir: dir.path().join("registry"),
            },
            &OpenCodeMcpConfigArgs {
                base_url: format!("http://{addr}"),
                state_path,
                team: "team".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            OpenCodeMcpListArgs {
                include_details: false,
                include_raw: false,
            },
        )
        .await
        .unwrap();

        assert_eq!(result["agents"][0]["alias"], "team");
        assert_eq!(result["agents"][0]["bindingLiveness"]["status"], "stale");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn agentswarm_list_includes_opencode_binding_liveness() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 2048];
                let bytes = stream
                    .readable()
                    .await
                    .and_then(|_| stream.try_read(&mut buffer));
                let request = String::from_utf8_lossy(&buffer[..bytes.unwrap_or(0)]);
                let first_line = request.lines().next().unwrap_or_default();
                let (status, body) = if first_line.starts_with("GET /global/health ") {
                    ("200 OK", r#"{"healthy":true,"version":"test"}"#)
                } else if first_line.starts_with("GET /session/status ") {
                    ("200 OK", "{}")
                } else if first_line.starts_with("GET /session/ses_missing ") {
                    ("404 Not Found", r#"{"error":"not found"}"#)
                } else {
                    (
                        "500 Internal Server Error",
                        r#"{"error":"unexpected request"}"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.writable().await.unwrap();
                stream.try_write(response.as_bytes()).unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("opencode.json");
        let identity = AgentIdentity::new("team", "did:p2p:team-unified-stale", "team-peer");
        let runtime = opencode_runtime_binding(
            &identity,
            "ses_missing",
            dir.path(),
            serde_json::json!({
                "harness": "opencode",
                "opencode": {
                    "id": "ses_missing"
                }
            }),
        );
        save_opencode_session(
            &state_path,
            &OpenCodeSessionState {
                version: 1,
                name: "team".to_string(),
                workspace: dir.path().to_path_buf(),
                base_url: format!("http://{addr}"),
                team: StoredOpenCodeAgent {
                    identity,
                    runtime,
                    title: Some("team".to_string()),
                    agent: None,
                    model: None,
                    last_user_message_id: None,
                    last_assistant_message_id: None,
                    metadata: serde_json::Value::Null,
                },
                agents: BTreeMap::new(),
            },
        )
        .unwrap();

        let result = agents_mcp_list_value(
            &AgentRegistryArgs {
                state_dir: dir.path().join("registry"),
            },
            &dir.path().join("codex-app-server.json"),
            &OpenCodeMcpConfigArgs {
                base_url: format!("http://{addr}"),
                state_path,
                team: "team".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
        )
        .await
        .unwrap();

        assert_eq!(result["agents"][0]["alias"], "team");
        assert_eq!(
            result["agents"][0]["bindings"][0]["bindingLiveness"]["status"],
            "stale"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn agentswarm_list_does_not_remigrate_unregistered_legacy_alias() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("opencode.json");
        let identity = AgentIdentity::new("team", "did:p2p:team-tombstone", "team-peer");
        let runtime = opencode_runtime_binding(
            &identity,
            "ses_legacy",
            dir.path(),
            serde_json::json!({
                "harness": "opencode",
                "opencode": {
                    "id": "ses_legacy"
                }
            }),
        );
        save_opencode_session(
            &state_path,
            &OpenCodeSessionState {
                version: 1,
                name: "team".to_string(),
                workspace: dir.path().to_path_buf(),
                base_url: "http://127.0.0.1:1".to_string(),
                team: StoredOpenCodeAgent {
                    identity,
                    runtime,
                    title: Some("team".to_string()),
                    agent: None,
                    model: None,
                    last_user_message_id: None,
                    last_assistant_message_id: None,
                    metadata: serde_json::Value::Null,
                },
                agents: BTreeMap::new(),
            },
        )
        .unwrap();

        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let opencode_config = OpenCodeMcpConfigArgs {
            base_url: "http://127.0.0.1:1".to_string(),
            state_path,
            team: "team".to_string(),
            workspace: dir.path().to_path_buf(),
            opencode_bin: "opencode".to_string(),
            no_start_server: true,
            server_logs: false,
            server_timeout_ms: 1,
        };

        let first = agents_mcp_list_value(
            &registry_args,
            &dir.path().join("codex-app-server.json"),
            &opencode_config,
        )
        .await
        .unwrap();
        assert_eq!(first["agents"][0]["alias"], "team");

        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        assert!(registry.unregister_agent("team").await.unwrap());
        drop(registry);

        let second = agents_mcp_list_value(
            &registry_args,
            &dir.path().join("codex-app-server.json"),
            &opencode_config,
        )
        .await
        .unwrap();
        assert!(second["agents"].as_array().unwrap().is_empty());
        assert_eq!(
            second["legacySync"]["opencode"]["agentsSkippedTombstoned"],
            1
        );
    }

    #[tokio::test]
    async fn agentswarm_list_probes_registry_only_opencode_binding_liveness() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0_u8; 2048];
                let bytes = stream
                    .readable()
                    .await
                    .and_then(|_| stream.try_read(&mut buffer));
                let request = String::from_utf8_lossy(&buffer[..bytes.unwrap_or(0)]);
                let first_line = request.lines().next().unwrap_or_default();
                let (status, body) = if first_line.starts_with("GET /global/health ") {
                    ("200 OK", r#"{"healthy":true,"version":"test"}"#)
                } else if first_line.starts_with("GET /session/status ") {
                    ("200 OK", r#"{"ses_registry_only":{"type":"idle"}}"#)
                } else {
                    (
                        "500 Internal Server Error",
                        r#"{"error":"unexpected request"}"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.writable().await.unwrap();
                stream.try_write(response.as_bytes()).unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new(
            "registry-only",
            "did:p2p:registry-only",
            "registry-only-peer",
        );
        registry
            .register_agent(
                "registry-only",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_registry_only".to_string(),
                    model: None,
                    workspace: Some(dir.path().display().to_string()),
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let result = agents_mcp_list_value(
            &registry_args,
            &dir.path().join("codex-app-server.json"),
            &OpenCodeMcpConfigArgs {
                base_url: format!("http://{addr}"),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
        )
        .await
        .unwrap();

        assert_eq!(result["agents"][0]["alias"], "registry-only");
        assert_eq!(
            result["agents"][0]["bindings"][0]["bindingLiveness"]["status"],
            "live"
        );
        assert_eq!(
            result["agents"][0]["bindings"][0]["bindingLiveness"]["detail"],
            "idle"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn mcp_request_handler_serves_unified_list_tool_without_stdio() {
        let dir = tempfile::tempdir().unwrap();
        let args = McpCodexAppServerArgs {
            registry: AgentRegistryArgs {
                state_dir: dir.path().join("registry"),
            },
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: "http://127.0.0.1:1".to_string(),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: dir.path().join("events.jsonl"),
        };

        let initialize = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "initialize".to_string(),
                params: Some(serde_json::json!({
                    "protocolVersion": "2025-06-18"
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(initialize["protocolVersion"], "2025-06-18");
        assert_eq!(initialize["serverInfo"]["name"], "agentswarm-mcp");
        assert!(initialize["capabilities"]["tools"].is_object());

        let tools = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(2)),
                method: "tools/list".to_string(),
                params: Some(serde_json::json!({})),
            },
        )
        .await
        .unwrap();
        assert!(tools["tools"].as_array().unwrap().iter().any(|tool| {
            tool.get("name").and_then(serde_json::Value::as_str) == Some("agentswarm.list")
        }));
        assert!(tools["tools"].as_array().unwrap().iter().any(|tool| {
            tool.get("name").and_then(serde_json::Value::as_str) == Some("agentswarm.conformance")
        }));
        assert!(tools["tools"].as_array().unwrap().iter().any(|tool| {
            tool.get("name").and_then(serde_json::Value::as_str) == Some("agentswarm.artifacts")
        }));
        assert!(tools["tools"].as_array().unwrap().iter().any(|tool| {
            tool.get("name").and_then(serde_json::Value::as_str) == Some("agentswarm.batchStatus")
        }));
        assert!(tools["tools"].as_array().unwrap().iter().any(|tool| {
            tool.get("name").and_then(serde_json::Value::as_str) == Some("agentswarm.status")
        }));
        assert!(tools["tools"].as_array().unwrap().iter().any(|tool| {
            tool.get("name").and_then(serde_json::Value::as_str) == Some("agentswarm.steer")
        }));
        assert!(tools["tools"].as_array().unwrap().iter().any(|tool| {
            tool.get("name").and_then(serde_json::Value::as_str)
                == Some("agentswarm.batchArtifacts")
        }));

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(3)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.list",
                    "arguments": {}
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            result["structuredContent"]["source"],
            serde_json::Value::String("registry.sled".to_string())
        );
        assert_eq!(result["structuredContent"]["agents"], serde_json::json!([]));
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("No registry agents")
        );

        let codex_list = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(4)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agents.list",
                    "arguments": {}
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            codex_list["structuredContent"]["source"],
            serde_json::Value::String("registry.sled".to_string())
        );
        assert_eq!(
            codex_list["structuredContent"]["codex"]["ready"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(
            codex_list["structuredContent"]["agents"],
            serde_json::json!([])
        );

        let conformance = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(5)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.conformance",
                    "arguments": {}
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            conformance["structuredContent"]["reports"][0]["harness"],
            "fake"
        );
        assert!(
            conformance["structuredContent"]["reports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|report| report["harness"] == "codex_app_server")
        );

        let release = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(6)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.conformance",
                    "arguments": {
                        "includeRelease": true
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            release["structuredContent"]["release"]["conformance"][0]["harness"],
            "fake"
        );
        assert!(
            release["structuredContent"]["release"]["smokeCommands"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("agentswarm conformance"))
        );

        let invalid = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(7)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.delegate",
                    "arguments": {
                        "name": "",
                        "message": "   "
                    }
                })),
            },
        )
        .await;
        assert!(invalid.is_err());
    }

    #[tokio::test]
    async fn mcp_request_handler_returns_single_status_and_updates_last_active() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("harness-specialist", "did:p2p:status", "peer-status");
        registry
            .register_agent(
                "harness-specialist",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_status".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_status".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let args = McpCodexAppServerArgs {
            registry: registry_args.clone(),
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: "http://127.0.0.1:1".to_string(),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: dir.path().join("events.jsonl"),
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.status",
                    "arguments": {
                        "target": "harness-specialist"
                    }
                })),
            },
        )
        .await
        .unwrap();

        let content = &result["structuredContent"];
        assert_eq!(content["target"], "harness-specialist");
        assert_eq!(content["resolved"], true);
        assert_eq!(content["runtimeHandle"], "opencode:ses_status");
        assert_eq!(content["lastActiveWasUpdated"], true);
        assert!(
            content["lastActive"].as_str().unwrap() > "2026-05-20T00:00:00Z",
            "single status should return the touched lastActive timestamp"
        );

        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let record = registry
            .get_agent("harness-specialist")
            .await
            .unwrap()
            .unwrap();
        let binding = record.most_recent_binding_for("opencode").unwrap();
        assert!(
            binding.last_active.as_deref().unwrap() > "2026-05-20T00:00:00Z",
            "single status should persist lastActive to the registry"
        );
    }

    #[tokio::test]
    async fn mcp_request_handler_returns_compact_batch_status() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = dir.path().join("events.jsonl");
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let mut registered_agent_ids = Vec::new();
        for (alias, did, peer, external_id) in [
            (
                "runtime-implementer",
                "did:p2p:runtime",
                "peer-runtime",
                "ses_runtime",
            ),
            ("docs-operator", "did:p2p:docs", "peer-docs", "ses_docs"),
        ] {
            let identity = AgentIdentity::new(alias, did, peer);
            registered_agent_ids.push(identity.id.clone());
            registry
                .register_agent(
                    alias,
                    identity.clone(),
                    agentswarm_registry::AgentPolicy::default(),
                    agentswarm_registry::RuntimeBindingV1 {
                        id: format!("binding_{alias}"),
                        agent_id: identity.id.clone(),
                        agent_did: identity.did.clone(),
                        harness: "opencode".to_string(),
                        external_id: external_id.to_string(),
                        model: None,
                        workspace: None,
                        options: serde_json::Value::Null,
                        last_active: Some("2026-05-20T00:00:00Z".to_string()),
                        workload: None,
                        delegation: None,
                        metadata: serde_json::Value::Null,
                    },
                )
                .await
                .unwrap();
        }
        drop(registry);

        let store = EventStore::with_jsonl_log(&event_log, 8).unwrap();
        for (agent_id, status) in registered_agent_ids.into_iter().zip([
            agentswarm_runtime::harness::HarnessStatus::Busy,
            agentswarm_runtime::harness::HarnessStatus::Idle,
        ]) {
            let agent_id = agentswarm_runtime::harness::AgentId(agent_id);
            store.append(
                &agent_id,
                agentswarm_runtime::events::HarnessEvent {
                    timestamp: "2026-05-20T00:00:00Z".to_string(),
                    kind: agentswarm_runtime::events::HarnessEventKind::StatusChange {
                        previous: None,
                        current: status,
                    },
                    source: "opencode".to_string(),
                    agent_id: agent_id.clone(),
                    payload: serde_json::json!({
                        "provider_payload": {
                            "secret": true
                        },
                        "message": "summarize only"
                    }),
                },
            );
        }

        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: "http://127.0.0.1:1".to_string(),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log,
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.batchStatus",
                    "arguments": {
                        "targets": ["runtime-implementer", "docs-operator", "missing-alias"]
                    }
                })),
            },
        )
        .await
        .unwrap();

        let content = &result["structuredContent"];
        assert_eq!(content["targetCount"], 3);
        assert_eq!(content["resolvedCount"], 2);
        assert_eq!(content["errorCount"], 1);
        assert_eq!(content["results"].as_array().unwrap().len(), 3);
        assert_eq!(content["results"][0]["target"], "runtime-implementer");
        assert_eq!(content["results"][0]["resolved"], true);
        assert_eq!(
            content["results"][0]["runtimeHandle"],
            "opencode:ses_runtime"
        );
        assert_eq!(
            content["results"][0]["latestEvents"][0]["payloadSummary"]["valueType"],
            "object"
        );
        assert!(
            content["results"][0].get("transcript").is_none(),
            "batch status must not inline transcripts"
        );
        assert!(
            content["results"][0]["latestEvents"][0]
                .get("payload")
                .is_none(),
            "batch status must not inline raw event payloads"
        );
        assert_eq!(content["results"][2]["resolved"], false);
        assert!(
            content["results"][2]["error"]
                .as_str()
                .unwrap()
                .contains("not registered")
        );
    }

    #[tokio::test]
    async fn mcp_request_handler_returns_compact_batch_artifacts() {
        let dir = tempfile::tempdir().unwrap();
        let artifact_log = dir.path().join("artifacts.jsonl");
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let mut registered_agent_ids = Vec::new();
        for (alias, did, peer, external_id) in [
            (
                "runtime-implementer",
                "did:p2p:runtime-artifacts",
                "peer-runtime-artifacts",
                "ses_runtime",
            ),
            (
                "docs-operator",
                "did:p2p:docs-artifacts",
                "peer-docs-artifacts",
                "ses_docs",
            ),
        ] {
            let identity = AgentIdentity::new(alias, did, peer);
            registered_agent_ids.push(identity.id.clone());
            registry
                .register_agent(
                    alias,
                    identity.clone(),
                    agentswarm_registry::AgentPolicy::default(),
                    agentswarm_registry::RuntimeBindingV1 {
                        id: format!("binding_{alias}"),
                        agent_id: identity.id.clone(),
                        agent_did: identity.did.clone(),
                        harness: "opencode".to_string(),
                        external_id: external_id.to_string(),
                        model: None,
                        workspace: None,
                        options: serde_json::Value::Null,
                        last_active: Some("2026-05-20T00:00:00Z".to_string()),
                        workload: None,
                        delegation: None,
                        metadata: serde_json::Value::Null,
                    },
                )
                .await
                .unwrap();
        }
        drop(registry);

        let store =
            agentswarm_runtime::harness::ArtifactStore::with_jsonl_log(&artifact_log, 8).unwrap();
        store.append(agentswarm_runtime::harness::ArtifactRef {
            kind: "opencode.diff".to_string(),
            target_id: agentswarm_runtime::harness::AgentId(registered_agent_ids[0].clone()),
            payload: serde_json::json!({
                "files": ["src/lib.rs"],
                "provider_payload": {
                    "secret": true
                }
            }),
        });
        store.append(agentswarm_runtime::harness::ArtifactRef {
            kind: "opencode.provider_payload".to_string(),
            target_id: agentswarm_runtime::harness::AgentId(registered_agent_ids[1].clone()),
            payload: serde_json::json!({
                "provider_payload": {
                    "secret": true
                }
            }),
        });
        drop(store);

        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: "http://127.0.0.1:1".to_string(),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: dir.path().join("events.jsonl"),
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.batchArtifacts",
                    "arguments": {
                        "targets": ["runtime-implementer", "docs-operator", "missing-alias"],
                        "artifactLog": artifact_log,
                        "limit": 1
                    }
                })),
            },
        )
        .await
        .unwrap();

        let content = &result["structuredContent"];
        assert_eq!(content["targetCount"], 3);
        assert_eq!(content["resolvedCount"], 2);
        assert_eq!(content["errorCount"], 1);
        assert_eq!(content["artifactCount"], 2);
        assert_eq!(content["results"].as_array().unwrap().len(), 3);
        assert_eq!(content["results"][0]["target"], "runtime-implementer");
        assert_eq!(content["results"][0]["resolved"], true);
        assert_eq!(
            content["results"][0]["runtimeHandle"],
            "opencode:ses_runtime"
        );
        assert_eq!(content["results"][0]["artifactCount"], 1);
        assert_eq!(
            content["results"][0]["artifacts"][0]["payload"]["files"][0],
            "src/lib.rs"
        );
        assert!(
            content["results"][0].get("transcript").is_none(),
            "batch artifacts must not inline transcripts"
        );
        assert_eq!(content["results"][1]["rawPayloadsRedacted"], true);
        assert_eq!(
            content["results"][1]["artifacts"][0]["payload"]["redacted"],
            true
        );
        assert!(
            content["results"][1]["artifacts"][0]["payload"]
                .get("provider_payload")
                .is_none(),
            "batch artifacts must not inline raw provider payloads by default"
        );
        assert_eq!(content["results"][2]["resolved"], false);
        assert!(
            content["results"][2]["error"]
                .as_str()
                .unwrap()
                .contains("not registered")
        );
    }

    #[tokio::test]
    async fn mcp_request_handler_replays_registry_backed_artifacts() {
        let dir = tempfile::tempdir().unwrap();
        let artifact_log = dir.path().join("artifacts.jsonl");
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("coder", "did:p2p:coder-artifacts", "coder-peer");
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_artifacts".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let store =
            agentswarm_runtime::harness::ArtifactStore::with_jsonl_log(&artifact_log, 8).unwrap();
        let agent_id = agentswarm_runtime::harness::AgentId(identity.id.clone());
        let other_agent_id = agentswarm_runtime::harness::AgentId("other-agent".to_string());
        store.append(agentswarm_runtime::harness::ArtifactRef {
            kind: "opencode.trace".to_string(),
            target_id: agent_id.clone(),
            payload: serde_json::json!({ "provider": { "secret": true } }),
        });
        store.append(agentswarm_runtime::harness::ArtifactRef {
            kind: "opencode.diff".to_string(),
            target_id: agent_id.clone(),
            payload: serde_json::json!({ "files": ["src/lib.rs"] }),
        });
        store.append(agentswarm_runtime::harness::ArtifactRef {
            kind: "opencode.diff".to_string(),
            target_id: other_agent_id,
            payload: serde_json::json!({ "files": ["other.rs"] }),
        });
        drop(store);

        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: "http://127.0.0.1:1".to_string(),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: dir.path().join("events.jsonl"),
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.artifacts",
                    "arguments": {
                        "target": "coder",
                        "artifactLog": artifact_log,
                        "limit": 1
                    }
                })),
            },
        )
        .await
        .unwrap();

        let content = &result["structuredContent"];
        assert_eq!(content["target"], "coder");
        assert_eq!(content["agentId"], identity.id);
        assert_eq!(content["resolvedFromRegistry"], true);
        assert_eq!(content["artifactCount"], 1);
        assert_eq!(content["rawPayloadsRedacted"], false);
        assert_eq!(content["artifacts"][0]["kind"], "diff");
        assert_eq!(content["artifacts"][0]["sourceKind"], "opencode.diff");
        assert_eq!(content["artifacts"][0]["payload"]["files"][0], "src/lib.rs");

        let raw_agent_replay = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(2)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.artifacts",
                    "arguments": {
                        "target": identity.id.clone(),
                        "artifactLog": artifact_log,
                        "includeRaw": true
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            raw_agent_replay["structuredContent"]["resolvedFromRegistry"],
            false
        );
        assert_eq!(
            raw_agent_replay["structuredContent"]["artifacts"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        let missing_alias = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(3)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.artifacts",
                    "arguments": {
                        "target": "missing-alias",
                        "artifactLog": artifact_log
                    }
                })),
            },
        )
        .await;
        assert!(
            missing_alias
                .unwrap_err()
                .to_string()
                .contains("not registered for replay")
        );
    }

    #[tokio::test]
    async fn mcp_request_handler_recovers_events_and_artifacts_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = dir.path().join("events.jsonl");
        let artifact_log = dir.path().join("artifacts.jsonl");
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("coder", "did:p2p:coder-restart", "coder-peer");
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_restart".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let event_store = EventStore::with_jsonl_log(&event_log, 8).unwrap();
        let artifact_store =
            agentswarm_runtime::harness::ArtifactStore::with_jsonl_log(&artifact_log, 8).unwrap();
        let agent_id = agentswarm_runtime::harness::AgentId(identity.id.clone());
        for index in 0..2 {
            event_store.append(
                &agent_id,
                agentswarm_runtime::events::HarnessEvent {
                    timestamp: format!("2026-05-20T00:00:0{index}Z"),
                    kind: agentswarm_runtime::events::HarnessEventKind::StatusChange {
                        previous: None,
                        current: agentswarm_runtime::harness::HarnessStatus::Busy,
                    },
                    source: "opencode".to_string(),
                    agent_id: agent_id.clone(),
                    payload: serde_json::json!({ "index": index }),
                },
            );
        }
        artifact_store.append(agentswarm_runtime::harness::ArtifactRef {
            kind: "opencode.diff".to_string(),
            target_id: agent_id.clone(),
            payload: serde_json::json!({ "files": ["src/lib.rs"] }),
        });
        drop(artifact_store);

        let initial_args = McpCodexAppServerArgs {
            registry: registry_args.clone(),
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: "http://127.0.0.1:1".to_string(),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log: event_log.clone(),
        };

        let checkpointed = handle_codex_mcp_request(
            &initial_args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "coder",
                        "cursorKey": "restart",
                        "updateStoredCursor": true
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(checkpointed["structuredContent"]["nextCursor"], "2");

        event_store.append(
            &agent_id,
            agentswarm_runtime::events::HarnessEvent {
                timestamp: "2026-05-20T00:00:02Z".to_string(),
                kind: agentswarm_runtime::events::HarnessEventKind::Completion {
                    status: agentswarm_runtime::harness::HarnessStatus::Idle,
                },
                source: "opencode".to_string(),
                agent_id: agent_id.clone(),
                payload: serde_json::json!({ "index": 2 }),
            },
        );
        drop(event_store);
        drop(initial_args);

        let restarted_args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: "http://127.0.0.1:1".to_string(),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log,
        };

        let listed = handle_codex_mcp_request(
            &restarted_args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(2)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.list",
                    "arguments": {}
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(listed["structuredContent"]["agents"][0]["alias"], "coder");

        let unread = handle_codex_mcp_request(
            &restarted_args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(3)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "coder",
                        "cursorKey": "restart",
                        "useStoredCursor": true,
                        "updateStoredCursor": true
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(unread["structuredContent"]["storedCursorBefore"], "2");
        assert_eq!(unread["structuredContent"]["eventCount"], 1);
        assert_eq!(unread["structuredContent"]["events"][0]["cursor"], "3");
        assert_eq!(
            unread["structuredContent"]["events"][0]["payload"]["index"],
            2
        );

        let artifacts = handle_codex_mcp_request(
            &restarted_args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(4)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.artifacts",
                    "arguments": {
                        "target": "coder"
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(artifacts["structuredContent"]["artifactCount"], 1);
        assert_eq!(
            artifacts["structuredContent"]["artifacts"][0]["payload"]["files"][0],
            "src/lib.rs"
        );
    }

    #[tokio::test]
    async fn mcp_request_handler_replays_registry_backed_events() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = dir.path().join("events.jsonl");
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("coder", "did:p2p:coder-events", "coder-peer");
        registry
            .register_agent(
                "coder",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_opencode".to_string(),
                    agent_id: identity.id.clone(),
                    agent_did: identity.did.clone(),
                    harness: "opencode".to_string(),
                    external_id: "ses_events".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: Some("2026-05-20T00:00:00Z".to_string()),
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let store = EventStore::with_jsonl_log(&event_log, 8).unwrap();
        let agent_id = agentswarm_runtime::harness::AgentId(identity.id.clone());
        let other_agent_id = agentswarm_runtime::harness::AgentId("other-agent".to_string());
        for index in 0..2 {
            store.append(
                &agent_id,
                agentswarm_runtime::events::HarnessEvent {
                    timestamp: format!("2026-05-20T00:00:0{index}Z"),
                    kind: agentswarm_runtime::events::HarnessEventKind::StatusChange {
                        previous: None,
                        current: agentswarm_runtime::harness::HarnessStatus::Busy,
                    },
                    source: "opencode".to_string(),
                    agent_id: agent_id.clone(),
                    payload: serde_json::json!({ "index": index }),
                },
            );
        }
        store.append(
            &other_agent_id,
            agentswarm_runtime::events::HarnessEvent {
                timestamp: "2026-05-20T00:00:02Z".to_string(),
                kind: agentswarm_runtime::events::HarnessEventKind::Completion {
                    status: agentswarm_runtime::harness::HarnessStatus::Idle,
                },
                source: "opencode".to_string(),
                agent_id: other_agent_id.clone(),
                payload: serde_json::json!({ "index": 99 }),
            },
        );

        let args = McpCodexAppServerArgs {
            registry: registry_args,
            state: CodexAppServerStateArgs {
                state: dir.path().join("codex-app-server.json"),
            },
            process: CodexAppServerProcessArgs::default(),
            opencode: OpenCodeMcpConfigArgs {
                base_url: "http://127.0.0.1:1".to_string(),
                state_path: dir.path().join("opencode.json"),
                team: "agentswarm".to_string(),
                workspace: dir.path().to_path_buf(),
                opencode_bin: "opencode".to_string(),
                no_start_server: true,
                server_logs: false,
                server_timeout_ms: 1,
            },
            event_log,
        };

        let result = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "coder",
                        "limit": 1
                    }
                })),
            },
        )
        .await
        .unwrap();

        let content = &result["structuredContent"];
        assert_eq!(content["target"], "coder");
        assert_eq!(content["agentId"], identity.id);
        assert_eq!(content["resolvedFromRegistry"], true);
        let events = content["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(content["eventCount"], 1);
        assert_eq!(content["cursorBefore"], serde_json::Value::Null);
        assert_eq!(content["nextCursor"], "2");
        assert_eq!(events[0]["cursor"], "2");
        assert_eq!(events[0]["payload"]["index"], 1);

        let resumed = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(2)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "coder",
                        "afterCursor": "1"
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(resumed["structuredContent"]["cursorBefore"], "1");
        assert_eq!(resumed["structuredContent"]["nextCursor"], "2");
        assert_eq!(
            resumed["structuredContent"]["events"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(resumed["structuredContent"]["events"][0]["cursor"], "2");
        assert_eq!(
            resumed["structuredContent"]["events"][0]["payload"]["index"],
            1
        );

        let checkpointed = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(21)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "coder",
                        "cursorKey": "reviewer",
                        "updateStoredCursor": true
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            checkpointed["structuredContent"]["storedCursorUpdated"],
            true
        );
        assert_eq!(
            checkpointed["structuredContent"]["storedCursorAfter"],
            checkpointed["structuredContent"]["nextCursor"]
        );

        store.append(
            &agent_id,
            agentswarm_runtime::events::HarnessEvent {
                timestamp: "2026-05-20T00:00:02Z".to_string(),
                kind: agentswarm_runtime::events::HarnessEventKind::Completion {
                    status: agentswarm_runtime::harness::HarnessStatus::Idle,
                },
                source: "opencode".to_string(),
                agent_id: agent_id.clone(),
                payload: serde_json::json!({ "index": 2 }),
            },
        );

        let unread = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(22)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "coder",
                        "cursorKey": "reviewer",
                        "useStoredCursor": true,
                        "updateStoredCursor": true
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(unread["structuredContent"]["cursorKey"], "reviewer");
        assert_eq!(unread["structuredContent"]["storedCursorBefore"], "2");
        assert_eq!(unread["structuredContent"]["cursorBefore"], "2");
        assert_eq!(unread["structuredContent"]["eventCount"], 1);
        assert_eq!(unread["structuredContent"]["events"][0]["cursor"], "3");
        assert_eq!(
            unread["structuredContent"]["events"][0]["payload"]["index"],
            2
        );
        assert_eq!(unread["structuredContent"]["storedCursorAfter"], "3");

        store.append(
            &agent_id,
            agentswarm_runtime::events::HarnessEvent {
                timestamp: "2026-05-20T00:00:03Z".to_string(),
                kind: agentswarm_runtime::events::HarnessEventKind::RawFallback,
                source: "opencode".to_string(),
                agent_id: agent_id.clone(),
                payload: serde_json::json!({
                    "type": "provider.session.updated",
                    "secret": true
                }),
            },
        );
        let redacted = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(2)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "coder",
                        "limit": 1
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(redacted["structuredContent"]["rawPayloadsRedacted"], true);
        assert_eq!(
            redacted["structuredContent"]["events"][0]["payload"]["redacted"],
            true
        );
        assert_eq!(
            redacted["structuredContent"]["events"][0]["payload"]["summary"]["eventType"],
            "provider.session.updated"
        );
        assert_eq!(
            redacted["structuredContent"]["events"][0]["payload"]["summary"]["valueType"],
            "object"
        );
        assert!(
            redacted["structuredContent"]["events"][0]["payload"]
                .get("secret")
                .is_none()
        );

        let raw = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(3)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "coder",
                        "limit": 1,
                        "includeRaw": true
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(raw["structuredContent"]["rawPayloadsRedacted"], false);
        assert_eq!(
            raw["structuredContent"]["events"][0]["payload"]["secret"],
            true
        );

        store.append(
            &agent_id,
            agentswarm_runtime::events::HarnessEvent {
                timestamp: "2026-05-20T00:00:04Z".to_string(),
                kind: agentswarm_runtime::events::HarnessEventKind::ToolCall {
                    tool: "provider.debug".to_string(),
                    arguments: serde_json::json!({}),
                },
                source: "opencode".to_string(),
                agent_id: agent_id.clone(),
                payload: serde_json::json!({
                    "safe": "kept",
                    "raw": {
                        "secret": true
                    },
                    "raw_payload": {
                        "secret": true
                    },
                    "provider_payload": {
                        "secret": true
                    }
                }),
            },
        );
        let nested_redacted = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(4)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "coder",
                        "limit": 1
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            nested_redacted["structuredContent"]["events"][0]["payload"]["safe"],
            "kept"
        );
        assert_eq!(
            nested_redacted["structuredContent"]["events"][0]["payload"]["raw"]["redacted"],
            true
        );
        assert_eq!(
            nested_redacted["structuredContent"]["events"][0]["payload"]["raw_payload"]["redacted"],
            true
        );
        assert_eq!(
            nested_redacted["structuredContent"]["events"][0]["payload"]["provider_payload"]["redacted"],
            true
        );

        let missing_alias = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(5)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": "missing-alias"
                    }
                })),
            },
        )
        .await;
        assert!(
            missing_alias
                .unwrap_err()
                .to_string()
                .contains("not registered for event replay")
        );

        let raw_agent_replay = handle_codex_mcp_request(
            &args,
            McpJsonRpcRequest {
                id: Some(serde_json::json!(6)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": "agentswarm.events",
                    "arguments": {
                        "target": identity.id.clone(),
                        "limit": 1
                    }
                })),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            raw_agent_replay["structuredContent"]["resolvedFromRegistry"],
            false
        );
        assert_eq!(
            raw_agent_replay["structuredContent"]["agentId"],
            identity.id
        );
        assert_eq!(
            raw_agent_replay["structuredContent"]["events"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn harness_run_args_default_event_log_is_agentswarm_jsonl() {
        let command = Cli::try_parse_from([
            "agentswarm",
            "codex-app-server",
            "run",
            "team",
            "--prompt",
            "hello",
        ])
        .unwrap();

        let Command::CodexAppServer {
            command: CodexAppServerCommand::Run(args),
        } = command.command
        else {
            panic!("expected codex-app-server run command");
        };
        assert_eq!(
            args.harness.event_log,
            PathBuf::from(".agentswarm/events.jsonl")
        );
    }

    #[test]
    fn mcp_serve_command_matches_repo_config_entrypoint() {
        let command = Cli::try_parse_from(["agentswarm", "mcp", "serve"]).unwrap();

        let Command::Mcp {
            command: McpCommand::Serve(args),
        } = command.command
        else {
            panic!("expected mcp serve command");
        };
        assert_eq!(args.event_log, PathBuf::from(".agentswarm/events.jsonl"));
    }

    #[test]
    fn conformance_command_parses_as_machine_readable_report() {
        let command = Cli::try_parse_from(["agentswarm", "conformance"]).unwrap();

        assert!(matches!(
            command.command,
            Command::Conformance { release: false }
        ));

        let release_command =
            Cli::try_parse_from(["agentswarm", "conformance", "--release"]).unwrap();
        assert!(matches!(
            release_command.command,
            Command::Conformance { release: true }
        ));
    }

    #[test]
    fn run_check_command_parses_as_bounded_readiness_probe() {
        let command =
            Cli::try_parse_from(["agentswarm", "run", "--config", "agent.toml", "--check"])
                .unwrap();

        assert!(matches!(
            command.command,
            Command::Run {
                config,
                check: true,
                ..
            } if config.as_os_str() == "agent.toml"
        ));
    }

    #[test]
    fn agent_repair_dry_run_command_parses_as_preview_only() {
        let command = Cli::try_parse_from([
            "agentswarm",
            "agent",
            "repair",
            "runtime-implementer",
            "--dry-run",
        ])
        .unwrap();

        assert!(matches!(
            command.command,
            Command::Agent {
                command: AgentCommand::Repair(AgentRepairArgs {
                    alias,
                    dry_run: true,
                    ..
                })
            } if alias == "runtime-implementer"
        ));
    }

    #[tokio::test]
    async fn codex_legacy_thread_state_migrates_to_identity_runtime_binding() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("codex-app-server.json");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();

        let stored = StoredCodexThreadFile {
            identity: None,
            runtime: None,
            thread_id: Some("thread_123".to_string()),
            title: Some("researcher".to_string()),
            last_turn_id: Some("turn_1".to_string()),
            metadata: serde_json::json!({
                "harness": "codex_app_server",
                "codex": {
                    "id": "thread_123"
                }
            }),
            observation: CodexObservationCursor::default(),
        };

        let thread = codex_thread_from_file(&state_path, "researcher", &workspace, stored)
            .await
            .unwrap();
        let serialized = serde_json::to_value(&thread).unwrap();

        assert_eq!(thread.thread_id(), "thread_123");
        assert_eq!(thread.identity.name, "researcher");
        assert!(thread.identity.did.starts_with("did:p2p:"));
        assert_eq!(thread.runtime.harness(), "codex_app_server");
        assert_eq!(thread.runtime.external_id(), "thread_123");
        let expected_workspace = workspace.display().to_string();
        assert_eq!(
            thread.runtime.workspace.as_deref(),
            Some(expected_workspace.as_str())
        );
        assert_eq!(
            thread.runtime.metadata["harness"].as_str(),
            Some("codex_app_server")
        );
        assert!(serialized.get("threadId").is_none());
        assert_eq!(
            serialized["runtime"]["kind"]["harness"].as_str(),
            Some("codex_app_server")
        );
    }

    #[test]
    fn codex_catchup_cursor_reports_only_unseen_turn_deltas() {
        let thread = CodexThread {
            id: "thread_123".to_string(),
            status: agentswarm_runtime::harness::HarnessStatus::Busy,
            raw: serde_json::json!({
                "status": {"type": "busy"},
                "turns": [
                    {
                        "id": "turn_1",
                        "status": "in_progress",
                        "items": [
                            {
                                "type": "message",
                                "role": "assistant",
                                "content": [
                                    {"type": "output_text", "text": "first"}
                                ]
                            }
                        ]
                    }
                ]
            }),
        };

        let (first, cursor) = codex_build_catchup_result(
            "worker",
            "thread_123",
            &thread,
            &CodexObservationCursor::default(),
            false,
        );
        assert_eq!(first["changedTurnCount"].as_u64(), Some(1));
        assert_eq!(cursor.item_counts.get("turn_1"), Some(&1));
        assert_eq!(
            cursor.turn_statuses.get("turn_1").map(String::as_str),
            Some("in_progress")
        );

        let (second, _) =
            codex_build_catchup_result("worker", "thread_123", &thread, &cursor, false);
        assert_eq!(second["changedTurnCount"].as_u64(), Some(0));

        let completed = CodexThread {
            id: "thread_123".to_string(),
            status: agentswarm_runtime::harness::HarnessStatus::Idle,
            raw: serde_json::json!({
                "status": {"type": "idle"},
                "turns": [
                    {
                        "id": "turn_1",
                        "status": "completed",
                        "items": [
                            {"type": "message", "content": [{"text": "first"}]},
                            {"type": "message", "content": [{"text": "second"}]}
                        ]
                    }
                ]
            }),
        };
        let (third, cursor) =
            codex_build_catchup_result("worker", "thread_123", &completed, &cursor, false);
        assert_eq!(third["changedTurnCount"].as_u64(), Some(1));
        assert_eq!(
            third["turns"][0]["previousStatus"].as_str(),
            Some("in_progress")
        );
        assert_eq!(third["turns"][0]["status"].as_str(), Some("completed"));
        assert_eq!(
            third["turns"][0]["newItems"].as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(cursor.item_counts.get("turn_1"), Some(&2));
    }

    #[test]
    fn transcript_and_trace_responses_include_artifact_envelope_metadata() {
        let codex_thread = CodexThread {
            id: "thread_123".to_string(),
            status: agentswarm_runtime::harness::HarnessStatus::Idle,
            raw: serde_json::json!({
                "status": {"type": "idle"},
                "turns": [
                    {
                        "id": "turn_1",
                        "status": "completed",
                        "items": [
                            {
                                "type": "message",
                                "role": "assistant",
                                "content": [{"type": "output_text", "text": "done"}]
                            }
                        ]
                    }
                ]
            }),
        };
        let codex_transcript =
            codex_build_transcript("worker", "thread_123", &codex_thread, None, false);
        assert_eq!(
            codex_transcript["artifactEnvelope"],
            serde_json::json!({
                "schemaVersion": 1,
                "kind": "transcript",
                "sourceKind": "codex_app_server.transcript",
                "targetId": "worker",
                "rawPayload": false
            })
        );
        let codex_trace = codex_build_trace("worker", "thread_123", &codex_thread, None, false);
        assert_eq!(
            codex_trace["artifactEnvelope"],
            serde_json::json!({
                "schemaVersion": 1,
                "kind": "trace",
                "sourceKind": "codex_app_server.trace",
                "targetId": "worker",
                "rawPayload": false
            })
        );

        let opencode_messages = serde_json::json!([
            {
                "info": {"id": "msg_1", "role": "assistant"},
                "parts": [{"id": "part_1", "type": "text", "text": "done"}]
            }
        ]);
        let opencode_transcript =
            opencode_build_transcript("worker", "ses_123", &opencode_messages, false, false);
        assert_eq!(
            opencode_transcript["artifactEnvelope"],
            serde_json::json!({
                "schemaVersion": 1,
                "kind": "transcript",
                "sourceKind": "opencode.transcript",
                "targetId": "worker",
                "rawPayload": false
            })
        );
        let opencode_trace = opencode_build_trace("worker", "ses_123", &opencode_messages, false);
        assert_eq!(
            opencode_trace["artifactEnvelope"],
            serde_json::json!({
                "schemaVersion": 1,
                "kind": "trace",
                "sourceKind": "opencode.trace",
                "targetId": "worker",
                "rawPayload": false
            })
        );

        let opencode_paginated_messages = serde_json::json!({
            "items": [
                {
                    "info": {"id": "msg_page_1", "role": "assistant"},
                    "parts": [{"id": "part_page_1", "type": "text", "text": "paged done"}]
                }
            ],
            "cursor": {"next": null}
        });
        let opencode_paginated_transcript = opencode_build_transcript(
            "worker",
            "ses_123",
            &opencode_paginated_messages,
            false,
            false,
        );
        assert_eq!(
            opencode_paginated_transcript["latestAssistantText"],
            "paged done"
        );
        assert_eq!(
            opencode_paginated_transcript["messages"][0]["messageId"],
            "msg_page_1"
        );
    }

    #[test]
    fn codex_diff_response_projects_raw_thread_diff_items() {
        let codex_thread = CodexThread {
            id: "thread_123".to_string(),
            status: agentswarm_runtime::harness::HarnessStatus::Idle,
            raw: serde_json::json!({
                "status": {"type": "idle"},
                "turns": [
                    {
                        "id": "turn_1",
                        "status": "completed",
                        "items": [
                            {
                                "id": "item_msg",
                                "type": "message",
                                "content": [{"type": "output_text", "text": "done"}]
                            },
                            {
                                "id": "item_diff",
                                "diff": "@@ -1 +1 @@",
                                "path": "src/lib.rs",
                                "status": "completed"
                            },
                            {
                                "id": "item_file_change",
                                "type": "fileChange",
                                "filePath": "src/main.rs",
                                "changes": [{"kind": "modified"}]
                            }
                        ]
                    }
                ]
            }),
        };

        let diff = codex_build_diff("worker", "thread_123", &codex_thread, None, false);
        assert_eq!(
            diff["artifactEnvelope"],
            serde_json::json!({
                "schemaVersion": 1,
                "kind": "diff",
                "sourceKind": "codex_app_server.diff",
                "targetId": "worker",
                "rawPayload": false
            })
        );
        assert_eq!(diff["diff"]["itemCount"], 2);
        assert_eq!(diff["diff"]["items"][0]["turnId"], "turn_1");
        assert_eq!(diff["diff"]["items"][0]["path"], "src/lib.rs");
        assert_eq!(diff["diff"]["items"][1]["path"], "src/main.rs");
        assert!(diff["diff"]["items"][0].get("raw").is_none());
    }

    #[test]
    fn mcp_error_response_classifies_codex_recovery_errors() {
        let cases = [
            (
                "codex app-server binary `missing` was not found; install the Codex CLI",
                "missing_codex_binary",
            ),
            (
                "no persisted Codex app-server state at .agentswarm/codex-app-server.json",
                "missing_codex_state",
            ),
            (
                "send without waitMs requires a persisted --sock app-server connection",
                "missing_codex_socket",
            ),
            (
                "creating a worker without an initial prompt requires a persisted --sock app-server; ephemeral app-server workers do not have a resumable rollout until a turn is recorded",
                "non_resumable_codex_worker",
            ),
            ("unsupported MCP method: nope", "unsupported"),
        ];

        for (message, category) in cases {
            let response = mcp_error_response(serde_json::json!(1), -32000, message);
            assert_eq!(response["error"]["message"], message);
            assert_eq!(response["error"]["data"]["category"], category);
            assert!(
                !response["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("os error 2")
            );
        }
    }

    #[test]
    fn parses_opencode_base_url_for_auto_start() {
        assert_eq!(
            parse_opencode_base_url("http://127.0.0.1:4096").unwrap(),
            ParsedOpenCodeBaseUrl {
                host: "127.0.0.1".to_string(),
                port: 4096,
            }
        );
        assert_eq!(
            parse_opencode_base_url("http://localhost:4100/api").unwrap(),
            ParsedOpenCodeBaseUrl {
                host: "localhost".to_string(),
                port: 4100,
            }
        );
        assert!(parse_opencode_base_url("https://localhost:4100").is_err());
        assert!(parse_opencode_base_url("http://localhost").is_err());
    }

    #[tokio::test]
    async fn register_or_attach_rejects_alias_did_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let registry = agentswarm_registry::AgentRegistry::open(dir.path())
            .await
            .unwrap();
        let original = AgentIdentity::new("coder", "did:p2p:original", "original");
        let replacement = AgentIdentity::new("coder", "did:p2p:replacement", "replacement");
        let original_binding = agentswarm_registry::RuntimeBindingV1 {
            id: "binding_original".to_string(),
            agent_id: original.id.clone(),
            agent_did: original.did.clone(),
            harness: "opencode".to_string(),
            external_id: "session_original".to_string(),
            model: None,
            workspace: None,
            options: serde_json::Value::Null,
            last_active: None,
            workload: None,
            delegation: None,
            metadata: serde_json::Value::Null,
        };
        let replacement_binding = agentswarm_registry::RuntimeBindingV1 {
            id: "binding_replacement".to_string(),
            agent_id: replacement.id.clone(),
            agent_did: replacement.did.clone(),
            harness: "opencode".to_string(),
            external_id: "session_replacement".to_string(),
            model: None,
            workspace: None,
            options: serde_json::Value::Null,
            last_active: None,
            workload: None,
            delegation: None,
            metadata: serde_json::Value::Null,
        };
        let mut report = MigrationReport::default();

        register_or_attach(&registry, "coder", &original, original_binding, &mut report)
            .await
            .unwrap();

        let result = register_or_attach(
            &registry,
            "coder",
            &replacement,
            replacement_binding,
            &mut report,
        )
        .await;
        assert!(result.is_err());

        let fetched = registry.get_agent("coder").await.unwrap().expect("present");
        assert_eq!(fetched.identity.did, "did:p2p:original");
        assert_eq!(fetched.bindings.len(), 1);
        assert_eq!(fetched.bindings[0].external_id, "session_original");
    }

    #[tokio::test]
    async fn agent_repair_preview_reports_binding_identity_mismatch_without_mutating() {
        let dir = tempfile::tempdir().unwrap();
        let registry_args = AgentRegistryArgs {
            state_dir: dir.path().join("registry"),
        };
        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let identity = AgentIdentity::new("runtime-implementer", "did:p2p:runtime", "peer-runtime");
        registry
            .register_agent(
                "runtime-implementer",
                identity.clone(),
                agentswarm_registry::AgentPolicy::default(),
                agentswarm_registry::RuntimeBindingV1 {
                    id: "binding_stale".to_string(),
                    agent_id: "agent_stale".to_string(),
                    agent_did: "did:p2p:stale".to_string(),
                    harness: "opencode".to_string(),
                    external_id: "ses_runtime".to_string(),
                    model: None,
                    workspace: None,
                    options: serde_json::Value::Null,
                    last_active: None,
                    workload: None,
                    delegation: None,
                    metadata: serde_json::Value::Null,
                },
            )
            .await
            .unwrap();
        drop(registry);

        let preview = agent_repair_preview_value(&registry_args, "runtime-implementer")
            .await
            .unwrap();
        assert_eq!(preview["alias"], "runtime-implementer");
        assert_eq!(preview["mutated"], false);
        assert_eq!(preview["actionCount"], 1);
        assert_eq!(preview["actions"][0]["action"], "repairBindingIdentity");
        assert_eq!(preview["actions"][0]["currentAgentDid"], "did:p2p:stale");
        assert_eq!(preview["actions"][0]["expectedAgentDid"], "did:p2p:runtime");

        let registry = agentswarm_registry::AgentRegistry::open(&registry_args.state_dir)
            .await
            .unwrap();
        let fetched = registry
            .get_agent("runtime-implementer")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fetched.bindings[0].agent_id, "agent_stale");
        assert_eq!(fetched.bindings[0].agent_did, "did:p2p:stale");
    }
}
