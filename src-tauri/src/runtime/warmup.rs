//! Provider env preparation, warm connections, preflight/auth and shutdown.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use crate::drivers::acp::SpawnConfig;
use crate::drivers::AgentConn;

use super::*;

/// Whole-app shutdown budget. Subsystem cleanups run together; a stuck
/// terminal, PTY, background job or gateway must not keep the process alive.
const SHUTDOWN_BUDGET: std::time::Duration = std::time::Duration::from_secs(6);

/// Merges plain and vault-backed env. Missing secrets fail before spawning so
/// the UI can point at the exact variable instead of an opaque auth error.
pub(super) fn merged_env(
    store: &crate::store::Store,
    spec: &crate::config::InstanceSpec,
) -> Result<HashMap<String, String>, crate::PultError> {
    let mut env: HashMap<String, String> = spec
        .env
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    for key in &spec.secret_env_keys {
        let value = store
            .get_secret(&provider_secret_key(&spec.id, key))
            .map_err(|error| {
                crate::PultError::with_code(
                    "provider.secret_missing",
                    format!("secret {key} for {} could not be read: {error}", spec.id),
                )
            })?
            .ok_or_else(|| {
                crate::PultError::with_code(
                    "provider.secret_missing",
                    format!("set secret {key} for {} in Settings → Providers", spec.id),
                )
            })?;
        env.insert(key.clone(), value);
    }
    if let Some(home) = spec
        .shadow_home_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            spec.home_path
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
    {
        if let Some(variable) = provider_home_env(spec) {
            env.insert(variable.to_string(), home.to_string());
        }
    }
    if is_muse(spec) {
        env.entry("MUSE_NO_AUTO_UPDATE".to_string())
            .or_insert_with(|| "1".to_string());
    }
    // Agents installed through Pult (or launched with `npx`) need Pult's npm
    // prefix and portable Node ahead of a stale GUI PATH.
    if let Some(path) = crate::toolchain::spawn_path(env.get("PATH").map(String::as_str)) {
        env.insert("PATH".to_string(), path.to_string_lossy().into_owned());
    }
    Ok(env)
}

fn provider_haystack(spec: &crate::config::InstanceSpec) -> String {
    format!("{} {}", spec.id, spec.command).to_ascii_lowercase()
}

fn is_grok(spec: &crate::config::InstanceSpec) -> bool {
    provider_haystack(spec).contains("grok")
}

fn is_muse(spec: &crate::config::InstanceSpec) -> bool {
    provider_haystack(spec).contains("muse")
}

/// Env variable a provider reads for its config directory.
fn provider_home_env(spec: &crate::config::InstanceSpec) -> Option<&'static str> {
    let haystack = format!("{} {}", spec.id, spec.command).to_ascii_lowercase();
    if haystack.contains("claude") {
        Some("CLAUDE_CONFIG_DIR")
    } else if haystack.contains("codex") {
        Some("CODEX_HOME")
    } else {
        None
    }
}

/// Hardlink (or copy) the provider's `auth.json` into a shadow home so the
/// shadow profile starts signed in without sharing the whole config tree.
/// Best effort: a read-only profile must not stop the agent from spawning.
pub(super) fn prepare_shadow_home(spec: &crate::config::InstanceSpec) {
    let Some(shadow) = spec
        .shadow_home_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    if let Err(error) = std::fs::create_dir_all(shadow) {
        tracing::warn!(target: "pult::runtime", path = %shadow, error = %error,
            "could not create the shadow provider home");
        return;
    }
    let Some(home) = spec
        .home_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    let auth = std::path::Path::new(home).join("auth.json");
    let target = std::path::Path::new(shadow).join("auth.json");
    if !auth.is_file() || target.exists() {
        return;
    }
    // A private copy, never a hardlink: a provider that rewrites auth.json in
    // place must not mutate the user's real profile through the shadow home.
    // Published through a temp file so a half-written copy is never read.
    let temp = std::path::Path::new(shadow).join("auth.json.pult-tmp");
    match std::fs::copy(&auth, &temp) {
        Ok(_) => {
            if let Err(error) = std::fs::rename(&temp, &target) {
                let _ = std::fs::remove_file(&temp);
                tracing::warn!(target: "pult::runtime", path = %target.display(), error = %error,
                    "could not publish auth.json into the shadow provider home");
            }
        }
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            tracing::warn!(target: "pult::runtime", path = %target.display(), error = %error,
                "could not copy auth.json into the shadow provider home");
        }
    }
}

