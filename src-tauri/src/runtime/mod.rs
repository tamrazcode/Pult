//! AgentRuntime (В§4.4): run orchestration, permission policy, event fan-out
//! (persist + emit to the UI), and the fs sandbox for client callbacks.
//!
//! M1 simplifications (DEVLOG): one ACP connection per RUN (spawn on dispatch,
//! kill on finish вЂ” the mock agent is single-session; pooling lands in M6);
//! supervised permission policy only (auto modes + tests land in M3); one
//! implicit workspace project (projects UI comes later).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::OptionalExtension;
use serde::Serialize;
use tokio::sync::mpsc;

use crate::drivers::acp::ClientRequest;
use crate::drivers::AgentConn;
use crate::events::{AgentCapsPayload, Event, EventKind, RunEventsPayload};
use crate::protocol::types::{
    AgentCapabilities, ConfigOptionValue, ElicitationAction, SessionConfigOption,
};
use crate::runtime::permissions::PermissionMode;
use crate::runtime::terminals::TerminalRegistry;
use crate::store::records::{QueueItem, RunRecord, ThreadRecord};
use crate::store::Store;

pub use approvals::{PermissionRequestPayload, RememberedPermission};
pub use elicitations::ElicitationRequestPayload;
pub use warmup::PreflightReport;

use elicitations::McpElicitationSender;
use turn_loop::{is_synthetic_instruction_title, session_config_value_valid};
use warmup::{looks_secret_env, mcp_stdio_binary, migrate_plaintext_env};

pub(crate) use sandbox_fs::safe_path;

#[cfg(test)]
use sandbox_fs::{read_file_sandboxed, write_file_sandboxed};
#[cfg(test)]
use turn_loop::{config_apply_order, handle_terminal_create, prompt_content, InstructionState};
#[cfg(test)]
use warmup::{merged_env, move_plaintext_env, nested_session_env, prepare_shadow_home, KillOnDrop};

/// Automatic checkpoint refs kept per thread; older refs are pruned after a
/// successful capture so a long thread cannot grow its repo forever.
const CHECKPOINT_REFS_PER_THREAD: usize = 32;

/// Event fan-out seam: the production sink is the Tauri app handle; tests
/// record emissions in memory. Payloads are serialized once here. `notify`
/// posts an OS notification when the window is unfocused (В§5.5); the focus
/// check lives in the sink implementation.
pub trait EventSink: Send + Sync + 'static {
    fn emit(&self, event: &str, payload: serde_json::Value) -> Result<(), String>;
    fn notify(&self, title: &str, body: &str);
    /// In-memory turn telemetry (not persisted).
    fn emit_run_timing(&self, _timing: &crate::events::RunTiming) {}
}

impl<R: tauri::Runtime> EventSink for tauri::AppHandle<R> {
    fn emit(&self, event: &str, payload: serde_json::Value) -> Result<(), String> {
        tauri::Emitter::emit(self, event, payload).map_err(|e| e.to_string())
    }

    fn emit_run_timing(&self, timing: &crate::events::RunTiming) {
        let _ = tauri::Emitter::emit(self, "run:timing", timing);
    }

    fn notify(&self, title: &str, body: &str) {
        use tauri::Manager;
        use tauri_plugin_notification::NotificationExt;
        let Some(window) = self.get_webview_window("main") else {
            return;
        };
        // Only bother the user when the window is not focused.
        if window.is_focused().unwrap_or(true) {
            return;
        }
        let _ = window
            .notification()
            .builder()
            .title(title)
            .body(body)
            .show();
    }
}

/// Per-thread session config picks, keyed by config option id.
pub type DesiredConfigMap = HashMap<String, ConfigOptionValue>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceInfo {
    pub id: String,
    pub display_name: String,
    /// Disabled providers stay configured but never spawn (T3-style toggle).
    pub enabled: bool,
    pub driver: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    /// Secret env names with `hasValue` + mask; raw values never cross IPC.
    pub secret_env: Vec<SecretEnvMeta>,
    /// Provider config directory shown in Settings.
    pub home_path: Option<String>,
    pub shadow_home_path: Option<String>,
    pub status: String,
    /// From the last initialize this instance answered: images in prompts.
    pub prompt_image: bool,
    /// From the last initialize: `session/load` supported (resume path).
    pub load_session: bool,
    /// From the last initialize: `_session/steering` advertised.
    pub steering_supported: bool,
    /// Session modes the agent advertised (M6 picker; empty until known).
    pub modes: Vec<crate::protocol::types::SessionMode>,
    /// Session config options (model, thought level, toggles) from the cache.
    pub config_options: Vec<SessionConfigOption>,
    /// Auth methods advertised at the last handshake.
    pub auth_methods: Vec<crate::protocol::types::AuthMethod>,
    /// A hint explaining why the agent still needs sign-in.
    pub auth_hint: Option<String>,
}

/// Masked secret env entry shown in Settings.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretEnvMeta {
    pub key: String,
    pub has_value: bool,
    pub masked: Option<String>,
}

/// Capabilities observed during a run's handshake, cached per instance so the
/// UI can gate composer features before the first dispatch.
#[derive(Debug, Clone, PartialEq)]
struct CachedCaps {
    prompt_image: bool,
    load_session: bool,
    /// Live `_session/steering` advertised at the last handshake.
    steering_supported: bool,
    /// Session modes the agent advertised at the last handshake (M6 picker).
    modes: Vec<crate::protocol::types::SessionMode>,
    /// Session config options from the last handshake or update.
    config_options: Vec<SessionConfigOption>,
    /// Auth state observed at the last preflight/handshake.
    auth_methods: Vec<crate::protocol::types::AuthMethod>,
    auth_required: bool,
    auth_hint: Option<String>,
}

impl CachedCaps {
    fn payload(&self, instance_id: &str) -> AgentCapsPayload {
        AgentCapsPayload {
            instance_id: instance_id.to_string(),
            prompt_image: self.prompt_image,
            load_session: self.load_session,
            steering_supported: self.steering_supported,
            modes: self.modes.clone(),
            config_options: self.config_options.clone(),
            auth_methods: self.auth_methods.clone(),
            auth_hint: self.auth_hint.clone(),
        }
    }
}

