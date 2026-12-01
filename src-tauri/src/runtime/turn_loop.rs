//! Run dispatch, the per-prompt turn loop, queueing and cancellation.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::mpsc;

use crate::drivers::acp::{
    elicitation_reply, fs_error, permission_reply, ClientReply, SpawnConfig,
};
use crate::drivers::AgentConn;
use crate::events::{now_millis, Event, EventKind, RunTiming};
use crate::protocol::types::{ConfigOptionValue, CreateTerminalParams, SessionConfigOption};
use crate::runtime::terminals::TerminalRegistry;
use crate::store::records::{ImageInput, QueueItem, RunRecord, ThreadRecord};

use super::approvals::{handle_permission_request, request_id_key, PendingPermission};
use super::elicitations::{surface_elicitation, PendingElicitation};
use super::sandbox_fs::{read_file_sandboxed, safe_path, write_file_sandboxed};
use super::warmup::workspace_key;
use super::*;

/// Everything one prompt turn needs; keeps run_turn's arity clippy-clean.
struct RunTask {
    runtime: Arc<AgentRuntime>,
    spawn_config: SpawnConfig,
    run_id: String,
    thread_id: String,
    instance_id: String,
    root: PathBuf,
    text: String,
    images: Vec<ImageInput>,
    /// Mode picked before the run started; applied right after the session.
    mode: Option<String>,
    /// Config options picked for this thread; applied before the prompt.
    config: DesiredConfigMap,
    answers_rx: mpsc::UnboundedReceiver<(String, AnswerPayload)>,
}

/// Persists one coalesced batch in a single transaction, then fans it out as
/// one `run:events` IPC message. Empty batches are free.
pub(super) fn persist_event_batch(
    runtime: &AgentRuntime,
    run_id: &str,
    events: Vec<Event>,
) -> Result<(), crate::PultError> {
    if events.is_empty() {
        return Ok(());
    }
    let events = match runtime.store.append_events_batch(&events) {
        Ok(()) => events,
        Err(err) if is_seq_conflict(&err) => {
            // A live steer appended a user message to this run between
            // flushes; renumber this batch onto the tail instead of failing it.
            let mut next = runtime.store.next_seq(run_id)?;
            let renumbered: Vec<Event> = events
                .into_iter()
                .map(|event| {
                    let event = Event::new(run_id.to_string(), next, event.kind);
                    next += 1;
                    event
                })
                .collect();
            runtime.store.append_events_batch(&renumbered)?;
            renumbered
        }
        Err(err) => return Err(err),
    };
    runtime.emit_run_events(run_id, &events);
    Ok(())
}

/// The batcher numbered its batch behind a row written by a live steer.
fn is_seq_conflict(err: &crate::PultError) -> bool {
    matches!(err, crate::PultError::Store { message }
        if message.starts_with("append_event: duplicate (run_id, seq)"))
}

/// Applies one projected agent event to the run: first-delta timing, coalesced
/// persistence, and session metadata. Shared by the select loop and the
/// post-prompt drain, which picks up events the select did not get to.
#[allow(clippy::too_many_arguments)]
fn apply_session_event(
    runtime: &AgentRuntime,
    run_id: &str,
    thread_id: &str,
    instance_id: &str,
    timing: &mut RunTiming,
    batcher: &mut crate::runtime::batch::EventBatcher,
    applied_config: &mut DesiredConfigMap,
    prompt_started: std::time::Instant,
    kind: EventKind,
) -> Result<(), String> {
    // The user bubble is persisted by `dispatch_with` (and by a live steer).
    // Agents echo the prompt back as user_message_chunk; that echo is never a
    // second transcript row, so every projected UserMessage is dropped here.
    if matches!(&kind, EventKind::UserMessage { .. }) {
        return Ok(());
    }
    if timing.first_delta_ms.is_none()
        && matches!(
            &kind,
            EventKind::AgentMessageDelta { .. } | EventKind::AgentThoughtDelta { .. }
        )
    {
        timing.first_delta_ms = Some(prompt_started.elapsed().as_millis() as u64);
    }
    let metadata = matches!(
        &kind,
        EventKind::ConfigOptions { .. } | EventKind::SessionInfo { title: Some(_) }
    )
    .then(|| kind.clone());
    let flushed = batcher.push(kind);
    persist_event_batch(runtime, run_id, flushed).map_err(|err| format!("store: {err}"))?;
    if let Some(kind) = metadata {
        if let EventKind::ConfigOptions { options } = &kind {
            sync_applied_config(applied_config, options);
        }
        runtime.apply_session_metadata(thread_id, instance_id, &kind);
    }
    Ok(())
}

/// `dispatch` refused because another run won the thread (queue instead).
fn is_thread_busy(err: &crate::PultError) -> bool {
    matches!(err, crate::PultError::Internal { code, .. } if code == "thread.busy")
}

/// Unique row id: wall clock plus a process-local counter, so two sends in the
/// same millisecond do not collide on a primary key.
fn new_row_id(prefix: &str, thread_id: &str) -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{prefix}-{}-{seq}-{thread_id}", now_millis())
}