/// A Claude agent started from inside another Claude session refuses to run;
/// these variables come from Pult's environment, not from the user's config.
pub(super) fn nested_session_env(spec: &crate::config::InstanceSpec) -> Vec<String> {
    let haystack = provider_haystack(spec);
    if haystack.contains("claude") {
        [
            "CLAUDECODE",
            "CLAUDE_CODE_SESSION_ID",
            "ELECTRON_RUN_AS_NODE",
        ]
        .into_iter()
        .map(str::to_string)
        .collect()
    } else if haystack.contains("muse") {
        // A Muse key in Pult's own shell must not override the instance secret.
        vec!["META_API_KEY".to_string()]
    } else {
        Vec::new()
    }
}

pub(super) fn looks_secret_env(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper.contains("TOKEN")
        || upper.contains("SECRET")
        || upper.contains("PASSWORD")
        || upper.contains("API_KEY")
        || upper.contains("APIKEY")
        || upper.ends_with("_KEY")
}

/// One-time startup migration: values already sitting in config.toml under a
/// credential-looking name move into the vault and the file is rewritten.
pub(super) fn migrate_plaintext_env(
    store: &crate::store::Store,
    specs: Vec<crate::config::InstanceSpec>,
) -> Vec<crate::config::InstanceSpec> {
    let (specs, changed) = move_plaintext_env(store, specs);
    if changed {
        if let Err(error) = crate::config::save_instances(&crate::pult_home(), &specs) {
            tracing::warn!(target: "pult::runtime", error = %error,
                "provider secret migration could not rewrite config.toml");
        }
    }
    specs
}

/// Pure half of the migration (no file writes), shared with tests.
pub(super) fn move_plaintext_env(
    store: &crate::store::Store,
    mut specs: Vec<crate::config::InstanceSpec>,
) -> (Vec<crate::config::InstanceSpec>, bool) {
    let mut changed = false;
    for spec in &mut specs {
        let keys: Vec<String> = spec.env.keys().cloned().collect();
        for key in keys {
            if !looks_secret_env(&key) || spec.secret_env_keys.contains(&key) {
                continue;
            }
            if let Some(value) = spec.env.remove(&key) {
                if !value.is_empty() {
                    if let Err(error) =
                        store.set_secret(&provider_secret_key(&spec.id, &key), &value)
                    {
                        tracing::warn!(target: "pult::runtime", error = %error,
                            instance = %spec.id, key = %key, "provider secret migration failed");
                        continue;
                    }
                }
                spec.secret_env_keys.push(key);
                changed = true;
            }
        }
    }
    (specs, changed)
}

/// Binary agents run for the stdio MCP bridge (`pult mcp-stdio`).
pub(super) fn mcp_stdio_binary() -> String {
    std::env::var("PULT_MCP_STDIO_BIN")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .map(|path| path.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "pult-core".to_string())
}

/// Stable key for workspace-scoped settings (remembered permissions).
pub(super) fn workspace_key(root: &Path) -> String {
    clean_verbatim(root.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn mock_spawn_config() -> Option<SpawnConfig> {
    let script = mock_agent_script()?;
    let mut env = HashMap::new();
    for key in [
        "MOCK_DELAY_MS",
        "MOCK_SLOW_TURN",
        "MOCK_BAD_JSON",
        "MOCK_CRASH_MID_TURN",
        "MOCK_HANG",
        "MOCK_AUTH_REQUIRED",
        "MOCK_AUTH_FAIL",
        "MOCK_AUTH_STILL_REQUIRED",
        "MOCK_AUTH_TERMINAL",
        "MOCK_AUTH_STATE_FILE",
    ] {
        if let Ok(value) = std::env::var(key) {
            env.insert(key.to_string(), value);
        }
    }
    Some(SpawnConfig {
        command: "node".to_string(),
        args: vec![script.to_string_lossy().into_owned()],
        env,
        env_remove: Vec::new(),
        initialize_timeout: std::time::Duration::from_secs(60),
        cancel_meta: None,
        driver: "mock".to_string(),
        cwd: None,
    })
}

fn mock_agent_script() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(path) = std::env::var("PULT_MOCK_AGENT") {
        candidates.push(PathBuf::from(path));
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("fixtures/mock-acp-agent.mjs"));
        candidates.push(cwd.join("../fixtures/mock-acp-agent.mjs"));
    }
    let chosen = candidates.into_iter().find(|p| p.is_file())?;
    // Agents spawn in the thread's workspace now, so the mock script argument
    // must be absolute: PULT_MOCK_AGENT keeps meaning "relative to Pult's cwd".
    std::path::absolute(&chosen).ok().map(clean_verbatim)
}