/// Result of the queue-aware send: either a fresh run or a queue slot.
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SendOutcome {
    pub run: Option<RunRecord>,
    pub queued: bool,
    pub queue_id: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct QueueUpdatedPayload {
    pub thread_id: String,
    pub items: Vec<QueueItem>,
}

/// What the UI (or the policy) answered for one surfaced client request.
#[derive(Debug, Clone)]
pub enum AnswerPayload {
    /// Permission option id, or None to cancel.
    Permission { option_id: Option<String> },
    /// Elicitation action + optional form content.
    Elicitation {
        action: ElicitationAction,
        content: Option<serde_json::Value>,
    },
    /// Live config option switch; applied by the run loop (single event writer).
    ConfigOption {
        config_id: String,
        value: ConfigOptionValue,
    },
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RunEventPayload {
    pub run_id: String,
    /// Owning thread, so a listener can place the run before `run:started`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    pub event: Event,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RunStartedPayload {
    pub run: RunRecord,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ThreadUpdatedPayload {
    pub thread: ThreadRecord,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ProcessEventPayload {
    pub instance_id: String,
    pub kind: String,
    pub detail: Option<String>,
}

struct RunState {
    conn: Arc<AgentConn>,
    session_id: String,
    /// Terminal ownership token for this live connection.
    owner_token: String,
    /// Which configured instance owns this run (diagnostics, M6).
    instance_id: String,
    /// Thread this run belongs to (run-event payloads carry it).
    thread_id: String,
    /// The agent advertised `_session/steering` for this session.
    steering_supported: bool,
}

/// Pre-initialized agent connection for the selected provider. `session/new`
/// still runs on first use, but the slow CLI startup + initialize are paid
/// while the user is reading the empty state instead of on the first send.
struct WarmConn {
    conn: Arc<AgentConn>,
    events_rx: mpsc::UnboundedReceiver<EventKind>,
    client_requests_rx: mpsc::UnboundedReceiver<ClientRequest>,
    init: crate::protocol::types::InitializeResult,
    root: PathBuf,
    spawn_sig: crate::runtime::pool::SpawnSig,
    created: std::time::Instant,
}

pub(crate) struct ResolvedSession {
    pub session_id: String,
    pub resumed: bool,
    /// The handshake advertised `_session/steering` for this session.
    pub steering_supported: bool,
    /// Bearer issued for this session's orchestrator MCP entry.
    pub mcp_token: Option<String>,
    /// Set when the UI history and the agent's context can no longer match.
    pub context_reset_reason: Option<String>,
    /// MCP configuration generation this session was opened under.
    pub mcp_generation: u64,
    pub handshake_ms: u64,
    pub session_ms: u64,
}

/// Clears the in-flight marker even when warmup fails or the app navigates on.
struct WarmGuard {
    runtime: Arc<AgentRuntime>,
    instance_id: String,
}

impl Drop for WarmGuard {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.runtime.inner.lock() {
            inner.warming.remove(&self.instance_id);
        }
    }
}

struct Inner {
    /// Active runs: run_id в†’ live connection/session.
    runs: HashMap<String, RunState>,
    /// Per-run queue the IPC layer pushes UI answers into.
    answer_queues: HashMap<String, mpsc::UnboundedSender<(String, AnswerPayload)>>,
    /// thread_id в†’ active run_id (В§4.2: at most one active run per thread).
    threads_working: HashMap<String, String>,
    /// Threads being deleted: no new runs and no queue drain while present.
    deleting_threads: std::collections::HashSet<String>,
    /// Runs whose Stop was pressed (grace timer or force kill in flight).
    cancelling_runs: std::collections::HashSet<String>,
    /// Surfaced requests the agent is still waiting for, keyed by
    /// (run_id, request_key). A late answer is rejected instead of looking
    /// accepted while the run loop silently drops it.
    pending_requests: std::collections::HashSet<(String, String)>,
    /// Full elicitation surfaces still awaiting an answer, for resync after a
    /// listener gap (the persisted transcript has no requestId).
    pending_elicitations: HashMap<(String, String), ElicitationRequestPayload>,
    /// MCP-originated `ask_user` waiters keyed by (run_id, request_id) -> (thread_id, tx).
    mcp_elicitations: HashMap<(String, String), (String, McpElicitationSender)>,
    /// Hidden wake/continuation runs: the agent may echo the prompt as a
    /// user_message_chunk; that echo must never become a visible bubble.
    hidden_runs: std::collections::HashSet<String>,
    /// instance_id в†’ capabilities observed at the last handshake.
    capabilities: HashMap<String, CachedCaps>,
    /// thread_id в†’ permission mode override (settings default otherwise).
    permission_modes: HashMap<String, PermissionMode>,
    /// Terminal callbacks registry (В§5.5); survives runs for M5 reattach.
    terminals: Arc<TerminalRegistry>,
    /// User-facing PTY terminals (M5 panel): ConPTY-backed, event-streamed.
    ptys: Arc<crate::runtime::ptys::PtyRegistry>,
    /// Pre-initialized agent processes (selected provider) ready for a session.
    warm: HashMap<String, WarmConn>,
    /// Bumped whenever an instance's config may have changed; a warmup that
    /// started on an older generation must not install its connection.
    warm_generations: HashMap<String, u64>,
    /// Providers whose warmup is currently in flight (no duplicate spawns).
    warming: std::collections::HashSet<String>,
    /// The agent matrix (В§4.5 config.toml instances; mock fallback).
    instances: Vec<crate::config::InstanceSpec>,
    /// Read/parse failure of config.toml; surfaced in Settings instead of
    /// looking like a normal empty install.
    config_error: Option<String>,
}

/// A direct child of an agent process that appeared during the run and may
/// outlive it. Best-effort: the OS tree cannot tell a background command from
/// an internal helper, so short exits are ignored and an active run wins.
/// OS helpers that ride along with console/webview children: they are never a
/// background command and must not wake the thread.
fn is_native_helper(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "conhost"
            | "conhost.exe"
            | "openconsole.exe"
            | "msedgewebview2.exe"
            | "wslhost.exe"
            | "opencode"
            | "opencode.exe"
            | "bun"
            | "bun.exe"
            | "pult-core.exe"
            | "pult.exe"
    )
}

#[derive(Clone)]
struct NativeWatch {
    thread_id: String,
    pid: u32,
    name: String,
    since: std::time::Instant,
}

pub struct AgentRuntime {
    store: Arc<Store>,
    sink: Arc<dyn EventSink>,
    inner: Mutex<Inner>,
    /// Serializes read→transform→write of the whole remembered-permissions
    /// JSON map: both mutations replace the map, so overlapping calls could
    /// resurrect a just-revoked grant. Never held across `inner`.
    remembered_permissions_lock: std::sync::Mutex<()>,
    /// Warm processes/sessions parked after a successful turn.
    pub pool: crate::runtime::pool::IdlePool,
    /// App-owned orchestration tools and task log.
    pub orchestrator: Arc<crate::orchestrator::engine::OrchestratorEngine>,
    /// Agent-started background shell jobs (in memory; the job object owns
    /// the child tree and a restart kills it).
    pub bg: Arc<crate::runtime::background::BackgroundJobs>,
    /// Bearer tokens for the orchestrator MCP server.
    pub mcp_registry: Arc<crate::orchestrator::McpTokenRegistry>,
    /// Bearer tokens for user MCP gateway endpoints, per ACP session.
    pub gateway_tokens: Arc<crate::mcp::gateway::GatewayTokens>,
    /// Loopback gateway for user MCP servers; set once at boot.
    pub gateway: std::sync::OnceLock<Arc<crate::mcp::gateway::McpGateway>>,
    /// Boot gate: runs dispatched before the MCP servers are up wait here.
    pub readiness: ReadinessGate,
    /// Bumped on any custom MCP config change; warm sessions from an older
    /// generation are discarded instead of serving a stale server list.
    pub mcp_generation: std::sync::atomic::AtomicU64,
    /// Direct children of the agent created during a turn; the ticker wakes
    /// idle threads when one exits.
    native_watches: std::sync::Mutex<Vec<NativeWatch>>,
    native_ticker_started: std::sync::atomic::AtomicBool,
}

/// One-shot boot gate. The window opens while the MCP gateway and the
/// orchestrator server start in the background; anything that needs those
/// servers waits on [`ReadinessGate::wait`] instead of racing a half-started
/// runtime. `mark_ready` is called on every startup outcome, success or not,
/// so a failed server can never wedge the app.
#[derive(Clone)]
pub struct ReadinessGate {
    ready: tokio::sync::watch::Sender<bool>,
}

impl ReadinessGate {
    fn new() -> Self {
        // Starts open: unit tests and headless runtimes never run the app
        // startup task. `lib.rs` closes it for the real window and reopens it
        // when both loopback servers have settled.
        let (ready, _) = tokio::sync::watch::channel(true);
        Self { ready }
    }

    /// Closes the gate while boot starts the MCP servers.
    pub fn defer(&self) {
        self.ready.send_replace(false);
    }

    pub fn mark_ready(&self) {
        // `send_replace` updates even when nobody is subscribed yet.
        self.ready.send_replace(true);
    }

    pub fn is_ready(&self) -> bool {
        *self.ready.borrow()
    }

    pub async fn wait(&self) {
        let mut receiver = self.ready.subscribe();
        if *receiver.borrow() {
            return;
        }
        let _ = receiver.wait_for(|ready| *ready).await;
    }
}

/// `canonicalize()` returns verbatim `\\?\C:\...` paths; agents validate cwd
/// and reject the prefix (opencode answers -32602 "cwd must be an absolute
/// path"). Strip it; UNC verbatim form maps back to `\\server\share`.
pub(crate) fn clean_verbatim(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    PathBuf::from(s.replace(r"\\?\", ""))
}

pub(crate) fn provider_secret_key(instance_id: &str, key: &str) -> String {
    format!("provider:{instance_id}:{key}")
}

/// Repository holding a thread's checkpoint refs: the recorded main repo for a
/// linked worktree (it survives the worktree removal), else its workspace.
pub(crate) fn checkpoint_repo(thread: &ThreadRecord) -> Option<PathBuf> {
    thread
        .main_repo
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            thread
                .workspace
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .map(PathBuf::from)
}

impl AgentRuntime {
    pub fn new(store: Arc<Store>, sink: Arc<dyn EventSink>) -> Self {
        // Runs live only as long as the process: threads left in a run-state
        // by a previous shutdown are orphans вЂ” make them drafts at boot.
        match store.reset_orphaned_run_states() {
            Ok(0) => {}
            Ok(n) => {
                tracing::info!(target: "pult::runtime", count = n, "reset orphaned run states at boot")
            }
            Err(err) => {
                tracing::warn!(target: "pult::runtime", error = %err, "orphaned run-state reset failed")
            }
        }
        let home = crate::pult_home();
        let (instances, config_error) = match crate::config::load_instances_checked(&home) {
            Ok(instances) => (migrate_plaintext_env(&store, instances), None),
            Err(err) => {
                tracing::error!(target: "pult::runtime", error = %err,
                    "config.toml could not be read; no agents are available until it is fixed");
                (Vec::new(), Some(err))
            }
        };
        let terminals = Arc::new(TerminalRegistry::default());
        let pool_terminals = Arc::clone(&terminals);
        let orchestrator = Arc::new(crate::orchestrator::engine::OrchestratorEngine::new(
            Arc::clone(&store),
        ));
        let mcp_registry = Arc::new(crate::orchestrator::McpTokenRegistry::new());
        let gateway_tokens = Arc::new(crate::mcp::gateway::GatewayTokens::new());
        Self {
            store,
            sink: Arc::clone(&sink),
            inner: Mutex::new(Inner {
                runs: HashMap::new(),
                answer_queues: HashMap::new(),
                threads_working: HashMap::new(),
                deleting_threads: std::collections::HashSet::new(),
                cancelling_runs: std::collections::HashSet::new(),
                pending_requests: std::collections::HashSet::new(),
                pending_elicitations: HashMap::new(),
                mcp_elicitations: HashMap::new(),
                hidden_runs: std::collections::HashSet::new(),
                capabilities: HashMap::new(),
                permission_modes: HashMap::new(),
                terminals,
                ptys: Arc::new(crate::runtime::ptys::PtyRegistry::new(sink)),
                warm: HashMap::new(),
                warm_generations: HashMap::new(),
                warming: std::collections::HashSet::new(),
                instances,
                config_error,
            }),
            remembered_permissions_lock: std::sync::Mutex::new(()),
            pool: crate::runtime::pool::IdlePool::with_terminals(pool_terminals)
                .with_mcp_registry(Arc::clone(&mcp_registry))
                .with_gateway_tokens(Arc::clone(&gateway_tokens)),
            orchestrator,
            bg: Arc::new(crate::runtime::background::BackgroundJobs::default()),
            mcp_registry,
            gateway_tokens,
            gateway: std::sync::OnceLock::new(),
            readiness: ReadinessGate::new(),
            mcp_generation: std::sync::atomic::AtomicU64::new(0),
            native_watches: std::sync::Mutex::new(Vec::new()),
            native_ticker_started: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Resolves once boot finished starting (or failed to start) the MCP
    /// servers. Every new run waits here so an early message still gets the
    /// orchestrator tools instead of a session without them.
    pub async fn ready(&self) {
        self.readiness.wait().await;
    }

    /// Connects the engine back to this runtime. Called once at boot, after
    /// the runtime is behind an `Arc`.
    pub fn attach_orchestrator(self: &Arc<Self>) {
        self.orchestrator.attach(self);
        self.terminals()
            .attach_wake(Arc::downgrade(&self.orchestrator));
    }

    /// Drops the upstream connection and every agent token after a custom MCP
    /// edit. Warm sessions are invalidated because their `session/new` already
    /// carried the old server list.
    pub async fn custom_mcp_changed(&self, server_id: &str) {
        self.bump_mcp_generation();
        if let Some(gateway) = self.gateway.get() {
            gateway.close_server(server_id).await;
        }
    }

    /// Generation-only invalidation for bulk changes (JSON import) that touch
    /// several servers at once.
    pub fn bump_mcp_generation(&self) {
        self.mcp_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.pool.invalidate_all();
    }

    /// User PTY terminal registry (M5 terminal panel).
    pub fn ptys(&self) -> Arc<crate::runtime::ptys::PtyRegistry> {
        Arc::clone(&self.inner.lock().expect("runtime lock poisoned").ptys)
    }

    /// ACP client terminals the agent runs through Pult.
    pub fn terminals(&self) -> Arc<TerminalRegistry> {
        Arc::clone(&self.inner.lock().expect("runtime lock poisoned").terminals)
    }

    /// Called at run finalize while the agent stays warm: record direct
    /// children created during the turn. A ticker wakes the idle thread when
    /// one exits. Best-effort: a native shell's output stays with the harness.
    pub fn watch_native_children(
        self: &Arc<Self>,
        thread_id: &str,
        agent_pid: u32,
        created_after_ms: i64,
    ) {
        let children = crate::processes::direct_children_since(agent_pid, created_after_ms);
        if children.is_empty() {
            return;
        }
        // A nested process of the agent binary (opencode/node) is the harness
        // itself, not the agent's background command.
        let root_name = crate::processes::process_name(agent_pid);
        let now = std::time::Instant::now();
        {
            let mut watches = self.native_watches.lock().expect("native watch lock");
            for (pid, name) in children {
                if pid == agent_pid
                    || is_native_helper(&name)
                    || root_name
                        .as_deref()
                        .is_some_and(|root| root.eq_ignore_ascii_case(&name))
                    || watches.iter().any(|watch| watch.pid == pid)
                {
                    continue;
                }
                watches.push(NativeWatch {
                    thread_id: thread_id.to_string(),
                    pid,
                    name,
                    since: now,
                });
            }
        }
        if !self
            .native_ticker_started
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let weak = Arc::downgrade(self);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    let Some(runtime) = weak.upgrade() else {
                        break;
                    };
                    runtime.tick_native_watches();
                }
            });
        }
    }

    fn tick_native_watches(self: &Arc<Self>) {
        let pids: Vec<u32> = self
            .native_watches
            .lock()
            .expect("native watch lock")
            .iter()
            .map(|watch| watch.pid)
            .collect();
        if pids.is_empty() {
            return;
        }
        let alive = crate::processes::live_pids(&pids);
        let now = std::time::Instant::now();
        let mut exited = Vec::new();
        {
            let mut watches = self.native_watches.lock().expect("native watch lock");
            watches.retain(|watch| {
                if now.duration_since(watch.since) > std::time::Duration::from_secs(2 * 60 * 60) {
                    return false;
                }
                if alive.contains(&watch.pid) {
                    return true;
                }
                // A helper that dies right at the turn boundary is not a
                // background command worth waking for.
                if now.duration_since(watch.since) >= std::time::Duration::from_secs(2) {
                    exited.push(watch.clone());
                }
                false
            });
        }
        for watch in exited {
            if self.active_run_for(&watch.thread_id).is_some() {
                continue; // the harness or a user turn already resumed it
            }
            if self
                .store
                .list_queue(&watch.thread_id)
                .map(|queue| !queue.is_empty())
                .unwrap_or(false)
            {
                continue;
            }
            self.orchestrator
                .wake_native_process(&watch.thread_id, &watch.name, watch.pid);
        }
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    /// Raw configured instances (update checks need command/args).
    pub fn instances_spec(&self) -> Vec<crate::config::InstanceSpec> {
        self.inner
            .lock()
            .expect("runtime lock poisoned")
            .instances
            .clone()
    }

    /// MCP servers for one ACP session: always the app-owned orchestrator,
    /// spoken over HTTP when the agent advertises it, else through the stdio
    /// bridge. The token is bound to this connection and revoked with it.
    pub fn mcp_servers_for(
        &self,
        thread_id: &str,
        instance_id: &str,
        owner_token: &str,
        http_capable: bool,
    ) -> (Vec<crate::protocol::types::McpServer>, Option<String>) {
        let Some(server) = self.orchestrator.server() else {
            return (Vec::new(), None);
        };
        let depth = self
            .store
            .get_thread(thread_id)
            .map(|thread| thread.depth.clamp(0, u8::MAX as i64) as u8)
            .unwrap_or(0);
        let scope = crate::orchestrator::McpScope {
            owner_token: owner_token.to_string(),
            thread_id: thread_id.to_string(),
            depth,
            can_orchestrate: depth < crate::orchestrator::instructions::MAX_DEPTH,
        };
        let token = self.mcp_registry.issue(scope);
        let entry = if http_capable {
            crate::protocol::types::McpServer::Http {
                extra: serde_json::json!({
                    "name": crate::orchestrator::ORCHESTRATOR_SERVER_NAME,
                    "url": server.url(),
                    "headers": [{
                        "name": "Authorization",
                        "value": format!("Bearer {token}")
                    }]
                }),
            }
        } else {
            let binary = std::env::var("PULT_MCP_STDIO_BIN")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .or_else(|| {
                    std::env::current_exe()
                        .ok()
                        .map(|path| path.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| "pult-core".to_string());
            crate::protocol::types::McpServer::Stdio {
                extra: serde_json::json!({
                    "name": crate::orchestrator::ORCHESTRATOR_SERVER_NAME,
                    "command": binary,
                    "args": ["mcp-stdio"],
                    "env": [
                        { "name": "PULT_MCP_URL", "value": server.url() },
                        { "name": "PULT_MCP_TOKEN", "value": token }
                    ]
                }),
            }
        };
        let mut servers = vec![entry];
        let Some(gateway) = self.gateway.get() else {
            return (servers, Some(token));
        };
        let thread = match self.store.get_thread(thread_id) {
            Ok(thread) => thread,
            Err(error) => {
                tracing::warn!(target: "pult::mcp", error = %error,
                    "custom MCP servers skipped: thread lookup failed");
                return (servers, Some(token));
            }
        };
        let resolved =
            match crate::mcp::resolve::resolve_for_thread(&self.store, &thread, instance_id) {
                Ok(resolved) => resolved,
                Err(error) => {
                    tracing::warn!(target: "pult::mcp", error = %error,
                        "custom MCP servers skipped: resolution failed");
                    return (servers, Some(token));
                }
            };
        let binary = mcp_stdio_binary();
        for custom in resolved {
            let endpoint = match gateway.endpoint_for(Some(owner_token), &custom.id) {
                Ok(endpoint) => endpoint,
                Err(error) => {
                    tracing::warn!(target: "pult::mcp", error = %error,
                        server = %custom.name, "custom MCP endpoint skipped");
                    continue;
                }
            };
            let entry = if http_capable {
                crate::protocol::types::McpServer::Http {
                    extra: serde_json::json!({
                        "name": custom.name,
                        "url": endpoint.url,
                        "headers": [{
                            "name": "Authorization",
                            "value": format!("Bearer {}", endpoint.token)
                        }]
                    }),
                }
            } else {
                crate::protocol::types::McpServer::Stdio {
                    extra: serde_json::json!({
                        "name": custom.name,
                        "command": binary,
                        "args": ["mcp-stdio", "--custom", custom.id],
                        "env": [
                            { "name": "PULT_MCP_URL", "value": endpoint.url },
                            { "name": "PULT_MCP_TOKEN", "value": endpoint.token }
                        ]
                    }),
                }
            };
            servers.push(entry);
        }
        (servers, Some(token))
    }

    /// Agent matrix projection (§4.3): configured instances + capabilities
    /// from the last handshake each completed (empty until the first run).
    pub fn instances(&self) -> Vec<InstanceInfo> {
        let inner = self.inner.lock().expect("runtime lock poisoned");
        inner
            .instances
            .iter()
            .map(|spec| {
                let caps = inner
                    .capabilities
                    .get(&spec.id)
                    .cloned()
                    .unwrap_or(CachedCaps {
                        prompt_image: false,
                        load_session: false,
                        steering_supported: false,
                        modes: Vec::new(),
                        config_options: Vec::new(),
                        auth_methods: Vec::new(),
                        auth_required: false,
                        auth_hint: None,
                    });
                InstanceInfo {
                    id: spec.id.clone(),
                    display_name: spec.display_name.clone(),
                    enabled: spec.enabled,
                    driver: spec.driver.clone(),
                    command: spec.command.clone(),
                    args: spec.args.clone(),
                    env: spec
                        .env
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    secret_env: spec
                        .secret_env_keys
                        .iter()
                        .map(|key| {
                            let full = provider_secret_key(&spec.id, key);
                            match self.store.get_secret(&full) {
                                Ok(Some(value)) => SecretEnvMeta {
                                    key: key.clone(),
                                    has_value: true,
                                    masked: Some(crate::mcp::secrets::mask_secret(&value)),
                                },
                                _ => SecretEnvMeta {
                                    key: key.clone(),
                                    has_value: false,
                                    masked: None,
                                },
                            }
                        })
                        .collect(),
                    home_path: spec.home_path.clone(),
                    shadow_home_path: spec.shadow_home_path.clone(),
                    status: if caps.auth_required {
                        "needs_auth".to_string()
                    } else {
                        "stopped".to_string()
                    },
                    prompt_image: caps.prompt_image,
                    load_session: caps.load_session,
                    steering_supported: caps.steering_supported,
                    modes: caps.modes,
                    config_options: caps.config_options,
                    auth_methods: caps.auth_methods,
                    auth_hint: caps.auth_hint,
                }
            })
            .collect()
    }

    /// Test seam: swap the registry without writing `config.toml`.
    #[cfg(test)]
    pub fn set_instances_in_memory(&self, specs: Vec<crate::config::InstanceSpec>) {
        self.inner.lock().expect("runtime lock poisoned").instances = specs;
    }

    /// Rewrites the agent matrix (settings UI save): validates ids, writes
    /// config.toml, and swaps the live registry.
    pub fn set_instances(
        &self,
        specs: Vec<crate::config::InstanceSpec>,
    ) -> Result<(), crate::PultError> {
        let previous = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            inner.instances.clone()
        };
        let mut cleaned = Vec::with_capacity(specs.len());
        for mut spec in specs {
            if spec.id.trim().is_empty() {
                return Err(crate::PultError::with_code(
                    "provider.invalid_id",
                    "instance id must not be empty",
                ));
            }
            if spec.driver != "acp" && spec.driver != "mock" && spec.driver != "pi_rpc" {
                return Err(crate::PultError::internal(format!(
                    "unknown driver {:?} (acp | pi_rpc | mock)",
                    spec.driver
                )));
            }
            if (spec.driver == "acp" || spec.driver == "pi_rpc") && spec.command.trim().is_empty() {
                return Err(crate::PultError::internal(format!(
                    "instance {:?} needs a command",
                    spec.id
                )));
            }
            if spec.driver == "pi_rpc" {
                crate::drivers::pi_rpc::validate_launch_args(&spec.args)
                    .map_err(crate::PultError::internal)?;
            }
            // Secret values move to the vault before config.toml is written;
            // only names stay in the file.
            for key in spec.env.keys().cloned().collect::<Vec<_>>() {
                if looks_secret_env(&key) && !spec.secret_env_keys.contains(&key) {
                    spec.secret_env_keys.push(key);
                }
            }
            let mut keys = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for raw in std::mem::take(&mut spec.secret_env_keys) {
                let key = raw.trim().to_string();
                if key.is_empty() {
                    continue;
                }
                if key.chars().any(|c| c.is_control() || c == '=') {
                    return Err(crate::PultError::with_code(
                        "provider.invalid_secret_key",
                        format!("invalid secret env name {key:?}"),
                    ));
                }
                if !seen.insert(key.clone()) {
                    continue;
                }
                if let Some(value) = spec.env.remove(&key) {
                    if !value.is_empty() {
                        self.store
                            .set_secret(&provider_secret_key(&spec.id, &key), &value)?;
                    }
                }
                keys.push(key);
            }
            spec.secret_env_keys = keys;
            if let Some(old) = previous.iter().find(|old| old.id == spec.id) {
                for key in &old.secret_env_keys {
                    if !spec.secret_env_keys.contains(key) {
                        let _ = self
                            .store
                            .delete_secret(&provider_secret_key(&spec.id, key));
                    }
                }
            }
            cleaned.push(spec);
        }
        for old in &previous {
            if !cleaned.iter().any(|spec| spec.id == old.id) {
                let _ = self
                    .store
                    .delete_secrets_with_prefix(&format!("provider:{}:", old.id));
                let _ = self.store.delete_provider_model_prefs(&old.id);
            }
        }
        crate::config::save_instances(&crate::pult_home(), &cleaned)?;
        // Warm processes are stale for every removed or saved instance.
        let mut affected_ids: Vec<String> = previous.iter().map(|spec| spec.id.clone()).collect();
        affected_ids.extend(cleaned.iter().map(|spec| spec.id.clone()));
        affected_ids.sort();
        affected_ids.dedup();
        for id in &affected_ids {
            self.pool.invalidate_instance(id);
        }
        let stale_warm: Vec<Arc<AgentConn>> = {
            let mut inner = self.inner.lock().expect("runtime lock poisoned");
            inner.instances = cleaned;
            // A successful save replaces the broken file we complained about.
            inner.config_error = None;
            let mut stale = Vec::new();
            for id in &affected_ids {
                *inner.warm_generations.entry(id.clone()).or_insert(0) += 1;
                if let Some(warm) = inner.warm.remove(id) {
                    stale.push(warm.conn);
                }
            }
            stale
        };
        for conn in stale_warm {
            conn.kill();
        }
        Ok(())
    }

    /// Last config.toml read/parse failure, if any (Settings banner).
    pub fn config_error(&self) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.config_error.clone())
    }

    /// Diagnostics (В§8 M6): last raw protocol frames from any live run of
    /// this instance; no live session в†’ typed error.
    pub fn diagnostics_frames(&self, instance_id: &str) -> Result<Vec<String>, crate::PultError> {
        let inner = self.inner.lock().expect("runtime lock poisoned");
        for state in inner.runs.values() {
            if state.instance_id == instance_id {
                return Ok(state.conn.diagnostics_frames());
            }
        }
        Err(crate::PultError::internal(format!(
            "no live session for {instance_id} вЂ” frames appear while a run is active"
        )))
    }

    /// Switches the session mode (В§5.4 session/set_mode). The choice is
    /// remembered even when no run is live (connection-per-run): the next
    /// dispatch applies it before its first prompt.
    pub fn set_mode(&self, thread_id: &str, mode_id: &str) -> Result<(), crate::PultError> {
        self.store.set_setting(
            &format!("thread_mode:{thread_id}"),
            &serde_json::Value::String(mode_id.to_string()),
        )?;
        let Some(run_id) = self.active_run_for(thread_id) else {
            return Ok(());
        };
        let (conn, session_id) = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            match inner.runs.get(&run_id) {
                Some(state) => (Arc::clone(&state.conn), state.session_id.clone()),
                None => {
                    return Err(crate::PultError::internal(format!(
                        "run {run_id} is not active"
                    )))
                }
            }
        };
        let mode_id = mode_id.to_string();
        // Sync commands run on the main thread вЂ” reach the reactor through a
        // handle instead of panicking outside the tokio context.
        let handle = tokio::runtime::Handle::try_current().map_err(|_| {
            crate::PultError::internal("no tokio runtime вЂ” cannot reach the agent process")
        })?;
        handle.spawn(async move {
            if let Err(err) = conn.set_mode(&session_id, &mode_id).await {
                tracing::warn!(target: "pult::runtime", error = %err, "set_mode failed");
            }
        });
        Ok(())
    }

    /// The mode the user picked for this thread, applied to the next run.
    pub fn desired_mode(&self, thread_id: &str) -> Option<String> {
        self.store
            .get_setting(&format!("thread_mode:{thread_id}"))
            .ok()
            .flatten()
            .and_then(|value| value.as_str().map(str::to_string))
    }

    /// Session config picks for this thread (model, thought level, toggles).
    pub fn desired_config(&self, thread_id: &str) -> DesiredConfigMap {
        self.store
            .get_setting(&format!("thread_config:{thread_id}"))
            .ok()
            .flatten()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default()
    }

    fn save_desired_config(
        &self,
        thread_id: &str,
        config: &DesiredConfigMap,
    ) -> Result<(), crate::PultError> {
        let value = serde_json::to_value(config)
            .map_err(|e| crate::PultError::store(format!("config encode: {e}")))?;
        self.store
            .set_setting(&format!("thread_config:{thread_id}"), &value)
    }

    /// Merges a draft's picks into a thread (first send from `/chat`).
    pub fn merge_desired_config(
        &self,
        thread_id: &str,
        patch: &DesiredConfigMap,
    ) -> Result<(), crate::PultError> {
        let mut config = self.desired_config(thread_id);
        config.extend(patch.clone());
        self.save_desired_config(thread_id, &config)
    }

    /// Applies a config option now (live run) and remembers it for the next
    /// run. The run loop is the single event writer, so a mid-run switch is
    /// queued to it instead of racing its sequence counter.
    pub async fn set_config_option(
        &self,
        thread_id: &str,
        config_id: &str,
        value: ConfigOptionValue,
    ) -> Result<(), crate::PultError> {
        let mut config = self.desired_config(thread_id);
        config.insert(config_id.to_string(), value.clone());
        self.save_desired_config(thread_id, &config)?;

        let Some(run_id) = self.active_run_for(thread_id) else {
            return Ok(());
        };
        let tx = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            inner.answer_queues.get(&run_id).cloned()
        };
        if let Some(tx) = tx {
            let _ = tx.send((
                config_id.to_string(),
                AnswerPayload::ConfigOption {
                    config_id: config_id.to_string(),
                    value,
                },
            ));
        }
        Ok(())
    }

    /// Pushes the thread's current queue to the UI ("queue:update").
    pub fn emit_queue_updated(&self, thread_id: &str) {
        let items = self.store.list_queue(thread_id).unwrap_or_default();
        self.emit(
            "queue:update",
            &QueueUpdatedPayload {
                thread_id: thread_id.to_string(),
                items,
            },
        );
    }

    /// A queued message could not start (bad/missing agent, workspace, DB).
    /// The row stays queued; the UI shows the reason and retries by its id.
    fn emit_queue_error(&self, thread_id: &str, queue_id: &str, message: &str) {
        self.emit(
            "queue:error",
            &serde_json::json!({
                "threadId": thread_id,
                "queueId": queue_id,
                "message": message,
            }),
        );
    }

    /// Remembers handshake capabilities per instance for composer gating and
    /// the M6 mode picker (modes come from the session handshake). An empty
    /// mode list preserves the previously cached one вЂ” resumes that carry no
    /// advertised list must not blind the picker.
    fn cache_capabilities(
        &self,
        instance_id: &str,
        caps: &AgentCapabilities,
        steering_supported: bool,
        modes: Vec<crate::protocol::types::SessionMode>,
        config_options: Vec<SessionConfigOption>,
    ) {
        let cached;
        let changed;
        {
            let mut inner = self.inner.lock().expect("runtime lock poisoned");
            let previous = inner.capabilities.get(instance_id).cloned();
            let modes = if modes.is_empty() {
                previous
                    .as_ref()
                    .map(|c| c.modes.clone())
                    .unwrap_or_default()
            } else {
                modes
            };
            let config_options = if config_options.is_empty() {
                previous
                    .as_ref()
                    .map(|c| c.config_options.clone())
                    .unwrap_or_default()
            } else {
                config_options
            };
            cached = CachedCaps {
                prompt_image: caps.prompt_capabilities.image,
                load_session: caps.load_session,
                steering_supported,
                modes,
                config_options,
                auth_methods: previous
                    .as_ref()
                    .map(|c| c.auth_methods.clone())
                    .unwrap_or_default(),
                auth_required: previous.as_ref().map(|c| c.auth_required).unwrap_or(false),
                auth_hint: previous.as_ref().and_then(|c| c.auth_hint.clone()),
            };
            changed = previous.as_ref() != Some(&cached);
            inner
                .capabilities
                .insert(instance_id.to_string(), cached.clone());
        }
        if changed {
            self.emit("agent:caps", &cached.payload(instance_id));
        }
    }

    /// Records the auth state observed at preflight/authenticate/session start.
    fn cache_auth_state(
        &self,
        instance_id: &str,
        auth_methods: Vec<crate::protocol::types::AuthMethod>,
        auth_required: bool,
        auth_hint: Option<String>,
    ) {
        let cached;
        let changed;
        {
            let mut inner = self.inner.lock().expect("runtime lock poisoned");
            let before = inner.capabilities.get(instance_id).cloned();
            let caps = inner
                .capabilities
                .entry(instance_id.to_string())
                .or_insert(CachedCaps {
                    prompt_image: false,
                    load_session: false,
                    steering_supported: false,
                    modes: Vec::new(),
                    config_options: Vec::new(),
                    auth_methods: Vec::new(),
                    auth_required: false,
                    auth_hint: None,
                });
            if !auth_methods.is_empty() {
                caps.auth_methods = auth_methods;
            } else {
                caps.auth_methods.clear();
            }
            caps.auth_required = auth_required;
            caps.auth_hint = auth_hint;
            cached = caps.clone();
            changed = before.as_ref() != Some(&cached);
        }
        if changed {
            self.emit("agent:caps", &cached.payload(instance_id));
        }
    }

    /// Ids advertised by the agent at the last handshake. `None` means the
    /// agent exposes no config options (or none are cached yet) and stale
    /// picks cannot be validated.
    fn config_option_ids(&self, instance_id: &str) -> Option<std::collections::HashSet<String>> {
        let inner = self.inner.lock().expect("runtime lock poisoned");
        inner.capabilities.get(instance_id).map(|caps| {
            caps.config_options
                .iter()
                .map(|option| option.id.clone())
                .collect()
        })
    }

    /// The last advertised option set, cloned so callers can validate without
    /// holding the runtime lock across awaits.
    fn config_options_for(&self, instance_id: &str) -> Option<Vec<SessionConfigOption>> {
        let inner = self.inner.lock().expect("runtime lock poisoned");
        inner
            .capabilities
            .get(instance_id)
            .map(|caps| caps.config_options.clone())
    }

    /// Keeps only persisted picks the newly selected provider advertises.
    /// No cached options means no safe judgement: leave the picks untouched
    /// so a pick made before the first handshake is never lost.
    pub fn clear_stale_provider_config(
        &self,
        thread_id: &str,
        instance_id: &str,
    ) -> Result<(), crate::PultError> {
        let Some(options) = self.config_options_for(instance_id) else {
            return Ok(());
        };
        let config = self.desired_config(thread_id);
        if config.is_empty() {
            return Ok(());
        }
        let filtered: DesiredConfigMap = config
            .iter()
            .filter(|(id, value)| session_config_value_valid(&options, id, value))
            .map(|(id, value)| (id.clone(), value.clone()))
            .collect();
        self.save_desired_config(thread_id, &filtered)
    }

    /// Applies the same advertised-value filter used by the run loop.
    fn filter_config_for_instance(
        &self,
        instance_id: &str,
        config: &DesiredConfigMap,
    ) -> DesiredConfigMap {
        match self.config_options_for(instance_id) {
            Some(options) => config
                .iter()
                .filter(|(id, value)| session_config_value_valid(&options, id, value))
                .map(|(id, value)| (id.clone(), value.clone()))
                .collect(),
            None => config.clone(),
        }
    }

    /// Replaces the cached config options from a `set_config_option` reply or
    /// a live `config_option_update`.
    fn update_cached_config_options(
        &self,
        instance_id: &str,
        config_options: Vec<SessionConfigOption>,
    ) {
        let cached = {
            let mut inner = self.inner.lock().expect("runtime lock poisoned");
            match inner.capabilities.get_mut(instance_id) {
                Some(caps) if caps.config_options != config_options => {
                    caps.config_options = config_options;
                    Some(caps.clone())
                }
                _ => None,
            }
        };
        if let Some(cached) = cached {
            self.emit("agent:caps", &cached.payload(instance_id));
        }
    }

    fn set_thread_status(&self, thread_id: &str, status: &str) -> Result<(), crate::PultError> {
        self.store.set_thread_status(thread_id, status)?;
        self.emit_thread_updated(thread_id);
        Ok(())
    }

    /// Pushes the current thread state to the UI ("thread:update").
    pub fn emit_thread_updated(&self, thread_id: &str) {
        if let Ok(thread) = self.store.get_thread(thread_id) {
            self.emit("thread:update", &ThreadUpdatedPayload { thread });
        }
    }

    /// Persistence/cache side effects of session-metadata events. Applied both
    /// in the live turn loop and when a session/load replay is drained.
    fn apply_session_metadata(&self, thread_id: &str, instance_id: &str, kind: &EventKind) {
        if let EventKind::ConfigOptions { options } = kind {
            self.update_cached_config_options(instance_id, options.clone());
        }
        // Agent-chosen session titles rename the thread live (session_info_update).
        // Adapters that auto-title from the first text block sometimes echo the
        // wire-only instruction block back; that is not a thread title.
        if let EventKind::SessionInfo { title: Some(title) } = kind {
            if !title.trim().is_empty() && !is_synthetic_instruction_title(title) {
                if let Err(err) = self.store.rename_thread(thread_id, title) {
                    tracing::warn!(target: "pult::runtime",
                        error = %err, "session title rename failed");
                }
                self.emit_thread_updated(thread_id);
            }
        }
    }

    /// Owning thread of a run: the live map answers while the run is up, the
    /// persisted row covers events emitted around teardown.
    fn thread_id_for_run(&self, run_id: &str) -> Option<String> {
        if let Ok(guard) = self.inner.lock() {
            if let Some(live) = guard.runs.get(run_id) {
                return Some(live.thread_id.clone());
            }
        }
        self.store
            .with_read_conn(|conn| {
                conn.query_row(
                    "SELECT thread_id FROM runs WHERE id = ?1",
                    [run_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| crate::PultError::store(format!("thread_id_for_run: {e}")))
            })
            .ok()
            .flatten()
    }

    fn emit_run_event(&self, run_id: &str, event: &Event) {
        self.emit(
            "run:event",
            &RunEventPayload {
                run_id: run_id.to_string(),
                thread_id: self.thread_id_for_run(run_id),
                event: event.clone(),
            },
        );
    }

    /// One IPC round-trip for a whole coalesced batch (streaming hot path).
    fn emit_run_events(&self, run_id: &str, events: &[Event]) {
        if events.is_empty() {
            return;
        }
        self.emit(
            "run:events",
            &RunEventsPayload {
                run_id: run_id.to_string(),
                thread_id: self.thread_id_for_run(run_id),
                events: events.to_vec(),
            },
        );
    }

    /// Single fan-out point: serialize + hand to the sink.
    pub(crate) fn emit(&self, event: &str, payload: &impl Serialize) {
        let value = serde_json::to_value(payload).unwrap_or(serde_json::Value::Null);
        let _ = self.sink.emit(event, value);
    }

    /// OS notification seam (the sink decides whether the window cares).
    fn sink_notify(&self, title: &str, body: &str) {
        self.sink.notify(title, body);
    }

    /// M1 workspace root: PULT_WORKSPACE override or ~/pult-workspace.
    fn workspace_root(&self) -> Result<PathBuf, crate::PultError> {
        let root = default_workspace_root();
        std::fs::create_dir_all(&root)
            .map_err(|e| crate::PultError::internal(format!("workspace root: {e}")))?;
        root.canonicalize()
            .map_err(|e| crate::PultError::internal(format!("workspace root: {e}")))
    }

    /// Global fallback root for callers that create threads before choosing
    /// a workspace (threads_create with worktree=true and no explicit dir).
    pub fn global_workspace_root(&self) -> Result<PathBuf, crate::PultError> {
        self.workspace_root().map(clean_verbatim)
    }

    /// Session cwd for a thread: its explicit workspace (worktree threads
    /// pin theirs at creation), else its project's folder, else the global
    /// root. A missing folder is an explicit error, never a silent fallback.
    pub(crate) fn workspace_root_for(
        &self,
        thread: &ThreadRecord,
    ) -> Result<PathBuf, crate::PultError> {
        if let Some(ws) = thread
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let path = PathBuf::from(ws);
            if !path.is_absolute() || !path.is_dir() {
                return Err(crate::PultError::with_code(
                    "workspace.missing",
                    format!("Project or thread folder not found: {ws}"),
                ));
            }
            return Ok(clean_verbatim(path));
        }
        if let Some(project_id) = &thread.project_id {
            let project = self.store.get_project(project_id).map_err(|_| {
                crate::PultError::with_code(
                    "workspace.missing",
                    format!("Project or thread folder not found: project {project_id}"),
                )
            })?;
            let path = PathBuf::from(&project.root_path);
            if !path.is_absolute() || !path.is_dir() {
                return Err(crate::PultError::with_code(
                    "workspace.missing",
                    format!("Project or thread folder not found: {}", project.root_path),
                ));
            }
            return Ok(clean_verbatim(path));
        }
        let root = self.workspace_root()?;
        Ok(clean_verbatim(root))
    }

    /// Writes a hidden `refs/pult/checkpoints/<run_id>` ref so any run's
    /// resulting tree stays recoverable (В§4.4; the rollback UI stays out of
    /// scope, the data does not). Best-effort: skips non-repo workspaces.
    /// Awaited by finalize so the next turn cannot start before the capture.
    async fn checkpoint_turn(&self, thread: &ThreadRecord, run_id: &str) {
        let Some(workspace) = thread.workspace.clone() else {
            return;
        };
        let repo = checkpoint_repo(thread).unwrap_or_else(|| PathBuf::from(&workspace));
        // One budget for capture plus retention: a wedged git must not pin the
        // thread (and its queue) for longer than the old capture timeout.
        let work = async {
            crate::git::checkpoint(Path::new(&workspace), run_id).await?;
            let runs = match self.store.list_runs(&thread.id) {
                Ok(runs) => runs,
                Err(err) => {
                    // Unknown ownership: never delete a ref on a failed read.
                    tracing::warn!(target: "pult::runtime", thread_id = %thread.id,
                        run_id = %run_id, error = %err,
                        "checkpoint retention skipped: run list failed");
                    return Ok::<(), crate::PultError>(());
                }
            };
            // A delete may have finished while the capture was in flight: the
            // FK cascade removed the runs, so the ref just written is an orphan.
            if !runs.iter().any(|run| run.id == run_id) {
                if let Err(err) =
                    crate::git::delete_checkpoint_refs(&repo, &[run_id.to_string()]).await
                {
                    tracing::info!(target: "pult::runtime", run_id = %run_id,
                        error = %err, "orphan checkpoint ref cleanup skipped");
                }
                return Ok::<(), crate::PultError>(());
            }
            self.prune_checkpoint_refs(&thread.id, &runs, &repo).await;
            Ok::<(), crate::PultError>(())
        };
        match tokio::time::timeout(std::time::Duration::from_secs(60), work).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::info!(target: "pult::runtime", run_id = %run_id,
                error = %err, "checkpoint skipped"),
            Err(_) => tracing::warn!(target: "pult::runtime", run_id = %run_id,
                "checkpoint timed out; the next turn is released"),
        }
    }

    /// Keeps the newest existing checkpoint refs of one thread. Only run ids
    /// persisted for this thread are candidates, so refs of other threads and
    /// manual/restore refs are never touched.
    async fn prune_checkpoint_refs(&self, thread_id: &str, runs: &[RunRecord], repo: &Path) {
        if runs.len() <= CHECKPOINT_REFS_PER_THREAD {
            return;
        }
        let existing: std::collections::HashSet<String> =
            match crate::git::checkpoints_list(repo).await {
                Ok(refs) => refs.into_iter().collect(),
                Err(err) => {
                    tracing::info!(target: "pult::runtime", thread_id = %thread_id,
                        error = %err, "checkpoint retention skipped");
                    return;
                }
            };
        let mut remaining = CHECKPOINT_REFS_PER_THREAD;
        let mut stale = Vec::new();
        for run in runs.iter().rev() {
            if !existing.contains(&run.id) {
                continue;
            }
            if remaining > 0 {
                remaining -= 1;
            } else {
                stale.push(run.id.clone());
            }
        }
        if stale.is_empty() {
            return;
        }
        if let Err(err) = crate::git::delete_checkpoint_refs(repo, &stale).await {
            tracing::warn!(target: "pult::runtime", thread_id = %thread_id,
                error = %err, "checkpoint retention prune failed");
        }
    }
}

