use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use agentswarm_did::key_manager::KeyManager;
use agentswarm_did::method::DidMethod;
use agentswarm_runtime::claude_sdk::{ClaudeSdkAdapter, ClaudeSdkConfig};
use agentswarm_runtime::codex_app_server::{
    CodexAppServerAdapter, CodexAppServerClient, CodexAppServerSpawnOptions, CodexThread,
    CodexThreadOpenOptions, CodexThreadStartParams, CodexTurnOverrides,
};
use agentswarm_runtime::harness::{
    AgentMessage, HarnessAdapter, ModelRef as HarnessModelRef, SendOptions, SpawnSpec, TeamSpec,
};
use agentswarm_runtime::identity::{AgentIdentity, RuntimeBinding, RuntimeBindingKind};
use agentswarm_runtime::opencode::{
    OpenCodeClient, OpenCodeCreateSession, OpenCodeEventStream, OpenCodeModelRef, OpenCodePrompt,
};
use agentswarm_runtime::pi::{PiAdapter, PiConfig};
use anyhow::Context;
use clap::{Args, Parser, Subcommand};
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
    },
    /// Start an agent node
    Run {
        /// Path to agent configuration file
        #[arg(short, long, default_value = "agent.toml")]
        config: PathBuf,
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
    state: CodexAppServerStateArgs,
    #[command(flatten)]
    process: CodexAppServerProcessArgs,
    #[command(flatten)]
    opencode: OpenCodeMcpConfigArgs,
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
        } => {
            let dir = dir.unwrap_or_else(|| PathBuf::from(&name));
            init_agent(&name, &dir, provider, model).await?;
        }
        Command::Run { config } => {
            run_node(&config).await?;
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
    }

    Ok(())
}

async fn init_agent(
    name: &str,
    dir: &std::path::Path,
    provider: Option<String>,
    model: Option<String>,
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
    config.storage.key_path = Some(PathBuf::from("keys").join("did.pem"));
    config.storage.db_path = Some(PathBuf::from("data").join("tasks.db"));

    let config_path = dir.join("agent.toml");
    config.to_file(&config_path)?;
    println!("Created configuration: {}", config_path.display());

    // Generate DID key in the agent directory.
    let key_path = dir.join("keys").join("did.pem");
    let key_manager = node::load_or_create_key_manager(
        &config::StorageConfig {
            key_path: Some(key_path.clone()),
            key_backend: config::KeyBackend::File,
            ..Default::default()
        },
        name,
    )
    .await?;
    let did = agentswarm_did::method::DidP2p::new().create(key_manager.keypair()?)?;
    println!("Generated DID: {did}");
    println!("Saved key: {}", key_path.display());

    println!("\nTo start your agent, run:");
    println!("  agentswarm run --config {}", config_path.display());

    Ok(())
}