/// Result of a one-click connect check (В§4.3 providers surface).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightReport {
    pub instance_id: String,
    pub agent_name: String,
    pub agent_version: Option<String>,
    pub load_session: bool,
    pub prompt_image: bool,
    /// Live steering (`_session/steering`) advertised at the handshake.
    pub steering_supported: bool,
    /// Real auth state: a probe `session/new` succeeded (T3-style
    /// "Authenticated"), not just advertised auth methods.
    pub auth_required: bool,
    /// Detail when the probe failed (shown under "Needs sign-in").
    pub auth_hint: Option<String>,
    /// Session config options observed on the probe session (pickers warm).
    pub config_options: Vec<SessionConfigOption>,
    /// Auth methods advertised at the handshake (sign-in actions).
    pub auth_methods: Vec<crate::protocol::types::AuthMethod>,
}

/// Kills an agent's whole process tree when its owning scope ends — including
/// early returns and a cancelled preflight/authenticate future, where no
/// explicit `kill()` runs and `.cmd`/`node` grandchildren would be orphaned.
pub(super) struct KillOnDrop(pub(super) Arc<crate::drivers::AgentConn>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        self.0.kill();
    }
}

impl AgentRuntime {
    /// Spawns and initializes the selected provider in the background so the
    /// first turn skips the slow CLI startup/handshake (Codex cold start ~11 s).
    pub async fn warmup(
        self: &Arc<Self>,
        instance_id: &str,
        workspace: Option<&str>,
    ) -> Result<(), crate::PultError> {
        let (mut spawn_config, start_gen) = self.spawn_config_and_warm_gen_for(instance_id)?;
        let root =
            match workspace.map(str::trim).filter(|value| !value.is_empty()) {
                Some(path) => {
                    let path = PathBuf::from(path);
                    if !path.is_dir() {
                        return Err(crate::PultError::with_code(
                            "workspace.missing",
                            format!("Project or thread folder not found: {}", path.display()),
                        ));
                    }
                    clean_verbatim(path.canonicalize().map_err(|e| {
                        crate::PultError::internal(format!("warmup workspace: {e}"))
                    })?)
                }
                None => self.workspace_root()?,
            };
        spawn_config.cwd = Some(root.clone());
        let spawn_sig = crate::runtime::pool::SpawnSig {
            command: spawn_config.command.clone(),
            args: spawn_config.args.clone(),
            env: spawn_config
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        };
        {
            let mut inner = self.inner.lock().expect("runtime lock poisoned");
            if let Some(existing) = inner.warm.get(instance_id) {
                if existing.root == root
                    && existing.spawn_sig == spawn_sig
                    && !existing.conn.is_dead()
                    && existing.created.elapsed() < std::time::Duration::from_secs(600)
                {
                    return Ok(());
                }
            }
            // Project/provider switches can fire several warmup requests while a
            // cold Codex start is still in flight: one spawn is enough.
            if inner
                .warm_generations
                .get(instance_id)
                .copied()
                .unwrap_or(0)
                != start_gen
            {
                return Ok(());
            }
            if !inner.warming.insert(instance_id.to_string()) {
                return Ok(());
            }
        }
        let _guard = WarmGuard {
            runtime: Arc::clone(self),
            instance_id: instance_id.to_string(),
        };
        let (conn, streams) = AgentConn::spawn(&spawn_config)
            .map_err(|e| crate::PultError::internal(format!("warmup spawn: {e}")))?;
        let pid = conn.pid();
        let conn = Arc::new(conn);
        if let Some(pid) = pid {
            crate::processes::register_process(
                pid,
                crate::processes::ProcessMeta::new("agent")
                    .with_label(instance_id)
                    .with_instance(instance_id),
            );
        }
        let init = conn
            .initialize()
            .await
            .map_err(|e| crate::PultError::internal(format!("warmup initialize: {e}")))?;
        if conn.is_dead() {
            conn.kill();
            return Err(crate::PultError::with_code(
                "provider.warmup_failed",
                "warmup agent exited",
            ));
        }
        let warm = WarmConn {
            conn: Arc::clone(&conn),
            events_rx: streams.events_rx,
            client_requests_rx: streams.client_requests_rx,
            init,
            root,
            spawn_sig,
            created: std::time::Instant::now(),
        };
        // Never hold the lock across an await: decide inside, act outside.
        let installed = {
            let mut inner = self.inner.lock().expect("runtime lock poisoned");
            let current_gen = inner
                .warm_generations
                .get(instance_id)
                .copied()
                .unwrap_or(0);
            let still_enabled = inner
                .instances
                .iter()
                .any(|instance| instance.id == instance_id && instance.enabled);
            if current_gen != start_gen || !still_enabled {
                None
            } else {
                Some(inner.warm.insert(instance_id.to_string(), warm))
            }
        };
        match installed {
            None => {
                // The provider changed while the CLI was starting: this
                // connection carries the old config and must never be served.
                conn.kill_async().await;
                Ok(())
            }
            Some(old) => {
                if let Some(old) = old {
                    old.conn.kill_async().await;
                }
                Ok(())
            }
        }
    }