#[allow(clippy::too_many_arguments)]
async fn resolve_session(
    conn: &AgentConn,
    runtime: &AgentRuntime,
    thread_id: &str,
    instance_id: &str,
    owner_token: &str,
    current_run_id: &str,
    root: &Path,
    preinit: Option<crate::protocol::types::InitializeResult>,
) -> Result<ResolvedSession, crate::PultError> {
    let t_handshake = std::time::Instant::now();
    let init = match preinit {
        Some(init) => init,
        None => conn
            .initialize()
            .await
            .map_err(|e| crate::PultError::internal(e.to_string()))?,
    };
    let handshake_ms = t_handshake.elapsed().as_millis() as u64;
    let t_session = std::time::Instant::now();
    let mut resumed = false;
    tracing::info!(target: "pult::runtime",
        agent = %init.agent_info.as_ref().map(|i| i.name.clone()).unwrap_or_default(),
        load_session = init.agent_capabilities.load_session,
        "agent initialized");
    let cwd = root.to_string_lossy().into_owned();
    // Orchestration is injected per session: HTTP when the agent says it can
    // speak it, otherwise the stdio bridge. A missing server (tests) is fine.
    let http_mcp = init
        .agent_capabilities
        .mcp_capabilities
        .as_ref()
        .and_then(|caps| caps.get("http"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    // Capture before resolving: a config edit during session creation must
    // leave this session stamped with the old generation.
    let mcp_generation = runtime
        .mcp_generation
        .load(std::sync::atomic::Ordering::Relaxed);
    let (mcp_servers, mcp_token) = {
        // Pi's native RPC has no MCP transport yet; injecting orchestrator
        // instructions would promise tools the driver cannot call.
        let driver = runtime
            .instances()
            .into_iter()
            .find(|instance| instance.id == instance_id)
            .map(|instance| instance.driver)
            .unwrap_or_default();
        if driver == "pi_rpc" {
            (Vec::new(), None)
        } else {
            runtime.mcp_servers_for(thread_id, instance_id, owner_token, http_mcp)
        }
    };
    // A SQLite failure is not "no previous session": surface it instead of
    // silently starting fresh.
    let session_ref = runtime.store.get_session_ref(thread_id, instance_id)?;
    let previous_instance = runtime.store.list_runs(thread_id).ok().and_then(|runs| {
        // This run's own row already exists: the previous agent is the last
        // row that is not the current run.
        runs.into_iter()
            .rev()
            .find(|run| run.id != current_run_id)
            .map(|run| run.instance_id)
    });
    let mut context_reset_reason = None;
    let session = match session_ref {
        Some(remote) if init.agent_capabilities.load_session => {
            match conn
                .load_session_with_mcp(&remote, &cwd, mcp_servers.clone())
                .await
            {
                Ok(loaded) => {
                    resumed = true;
                    tracing::info!(target: "pult::runtime",
                        session = %remote, "resumed session via session/load");
                    runtime.cache_auth_state(instance_id, init.auth_methods.clone(), false, None);
                    runtime.cache_capabilities(
                        instance_id,
                        &init.agent_capabilities,
                        init.steering_supported(),
                        loaded.modes.as_ref().map(collect_modes).unwrap_or_default(),
                        loaded.config_options.clone(),
                    );
                    remote
                }
                Err(err) => {
                    tracing::warn!(target: "pult::runtime",
                        error = %err, "session/load failed; starting a new session");
                    context_reset_reason = Some(
                        "The previous session could not be resumed вЂ” this run starts with fresh agent context."
                            .to_string(),
                    );
                    let fresh = runtime
                        .open_session(conn, &cwd, instance_id, &init.auth_methods, &mcp_servers)
                        .await?;
                    let _ =
                        runtime
                            .store
                            .upsert_session_ref(thread_id, instance_id, &fresh.session_id);
                    runtime.cache_capabilities(
                        instance_id,
                        &init.agent_capabilities,
                        init.steering_supported(),
                        fresh.modes.as_ref().map(collect_modes).unwrap_or_default(),
                        fresh.config_options.clone(),
                    );
                    fresh.session_id
                }
            }
        }
        Some(_) => {
            // The agent advertises no session/load: the visible history is
            // not its context, so say so instead of pretending to continue.
            context_reset_reason = Some(
                "This agent cannot resume sessions вЂ” this run starts with fresh agent context."
                    .to_string(),
            );
            let fresh = runtime
                .open_session(conn, &cwd, instance_id, &init.auth_methods, &mcp_servers)
                .await?;
            let _ = runtime
                .store
                .upsert_session_ref(thread_id, instance_id, &fresh.session_id);
            runtime.cache_capabilities(
                instance_id,
                &init.agent_capabilities,
                init.steering_supported(),
                fresh.modes.as_ref().map(collect_modes).unwrap_or_default(),
                fresh.config_options.clone(),
            );
            fresh.session_id
        }
        None => {
            if previous_instance
                .as_deref()
                .is_some_and(|previous| previous != instance_id)
            {
                context_reset_reason = Some(
                    "Switched agent вЂ” this run starts without the previous agent's context."
                        .to_string(),
                );
            }
            let fresh = runtime
                .open_session(conn, &cwd, instance_id, &init.auth_methods, &mcp_servers)
                .await?;
            let _ = runtime
                .store
                .upsert_session_ref(thread_id, instance_id, &fresh.session_id);
            runtime.cache_capabilities(
                instance_id,
                &init.agent_capabilities,
                init.steering_supported(),
                fresh.modes.as_ref().map(collect_modes).unwrap_or_default(),
                fresh.config_options.clone(),
            );
            fresh.session_id
        }
    };
    Ok(ResolvedSession {
        session_id: session,
        resumed,
        steering_supported: init.steering_supported(),
        mcp_token,
        context_reset_reason,
        mcp_generation,
        handshake_ms,
        session_ms: t_session.elapsed().as_millis() as u64,
    })
}

/// M6: the mode picker works from the advertised mode list.
fn collect_modes(
    state: &crate::protocol::types::SessionModeState,
) -> Vec<crate::protocol::types::SessionMode> {
    state.available_modes.clone()
}

/// `<pult_instructions>` tracking for one agent session. A slash command must
/// reach the adapter unglued, so it does not consume the injection: the next
/// normal prompt still carries the block, and a session that already got it is
/// never re-injected.
#[derive(Debug, Clone, Copy)]
pub(super) struct InstructionState {
    pub(super) injected: bool,
}

impl InstructionState {
    pub(super) fn needs_injection(&self, session_has_orchestrator: bool, text: &str) -> bool {
        session_has_orchestrator && !self.injected && !text.trim_start().starts_with('/')
    }
}

/// Adapters that auto-title from the first text block can echo the wire-only
/// `<pult_instructions>` / `<pult_subagent_context>` blocks as a session title.
/// Such a title must never rename the thread.
pub(super) fn is_synthetic_instruction_title(title: &str) -> bool {
    let title = title.trim();
    title.starts_with("<pult_instructions")
        || title.starts_with("<pult_subagent_context")
        || title.contains("<pult_instructions>")
        || title.contains("<pult_subagent_context>")
}

/// Prompt blocks for one turn: user text first, then the wire-only
/// instruction block (if any), then images.
pub(super) fn prompt_content(
    text: &str,
    images: &[ImageInput],
    instruction: Option<String>,
) -> Vec<crate::protocol::types::ContentBlock> {
    let mut content = Vec::with_capacity(2 + images.len());
    content.push(crate::protocol::types::ContentBlock::text(text));
    if let Some(block) = instruction {
        content.push(crate::protocol::types::ContentBlock::text(block));
    }
    for image in images {
        content.push(crate::protocol::types::ContentBlock::Image {
            data: image.data.clone(),
            mime_type: image.mime_type.clone(),
        });
    }
    content
}

/// String value of a desired config option (booleans never become model/effort).
fn desired_string(config: &DesiredConfigMap, id: &str) -> Option<String> {
    match config.get(id) {
        Some(ConfigOptionValue::String(value)) => Some(value.clone()),
        _ => None,
    }
}

/// Every id agents have used for the reasoning/thought level.
fn effort_id_order() -> &'static [&'static str] {
    &[
        "thought_level",
        "thinking_level",
        "reasoning_effort",
        "effort",
        "reasoning",
    ]
}

/// True when the value is one the option actually advertises right now.
pub(super) fn session_config_value_valid(
    options: &[SessionConfigOption],
    id: &str,
    value: &ConfigOptionValue,
) -> bool {
    let Some(option) = options.iter().find(|option| option.id == id) else {
        return false;
    };
    match (&option.kind, value) {
        (
            crate::protocol::types::SessionConfigOptionKind::Select { options, .. },
            ConfigOptionValue::String(value),
        ) => match options {
            crate::protocol::types::SessionConfigSelectOptions::Flat(items) => {
                items.iter().any(|item| &item.value == value)
            }
            crate::protocol::types::SessionConfigSelectOptions::Grouped(groups) => groups
                .iter()
                .flat_map(|group| group.options.iter())
                .any(|item| &item.value == value),
        },
        (
            crate::protocol::types::SessionConfigOptionKind::Boolean { .. },
            ConfigOptionValue::Bool(_),
        ) => true,
        _ => false,
    }
}

/// Application order: `model` first (agents narrow dependent options when it
/// changes), then thought level, then the rest.
pub(super) fn config_apply_order(id: &str) -> u8 {
    match id {
        "model" => 0,
        "thought_level" | "thinking_level" | "reasoning_effort" | "effort" | "reasoning" => 1,
        _ => 2,
    }
}

/// Mirrors the agent's effective option values into the parked-session
/// bookkeeping, so a pooled turn only re-sends values that really differ.
/// Crucially, applying `model` may narrow/reset dependent options; syncing
/// here makes the next pick in the same loop see the new current value.
fn sync_applied_config(applied: &mut DesiredConfigMap, options: &[SessionConfigOption]) {
    for option in options {
        let value = match &option.kind {
            crate::protocol::types::SessionConfigOptionKind::Select { current_value, .. } => {
                ConfigOptionValue::String(current_value.clone())
            }
            crate::protocol::types::SessionConfigOptionKind::Boolean { current_value } => {
                ConfigOptionValue::Bool(*current_value)
            }
        };
        applied.insert(option.id.clone(), value);
    }
}

/// `terminal/create` handler: sandbox-checked cwd + spawn (В§5.5).
pub(super) fn handle_terminal_create(
    terminals: &TerminalRegistry,
    owner_token: &str,
    root: &Path,
    params: &CreateTerminalParams,
    wake_owner: Option<super::terminals::TerminalWakeOwner>,
) -> ClientReply {
    // No cwd means "the project": inheriting the app's cwd would run the tool
    // outside the user's workspace.
    let cwd = match &params.cwd {
        Some(raw) => safe_path(root, raw)?,
        None => root.to_path_buf(),
    };
    let env: Vec<(String, String)> = params
        .env
        .iter()
        .map(|e| (e.name.clone(), e.value.clone()))
        .collect();
    terminals.create(
        owner_token,
        &params.command,
        &params.args,
        Some(&cwd),
        &env,
        params.output_byte_limit,
        wake_owner,
    )
}

/// Drive one prompt turn: consume projected events + client-side requests
/// while the prompt response is pending, then finalize the run.
async fn run_turn(task: RunTask) -> Result<(), crate::PultError> {
    let RunTask {
        runtime,
        spawn_config,
        run_id,
        thread_id,
        instance_id,
        root,
        text,
        images,
        mode,
        config,
        mut answers_rx,
    } = task;
    // The window opens before the MCP servers finish starting; a run whose
    // session needs their URLs waits here rather than losing the tools.
    runtime.ready().await;
    // Stop can arrive between `run:started` and this point; never spawn then.
    if runtime.cancel_requested(&run_id) {
        runtime
            .finalize_run(&run_id, &thread_id, "cancelled", "cancelled", None)
            .await?;
        return Ok(());
    }
    let turn_started = std::time::Instant::now();
    let mut timing = RunTiming {
        run_id: run_id.clone(),
        thread_id: thread_id.clone(),
        instance_id: instance_id.clone(),
        pooled: false,
        spawn_ms: 0,
        handshake_ms: 0,
        session_ms: 0,
        config_ms: 0,
        prompt_ms: 0,
        first_delta_ms: None,
        total_ms: 0,
    };
    let emit_process = |kind: &str, detail: Option<String>| {
        runtime.emit(
            "agent:process",
            &ProcessEventPayload {
                instance_id: instance_id.clone(),
                kind: kind.to_string(),
                detail,
            },
        );
    };

    emit_process("starting", None);
    let spawn_sig = crate::runtime::pool::SpawnSig {
        command: spawn_config.command.clone(),
        args: spawn_config.args.clone(),
        env: spawn_config
            .env
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    };
    // Warm process from a previous turn of this thread: skip spawn, initialize,
    // and session/new|load; re-send only the settings that changed.
    let pooled = runtime.pool.take_matching_generation(
        &thread_id,
        &instance_id,
        &root,
        &spawn_sig,
        runtime
            .mcp_generation
            .load(std::sync::atomic::Ordering::Relaxed),
    );

    let conn: Arc<AgentConn>;
    let mut events_rx: mpsc::UnboundedReceiver<EventKind>;
    let mut client_requests_rx: mpsc::UnboundedReceiver<ClientRequest>;
    let session_id: String;
    // Whether this session accepts `_session/steering` (from the handshake).
    let steering_supported: bool;
    // Terminals are owned by the connection, not by the ACP session id.
    let owner_token: String;
    let mut applied_config: DesiredConfigMap;
    let mcp_token: Option<String>;
    let mut instructions: InstructionState;
    let session_has_orchestrator: bool;
    let session_mcp_generation: u64;
    let mut context_reset_reason: Option<String> = None;
    let mut replayed_metadata = Vec::new();
    let mut preinit: Option<crate::protocol::types::InitializeResult> = None;
    let warm = if pooled.is_none() {
        runtime.take_warm(&instance_id, &root, &spawn_sig)
    } else {
        None
    };

    if let Some(entry) = pooled {
        timing.pooled = true;
        let entry_mcp_generation = entry.mcp_generation;
        let entry_steering = entry.steering_supported;
        let crate::runtime::pool::IdleConn {
            conn: pooled_conn,
            events_rx: mut pooled_events,
            client_requests_rx: pooled_requests,
            session_id: pooled_session,
            owner_token: pooled_owner,
            applied_config: pooled_config,
            mcp_token: pooled_token,
            instructions_injected: pooled_instructions,
            ..
        } = entry;
        // Anything buffered after the previous prompt completed is stale.
        while pooled_events.try_recv().is_ok() {}
        conn = pooled_conn;
        events_rx = pooled_events;
        client_requests_rx = pooled_requests;
        session_id = pooled_session;
        steering_supported = entry_steering;
        owner_token = pooled_owner;
        applied_config = pooled_config;
        mcp_token = pooled_token;
        session_mcp_generation = entry_mcp_generation;
        // A parked session that already received the block must not get it
        // again; one parked after only slash commands still needs it.
        instructions = InstructionState {
            injected: pooled_instructions,
        };
        session_has_orchestrator = mcp_token.is_some();
        {
            let mut guard = runtime.inner.lock().expect("runtime lock poisoned");
            guard.runs.insert(
                run_id.clone(),
                RunState {
                    conn: Arc::clone(&conn),
                    session_id: session_id.clone(),
                    owner_token: owner_token.clone(),
                    instance_id: instance_id.clone(),
                    thread_id: thread_id.clone(),
                    steering_supported,
                },
            );
        }
        emit_process("running", None);
    } else {
        // Warm process (if any) already finished spawn + initialize.
        let (spawn_conn, spawn_events, spawn_requests) = if let Some(warm) = warm {
            preinit = Some(warm.init);
            (warm.conn, warm.events_rx, warm.client_requests_rx)
        } else {
            // The receivers come back separately: the run loop owns them exclusively,
            // while the connection itself is shared through an Arc.
            let spawn_started = std::time::Instant::now();
            let (conn_raw, streams) = match AgentConn::spawn(&spawn_config) {
                Ok(parts) => parts,
                Err(err) => {
                    let msg = err.to_string();
                    emit_process("crashed", Some(msg.clone()));
                    runtime
                        .finalize_run(&run_id, &thread_id, "failed", "failed", Some(msg))
                        .await?;
                    return Ok(());
                }
            };
            let crate::drivers::AgentStreams {
                events_rx: spawned_events,
                client_requests_rx: spawned_requests,
            } = streams;
            timing.spawn_ms = spawn_started.elapsed().as_millis() as u64;
            emit_process("spawned", None);
            if let Some(pid) = conn_raw.pid() {
                crate::processes::register_process(
                    pid,
                    crate::processes::ProcessMeta::new("agent")
                        .with_label(instance_id.clone())
                        .with_thread(thread_id.clone())
                        .with_run(run_id.clone())
                        .with_instance(instance_id.clone()),
                );
            }
            (Arc::new(conn_raw), spawned_events, spawned_requests)
        };
        conn = spawn_conn;
        events_rx = spawn_events;
        client_requests_rx = spawn_requests;
        applied_config = DesiredConfigMap::new();
        owner_token = {
            let inner = runtime.inner.lock().expect("runtime lock poisoned");
            inner.terminals.new_owner_token()
        };

        {
            let mut guard = runtime.inner.lock().expect("runtime lock poisoned");
            guard.runs.insert(
                run_id.clone(),
                RunState {
                    conn: Arc::clone(&conn),
                    session_id: String::new(),
                    owner_token: owner_token.clone(),
                    instance_id: instance_id.clone(),
                    thread_id: thread_id.clone(),
                    steering_supported: false,
                },
            );
        }

        let resolved = match resolve_session(
            &conn,
            &runtime,
            &thread_id,
            &instance_id,
            &owner_token,
            &run_id,
            &root,
            preinit.take(),
        )
        .await
        {
            Ok(resolved) => resolved,
            Err(err) => {
                let died = conn.died_on_own();
                let auth_required = matches!(
                    &err,
                    crate::PultError::Internal { code, .. } if code == "auth_required"
                );
                conn.kill();
                // The session never opened: its bearer and terminals must die
                // with the attempt, not linger until app shutdown.
                runtime.mcp_registry.revoke(&owner_token);
                runtime.gateway_tokens.revoke_owner(&owner_token);
                if died {
                    emit_process("crashed", Some(err.to_string()));
                } else if !auth_required {
                    emit_process("exited", None);
                }
                runtime
                    .finalize_run(
                        &run_id,
                        &thread_id,
                        "failed",
                        "failed",
                        Some(err.to_string()),
                    )
                    .await?;
                return Ok(());
            }
        };
        timing.handshake_ms = resolved.handshake_ms;
        timing.session_ms = resolved.session_ms;
        session_id = resolved.session_id;
        steering_supported = resolved.steering_supported;
        context_reset_reason = resolved.context_reset_reason;
        mcp_token = resolved.mcp_token;
        session_mcp_generation = resolved.mcp_generation;
        // A resumed session keeps the context it was given before.
        instructions = InstructionState {
            injected: resolved.resumed,
        };
        session_has_orchestrator = mcp_token.is_some();
        // A resumed session re-announces the prior transcript while `session/load`
        // is in flight. Persisting that replay would duplicate history in this
        // run: drop transcript items, keep session metadata.
        if resolved.resumed {
            while let Ok(kind) = events_rx.try_recv() {
                if matches!(
                    kind,
                    EventKind::CommandsUpdate { .. }
                        | EventKind::ConfigOptions { .. }
                        | EventKind::ModeChange { .. }
                        | EventKind::SessionInfo { .. }
                ) {
                    replayed_metadata.push(kind);
                }
            }
        }
        {
            let mut guard = runtime.inner.lock().expect("runtime lock poisoned");
            if let Some(state) = guard.runs.get_mut(&run_id) {
                state.session_id = session_id.clone();
                state.steering_supported = steering_supported;
            }
        }
        emit_process("running", None);
    }

    // Stop during spawn/handshake: the session exists, but the prompt must
    // never be sent. Tear down exactly like a cancelled turn.
    if runtime.cancel_requested(&run_id) {
        conn.kill();
        runtime.mcp_registry.revoke(&owner_token);
        runtime.gateway_tokens.revoke_owner(&owner_token);
        let terminals = {
            let inner = runtime.inner.lock().expect("runtime lock poisoned");
            Arc::clone(&inner.terminals)
        };
        terminals.release_owner(&owner_token);
        emit_process("exited", None);
        runtime
            .finalize_run(&run_id, &thread_id, "cancelled", "cancelled", None)
            .await?;
        return Ok(());
    }

    // A mode picked before this run existed is applied before the prompt; a
    // rejecting agent must not kill the send. Modes are re-sent every turn:
    // live mode changes are not observable here, and one round-trip is cheap.
    if let Some(mode_id) = mode.as_deref() {
        if let Err(err) = conn.set_mode(&session_id, mode_id).await {
            tracing::warn!(target: "pult::runtime",
                mode = %mode_id, error = %err, "desired mode was not applied");
        }
    }

    let terminals: Arc<TerminalRegistry> = {
        let inner = runtime.inner.lock().expect("runtime lock poisoned");
        Arc::clone(&inner.terminals)
    };
    let mut next_seq = runtime.store.next_seq(&run_id)?;
    for kind in replayed_metadata {
        let event = Event::new(run_id.clone(), next_seq, kind);
        next_seq += 1;
        let _ = runtime.store.append_event(&event);
        runtime.emit_run_event(&run_id, &event);
        runtime.apply_session_metadata(&thread_id, &instance_id, &event.kind);
    }
    // Visible, persisted warning: the transcript on screen is NOT the agent's
    // context for this run (load failed, no load support, or agent switch).
    if let Some(message) = context_reset_reason {
        let event = Event::new(
            run_id.clone(),
            next_seq,
            EventKind::Notice {
                level: "warning".to_string(),
                message,
            },
        );
        next_seq += 1;
        let _ = runtime.store.append_event(&event);
        runtime.emit_run_event(&run_id, &event);
    }
    // Hot-path batching: deltas coalesce, barriers and the 40 ms tick flush.
    let mut batcher = crate::runtime::batch::EventBatcher::new(run_id.clone(), next_seq);

    // Apply the thread's config picks to this fresh session, then tell the
    // timeline about the effective option set. A rejecting agent never kills
    // the prompt (В§5.4: stale picks must degrade, not fail). `model` goes
    // first because agents narrow dependent options (thought level) when the
    // model changes.
    let advertised_config = runtime.config_option_ids(&instance_id);
    let cached_config = runtime.config_options_for(&instance_id);
    let mut picks: Vec<(String, ConfigOptionValue)> = config
        .into_iter()
        .filter(|(id, _)| {
            advertised_config
                .as_ref()
                .is_none_or(|ids| ids.contains(id))
        })
        .filter(|(id, value)| {
            cached_config
                .as_ref()
                .is_none_or(|options| session_config_value_valid(options, id, value))
        })
        .collect();
    picks.sort_by_key(|(id, _)| config_apply_order(id));
    let config_started = std::time::Instant::now();
    for (config_id, value) in picks {
        // Compare at apply time: an earlier pick may have narrowed dependents.
        if applied_config.get(&config_id) == Some(&value) {
            continue;
        }
        match conn.set_config_option(&session_id, &config_id, value).await {
            Ok(result) => {
                sync_applied_config(&mut applied_config, &result.config_options);
                runtime.update_cached_config_options(&instance_id, result.config_options.clone());
                let flushed = batcher.push(EventKind::ConfigOptions {
                    options: result.config_options,
                });
                let _ = persist_event_batch(&runtime, &run_id, flushed);
            }
            Err(err) => {
                tracing::warn!(target: "pult::runtime",
                    config = %config_id, error = %err, "desired config was not applied");
                let flushed = batcher.push(EventKind::Notice {
                    level: "warning".to_string(),
                    message: format!("The agent rejected {config_id}: {err}"),
                });
                let _ = persist_event_batch(&runtime, &run_id, flushed);
            }
        }
    }
    timing.config_ms = config_started.elapsed().as_millis() as u64;
    let mut pending_permissions: HashMap<String, PendingPermission> = HashMap::new();
    // Allow answers scoped to this run: ACP callbacks check them before
    // touching files or spawning a terminal.
    let mut approval_grants: Vec<crate::runtime::permissions::ApprovalGrant> = Vec::new();
    let mut pending_elicitations: HashMap<String, PendingElicitation> = HashMap::new();
    let mut failure: Option<String> = None;
    // Assigned on every break path before the post-loop read.
    let mut stop_reason: Option<String>;

    // A Stop may land after the handshake/config phase; then the prompt is
    // never built or sent, and the common cleanup finalizes the run.
    stop_reason = if runtime.cancel_requested(&run_id) {
        Some("cancelled".to_string())
    } else {
        None
    };
    if stop_reason.is_none() {
        let mut content = Vec::with_capacity(2 + images.len());
        // Wire-only block rule: the user's text always goes first (adapters that
        // auto-title a session from the first text block must see the message),
        // and a slash command is never glued to the block.
        let instruction = if instructions.needs_injection(session_has_orchestrator, &text) {
            runtime
                .store
                .get_thread(&thread_id)
                .ok()
                .and_then(|thread| crate::orchestrator::instructions::prompt_context(&thread))
        } else {
            None
        };
        if instruction.is_some() {
            instructions.injected = true;
        }
        content.extend(prompt_content(&text, &images, instruction));
        let prompt_started = std::time::Instant::now();
        let prompt_fut = conn.prompt(&session_id, content);
        tokio::pin!(prompt_fut);
        let mut batch_tick = tokio::time::interval_at(
            tokio::time::Instant::now() + crate::runtime::batch::BATCH_WINDOW,
            crate::runtime::batch::BATCH_WINDOW,
        );

        loop {
            tokio::select! {
                _ = batch_tick.tick() => {
                    match persist_event_batch(&runtime, &run_id, batcher.flush_now()) {
                        Ok(()) => {}
                        Err(err) => {
                            failure = Some(format!("store: {err}"));
                            stop_reason = Some("failed".to_string());
                            break;
                        }
                    }
                }
                answer = answers_rx.recv() => {
                    if let Some((request_id, payload)) = answer {
                        match payload {
                            AnswerPayload::Permission { option_id } => {
                                if let Some(pending) = pending_permissions.remove(&request_id) {
                                    runtime
                                        .inner
                                        .lock()
                                        .expect("runtime lock poisoned")
                                        .pending_requests
                                        .remove(&(run_id.clone(), request_id.clone()));
                                    runtime
                                        .orchestrator
                                        .mark_child_status(&thread_id, "running");
                                    let flushed = batcher.push(EventKind::ApprovalResponse {
                                        request_id: request_id.clone(),
                                        option_id: option_id.clone(),
                                        auto: false,
                                    });
                                    let _ = persist_event_batch(&runtime, &run_id, flushed);
                                    // Remember allow_always per (instance, tool class).
                                    if let Some(option_id) = &option_id {
                                        if let Some(kind) =
                                            pending.option_kinds.get(option_id).cloned()
                                        {
                                            if kind.starts_with("allow") {
                                                // Only an explicit "always" is permanent; other
                                                // execute allows cover a single terminal spawn.
                                                let remaining_uses = if pending.tool_kind == "execute"
                                                    && kind != "allow_always"
                                                {
                                                    Some(1)
                                                } else {
                                                    None
                                                };
                                                approval_grants.push(
                                                    crate::runtime::permissions::ApprovalGrant {
                                                        tool_kind: pending.tool_kind.clone(),
                                                        paths: pending.paths.clone(),
                                                        remaining_uses,
                                                    },
                                                );
                                            }
                                            if crate::runtime::permissions::is_rememberable(&kind) {
                                                runtime.remember_decision(
                                                    &workspace_key(&root),
                                                    &instance_id,
                                                    &pending.tool_kind,
                                                    option_id,
                                                );
                                            }
                                        }
                                    }
                                    // Reply with the ORIGINAL wire id, not the key.
                                    let _ = conn
                                        .respond_client(pending.wire_id, permission_reply(option_id))
                                        .await;
                                }
                            }
                            AnswerPayload::Elicitation { action, content } => {
                                if let Some(pending) = pending_elicitations.remove(&request_id) {
                                    {
                                        let mut inner = runtime.inner.lock().expect("runtime lock poisoned");
                                        inner
                                            .pending_requests
                                            .remove(&(run_id.clone(), request_id.clone()));
                                        inner
                                            .pending_elicitations
                                            .remove(&(run_id.clone(), request_id.clone()));
                                    }
                                    runtime
                                        .orchestrator
                                        .mark_child_status(&thread_id, "running");
                                    let _ = conn
                                        .respond_client(
                                            pending.wire_id,
                                            elicitation_reply(action, content),
                                        )
                                        .await;
                                }
                            }
                            AnswerPayload::ConfigOption { config_id, value } => {
                                if let Some(options) = runtime.config_options_for(&instance_id) {
                                    if !session_config_value_valid(&options, &config_id, &value) {
                                        tracing::warn!(target: "pult::runtime",
                                            config = %config_id, "live config value is no longer advertised");
                                        let flushed = batcher.push(EventKind::Notice {
                                            level: "warning".to_string(),
                                            message: format!(
                                                "The agent no longer offers {config_id}={value:?}"
                                            ),
                                        });
                                        let _ = persist_event_batch(&runtime, &run_id, flushed);
                                        continue;
                                    }
                                }
                                match conn
                                    .set_config_option(&session_id, &config_id, value)
                                    .await
                                {
                                    Ok(result) => {
                                        sync_applied_config(&mut applied_config, &result.config_options);
                                        runtime.update_cached_config_options(
                                            &instance_id,
                                            result.config_options.clone(),
                                        );
                                        let flushed = batcher.push(EventKind::ConfigOptions {
                                            options: result.config_options,
                                        });
                                        let _ = persist_event_batch(&runtime, &run_id, flushed);
                                    }
                                    Err(err) => {
                                        tracing::warn!(target: "pult::runtime",
                                            config = %config_id, error = %err,
                                            "live config option was not applied");
                                        let flushed = batcher.push(EventKind::Notice {
                                            level: "warning".to_string(),
                                            message: format!(
                                                "The agent rejected {config_id}: {err}"
                                            ),
                                        });
                                        let _ = persist_event_batch(&runtime, &run_id, flushed);
                                    }
                                }
                            }
                        }
                    }
                }
                kind = events_rx.recv() => {
                    if let Some(kind) = kind {
                        if let Err(err) = apply_session_event(
                            &runtime, &run_id, &thread_id, &instance_id, &mut timing,
                            &mut batcher, &mut applied_config, prompt_started, kind,
                        ) {
                            failure = Some(err);
                            stop_reason = Some("failed".to_string());
                            break;
                        }
                    }
                }
                request = client_requests_rx.recv() => {
                    if let Some(request) = request {
                        match request {
                            ClientRequest::Permission { request_id, params } => {
                                if let Err(err) = handle_permission_request(
                                    &runtime, &conn, &run_id, &thread_id, &instance_id,
                                    &root, &mut batcher, &mut pending_permissions,
                                    &request_id, params,
                                )
                                .await
                                {
                                    failure = Some(format!("permission: {err}"));
                                    stop_reason = Some("failed".to_string());
                                    break;
                                }
                                if pending_permissions.contains_key(&request_id_key(&request_id)) {
                                    runtime
                                        .orchestrator
                                        .mark_child_status(&thread_id, "waiting_approval");
                                }
                            }
                            ClientRequest::ReadFile { request_id, params } => {
                                // File IO + UTF-8 decode must not stall a Tokio
                                // worker; the agent is waiting on this reply.
                                let root = root.clone();
                                let reply = match tokio::task::spawn_blocking(move || {
                                    read_file_sandboxed(&root, &params)
                                })
                                .await
                                {
                                    Ok(reply) => reply,
                                    Err(err) => Err(fs_error(format!("read task: {err}"))),
                                };
                                let _ = conn.respond_client(request_id, reply).await;
                            }
                            ClientRequest::WriteFile { request_id, params } => {
                                // Supervised writes need an approval for this exact
                                // path; a direct callback must not bypass the card.
                                // Approval check and write share one blocking task so
                                // they stay ordered and off the async worker.
                                let mode = runtime.permission_mode_for(&thread_id);
                                let grants = approval_grants.clone();
                                let root = root.clone();
                                let result = tokio::task::spawn_blocking(move || {
                                    match crate::runtime::permissions::authorize_write(
                                        mode, &grants, &root, &params.path,
                                    ) {
                                        Ok(()) => Ok(write_file_sandboxed(&root, &params)),
                                        Err(message) => Err(message),
                                    }
                                })
                                .await;
                                let (reply, change) = match result {
                                    Ok(Ok(written)) => written,
                                    Ok(Err(message)) => {
                                        let _ = conn
                                            .respond_client(
                                                request_id,
                                                Err(crate::protocol::jsonrpc::RpcError::new(
                                                    -32000,
                                                    message,
                                                )),
                                            )
                                            .await;
                                        continue;
                                    }
                                    Err(err) => (
                                        Err(fs_error(format!("write task: {err}"))),
                                        None,
                                    ),
                                };
                                if let Some((path, diff, added, removed)) = change {
                                    let flushed = batcher.push(EventKind::FileChanged {
                                        path,
                                        diff,
                                        added,
                                        removed,
                                    });
                                    let _ = persist_event_batch(&runtime, &run_id, flushed);
                                }
                                let _ = conn.respond_client(request_id, reply).await;
                            }
                            ClientRequest::Elicitation { request_id, params } => {
                                if let Err(err) = surface_elicitation(
                                    &runtime, &run_id, &mut batcher,
                                    &mut pending_elicitations, &request_id, params,
                                ) {
                                    failure = Some(format!("elicitation: {err}"));
                                    stop_reason = Some("failed".to_string());
                                    break;
                                }
                                runtime
                                    .orchestrator
                                    .mark_child_status(&thread_id, "waiting_input");
                            }
                            ClientRequest::TerminalCreate { request_id, params } => {
                                let mode = runtime.permission_mode_for(&thread_id);
                                if let Err(message) =
                                    crate::runtime::permissions::authorize_terminal(
                                        mode,
                                        &mut approval_grants,
                                    )
                                {
                                    let _ = conn
                                        .respond_client(
                                            request_id,
                                            Err(crate::protocol::jsonrpc::RpcError::new(
                                                -32000,
                                                message,
                                            )),
                                        )
                                        .await;
                                    continue;
                                }
                                let reply = handle_terminal_create(
                                    &terminals,
                                    &owner_token,
                                    &root,
                                    &params,
                                    Some(super::terminals::TerminalWakeOwner {
                                        thread_id: thread_id.clone(),
                                        run_id: run_id.clone(),
                                        instance_id: instance_id.clone(),
                                    }),
                                );
                                let _ = conn.respond_client(request_id, reply).await;
                            }
                            ClientRequest::TerminalOutput { request_id, params } => {
                                let reply = terminals.output(&params.terminal_id, &owner_token);
                                let _ = conn.respond_client(request_id, reply).await;
                            }
                            ClientRequest::TerminalWait { request_id, params } => {
                                // Answer from a detached task: waiting must not
                                // stall the event stream (В§9 no blocking lanes).
                                let conn = Arc::clone(&conn);
                                let terminals = Arc::clone(&terminals);
                                let owner = owner_token.clone();
                                tokio::spawn(async move {
                                    let reply =
                                        terminals.wait_for_exit(&params.terminal_id, &owner).await;
                                    let _ = conn.respond_client(request_id, reply).await;
                                });
                            }
                            ClientRequest::TerminalKill { request_id, params } => {
                                let reply = terminals.kill(&params.terminal_id, &owner_token);
                                let _ = conn.respond_client(request_id, reply).await;
                            }
                            ClientRequest::TerminalRelease { request_id, params } => {
                                let reply = terminals.release(&params.terminal_id, &owner_token);
                                let _ = conn.respond_client(request_id, reply).await;
                            }
                        }
                    }
                }
                result = &mut prompt_fut => {
                    timing.prompt_ms = prompt_started.elapsed().as_millis() as u64;
                    match result {
                        Ok(prompt) => {
                            stop_reason = Some(
                                serde_json::to_value(prompt.stop_reason)
                                    .ok()
                                    .and_then(|v| v.as_str().map(str::to_string))
                                    .unwrap_or_else(|| "end_turn".to_string()),
                            );
                        }
                        Err(err) => {
                            // A deliberate Stop kills the process; that is a
                            // cancellation, not an agent failure.
                            let cancelled = runtime
                                .inner
                                .lock()
                                .expect("runtime lock poisoned")
                                .cancelling_runs
                                .contains(&run_id);
                            if cancelled {
                                stop_reason = Some("cancelled".to_string());
                            } else {
                                failure = Some(err.to_string());
                                stop_reason = Some("failed".to_string());
                            }
                        }
                    }
                    break;
                }
            }
        }

        // The prompt reply can win the select while the turn's last notifications
        // are still queued; they belong to this run, not to the next pooled turn.
        if failure.is_none() {
            while let Ok(kind) = events_rx.try_recv() {
                if let Err(err) = apply_session_event(
                    &runtime,
                    &run_id,
                    &thread_id,
                    &instance_id,
                    &mut timing,
                    &mut batcher,
                    &mut applied_config,
                    prompt_started,
                    kind,
                ) {
                    failure = Some(err);
                    stop_reason = Some("failed".to_string());
                    break;
                }
            }
        }

        // The buffered tail must land (and get lower seq) before run_finished.
        if let Err(err) = persist_event_batch(&runtime, &run_id, batcher.flush_now()) {
            failure = Some(format!("store: {err}"));
            stop_reason = Some("failed".to_string());
        }
    }
    let final_reason = stop_reason.unwrap_or_else(|| "failed".to_string());
    let status = match final_reason.as_str() {
        "cancelled" => "cancelled",
        "failed" => "failed",
        _ => "finished",
    };
    // The agent dying mid-run is a designed error state (В§8 M7): check before
    // our own kill() so a crash is not mistaken for a normal shutdown.
    let crashed_mid_run = conn.died_on_own();
    // Park a healthy session for the next turn of this thread; cancel, crash,
    // failure, or a deleted thread must tear the process down instead.
    let can_park = !crashed_mid_run
        && failure.is_none()
        && !conn.is_dead()
        && matches!(
            final_reason.as_str(),
            "end_turn" | "max_tokens" | "max_turn_requests"
        )
        && runtime.store.get_thread(&thread_id).is_ok();
    if can_park {
        runtime.pool.park(
            thread_id.clone(),
            crate::runtime::pool::IdleConn {
                conn: Arc::clone(&conn),
                events_rx,
                client_requests_rx,
                session_id: session_id.clone(),
                owner_token: owner_token.clone(),
                instance_id: instance_id.clone(),
                steering_supported,
                root: root.clone(),
                spawn_sig,
                applied_config,
                // Re-applied next turn: live mode changes are not tracked here.
                applied_mode: None,
                // The token stays valid while the ACP connection lives; the
                // pool revokes it when this entry is killed or evicted.
                mcp_token,
                instructions_injected: instructions.injected,
                compaction_epoch: 0,
                mcp_generation: session_mcp_generation,
                last_used: std::time::Instant::now(),
            },
        );
        // Close the delete/park race: deletion may have committed between the
        // existence check above and the insert.
        if runtime.store.get_thread(&thread_id).is_err() {
            runtime.pool.invalidate_thread(&thread_id);
        }
    } else {
        conn.kill();
        // The agent process is gone, so its terminals and bearer are dead too.
        runtime.mcp_registry.revoke(&owner_token);
        runtime.gateway_tokens.revoke_owner(&owner_token);
        // The agent process is gone, so its terminals are unreachable: kill
        // their children instead of leaking orphaned processes.
        terminals.release_owner(&owner_token);
    }
    if crashed_mid_run {
        emit_process("crashed", failure.clone());
    } else {
        // Idle now (pooled or killed): clear the "running" dot without a
        // providers_instances_list round-trip.
        emit_process("exited", None);
    }
    // The agent stays warm: watch direct children that appeared during this
    // turn so a native background shell can still wake the thread.
    if can_park {
        if let Some(pid) = conn.pid() {
            let created_after =
                crate::events::now_millis() - turn_started.elapsed().as_millis() as i64;
            runtime.watch_native_children(&thread_id, pid, created_after);
        }
    }
    runtime
        .finalize_run(&run_id, &thread_id, status, &final_reason, failure)
        .await?;
    timing.total_ms = turn_started.elapsed().as_millis() as u64;
    runtime.sink.emit_run_timing(&timing);
    Ok(())
}

impl AgentRuntime {
    /// Start a run (В§4.2): registers the run, persists the user message, and
    /// hands the turn to a background task. Returns the created run. Callers
    /// that must respect an active run use [`AgentRuntime::send`].
    pub fn dispatch(
        self: &Arc<Self>,
        thread: &ThreadRecord,
        text: &str,
        images: &[ImageInput],
        instance_id: &str,
    ) -> Result<RunRecord, crate::PultError> {
        self.dispatch_with(thread, text, images, instance_id, None, None, None, false)
    }

    /// Wake/continuation run: the prompt reaches the agent, but no user bubble
    /// is persisted, so the transcript shows only the agent's answer.
    pub fn dispatch_hidden(
        self: &Arc<Self>,
        thread: &ThreadRecord,
        text: &str,
        images: &[ImageInput],
        instance_id: &str,
    ) -> Result<RunRecord, crate::PultError> {
        self.dispatch_with(thread, text, images, instance_id, None, None, None, true)
    }

    /// `dispatch` with optional per-message settings. A queued message carries
    /// the mode/config it was written with, so later picker changes cannot
    /// rewrite it. `claim_queue_id` makes the run row, the user message and the
    /// queue-row delete one transaction (C09).
    #[allow(clippy::too_many_arguments)]
    fn dispatch_with(
        self: &Arc<Self>,
        thread: &ThreadRecord,
        text: &str,
        images: &[ImageInput],
        instance_id: &str,
        mode_override: Option<String>,
        config_override: Option<DesiredConfigMap>,
        claim_queue_id: Option<&str>,
        hidden: bool,
    ) -> Result<RunRecord, crate::PultError> {
        if self.thread_deleting(&thread.id) {
            return Err(crate::PultError::with_code(
                "thread.deleting",
                "thread is being deleted",
            ));
        }
        let mut spawn_config = self.spawn_config_for(instance_id)?;
        // Resolve the folder before creating the run so a missing workspace is
        // an immediate typed error, not a failed run record.
        let root = self.workspace_root_for(thread)?;
        spawn_config.cwd = Some(root.clone());

        let desired = match config_override {
            Some(config) => config,
            None => self.desired_config(&thread.id),
        };
        let effective_config = self.filter_config_for_instance(instance_id, &desired);
        let model = desired_string(&effective_config, "model");
        let effort = effort_id_order()
            .iter()
            .find_map(|id| desired_string(&effective_config, id));
        let run = RunRecord {
            id: new_row_id("run", &thread.id),
            thread_id: thread.id.clone(),
            idx: self.store.run_count(&thread.id)? as i64,
            status: "running".to_string(),
            instance_id: instance_id.to_string(),
            model,
            mode: mode_override.or_else(|| self.desired_mode(&thread.id)),
            effort,
            started_at: now_millis(),
            stopped_at: None,
            stop_reason: None,
            error: None,
        };
        // The prompt keeps the composer's base64; only the transcript row
        // references one content-addressed file per image.
        let transcript_images = crate::history_images::store_images(&crate::pult_home(), images)?;
        let user_event = Event::new(
            run.id.clone(),
            self.store.next_seq(&run.id)?,
            EventKind::UserMessage {
                text: text.to_string(),
                images: transcript_images,
            },
        );
        // Register before the DB write so a threads_get landing in between
        // sees the run as live instead of a zombie. Check-and-insert under one
        // lock: two concurrent dispatches must not both start a run.
        {
            let mut inner = self.inner.lock().expect("runtime lock poisoned");
            if inner.deleting_threads.contains(&thread.id) {
                return Err(crate::PultError::with_code(
                    "thread.deleting",
                    "thread is being deleted",
                ));
            }
            if inner.threads_working.contains_key(&thread.id) {
                return Err(crate::PultError::with_code(
                    "thread.busy",
                    "thread already has an active run; queue instead",
                ));
            }
            inner
                .threads_working
                .insert(thread.id.clone(), run.id.clone());
            if hidden {
                inner.hidden_runs.insert(run.id.clone());
            }
        }
        if let Some(queue_id) = claim_queue_id {
            if let Err(err) = self
                .store
                .commit_claimed_queue_run(queue_id, &run, &user_event)
            {
                self.rollback_run(&run.id, &thread.id);
                return Err(err);
            }
            // The thread status is part of that transaction; only the UI
            // notification is left, and it cannot fail the accepted input.
            self.emit_thread_updated(&thread.id);
        } else {
            if let Err(err) = self.store.create_run(&run) {
                self.rollback_run(&run.id, &thread.id);
                return Err(err);
            }
            if !hidden {
                if let Err(err) = self.store.append_event(&user_event) {
                    return Err(self.abort_run_start(&run, &thread.id, err));
                }
            }
        }

        let (answers_tx, answers_rx) = mpsc::unbounded_channel::<(String, AnswerPayload)>();

        {
            let mut inner = self.inner.lock().expect("runtime lock poisoned");
            inner.answer_queues.insert(run.id.clone(), answers_tx);
        }
        if claim_queue_id.is_none() {
            if let Err(err) = self.set_thread_status(&thread.id, "working") {
                return Err(self.abort_run_start(&run, &thread.id, err));
            }
        }
        // Covers backend-created runs too (queue auto-dispatch): the UI
        // registers the record so the timeline can select it. Emitted after
        // every fallible step so a failed start never leaves a ghost run.
        self.emit("run:started", &RunStartedPayload { run: run.clone() });
        if !hidden {
            self.emit_run_event(&run.id, &user_event);
        }

        let this = Arc::clone(self);
        let run_id = run.id.clone();
        let thread_id = thread.id.clone();
        let instance_id = instance_id.to_string();
        let text = text.to_string();
        let prompt_images = images.to_vec();
        let mode = run.mode.clone();
        let config = effective_config;
        tokio::spawn(async move {
            let outcome = run_turn(RunTask {
                runtime: this,
                spawn_config,
                run_id,
                thread_id,
                instance_id,
                root,
                text,
                images: prompt_images,
                mode,
                config,
                answers_rx,
            })
            .await;
            if let Err(err) = outcome {
                tracing::error!(target: "pult::runtime", error = %err, "run task failed");
            }
        });

        Ok(run)
    }

    /// Removes a run's in-memory registration after it failed to start.
    fn rollback_run(&self, run_id: &str, thread_id: &str) {
        let mut inner = self.inner.lock().expect("runtime lock poisoned");
        inner.runs.remove(run_id);
        inner.answer_queues.remove(run_id);
        inner.threads_working.remove(thread_id);
    }

    /// Roll back a start that failed after the run row was written; the row is
    /// marked failed so a restart does not adopt a ghost "running" run.
    fn abort_run_start(
        &self,
        run: &RunRecord,
        thread_id: &str,
        err: crate::PultError,
    ) -> crate::PultError {
        self.rollback_run(&run.id, thread_id);
        let _ = self.store.finish_run(
            &run.id,
            now_millis(),
            "failed",
            Some("failed"),
            Some(&err.to_string()),
        );
        err
    }

    /// Queue-aware send (В§6.1 composer semantics): if the thread is working,
    /// the message is stored and auto-dispatches when the active run ends;
    /// otherwise it starts a run immediately.
    #[allow(clippy::too_many_arguments)]
    pub fn send(
        self: &Arc<Self>,
        thread: &ThreadRecord,
        text: &str,
        images: &[ImageInput],
        instance_id: &str,
        mode: Option<&str>,
        config: &DesiredConfigMap,
    ) -> Result<SendOutcome, crate::PultError> {
        self.send_bounded(
            thread,
            text,
            images,
            instance_id,
            mode,
            config,
            usize::MAX,
            0,
        )
    }

    /// `send` with a bounded subagent queue: dedup identical text inside the
    /// window and refuse to grow past `max_queue_depth`.
    #[allow(clippy::too_many_arguments)]
    pub fn send_bounded(
        self: &Arc<Self>,
        thread: &ThreadRecord,
        text: &str,
        images: &[ImageInput],
        instance_id: &str,
        mode: Option<&str>,
        config: &DesiredConfigMap,
        max_queue_depth: usize,
        dedup_window_ms: i64,
    ) -> Result<SendOutcome, crate::PultError> {
        if self.thread_deleting(&thread.id) {
            return Err(crate::PultError::with_code(
                "thread.deleting",
                "thread is being deleted",
            ));
        }
        // Snapshot the effective settings for THIS message: desired picks plus
        // the ones the composer sent with it.
        let mut snapshot = self.desired_config(&thread.id);
        for (id, value) in config {
            snapshot.insert(id.clone(), value.clone());
        }
        let mode = mode.map(str::to_string);
        let active = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            inner.threads_working.get(&thread.id).cloned()
        };
        if active.is_none() {
            match self.dispatch_with(
                thread,
                text,
                images,
                instance_id,
                mode.clone(),
                Some(snapshot.clone()),
                None,
                false,
            ) {
                Ok(run) => {
                    // Persist the picker state only after this message owns the
                    // thread; a queued message must not rewrite the active run.
                    if let Some(mode) = &mode {
                        let key = format!("thread_mode:{}", thread.id);
                        let _ = self
                            .store
                            .set_setting(&key, &serde_json::Value::String(mode.clone()));
                    }
                    self.save_desired_config(&thread.id, &snapshot)?;
                    return Ok(SendOutcome {
                        run: Some(run),
                        queued: false,
                        queue_id: None,
                    });
                }
                // Lost the race to a concurrent send: queue behind its run
                // instead of refusing the message.
                Err(err) if is_thread_busy(&err) => {
                    tracing::debug!(target: "pult::runtime", error = %err,
                        "send raced with dispatch; queueing instead");
                }
                Err(err) => return Err(err),
            }
        }
        let item = QueueItem {
            id: new_row_id("q", &thread.id),
            thread_id: thread.id.clone(),
            instance_id: instance_id.to_string(),
            text: text.to_string(),
            images: images.to_vec(),
            mode,
            config_options: snapshot.into_iter().collect(),
            created_at: now_millis(),
        };
        let pending = self.store.list_queue(&thread.id)?;
        if dedup_window_ms > 0 {
            if let Some(existing) = pending.iter().rev().find(|entry| {
                entry.text == text && item.created_at - entry.created_at <= dedup_window_ms
            }) {
                return Ok(SendOutcome {
                    run: None,
                    queued: true,
                    queue_id: Some(existing.id.clone()),
                });
            }
        }
        if pending.len() >= max_queue_depth {
            return Err(crate::PultError::with_code(
                "queue.full",
                format!("subagent queue is full ({max_queue_depth})"),
            ));
        }
        self.store.enqueue_queue_item(&item)?;
        self.emit_queue_updated(&thread.id);
        // The active run may have finished between the check above and this
        // insert: nobody would drain that queue, so start it here.
        if self.active_run_for(&thread.id).is_none() {
            self.auto_dispatch_queue(&thread.id);
        }
        Ok(SendOutcome {
            run: None,
            queued: true,
            queue_id: Some(item.id),
        })
    }

    /// The thread's live run id, if any (В§4.2: at most one active run).
    /// True once the spawned turn has registered its live connection. Stop
    /// before that point is a no-op, so callers that must cancel reliably wait.
    pub fn live_run_registered(&self, run_id: &str) -> bool {
        self.inner
            .lock()
            .expect("runtime lock poisoned")
            .runs
            .contains_key(run_id)
    }

    pub fn active_run_for(&self, thread_id: &str) -> Option<String> {
        self.inner
            .lock()
            .expect("runtime lock poisoned")
            .threads_working
            .get(thread_id)
            .cloned()
    }

    /// Marks a thread as being deleted: no new runs, no queue drain.
    pub fn begin_delete_thread(&self, thread_id: &str) {
        self.inner
            .lock()
            .expect("runtime lock poisoned")
            .deleting_threads
            .insert(thread_id.to_string());
    }

    pub fn finish_delete_thread(&self, thread_id: &str) {
        self.inner
            .lock()
            .expect("runtime lock poisoned")
            .deleting_threads
            .remove(thread_id);
    }

    fn thread_deleting(&self, thread_id: &str) -> bool {
        self.inner
            .lock()
            .expect("runtime lock poisoned")
            .deleting_threads
            .contains(thread_id)
    }

    /// Sends a queued message now, without cancelling the active turn.
    ///
    /// Agents that advertise `_session/steering` get the message injected into
    /// the running turn; everyone else gets it moved to the head of the queue
    /// so it runs next. Neither path sends `session/cancel`.
    pub async fn steer(
        self: &Arc<Self>,
        thread_id: &str,
        queue_id: &str,
    ) -> Result<(), crate::PultError> {
        let Some(run_id) = self.active_run_for(thread_id) else {
            self.store.move_queue_item_to_head(thread_id, queue_id)?;
            self.emit_queue_updated(thread_id);
            self.auto_dispatch_queue(thread_id);
            return Ok(());
        };
        // Read the live session under the lock; never hold it across an await.
        let live = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            inner.runs.get(&run_id).map(|state| {
                (
                    Arc::clone(&state.conn),
                    state.session_id.clone(),
                    state.steering_supported,
                )
            })
        };
        let Some((conn, session_id, steering_supported)) = live else {
            // The run ended between the lookup and now: the queue is free.
            self.store.move_queue_item_to_head(thread_id, queue_id)?;
            self.emit_queue_updated(thread_id);
            if self.active_run_for(thread_id).is_none() {
                self.auto_dispatch_queue(thread_id);
            }
            return Ok(());
        };
        if !steering_supported || session_id.is_empty() {
            // No live steering (e.g. agy_acp_server.exe, or a run that is
            // still opening its session): prioritize the message; the active
            // turn keeps going.
            self.store.move_queue_item_to_head(thread_id, queue_id)?;
            self.emit_queue_updated(thread_id);
            if self.active_run_for(thread_id).is_none() {
                self.auto_dispatch_queue(thread_id);
            }
            return Ok(());
        }

        // Claim the item so a concurrent queue drain cannot run it twice.
        self.store.move_queue_item_to_head(thread_id, queue_id)?;
        let claim = new_row_id("steer", thread_id);
        let item = match self.store.claim_queue_head(thread_id, &claim)? {
            Some(item) if item.id == queue_id => item,
            other => {
                if let Some(item) = other {
                    let _ = self.store.release_queue_claim(&item.id);
                }
                self.emit_queue_updated(thread_id);
                return Ok(());
            }
        };
        // Prepare the transcript reference before the provider accepts: a
        // message the agent injected must always have its history row.
        let transcript_images =
            match crate::history_images::store_images(&crate::pult_home(), &item.images) {
                Ok(images) => images,
                Err(err) => {
                    let _ = self.store.release_queue_claim(&item.id);
                    self.emit_queue_updated(thread_id);
                    return Err(err);
                }
            };
        let mut content = Vec::with_capacity(1 + item.images.len());
        content.push(crate::protocol::types::ContentBlock::text(
            item.text.clone(),
        ));
        for image in &item.images {
            content.push(crate::protocol::types::ContentBlock::Image {
                data: image.data.clone(),
                mime_type: image.mime_type.clone(),
            });
        }
        match conn.steer(&session_id, content).await {
            Ok(result)
                if matches!(
                    result.outcome,
                    crate::protocol::types::SteerOutcome::Injected
                        | crate::protocol::types::SteerOutcome::StartedNewTurn
                ) =>
            {
                // The active turn owns the message now: show it once, on the
                // run it joined (the adapter echo is dropped in apply_session_event).
                // Recording and consuming the queue row are one transaction:
                // requeueing after the provider accepted would send it twice.
                let event = match self.store.commit_steered_queue_message(
                    &item.id,
                    &run_id,
                    EventKind::UserMessage {
                        text: item.text.clone(),
                        images: transcript_images,
                    },
                ) {
                    Ok(event) => event,
                    Err(err) => {
                        // The provider has the message; the transcript could
                        // not record it. Keep the row out of the queue and
                        // report the indeterminate outcome instead of retrying.
                        let _ = self.store.remove_queue_item(&item.id);
                        self.emit_queue_error(
                            thread_id,
                            &item.id,
                            &format!("the agent accepted the steer but it was not saved: {err}"),
                        );
                        self.emit_queue_updated(thread_id);
                        return Err(crate::PultError::with_code(
                            "steer.indeterminate",
                            "the agent accepted the message but it could not be recorded",
                        ));
                    }
                };
                self.emit_run_event(&run_id, &event);
                self.emit_queue_updated(thread_id);
                Ok(())
            }
            failed => {
                if let Err(err) = &failed {
                    tracing::warn!(target: "pult::runtime",
                        error = %err, "steering was not injected");
                }
                // Keep the message at the head of the queue for the next turn.
                self.store.release_queue_claim(&item.id)?;
                self.emit_queue_updated(thread_id);
                if self.active_run_for(thread_id).is_none() {
                    self.auto_dispatch_queue(thread_id);
                    return Ok(());
                }
                match failed {
                    Err(err) => Err(crate::PultError::internal(format!("steer failed: {err}"))),
                    Ok(_) => Ok(()),
                }
            }
        }
    }

    /// Stop button / Esc: cancel the active run's prompt turn (В§5.3).
    pub fn cancel(self: &Arc<Self>, run_id: &str) -> Result<(), crate::PultError> {
        self.cancel_with_opts(run_id, false, true)
    }

    /// Stop with escalation: the cancel notification is advisory, so a run
    /// that ignores it (hung CLI) is killed after a grace period. `force`
    /// skips the grace period entirely.
    pub fn cancel_with_force(
        self: &Arc<Self>,
        run_id: &str,
        force: bool,
    ) -> Result<(), crate::PultError> {
        self.cancel_with_opts(run_id, force, true)
    }

    /// Explicit turn replacement for orchestrator `mode: "interrupt"` / urgent
    /// steering: the queued message runs next on the same thread. It must not
    /// cascade: sending a new message to the parent is not a Stop, and running
    /// subagents keep working. Queue Steer from the composer never uses this.
    pub fn cancel_for_steer(self: &Arc<Self>, run_id: &str) -> Result<(), crate::PultError> {
        self.cancel_with_opts(run_id, false, false)
    }

    fn cancel_with_opts(
        self: &Arc<Self>,
        run_id: &str,
        force: bool,
        cascade_children: bool,
    ) -> Result<(), crate::PultError> {
        let (live, thread_id) = {
            let mut inner = self.inner.lock().expect("runtime lock poisoned");
            let thread_id = inner
                .threads_working
                .iter()
                .find(|(_, id)| id.as_str() == run_id)
                .map(|(thread, _)| thread.clone())
                .unwrap_or_default();
            match inner.runs.get(run_id) {
                Some(state) => {
                    let live = (
                        Arc::clone(&state.conn),
                        state.session_id.clone(),
                        state.owner_token.clone(),
                    );
                    inner.cancelling_runs.insert(run_id.to_string());
                    (Some(live), thread_id)
                }
                // Accepted but still starting: no RunState yet, so record the
                // intent instead of failing. run_turn checks it before the
                // spawn and again before the prompt.
                None if !thread_id.is_empty() => {
                    inner.cancelling_runs.insert(run_id.to_string());
                    (None, thread_id)
                }
                None => {
                    return Err(crate::PultError::internal(format!(
                        "run {run_id} is not active"
                    )))
                }
            }
        };
        self.emit(
            "run:cancelling",
            &serde_json::json!({ "runId": run_id, "threadId": thread_id }),
        );
        // Only an explicit Stop cascades: no child or grandchild outlives the
        // run the user asked to stop. A Steer is just the next message.
        if cascade_children {
            self.orchestrator.cancel_subtree(&thread_id, force);
            self.orchestrator.cancel_background_for_thread(&thread_id);
        }
        let Some((conn, session_id, owner_token)) = live else {
            return Ok(());
        };
        if force {
            conn.kill();
            let terminals = {
                let inner = self.inner.lock().expect("runtime lock poisoned");
                Arc::clone(&inner.terminals)
            };
            terminals.release_owner(&owner_token);
            return Ok(());
        }
        let handle = tokio::runtime::Handle::try_current().map_err(|_| {
            crate::PultError::internal("no tokio runtime - cannot reach the agent process")
        })?;
        handle.spawn(async move {
            if let Err(err) = conn.cancel(&session_id).await {
                tracing::warn!(target: "pult::runtime", error = %err, "cancel failed");
            }
        });
        let runtime = Arc::clone(self);
        let grace_run = run_id.to_string();
        handle.spawn(async move {
            let grace_ms = std::env::var("PULT_CANCEL_GRACE_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(5_000);
            tokio::time::sleep(std::time::Duration::from_millis(grace_ms)).await;
            let still_active = {
                let inner = runtime.inner.lock().expect("runtime lock poisoned");
                inner.cancelling_runs.contains(&grace_run) && inner.runs.contains_key(&grace_run)
            };
            if still_active {
                tracing::warn!(target: "pult::runtime", run_id = %grace_run,
                    "agent ignored cancel; force-killing the run");
                runtime.kill_run_async(&grace_run).await;
            }
        });
        Ok(())
    }

    /// Did the user press Stop while this run was still starting?
    fn cancel_requested(&self, run_id: &str) -> bool {
        self.inner
            .lock()
            .expect("runtime lock poisoned")
            .cancelling_runs
            .contains(run_id)
    }

    /// Force-kills a run's agent process (thread delete: a wedged agent may
    /// ignore `session/cancel` and keep its worktree files open).
    pub fn kill_run(&self, run_id: &str) {
        let Some((conn, owner_token)) = self.run_kill_target(run_id) else {
            return;
        };
        conn.kill();
        // The process is gone: its terminals are unreachable.
        self.release_run_terminals(&owner_token);
    }

    /// Async twin for runtime/IPC tasks: `taskkill` runs on a blocking pool
    /// thread instead of stalling a Tokio worker.
    pub async fn kill_run_async(&self, run_id: &str) {
        let Some((conn, owner_token)) = self.run_kill_target(run_id) else {
            return;
        };
        conn.kill_async().await;
        self.release_run_terminals(&owner_token);
    }

    fn run_kill_target(&self, run_id: &str) -> Option<(Arc<AgentConn>, String)> {
        let inner = self.inner.lock().expect("runtime lock poisoned");
        inner
            .runs
            .get(run_id)
            .map(|state| (Arc::clone(&state.conn), state.owner_token.clone()))
    }

    fn release_run_terminals(&self, owner_token: &str) {
        let terminals = {
            let inner = self.inner.lock().expect("runtime lock poisoned");
            Arc::clone(&inner.terminals)
        };
        terminals.release_owner(owner_token);
    }
}