fn default_workspace_root() -> PathBuf {
    if let Ok(root) = std::env::var("PULT_WORKSPACE") {
        return PathBuf::from(root);
    }
    home_dir_pub().join("pult-workspace")
}

/// Home directory helper shared with `lib.rs` (db/config paths live in `~/.pult`).
pub fn home_dir_pub() -> PathBuf {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

mod approvals;
pub mod background;
pub mod batch;
mod elicitations;
pub mod permissions;
pub mod pool;
pub mod ptys;
mod sandbox_fs;
pub mod terminals;
#[cfg(test)]
#[allow(clippy::assertions_on_constants)]
mod tests;
mod turn_loop;
mod warmup;

#[cfg(test)]
mod readiness_tests {
    use super::*;

    struct SilentSink;

    impl EventSink for SilentSink {
        fn emit(&self, _event: &str, _payload: serde_json::Value) -> Result<(), String> {
            Ok(())
        }

        fn notify(&self, _title: &str, _body: &str) {}
    }

    fn gate_only_runtime() -> Arc<AgentRuntime> {
        let store = Arc::new(Store::open_in_memory().unwrap());
        Arc::new(AgentRuntime::new(store, Arc::new(SilentSink)))
    }

    #[tokio::test]
    async fn early_runs_wait_for_the_boot_gate() {
        let runtime = gate_only_runtime();
        assert!(
            runtime.readiness.is_ready(),
            "a headless runtime must not block runs"
        );
        runtime.readiness.defer();
        assert!(!runtime.readiness.is_ready());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), runtime.ready())
                .await
                .is_err(),
            "a deferred runtime must not report ready"
        );

        runtime.readiness.mark_ready();
        assert!(runtime.readiness.is_ready());
        tokio::time::timeout(std::time::Duration::from_millis(50), runtime.ready())
            .await
            .expect("a marked runtime resolves waiters immediately");
    }

    #[tokio::test]
    async fn waiters_are_released_by_mark_ready() {
        let runtime = gate_only_runtime();
        runtime.readiness.defer();
        let waiter = {
            let runtime = Arc::clone(&runtime);
            tokio::spawn(async move { runtime.ready().await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        runtime.readiness.mark_ready();
        tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("mark_ready must release the waiter")
            .unwrap();
    }
}