    /// Takes the matching warm connection, discarding stale or mismatched ones.
    pub(super) fn take_warm(
        &self,
        instance_id: &str,
        root: &Path,
        spawn_sig: &crate::runtime::pool::SpawnSig,
    ) -> Option<WarmConn> {
        let warm = {
            let mut inner = self.inner.lock().expect("runtime lock poisoned");
            inner.warm.remove(instance_id)
        }?;
        let stale = warm.root != root
            || &warm.spawn_sig != spawn_sig
            || warm.conn.is_dead()
            || warm.created.elapsed() > std::time::Duration::from_secs(600);
        if stale {
            warm.conn.kill();
            return None;
        }
        Some(warm)
    }

    /// Spawn configuration for an instance (M6): `"mock"` resolves the
    /// fixtures script at spawn time; `"acp"` runs the configured argv.
    pub(super) fn spawn_config_for(
        &self,
        instance_id: &str,
    ) -> Result<SpawnConfig, crate::PultError> {
        let spec = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            inner
                .instances
                .iter()
                .find(|i| i.id == instance_id)
                .cloned()
        };
        self.spawn_config_from_spec(spec, instance_id)
    }

    /// Spec plus its warm generation from the SAME lock, so a config swap
    /// between reading the spec and registering the warmup is detectable.
    fn spawn_config_and_warm_gen_for(
        &self,
        instance_id: &str,
    ) -> Result<(SpawnConfig, u64), crate::PultError> {
        let (spec, gen) = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            (
                inner
                    .instances
                    .iter()
                    .find(|i| i.id == instance_id)
                    .cloned(),
                inner
                    .warm_generations
                    .get(instance_id)
                    .copied()
                    .unwrap_or(0),
            )
        };
        Ok((self.spawn_config_from_spec(spec, instance_id)?, gen))
    }

    fn spawn_config_from_spec(
        &self,
        spec: Option<crate::config::InstanceSpec>,
        instance_id: &str,
    ) -> Result<SpawnConfig, crate::PultError> {
        let Some(spec) = spec else {
            return Err(crate::PultError::internal(format!(
                "unknown instance {instance_id}"
            )));
        };
        if !spec.enabled {
            return Err(crate::PultError::internal(format!(
                "provider {instance_id} is disabled вЂ” turn it on in Settings в–ё Providers"
            )));
        }
        let env = merged_env(&self.store, &spec)?;
        prepare_shadow_home(&spec);
        match spec.driver.as_str() {
            "mock" => {
                let mut config = mock_spawn_config().ok_or_else(|| {
                    crate::PultError::internal(
                        "mock agent script not found (fixtures/mock-acp-agent.mjs)",
                    )
                })?;
                // Per-instance env wins: lets tests (and users) scope mock
                // scenarios without touching the process environment.
                config.env.extend(env);
                Ok(config)
            }
            "acp" | "pi_rpc" => {
                let grok = spec.driver == "acp" && is_grok(&spec);
                Ok(SpawnConfig {
                    command: spec.command.clone(),
                    args: spec.args.clone(),
                    env,
                    env_remove: nested_session_env(&spec),
                    initialize_timeout: if grok {
                        std::time::Duration::from_secs(20)
                    } else {
                        std::time::Duration::from_secs(60)
                    },
                    cancel_meta: grok.then(|| serde_json::json!({ "cancelTrigger": "ctrl_c" })),
                    driver: spec.driver.clone(),
                    cwd: None,
                })
            }
            other => Err(crate::PultError::internal(format!(
                "unknown driver {other:?} for instance {instance_id}"
            ))),
        }
    }

    /// Kill every live agent process: active runs, warm-up spawns and parked
    /// idle sessions. Tauri's exit path ends in `process::exit`, so no
    /// destructor runs and `kill_on_drop` never fires — this is the explicit
    /// shutdown that must run on `RunEvent::Exit`.
    pub fn shutdown_agents(&self) -> usize {
        let conns = self.shutdown_agent_conns();
        let total = conns.len();
        for conn in conns {
            conn.kill();
        }
        tracing::info!(target: "pult::processes", agents = total, "shutdown: agent trees killed");
        total
    }

    /// Async twin of [`Self::shutdown_agents`]: every `taskkill` runs on the
    /// blocking pool, concurrently, so app exit does not stall a Tokio worker.
    pub async fn shutdown_agents_async(&self) -> usize {
        let conns = self.shutdown_agent_conns();
        let total = conns.len();
        let mut kills = tokio::task::JoinSet::new();
        for conn in conns {
            kills.spawn(async move { conn.kill_async().await });
        }
        while kills.join_next().await.is_some() {}
        tracing::info!(target: "pult::processes", agents = total, "shutdown: agent trees killed");
        total
    }

    /// Every agent process the runtime owns: active runs, warm-up spawns and
    /// parked idle sessions.
    fn shutdown_agent_conns(&self) -> Vec<Arc<AgentConn>> {
        let mut conns: Vec<Arc<AgentConn>> = Vec::new();
        if let Ok(inner) = self.inner.lock() {
            conns.extend(inner.runs.values().map(|run| Arc::clone(&run.conn)));
            conns.extend(inner.warm.values().map(|warm| Arc::clone(&warm.conn)));
        }
        conns.extend(self.pool.conns());
        conns
    }

    /// App exit: stop subsystems that would otherwise outlive the process,
    /// then keep the existing agent-tree kill. Both shutdown gates close
    /// before any wait starts, agents stop creating new work, and the
    /// remaining cleanups share one deadline so a slow kill cannot serialize
    /// them. Tauri's exit path ends in `process::exit`, so these destructors
    /// never run on their own.
    pub async fn shutdown(&self) {
        self.bg.begin_shutdown();
        if let Some(gateway) = self.gateway.get() {
            gateway.begin_shutdown();
        }
        self.shutdown_agents_async().await;
        let (terminals, ptys) = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            (Arc::clone(&inner.terminals), Arc::clone(&inner.ptys))
        };
        let cleanup = async {
            tokio::join!(
                self.bg.shutdown(),
                async {
                    if let Some(gateway) = self.gateway.get() {
                        gateway.shutdown().await;
                    }
                },
                terminals.shutdown(),
                ptys.shutdown(),
            );
        };
        if tokio::time::timeout(SHUTDOWN_BUDGET, cleanup)
            .await
            .is_err()
        {
            tracing::warn!(target: "pult::runtime", "shutdown: subsystem cleanup hit the deadline");
        }
    }

    /// Shared `session/new` for the result path: only -32000 flips the
    /// provider to Needs sign-in and gets the typed `auth_required` code.
    pub(super) async fn open_session(
        &self,
        conn: &AgentConn,
        cwd: &str,
        instance_id: &str,
        methods: &[crate::protocol::types::AuthMethod],
        mcp_servers: &[crate::protocol::types::McpServer],
    ) -> Result<crate::protocol::types::NewSessionResult, crate::PultError> {
        match conn.new_session_with_mcp(cwd, mcp_servers.to_vec()).await {
            Ok(session) => {
                self.cache_auth_state(instance_id, methods.to_vec(), false, None);
                Ok(session)
            }
            Err(err) if err.is_auth_required() => {
                let hint = err.to_string();
                self.cache_auth_state(instance_id, methods.to_vec(), true, Some(hint.clone()));
                self.emit(
                    "agent:process",
                    &ProcessEventPayload {
                        instance_id: instance_id.to_string(),
                        kind: "needs_auth".to_string(),
                        detail: Some(hint.clone()),
                    },
                );
                Err(crate::PultError::with_code("auth_required", hint))
            }
            Err(err) => Err(crate::PultError::internal(err.to_string())),
        }
    }

    /// One-click connect check: spawn the agent, complete the initialize
    /// handshake, cache its capabilities, shut it down. No prompt is sent, so
    /// the check costs nothing and never touches a session вЂ” this is what the
    /// "Connect" button runs so the user never wires commands by hand.
    pub async fn preflight(&self, instance_id: &str) -> Result<PreflightReport, crate::PultError> {
        let spec = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            inner
                .instances
                .iter()
                .find(|i| i.id == instance_id)
                .cloned()
        }
        .ok_or_else(|| crate::PultError::internal(format!("unknown instance: {instance_id}")))?;
        if !spec.enabled {
            return Err(crate::PultError::internal(format!(
                "provider {instance_id} is disabled вЂ” turn it on in Settings в–ё Providers"
            )));
        }
        let mut spawn_config = self.spawn_config_for(instance_id)?;
        spawn_config.cwd = Some(std::env::temp_dir());
        let (conn, _streams) = crate::drivers::AgentConn::spawn(&spawn_config).map_err(|e| {
            crate::PultError::internal(format!("{} failed to start: {e}", spec.display_name))
        })?;
        let conn = Arc::new(conn);
        // Every return below — success, error, or a cancelled future — tears the
        // probe tree down.
        let _kill_guard = KillOnDrop(Arc::clone(&conn));
        if let Some(pid) = conn.pid() {
            crate::processes::register_process(
                pid,
                crate::processes::ProcessMeta::new("agent")
                    .with_label(&spec.display_name)
                    .with_instance(instance_id),
            );
        }
        let init = conn.initialize().await.map_err(|e| {
            crate::PultError::internal(format!(
                "{} did not answer the handshake: {e}",
                spec.display_name
            ))
        })?;
        // Auth is real only if a session can actually be created: authMethods
        // advertise SUPPORTED methods, not a missing login (T3 semantics).
        // The probe runs in a temp cwd and sends no prompt вЂ” free and safe.
        let probe_cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let (auth_required, auth_hint, config_options) = match conn.new_session(&probe_cwd).await {
            Ok(session) => (false, None, session.config_options),
            Err(err) if err.is_auth_required() => (true, Some(err.to_string()), Vec::new()),
            Err(err) => {
                return Err(crate::PultError::internal(format!(
                    "{} session probe failed: {err}",
                    spec.display_name
                )));
            }
        };
        // Capabilities cached here feed the composer gating immediately.
        self.cache_capabilities(
            instance_id,
            &init.agent_capabilities,
            init.steering_supported(),
            Vec::new(),
            config_options.clone(),
        );
        self.cache_auth_state(
            instance_id,
            init.auth_methods.clone(),
            auth_required,
            auth_hint.clone(),
        );
        if auth_required {
            self.emit(
                "agent:process",
                &ProcessEventPayload {
                    instance_id: instance_id.to_string(),
                    kind: "needs_auth".to_string(),
                    detail: auth_hint.clone(),
                },
            );
        }
        Ok(PreflightReport {
            instance_id: instance_id.to_string(),
            agent_name: init
                .agent_info
                .as_ref()
                .map(|i| i.name.clone())
                .unwrap_or_else(|| spec.display_name.clone()),
            agent_version: init.agent_info.as_ref().and_then(|i| i.version.clone()),
            load_session: init.agent_capabilities.load_session,
            prompt_image: init.agent_capabilities.prompt_capabilities.image,
            steering_supported: init.steering_supported(),
            auth_required,
            auth_hint,
            config_options,
            auth_methods: init.auth_methods.clone(),
        })
    }

    /// Runs an agent-managed sign-in: initialize в†’ authenticate(method) в†’
    /// fresh `session/new` probe в†’ kill. The second probe is the only honest
    /// proof: an agent may answer `{}` and still keep sessions locked.
    pub async fn authenticate(
        &self,
        instance_id: &str,
        method_id: &str,
    ) -> Result<PreflightReport, crate::PultError> {
        if method_id.trim().is_empty() {
            return Err(crate::PultError::with_code(
                "provider.auth_method_missing",
                "auth method id is empty",
            ));
        }
        let (spec, cached_methods) = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            let spec = inner
                .instances
                .iter()
                .find(|i| i.id == instance_id)
                .cloned()
                .ok_or_else(|| {
                    crate::PultError::internal(format!("unknown instance: {instance_id}"))
                })?;
            let methods = inner
                .capabilities
                .get(instance_id)
                .map(|c| c.auth_methods.clone())
                .unwrap_or_default();
            (spec, methods)
        };
        if !spec.enabled {
            return Err(crate::PultError::internal(format!(
                "provider {instance_id} is disabled вЂ” turn it on in Settings в–ё Providers"
            )));
        }
        if !cached_methods.is_empty() {
            match cached_methods
                .iter()
                .find(|m| m.id.as_deref() == Some(method_id))
            {
                Some(method) if !method.is_agent() => {
                    return Err(crate::PultError::internal(
                        "terminal sign-in runs the agent CLI outside pult; use Copy command",
                    ));
                }
                Some(_) => {}
                None => {
                    return Err(crate::PultError::internal(format!(
                        "unknown auth method: {method_id}"
                    )));
                }
            }
        }

        let mut spawn_config = self.spawn_config_for(instance_id)?;
        spawn_config.cwd = Some(std::env::temp_dir());
        let (conn, _streams) = crate::drivers::AgentConn::spawn(&spawn_config).map_err(|e| {
            crate::PultError::internal(format!("{} failed to start: {e}", spec.display_name))
        })?;
        let conn = Arc::new(conn);
        let _kill_guard = KillOnDrop(Arc::clone(&conn));
        if let Some(pid) = conn.pid() {
            crate::processes::register_process(
                pid,
                crate::processes::ProcessMeta::new("agent")
                    .with_label(&spec.display_name)
                    .with_instance(instance_id),
            );
        }
        let init = conn.initialize().await.map_err(|e| {
            crate::PultError::internal(format!(
                "{} did not answer the handshake: {e}",
                spec.display_name
            ))
        })?;
        match init
            .auth_methods
            .iter()
            .find(|m| m.id.as_deref() == Some(method_id))
        {
            Some(method) if !method.is_agent() => {
                return Err(crate::PultError::internal(
                    "terminal sign-in runs the agent CLI outside pult; use Copy command",
                ));
            }
            Some(_) => {}
            None => {
                return Err(crate::PultError::internal(format!(
                    "{} did not advertise auth method {method_id}",
                    spec.display_name
                )));
            }
        }
        if let Err(err) = conn.authenticate(method_id).await {
            return Err(crate::PultError::internal(format!(
                "{} sign-in failed: {err}",
                spec.display_name
            )));
        }

        let probe_cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let (auth_required, auth_hint, config_options) = match conn.new_session(&probe_cwd).await {
            Ok(session) => (false, None, session.config_options),
            Err(err) if err.is_auth_required() => (true, Some(err.to_string()), Vec::new()),
            Err(err) => {
                return Err(crate::PultError::internal(format!(
                    "{} session probe after sign-in failed: {err}",
                    spec.display_name
                )));
            }
        };
        self.cache_capabilities(
            instance_id,
            &init.agent_capabilities,
            init.steering_supported(),
            Vec::new(),
            config_options.clone(),
        );
        self.cache_auth_state(
            instance_id,
            init.auth_methods.clone(),
            auth_required,
            auth_hint.clone(),
        );
        if auth_required {
            self.emit(
                "agent:process",
                &ProcessEventPayload {
                    instance_id: instance_id.to_string(),
                    kind: "needs_auth".to_string(),
                    detail: auth_hint.clone(),
                },
            );
        }
        Ok(PreflightReport {
            instance_id: instance_id.to_string(),
            agent_name: init
                .agent_info
                .as_ref()
                .map(|i| i.name.clone())
                .unwrap_or_else(|| spec.display_name.clone()),
            agent_version: init.agent_info.as_ref().and_then(|i| i.version.clone()),
            load_session: init.agent_capabilities.load_session,
            prompt_image: init.agent_capabilities.prompt_capabilities.image,
            steering_supported: init.steering_supported(),
            auth_required,
            auth_hint,
            config_options,
            auth_methods: init.auth_methods.clone(),
        })
    }
}