impl AgentRuntime {
    async fn finalize_run(
        self: &Arc<Self>,
        run_id: &str,
        thread_id: &str,
        status: &str,
        stop_reason: &str,
        failure: Option<String>,
    ) -> Result<(), crate::PultError> {
        // Arm before the checkpoint await: a terminal that exits while the git
        // snapshot runs must still become Pending, not be suppressed as
        // "already exited before arming".
        self.terminals()
            .arm_after_run(run_id, stop_reason == "cancelled");
        match self.store.finish_run_with_terminal_event(
            run_id,
            thread_id,
            now_millis(),
            status,
            stop_reason,
            failure.as_deref(),
            EventKind::RunFinished {
                stop_reason: stop_reason.to_string(),
                error: failure.clone(),
            },
        ) {
            Ok(event) => {
                // Publish only after the transcript, the run row and the
                // settled thread are one committed fact.
                self.emit_run_event(run_id, &event);
            }
            Err(err) => {
                tracing::warn!(target: "pult::runtime",
                    error = %err, "terminal run commit failed; falling back");
                let fallback = Event::new(
                    run_id.to_string(),
                    self.store.next_seq(run_id).unwrap_or(0),
                    EventKind::RunFinished {
                        stop_reason: stop_reason.to_string(),
                        error: failure.clone(),
                    },
                );
                if self.store.append_event(&fallback).is_ok() {
                    self.emit_run_event(run_id, &fallback);
                }
                let _ = self.store.finish_run(
                    run_id,
                    now_millis(),
                    status,
                    Some(stop_reason),
                    failure.as_deref(),
                );
                let _ = self.store.set_thread_status(thread_id, "settled");
            }
        };
        // Child runs settle their delegated-task row only after the run is no
        // longer "working": a steer that lands in between sees a free thread
        // and dispatches a follow-up instead of racing a finished task.
        if let Some(detail) = &failure {
            tracing::warn!(target: "pult::runtime", detail = %detail, "run ended with failure");
        }
        // The settled status committed with the terminal event above, before
        // the working claim is released: a send accepted in the gap cannot be
        // overwritten back to settled.
        // Hold the thread through the capture: a manual or queued next turn
        // must not race the checkpoint's git snapshot. The provider is already
        // done (RunFinished was emitted), so this only delays the next start.
        if let Ok(thread) = self.store.get_thread(thread_id) {
            self.checkpoint_turn(&thread, run_id).await;
        }
        let deleting = {
            let mut guard = self.inner.lock().expect("runtime lock poisoned");
            guard.runs.remove(run_id);
            guard.answer_queues.remove(run_id);
            guard.threads_working.remove(thread_id);
            guard.cancelling_runs.remove(run_id);
            guard.hidden_runs.remove(run_id);
            guard.pending_requests.retain(|(run, _)| run != run_id);
            guard
                .pending_elicitations
                .retain(|(run, _), _| run != run_id);
            guard.mcp_elicitations.retain(|(run, _), _| run != run_id);
            guard.deleting_threads.contains(thread_id)
        };
        self.emit_thread_updated(thread_id);
        self.orchestrator.finish_child_run(
            thread_id,
            run_id,
            status,
            stop_reason,
            failure.as_deref(),
        );
        if deleting {
            // The thread is going away: never start its next queued message.
            return Ok(());
        }
        // Queue auto-dispatch: the oldest queued message starts its own run
        // now that the thread is free (В§6.1 queue semantics).
        self.auto_dispatch_queue(thread_id);
        // A child may have finished while this parent was busy: deliver the
        // batched result now that the thread is idle and the queue is empty.
        if self.active_run_for(thread_id).is_none() {
            self.orchestrator.wake_parent_if_idle(thread_id);
        }
        Ok(())
    }
}