async fn run_node(config_path: &std::path::Path) -> anyhow::Result<()> {
    // Initialize tracing.
    let config = NodeConfig::from_file(config_path)?;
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
        "agent": opencode_agent_summary(&agent_name, &stored),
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
    client.prompt_async(session_id, prompt).await?;
    if let Some(events) = events.as_mut() {
        Ok(Some(
            stream_opencode_events(
                events,
                session_id,
                request.stream_timeout,
                request.raw_events,
                request.print_stream,
            )
            .await?,
        ))
    } else {
        Ok(None)
    }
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
            let adapter = CodexAppServerAdapter::new(client);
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
        .register_agent(&args.alias, identity.clone(), policy, binding.clone())
        .await
        .map_err(|e| anyhow::anyhow!("register: {e}"))?;

    print_json(&serde_json::json!({
        "alias": args.alias,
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
    match registry.get_agent(alias).await {
        Ok(Some(existing)) => {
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
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": error.to_string(),
        },
    })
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
                    "name": "agentswarm-codex-app-server",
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
        "agents.list" => codex_list_value(&args.state.state).await,
        "agents.spawn" => {
            let tool_args = serde_json::from_value::<CodexMcpSpawnArgs>(arguments)?;
            codex_spawn_value(&args.state.state, &args.process, tool_args).await
        }
        "agents.send" => {
            let tool_args = serde_json::from_value::<CodexMcpSendArgs>(arguments)?;
            codex_send_value(&args.state.state, &args.process, tool_args).await
        }
        "agents.wait" => {
            let tool_args = serde_json::from_value::<CodexMcpWaitArgs>(arguments)?;
            codex_wait_value(&args.state.state, &args.process, tool_args).await
        }
        "agents.catchup" => {
            let tool_args = serde_json::from_value::<CodexMcpCatchupArgs>(arguments)?;
            codex_catchup_value(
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
            opencode_mcp_list_value(&args.opencode, tool_args).await
        }
        "opencode.delegate" => {
            let tool_args = serde_json::from_value::<OpenCodeMcpDelegateArgs>(arguments)?;
            opencode_mcp_delegate_value(&args.opencode, tool_args).await
        }
        "opencode.wait" => {
            let tool_args = serde_json::from_value::<OpenCodeMcpTargetArgs>(arguments)?;
            opencode_mcp_wait_value(&args.opencode, tool_args).await
        }
        "opencode.transcript" => {
            let tool_args = serde_json::from_value::<OpenCodeMcpReadArgs>(arguments)?;
            opencode_mcp_transcript_value(&args.opencode, tool_args).await
        }
        "opencode.trace" => {
            let tool_args = serde_json::from_value::<OpenCodeMcpReadArgs>(arguments)?;
            opencode_mcp_trace_value(&args.opencode, tool_args).await
        }
        "opencode.diff" => {
            let tool_args = serde_json::from_value::<OpenCodeMcpDiffArgs>(arguments)?;
            opencode_mcp_diff_value(&args.opencode, tool_args).await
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
            "name": "agents.list",
            "description": "List persisted AgentSwarm Codex agents and their runtime handles.",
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
                    "includeReasoning": {"type": "boolean"},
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
    let catchup = codex_catchup_value(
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
    let transcript = codex_transcript_value(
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
    let trace = codex_trace_value(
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

            let adapter = PiAdapter::new(config);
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

            let adapter = ClaudeSdkAdapter::spawn(config).await?;
            run_harness_round_trip(&adapter, harness, "claude_sdk").await
        }
    }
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

async fn codex_list_value(state_path: &Path) -> anyhow::Result<serde_json::Value> {
    let session = load_codex_session(state_path).await?;
    let agents = std::iter::once(("team", &session.team))
        .chain(
            session
                .agents
                .iter()
                .map(|(name, stored)| (name.as_str(), stored)),
        )
        .map(|(alias, stored)| codex_agent_summary(alias, stored))
        .collect::<Vec<_>>();

    Ok(serde_json::json!({
        "state": state_path,
        "session": {
            "name": session.name,
            "workspace": session.workspace,
            "socket": session.socket,
        },
        "agents": agents,
    }))
}

async fn codex_spawn_value(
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
    Ok(serde_json::json!({
        "state": state_path,
        "agent": summary,
        "turnHandle": send.as_ref().map(|send| codex_turn_handle(&args.name, &send.turn_id)),
        "send": send,
        "catchup": catchup,
    }))
}

async fn codex_send_value(
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    args: CodexMcpSendArgs,
) -> anyhow::Result<serde_json::Value> {
    let mut session = load_codex_session(state_path).await?;
    if !has_persistent_codex_socket(process, &session) && args.wait_ms.is_none() {
        anyhow::bail!("send without waitMs requires a persisted sock app-server connection");
    }

    let target_label = codex_normalize_target(Some(&args.target));
    let target = codex_target_thread(&session, Some(&target_label))?;
    let thread_id = target.thread_id().to_string();
    let previous_turn_id = target.last_turn_id.clone();
    let cursor_before = target.observation.clone();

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
    codex_target_thread_mut(&mut session, &target_label)?.last_turn_id = Some(send.turn_id.clone());

    let thread = client.thread_read(&thread_id, true).await?;
    let (catchup, cursor_after) = codex_build_catchup_result(
        &target_label,
        &thread_id,
        &thread,
        &cursor_before,
        args.include_raw,
    );
    if args.update_cursor {
        codex_target_thread_mut(&mut session, &target_label)?.observation = cursor_after;
    }
    save_codex_session(state_path, &session)?;

    Ok(serde_json::json!({
        "state": state_path,
        "target": target_label,
        "threadId": thread_id,
        "runtimeHandle": codex_runtime_handle(&thread_id),
        "turnId": send.turn_id,
        "turnHandle": codex_turn_handle(&target_label, &send.turn_id),
        "send": send,
        "catchup": catchup,
    }))
}

async fn codex_wait_value(
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    args: CodexMcpWaitArgs,
) -> anyhow::Result<serde_json::Value> {
    let mut session = load_codex_session(state_path).await?;
    let target_label = codex_normalize_target(args.target.as_deref());
    let target = codex_target_thread(&session, Some(&target_label))?;
    let turn_id = args
        .turn_id
        .clone()
        .or_else(|| target.last_turn_id.clone())
        .ok_or_else(|| anyhow::anyhow!("no turnId supplied and target has no lastTurnId"))?;
    let thread_id = target.thread_id().to_string();
    let cursor_before = target.observation.clone();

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
    if args.update_cursor {
        codex_target_thread_mut(&mut session, &target_label)?.observation = cursor_after;
    }
    save_codex_session(state_path, &session)?;

    Ok(serde_json::json!({
        "state": state_path,
        "target": target_label,
        "threadId": thread_id,
        "runtimeHandle": codex_runtime_handle(&thread_id),
        "turnId": turn_id,
        "turnHandle": codex_turn_handle(&target_label, &turn_id),
        "wait": wait,
        "catchup": catchup,
    }))
}

async fn codex_catchup_value(
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    target: Option<&str>,
    update_cursor: bool,
    include_raw: bool,
) -> anyhow::Result<serde_json::Value> {
    let mut session = load_codex_session(state_path).await?;
    let target_label = codex_normalize_target(target);
    let stored = codex_target_thread(&session, Some(&target_label))?;
    let thread_id = stored.thread_id().to_string();
    let cursor_before = stored.observation.clone();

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
    if update_cursor {
        codex_target_thread_mut(&mut session, &target_label)?.observation = cursor_after;
        save_codex_session(state_path, &session)?;
    }
    Ok(catchup)
}

async fn codex_transcript_value(
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    target: Option<&str>,
    turn_id: Option<&str>,
    include_raw: bool,
) -> anyhow::Result<serde_json::Value> {
    let (_session, target_label, thread_id, thread) =
        codex_read_target_thread(state_path, process, target, true).await?;
    Ok(codex_build_transcript(
        &target_label,
        &thread_id,
        &thread,
        turn_id,
        include_raw,
    ))
}

async fn codex_trace_value(
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    target: Option<&str>,
    turn_id: Option<&str>,
    include_raw: bool,
) -> anyhow::Result<serde_json::Value> {
    let (_session, target_label, thread_id, thread) =
        codex_read_target_thread(state_path, process, target, true).await?;
    Ok(codex_build_trace(
        &target_label,
        &thread_id,
        &thread,
        turn_id,
        include_raw,
    ))
}

async fn opencode_mcp_list_value(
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
    let agents = std::iter::once(("team", &session.team))
        .chain(
            session
                .agents
                .iter()
                .map(|(name, stored)| (name.as_str(), stored)),
        )
        .map(|(alias, stored)| {
            if args.include_details {
                opencode_agent_summary(alias, stored)
            } else {
                opencode_agent_brief(alias, stored)
            }
        })
        .collect::<Vec<_>>();
    let mut result = serde_json::json!({
        "mcpText": format!("{} OpenCode agent(s): {}.", agents.len(), agents.iter().filter_map(|agent| agent.get("alias").and_then(serde_json::Value::as_str)).collect::<Vec<_>>().join(", ")),
        "state": &config.state_path,
        "session": {
            "name": session.name,
            "workspace": session.workspace,
            "baseUrl": session.base_url,
        },
        "agents": agents,
    });
    if args.include_raw
        && let Some(object) = result.as_object_mut()
    {
        object.insert("rawSession".to_string(), serde_json::to_value(&session)?);
    }
    Ok(result)
}

async fn opencode_mcp_delegate_value(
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
    } else {
        format!(
            "OpenCode delegate `{}` queued. Session: {}. Use opencode.wait or opencode.transcript with target `{}`.",
            target_name,
            result
                .get("sessionID")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown"),
            target_name
        )
    };
    let agent = result
        .get("agent")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let stream = result
        .get("stream")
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
        "stream": {
            "completed": stream.get("completed").cloned().unwrap_or(serde_json::Value::Null),
            "userMessageId": stream.get("userMessageId").cloned().unwrap_or(serde_json::Value::Null),
            "assistantMessageId": stream.get("assistantMessageId").cloned().unwrap_or(serde_json::Value::Null),
        },
    });
    if include_raw && let Some(object) = compact.as_object_mut() {
        object.insert("rawDelegate".to_string(), result);
    }
    Ok(compact)
}

async fn opencode_mcp_wait_value(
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
    let (target, session_id) = opencode_resolve_mcp_target(session.as_ref(), Some(&args.target))?;
    let wait = wait_for_opencode_session(
        &client,
        &session_id,
        Duration::from_secs(args.timeout_seconds.min(MAX_MCP_WAIT_TIMEOUT_SECONDS)),
    )
    .await?;
    let transcript = if args.include_transcript {
        let directory = opencode_stream_directory(None, session.as_ref())?;
        let messages = client
            .messages(&session_id, Some(&directory), args.limit)
            .await?;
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
        "wait": wait,
        "transcript": transcript,
    }))
}

async fn opencode_mcp_transcript_value(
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
    let (target, session_id) =
        opencode_resolve_mcp_target(session.as_ref(), args.target.as_deref())?;
    let directory = opencode_stream_directory(None, session.as_ref())?;
    let messages = client
        .messages(&session_id, Some(&directory), args.limit)
        .await?;
    Ok(opencode_build_transcript(
        &target,
        &session_id,
        &messages,
        args.include_reasoning,
        args.include_raw,
    ))
}

async fn opencode_mcp_trace_value(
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
    let (target, session_id) =
        opencode_resolve_mcp_target(session.as_ref(), args.target.as_deref())?;
    let directory = opencode_stream_directory(None, session.as_ref())?;
    let messages = client
        .messages(&session_id, Some(&directory), args.limit)
        .await?;
    Ok(opencode_build_trace(
        &target,
        &session_id,
        &messages,
        args.include_raw,
    ))
}

async fn opencode_mcp_diff_value(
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
    let (target, session_id) = opencode_resolve_mcp_target(session.as_ref(), Some(&args.target))?;
    let diff = client.diff(&session_id, args.message_id.as_deref()).await?;
    Ok(serde_json::json!({
        "mcpText": format!("Fetched OpenCode diff for `{target}`. Full diff is in structuredContent."),
        "state": &config.state_path,
        "target": target,
        "sessionID": session_id,
        "runtimeHandle": opencode_runtime_handle(&session_id),
        "diff": diff,
    }))
}

async fn codex_read_target_thread(
    state_path: &Path,
    process: &CodexAppServerProcessArgs,
    target: Option<&str>,
    include_turns: bool,
) -> anyhow::Result<(CodexAppServerSession, String, String, CodexThread)> {
    let session = load_codex_session(state_path).await?;
    let target_label = codex_normalize_target(target);
    let thread_id = codex_target_thread(&session, Some(&target_label))?
        .thread_id()
        .to_string();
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

fn opencode_agent_brief(alias: &str, stored: &StoredOpenCodeAgent) -> serde_json::Value {
    let session_id = stored.session_id();
    serde_json::json!({
        "alias": alias,
        "agentHandle": stored.identity.did,
        "runtimeHandle": opencode_runtime_handle(session_id),
        "sessionID": session_id,
        "title": stored.title,
        "agent": stored.agent,
        "model": stored.model,
        "lastUserMessageId": stored.last_user_message_id,
        "lastUserMessageHandle": stored.last_user_message_id.as_ref().map(|message_id| opencode_message_handle(alias, message_id)),
        "lastAssistantMessageId": stored.last_assistant_message_id,
        "lastAssistantMessageHandle": stored.last_assistant_message_id.as_ref().map(|message_id| opencode_message_handle(alias, message_id)),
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
        "lastUserMessageId": summary.get("lastUserMessageId").cloned().unwrap_or(serde_json::Value::Null),
        "lastUserMessageHandle": summary.get("lastUserMessageHandle").cloned().unwrap_or(serde_json::Value::Null),
        "lastAssistantMessageId": summary.get("lastAssistantMessageId").cloned().unwrap_or(serde_json::Value::Null),
        "lastAssistantMessageHandle": summary.get("lastAssistantMessageHandle").cloned().unwrap_or(serde_json::Value::Null),
    })
}

fn opencode_agent_summary(alias: &str, stored: &StoredOpenCodeAgent) -> serde_json::Value {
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
        "lastUserMessageId": stored.last_user_message_id,
        "lastUserMessageHandle": stored.last_user_message_id.as_ref().map(|message_id| opencode_message_handle(alias, message_id)),
        "lastAssistantMessageId": stored.last_assistant_message_id,
        "lastAssistantMessageHandle": stored.last_assistant_message_id.as_ref().map(|message_id| opencode_message_handle(alias, message_id)),
    })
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
        .as_array()
        .map(|items| items.as_slice())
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
    serde_json::json!({
        "mcpText": format!(
            "OpenCode `{target}` transcript: {} visible message(s), latest assistant text {} char(s).",
            message_entries.len(),
            latest_assistant_text.as_ref().map(|text| text.chars().count()).unwrap_or(0)
        ),
        "target": target,
        "sessionID": session_id,
        "runtimeHandle": opencode_runtime_handle(session_id),
        "latestAssistantText": latest_assistant_text,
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
        .as_array()
        .map(|items| items.as_slice())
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
        "messages": message_entries,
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
    messages.as_array()?.iter().rev().find_map(|message| {
        let info = opencode_message_info(message);
        if info.get("role").and_then(serde_json::Value::as_str) != Some("assistant") {
            return None;
        }
        let text = message
            .get("parts")
            .and_then(serde_json::Value::as_array)?
            .iter()
            .filter(|part| opencode_part_kind(part) == "text")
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
        "turnId": turn_id_filter,
        "threadStatus": thread.raw.get("status").cloned().unwrap_or(serde_json::Value::Null),
        "turns": turns,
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

fn codex_find_string(item: &serde_json::Value, keys: &[&str]) -> Option<String> {
    codex_find_string_inner(item, keys, 0)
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
    let raw = std::fs::read_to_string(path)?;
    let file: CodexAppServerSessionFile = serde_json::from_str(&raw)?;
    codex_session_from_file(path, file).await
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
    session
        .agents
        .get_mut(target)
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
}