impl AgentRuntime {
    /// Claims the queue head and dispatches it, if the thread has one queued.
    /// The claim is atomic (two dispatchers cannot run the same row) and the
    /// run row + user event + queue delete commit in one transaction (C09).
    /// Best-effort: a dispatch error releases the claim, the message is kept.
    pub(super) fn auto_dispatch_queue(self: &Arc<Self>, thread_id: &str) {
        if self.thread_deleting(thread_id) {
            return;
        }
        let claim = new_row_id("claim", thread_id);
        match self.store.claim_queue_head(thread_id, &claim) {
            Ok(Some(item)) => {
                let thread = match self.store.get_thread(thread_id) {
                    Ok(thread) => thread,
                    Err(err) => {
                        tracing::error!(target: "pult::runtime",
                            error = %err, "queue dispatch: thread vanished");
                        let _ = self.store.release_queue_claim(&item.id);
                        return;
                    }
                };
                match self.dispatch_with(
                    &thread,
                    &item.text,
                    &item.images,
                    &item.instance_id,
                    item.mode.clone(),
                    Some(item.config_options.clone().into_iter().collect()),
                    Some(&item.id),
                    false,
                ) {
                    Ok(run) => {
                        // A queued steer becomes the task's new live run.
                        self.orchestrator.attach_child_run(thread_id, &run.id);
                    }
                    Err(err) => {
                        tracing::error!(target: "pult::runtime",
                            error = %err, "queue auto-dispatch failed");
                        // A failed dispatch must not eat the user's message.
                        let _ = self.store.release_queue_claim(&item.id);
                        // A concurrent run won the thread: its finalize drains
                        // the queue, unless it already ended in this gap.
                        if is_thread_busy(&err) && self.active_run_for(thread_id).is_none() {
                            self.auto_dispatch_queue(thread_id);
                        } else if !is_thread_busy(&err) {
                            // A queued steer whose next run cannot start must
                            // close the subagent card instead of hanging.
                            self.emit_queue_error(thread_id, &item.id, &err.to_string());
                            self.orchestrator
                                .mark_dispatch_failed(thread_id, &err.to_string());
                        }
                    }
                }
                self.emit_queue_updated(thread_id);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(target: "pult::runtime", error = %err, "queue claim failed");
            }
        }
    }
}
