//! User-facing PTY terminals (§4.3 `terminal.create/write/resize/kill`, M5):
//! real pseudo-terminals via ConPTY (portable-pty) so TUIs render, streamed
//! to the UI as coalesced `terminal:pty` events (§4.3 16–32 ms batching).
//! These are the *panel* terminals; the ACP `terminal/*` callbacks keep their
//! own pipe-based registry in `terminals.rs`.
//!
//! Restart policy: PTYs are children of the pult process — an app restart
//! ends them by definition. The registry is memory-only and the UI surfaces
//! that as "the terminal ended with the app" (clean restart policy, §8 M5).
//!
//! Lifecycle: the reader thread feeds a bounded queue with `blocking_send`
//! (backpressure, never unbounded growth) and drops the sender at EOF. The
//! coalescer caps its pending buffer, reports the exit once the child is
//! reaped (after sweeping bytes already queued; receiver close is the other
//! EOF signal), then discards the live state. Master/writer/child handles are
//! killed, waited and dropped on a dedicated thread because ConPTY teardown
//! can block; only small metadata stays for `list`/`info`.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write as IoWrite};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::PultError;

/// Output coalescing window (§4.3: never one event per chunk).
const FLUSH_INTERVAL_MS: u64 = 24;
/// PTY read chunk size — larger reads just split across chunks naturally.
const READ_CHUNK: usize = 8192;
/// Reader→coalescer queue bound (chunks): backpressure instead of growth.
const READ_QUEUE_CHUNKS: usize = 32;
/// Coalescer buffer bound: a full buffer flushes early, so sustained output
/// cannot grow memory past this (plus at most one read chunk).
const MAX_PENDING_BYTES: usize = 256 * 1024;
/// Resource-free finished metadata kept for list/info.
const MAX_FINISHED_PTYS: usize = 64;
/// Reader closed before the child was waitable (EOF-first): poll the child
/// for this long so the real exit code survives instead of a forced -1.
const EOF_EXIT_GRACE: Duration = Duration::from_secs(2);

/// Live terminal: one `PtyInfo` snapshot (its `exit` is the single observed
/// exit) plus the handles needed while it runs.
struct PtyState {
    /// Published snapshot: `exit` stays None until finalization.
    info: PtyInfo,
    /// Internal early observation: closes input and stops the child, but is
    /// never exposed through list/info before the drain completes.
    observed_exit: Option<i32>,
    writer: Option<Box<dyn IoWrite + Send>>,
    master: Option<Box<dyn MasterPty + Send>>,
    child: Option<Box<dyn Child + Send + Sync>>,
    /// OS pid for Diagnostics; unregistered when the child exits.
    pid: Option<u32>,
    /// Thread deleted or app shutting down: never keep a tombstone.
    forgotten: bool,
}

impl PtyState {
    fn take_resources(&mut self) -> Teardown {
        Teardown {
            writer: self.writer.take(),
            master: self.master.take(),
            child: self.child.take(),
        }
    }
}

/// Handles whose drop can wait on ConPTY; waited and dropped on a dedicated
/// thread. The kill is sent by the caller before it returns.
struct Teardown {
    writer: Option<Box<dyn IoWrite + Send>>,
    master: Option<Box<dyn MasterPty + Send>>,
    child: Option<Box<dyn Child + Send + Sync>>,
}

impl Teardown {
    fn spawn_drop(self) {
        if self.writer.is_none() && self.master.is_none() && self.child.is_none() {
            return;
        }
        std::thread::spawn(move || {
            let Teardown {
                writer,
                master,
                child,
            } = self;
            drop(writer);
            if let Some(mut child) = child {
                // Dropping portable-pty's child does not reap on Unix.
                let _ = child.wait();
            }
            drop(master);
        });
    }
}

#[derive(Default)]
struct RegistryState {
    live: HashMap<String, Arc<Mutex<PtyState>>>,
    /// Bounded, handle-free metadata for ended terminals.
    finished: VecDeque<PtyInfo>,
    /// Shutdown gate: a late `create` must not insert after the drain.
    closed: bool,
}

struct Shared {
    state: Mutex<RegistryState>,
    sink: Arc<dyn crate::runtime::EventSink>,
    next_id: AtomicU64,
}

impl Shared {
    fn registry(&self) -> std::sync::MutexGuard<'_, RegistryState> {
        self.state.lock().expect("pty registry lock poisoned")
    }

    fn live(&self, terminal_id: &str) -> Option<Arc<Mutex<PtyState>>> {
        self.registry().live.get(terminal_id).cloned()
    }

    fn finished_info(&self, terminal_id: &str) -> Option<PtyInfo> {
        self.registry()
            .finished
            .iter()
            .rev()
            .find(|info| info.terminal_id == terminal_id)
            .cloned()
    }

    fn owner(&self, terminal_id: &str) -> Option<String> {
        if let Some(state) = self.live(terminal_id) {
            return Some(
                state
                    .lock()
                    .expect("pty lock poisoned")
                    .info
                    .thread_id
                    .clone(),
            );
        }
        self.finished_info(terminal_id).map(|info| info.thread_id)
    }

    fn ended_error(&self, terminal_id: &str) -> PultError {
        if self.finished_info(terminal_id).is_some() {
            input_closed()
        } else {
            unknown_terminal(terminal_id)
        }
    }

    /// Publishes the observed exit and moves the terminal to bounded metadata
    /// in one registry-locked step; `info.exit` is never set on a live entry.
    fn finish(&self, state: &Arc<Mutex<PtyState>>, code: i32) {
        let mut registry = self.registry();
        let mut guard = state.lock().expect("pty lock poisoned");
        guard.info.exit = Some(code);
        registry.live.remove(&guard.info.terminal_id);
        if guard.forgotten {
            return;
        }
        registry.finished.push_back(guard.info.clone());
        if registry.finished.len() > MAX_FINISHED_PTYS {
            registry.finished.pop_front();
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PtyInfo {
    pub terminal_id: String,
    pub thread_id: String,
    pub title: String,
    pub exit: Option<i32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyOutputPayload {
    pub terminal_id: String,
    pub thread_id: String,
    /// Base64 of raw PTY bytes (survives multi-byte splits losslessly).
    pub data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyCreateParams {
    pub thread_id: String,
    /// Working directory (the thread workspace, sandbox-checked upstream).
    pub cwd: PathBuf,
    /// Overrides the default shell (`powershell -NoLogo`); argv[0] is the
    /// program, the rest are arguments.
    pub command: Option<Vec<String>>,
    pub rows: u16,
    pub cols: u16,
}

pub struct PtyRegistry {
    shared: Arc<Shared>,
}

/// Shell used when the caller did not name one. Windows has no `$SHELL`.
fn default_shell() -> (String, Vec<String>) {
    #[cfg(windows)]
    {
        ("powershell".to_string(), vec!["-NoLogo".to_string()])
    }
    #[cfg(not(windows))]
    {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string());
        (shell, Vec::new())
    }
}

impl PtyRegistry {
    pub fn new(sink: Arc<dyn crate::runtime::EventSink>) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(RegistryState::default()),
                sink,
                next_id: AtomicU64::new(0),
            }),
        }
    }

    /// Spawns a PTY running `command` (or the default shell) in `cwd` and
    /// starts the output pump: reader thread → channel → coalescing task.
    ///
    /// ConPTY note: on session start the child's console emits `\x1b[6n` (a
    /// cursor-position report request) and stalls until the terminal side
    /// answers. The REAL terminal (xterm.js) replies through `terminal_pty_
    /// write` with truthful coordinates — the backend never forges it.
    pub fn create(&self, params: &PtyCreateParams) -> Result<PtyInfo, PultError> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: params.rows.max(2),
                cols: params.cols.max(8),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| PultError::internal(format!("openpty: {e}")))?;

        let (program, args) = match &params.command {
            Some(argv) if !argv.is_empty() => (argv[0].clone(), argv[1..].to_vec()),
            _ => default_shell(),
        };
        let mut cmd = CommandBuilder::new(&program);
        cmd.args(&args);
        // canonicalize() yields `\\?\C:\…` on Windows; PowerShell would show
        // the ugly `FileSystem::\\?\…` location, so strip the prefix back to
        // a plain path for the child's cwd.
        let cwd_plain = params.cwd.to_string_lossy();
        let cwd_plain = cwd_plain.strip_prefix(r"\\?\").unwrap_or(&cwd_plain);
        cmd.cwd(PathBuf::from(cwd_plain));
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| PultError::internal(format!("pty spawn {program}: {e}")))?;
        let pid = child.process_id();
        if let Some(pid) = pid {
            crate::processes::job::adopt(pid);
        }
        // ConPTY keeps handles in the slave; drop our end after spawn.
        drop(pair.slave);

        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| PultError::internal(format!("pty reader: {e}")))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| PultError::internal(format!("pty writer: {e}")))?;

        let terminal_id = format!(
            "pty-{}-{}",
            crate::events::now_millis(),
            self.shared.next_id.fetch_add(1, Ordering::Relaxed)
        );
        let title = if args.is_empty() {
            program.clone()
        } else {
            format!("{program} {}", args.join(" "))
        };
        if let Some(pid) = pid {
            crate::processes::register_process(
                pid,
                crate::processes::ProcessMeta::new("terminal")
                    .with_label(&program)
                    .with_thread(&params.thread_id),
            );
        }
        let state = Arc::new(Mutex::new(PtyState {
            info: PtyInfo {
                terminal_id: terminal_id.clone(),
                thread_id: params.thread_id.clone(),
                title: title.trim().to_string(),
                exit: None,
            },
            observed_exit: None,
            writer: Some(writer),
            master: Some(pair.master),
            child: Some(child),
            pid,
            forgotten: false,
        }));

        let inserted = {
            let mut registry = self.shared.registry();
            if registry.closed {
                false
            } else {
                registry
                    .live
                    .insert(terminal_id.clone(), Arc::clone(&state));
                true
            }
        };
        if !inserted {
            let (pid, teardown) = {
                let mut guard = state.lock().expect("pty lock poisoned");
                // Kill synchronously so the never-exposed child cannot race
                // shutdown; only the wait/drop goes to the teardown thread.
                if let Some(child) = guard.child.as_mut() {
                    let _ = child.kill();
                }
                (guard.pid.take(), guard.take_resources())
            };
            if let Some(pid) = pid {
                crate::processes::unregister_process(pid);
            }
            teardown.spawn_drop();
            return Err(PultError::internal("pty registry shut down"));
        }

        // Reader thread (blocking std Read — portable-pty provides no async
        // reader) feeds a bounded queue; `blocking_send` gives the PTY pipe
        // backpressure. Dropping the sender is the EOF signal.
        let (tx, rx) = mpsc::channel::<Vec<u8>>(READ_QUEUE_CHUNKS);
        std::thread::spawn(move || {
            let mut reader = reader;
            let mut buf = vec![0u8; READ_CHUNK];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.blocking_send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });

        tokio::spawn(coalesce(Arc::clone(&self.shared), Arc::clone(&state), rx));

        Ok(PtyInfo {
            terminal_id,
            thread_id: params.thread_id.clone(),
            title,
            exit: None,
        })
    }

    /// Writes raw user input into the PTY (xterm.js `onData`).
    /// The UI may only mutate a PTY through its owning thread; a crossed id
    /// from a bug (or another surface) must not reach a foreign terminal.
    pub fn ensure_owner(&self, terminal_id: &str, thread_id: &str) -> Result<(), PultError> {
        let owner = self
            .shared
            .owner(terminal_id)
            .ok_or_else(|| unknown_terminal(terminal_id))?;
        if owner == thread_id {
            Ok(())
        } else {
            Err(PultError::with_code(
                "terminal.foreign_owner",
                "terminal belongs to another thread",
            ))
        }
    }

    pub fn write(&self, terminal_id: &str, data: &[u8]) -> Result<(), PultError> {
        let Some(state) = self.shared.live(terminal_id) else {
            return Err(self.shared.ended_error(terminal_id));
        };
        let mut guard = state.lock().expect("pty lock poisoned");
        if guard.observed_exit.is_some() {
            return Err(input_closed());
        }
        let Some(writer) = guard.writer.as_mut() else {
            return Err(input_closed());
        };
        writer
            .write_all(data)
            .and_then(|_| writer.flush())
            .map_err(|e| PultError::internal(format!("pty write: {e}")))
    }

    pub fn resize(&self, terminal_id: &str, rows: u16, cols: u16) -> Result<(), PultError> {
        let Some(state) = self.shared.live(terminal_id) else {
            return Err(self.shared.ended_error(terminal_id));
        };
        let guard = state.lock().expect("pty lock poisoned");
        guard
            .master
            .as_ref()
            .ok_or_else(input_closed)?
            .resize(PtySize {
                rows: rows.max(2),
                cols: cols.max(8),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| PultError::internal(format!("pty resize: {e}")))
    }

    /// Kills the terminal (stop button); the exit event follows once output
    /// drained. Stopping an already ended terminal is a no-op.
    pub fn kill(&self, terminal_id: &str) -> Result<(), PultError> {
        let Some(state) = self.shared.live(terminal_id) else {
            return if self.shared.finished_info(terminal_id).is_some() {
                Ok(())
            } else {
                Err(unknown_terminal(terminal_id))
            };
        };
        let pid = {
            let mut guard = state.lock().expect("pty lock poisoned");
            if guard.observed_exit.is_some() || guard.info.exit.is_some() {
                return Ok(());
            }
            if let Some(child) = guard.child.as_mut() {
                let _ = child.kill();
            }
            guard.pid.take()
        };
        if let Some(pid) = pid {
            crate::processes::unregister_process(pid);
        }
        Ok(())
    }

    /// All terminals for a thread, including resource-free metadata for
    /// terminals that already ended.
    pub fn list_for_thread(&self, thread_id: &str) -> Vec<PtyInfo> {
        let (live, mut rows) = {
            let registry = self.shared.registry();
            let live: Vec<Arc<Mutex<PtyState>>> = registry.live.values().cloned().collect();
            let finished: Vec<PtyInfo> = registry
                .finished
                .iter()
                .filter(|info| info.thread_id == thread_id)
                .cloned()
                .collect();
            (live, finished)
        };
        for state in live {
            let guard = state.lock().expect("pty lock poisoned");
            if guard.info.thread_id == thread_id {
                rows.push(guard.info.clone());
            }
        }
        rows
    }

    pub fn info(&self, terminal_id: &str) -> Result<PtyInfo, PultError> {
        if let Some(state) = self.shared.live(terminal_id) {
            return Ok(state.lock().expect("pty lock poisoned").info.clone());
        }
        self.shared
            .finished_info(terminal_id)
            .ok_or_else(|| unknown_terminal(terminal_id))
    }

    /// Kills and forgets every terminal owned by a thread (thread deleted):
    /// child processes must die before the worktree directory can be removed.
    pub fn kill_thread(&self, thread_id: &str) {
        for state in self.drain_live(Some(thread_id), false) {
            detach(&state);
        }
    }

    /// App exit lane: refuses new terminals, kills every PTY (the teardown
    /// thread reaps it), and keeps no metadata.
    pub async fn shutdown(&self) {
        for state in self.drain_live(None, true) {
            detach(&state);
        }
    }

    /// Removes live states matching `thread_id` (all when None), marks them
    /// forgotten while still under the registry lock, and optionally closes
    /// the registry so a concurrent `create` cannot insert afterwards.
    fn drain_live(&self, thread_id: Option<&str>, close: bool) -> Vec<Arc<Mutex<PtyState>>> {
        let mut registry = self.shared.registry();
        if close {
            registry.closed = true;
            registry.finished.clear();
        }
        if let Some(thread_id) = thread_id {
            registry.finished.retain(|info| info.thread_id != thread_id);
        }
        let ids: Vec<String> = registry
            .live
            .iter()
            .filter(|(_, state)| match thread_id {
                Some(thread_id) => {
                    state.lock().expect("pty lock poisoned").info.thread_id == thread_id
                }
                None => true,
            })
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| {
                let state = registry.live.remove(&id)?;
                state.lock().expect("pty lock poisoned").forgotten = true;
                Some(state)
            })
            .collect()
    }

    #[cfg(test)]
    fn get(&self, terminal_id: &str) -> Result<Arc<Mutex<PtyState>>, PultError> {
        self.shared
            .live(terminal_id)
            .ok_or_else(|| unknown_terminal(terminal_id))
    }
}

async fn coalesce(
    shared: Arc<Shared>,
    state: Arc<Mutex<PtyState>>,
    mut rx: mpsc::Receiver<Vec<u8>>,
) {
    let sink = Arc::clone(&shared.sink);
    let (terminal_id, thread_id) = {
        let guard = state.lock().expect("pty lock poisoned");
        (guard.info.terminal_id.clone(), guard.info.thread_id.clone())
    };
    let mut pending: Vec<u8> = Vec::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(FLUSH_INTERVAL_MS));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ticker.tick().await; // first tick fires immediately
    let mut exited = false;
    let mut lost_child = false;
    let mut reader_closed = false;
    let mut eof_at: Option<Instant> = None;

    loop {
        tokio::select! {
            chunk = rx.recv(), if !reader_closed => match chunk {
                Some(chunk) => {
                    append_pending(&sink, &terminal_id, &thread_id, &mut pending, &chunk);
                }
                None => {
                    // Reader closed: one real wait now, then a bounded grace
                    // on the ticker before ever forcing a -1 (EOF-first).
                    reader_closed = true;
                    eof_at = Some(Instant::now());
                    if !exited {
                        exited = observe_exit(&state, None);
                    }
                    flush(&sink, &terminal_id, &thread_id, &mut pending);
                    if exited {
                        break;
                    }
                }
            },
            _ = ticker.tick() => {
                flush(&sink, &terminal_id, &thread_id, &mut pending);
                if !exited {
                    exited = observe_exit(&state, None);
                }
                if exited {
                    // Sweep bytes the reader already queued before publishing
                    // the exit; dropping `rx` then stops the reader.
                    drain_ready(&mut rx, &sink, &terminal_id, &thread_id, &mut pending);
                    flush(&sink, &terminal_id, &thread_id, &mut pending);
                    break;
                }
                if reader_closed
                    && eof_at
                        .map(|at| at.elapsed() >= EOF_EXIT_GRACE)
                        .unwrap_or(false)
                {
                    // Last real poll; only then force the lost-console code.
                    if !observe_exit(&state, None) {
                        lost_child = true;
                        observe_exit(&state, Some(-1));
                    }
                    break;
                }
            }
        }
    }

    // Closing the receiver unblocks a reader parked in `blocking_send`
    // before ConPTY teardown starts waiting on its console.
    drop(rx);
    finish_terminal(&shared, &state, lost_child);
    drop(state);
}

fn append_pending(
    sink: &Arc<dyn crate::runtime::EventSink>,
    terminal_id: &str,
    thread_id: &str,
    pending: &mut Vec<u8>,
    chunk: &[u8],
) {
    if !pending.is_empty() && pending.len() + chunk.len() > MAX_PENDING_BYTES {
        flush(sink, terminal_id, thread_id, pending);
    }
    pending.extend_from_slice(chunk);
    if pending.len() >= MAX_PENDING_BYTES {
        flush(sink, terminal_id, thread_id, pending);
    }
}

/// Final sweep for bytes already queued at exit. A small multiple of the
/// queue bound stops a fast reader from keeping this loop alive forever.
fn drain_ready(
    rx: &mut mpsc::Receiver<Vec<u8>>,
    sink: &Arc<dyn crate::runtime::EventSink>,
    terminal_id: &str,
    thread_id: &str,
    pending: &mut Vec<u8>,
) {
    for _ in 0..READ_QUEUE_CHUNKS * 4 {
        match rx.try_recv() {
            Ok(chunk) => append_pending(sink, terminal_id, thread_id, pending, &chunk),
            Err(_) => break,
        }
    }
}

fn flush(
    sink: &Arc<dyn crate::runtime::EventSink>,
    terminal_id: &str,
    thread_id: &str,
    pending: &mut Vec<u8>,
) {
    if pending.is_empty() {
        return;
    }
    let data = base64::engine::general_purpose::STANDARD.encode(&*pending);
    pending.clear();
    let payload = serde_json::to_value(PtyOutputPayload {
        terminal_id: terminal_id.to_string(),
        thread_id: thread_id.to_string(),
        data,
    })
    .unwrap_or(serde_json::Value::Null);
    let _ = sink.emit("terminal:pty", payload);
}

/// Records the one internal exit observation: input closes immediately, but
/// `info.exit` stays None until `finish_terminal` publishes it. `forced`
/// bypasses the child poll (lost console); `None` waits for the child and
/// returns false while still running. PID cleanup happens after the lock.
fn observe_exit(state: &Arc<Mutex<PtyState>>, forced: Option<i32>) -> bool {
    let pid = {
        let mut guard = state.lock().expect("pty lock poisoned");
        if guard.observed_exit.is_some() {
            return false;
        }
        let code = match forced {
            Some(code) => code,
            None => match guard.child.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(Some(status)) => status.exit_code() as i32,
                    Ok(None) => return false,
                    Err(_) => -1,
                },
                None => -1,
            },
        };
        guard.observed_exit = Some(code);
        guard.pid.take()
    };
    if let Some(pid) = pid {
        crate::processes::unregister_process(pid);
    }
    true
}

/// Publishes the observed exit (`PtyInfo.exit`) and emits the matching event
/// in one synchronous step. The event goes first, so nobody can observe the
/// published exit before its event exists.
fn finish_terminal(shared: &Shared, state: &Arc<Mutex<PtyState>>, kill: bool) {
    let (code, pid, teardown, terminal_id, thread_id) = {
        let mut guard = state.lock().expect("pty lock poisoned");
        let code = *guard.observed_exit.get_or_insert(-1);
        if kill {
            if let Some(child) = guard.child.as_mut() {
                let _ = child.kill();
            }
        }
        let pid = guard.pid.take();
        let terminal_id = guard.info.terminal_id.clone();
        let thread_id = guard.info.thread_id.clone();
        (code, pid, guard.take_resources(), terminal_id, thread_id)
    };
    if let Some(pid) = pid {
        crate::processes::unregister_process(pid);
    }
    let payload = serde_json::json!({
        "terminalId": terminal_id,
        "threadId": thread_id,
        "exitCode": code,
    });
    let _ = shared.sink.emit("terminal:ptyExit", payload);
    shared.finish(state, code);
    teardown.spawn_drop();
}

/// Forgets the terminal immediately (no tombstone). The kill is sent here,
/// before returning, so a following worktree delete cannot race a shell;
/// only wait/drop is deferred to the teardown thread.
fn detach(state: &Arc<Mutex<PtyState>>) {
    let (pid, teardown) = {
        let mut guard = state.lock().expect("pty lock poisoned");
        guard.forgotten = true;
        if let Some(child) = guard.child.as_mut() {
            let _ = child.kill();
        }
        (guard.pid.take(), guard.take_resources())
    };
    if let Some(pid) = pid {
        crate::processes::unregister_process(pid);
    }
    teardown.spawn_drop();
}

fn unknown_terminal(terminal_id: &str) -> PultError {
    PultError::internal(format!("unknown terminal: {terminal_id}"))
}

fn input_closed() -> PultError {
    PultError::with_code("terminal.input_closed", "terminal input closed")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RecordingSink {
        events: Mutex<Vec<(String, serde_json::Value)>>,
    }
    impl RecordingSink {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                events: Mutex::new(Vec::new()),
            })
        }
        fn combined_output(&self, terminal_id: &str) -> String {
            let events = self.events.lock().expect("sink events poisoned");
            let decoded: Vec<String> = events
                .iter()
                .filter(|(event, payload)| {
                    event == "terminal:pty" && payload["terminalId"].as_str() == Some(terminal_id)
                })
                .filter_map(|(_, payload)| {
                    base64::engine::general_purpose::STANDARD
                        .decode(payload["data"].as_str()?)
                        .ok()
                })
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .collect();
            decoded.join("")
        }
        fn saw_exit(&self, terminal_id: &str) -> bool {
            self.events
                .lock()
                .expect("sink events poisoned")
                .iter()
                .any(|(event, payload)| {
                    event == "terminal:ptyExit"
                        && payload["terminalId"].as_str() == Some(terminal_id)
                })
        }
    }
    impl crate::runtime::EventSink for RecordingSink {
        fn emit(&self, event: &str, payload: serde_json::Value) -> Result<(), String> {
            self.events
                .lock()
                .expect("sink events poisoned")
                .push((event.to_string(), payload));
            Ok(())
        }
        fn notify(&self, _title: &str, _body: &str) {}
    }

    fn params(cwd: &std::path::Path, command: Vec<String>) -> PtyCreateParams {
        PtyCreateParams {
            thread_id: "th-test".to_string(),
            cwd: cwd.to_path_buf(),
            command: Some(command),
            rows: 24,
            cols: 80,
        }
    }

    #[tokio::test]
    async fn exited_pty_releases_the_live_state_but_keeps_its_metadata() {
        let sink = RecordingSink::new();
        let registry = PtyRegistry::new(Arc::clone(&sink) as Arc<dyn crate::runtime::EventSink>);
        let cwd = std::env::temp_dir();
        #[cfg(windows)]
        let command = vec!["cmd".to_string()];
        #[cfg(not(windows))]
        let command = vec!["/bin/sh".to_string()];
        let info = registry
            .create(&params(&cwd, command))
            .expect("PTY created");
        let state = Arc::downgrade(&registry.get(&info.terminal_id).expect("live state"));
        registry.kill(&info.terminal_id).expect("kill PTY");

        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            while !sink.saw_exit(&info.terminal_id) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("exit event");
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while state.upgrade().is_some() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("exit must drop the live PTY state");

        let listed = registry.list_for_thread(&info.thread_id);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].terminal_id, info.terminal_id);
        assert!(listed[0].exit.is_some());
        let err = registry.write(&info.terminal_id, b"input").unwrap_err();
        assert_eq!(err.code(), "terminal.input_closed");
    }

    #[tokio::test]
    async fn pty_round_trip_output_exit_and_input_write() {
        let sink = RecordingSink::new();
        let registry = PtyRegistry::new(Arc::clone(&sink) as Arc<dyn crate::runtime::EventSink>);
        let cwd = std::env::temp_dir();
        #[cfg(windows)]
        let first_command = vec![
            "cmd".to_string(),
            "/c".to_string(),
            // Give ConPTY's renderer time to receive the CPR answer
            // before the child prints and exits; an instant echo can
            // be dropped while the renderer is still blocked.
            "ping -n 2 127.0.0.1 >nul & echo pty-round-trip-marker".to_string(),
        ];
        #[cfg(not(windows))]
        let first_command = vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "sleep 1; echo pty-round-trip-marker".to_string(),
        ];
        let info = registry
            .create(&params(&cwd, first_command))
            .unwrap();
        // ConPTY blocks its renderer until the terminal side answers the
        // cursor-position report it emits on session start. The REAL
        // terminal answers via xterm.js `onData` → terminal_pty_write with
        // truthful coordinates; the test plays the same role over the
        // public API.
        let mut saw_marker = false;
        #[cfg(windows)]
        let mut answered_cpr = false;
        for _ in 0..200 {
            #[cfg(windows)]
            {
                let out = sink.combined_output(&info.terminal_id);
                if !answered_cpr && out.contains("\x1b[6n") {
                    registry
                        .write(&info.terminal_id, b"\x1b[1;1R")
                        .expect("CPR answer");
                    answered_cpr = true;
                }
            }
            if registry.info(&info.terminal_id).unwrap().exit.is_some() {
                // The process can exit before the output pump drains its last
                // chunk; give the sink a bounded grace period to catch up.
                for _ in 0..40 {
                    if sink
                        .combined_output(&info.terminal_id)
                        .contains("pty-round-trip-marker")
                    {
                        saw_marker = true;
                        break;
                    }
                    tokio::time::sleep(tokio::time::Duration::from_millis(25)).await;
                }
                break;
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
        }
        assert!(
            saw_marker,
            "echoed marker must arrive through the sink; got {:?} (exit: {:?})",
            sink.combined_output(&info.terminal_id),
            registry.info(&info.terminal_id).unwrap().exit,
        );
        assert!(sink.saw_exit(&info.terminal_id), "exit event emitted");
        assert_eq!(registry.info(&info.terminal_id).unwrap().exit, Some(0));
        {
            let events = sink.events.lock().unwrap();
            let last = events
                .iter()
                .rfind(|(_, payload)| {
                    payload["terminalId"].as_str() == Some(info.terminal_id.as_str())
                })
                .map(|(event, _)| event.as_str());
            assert_eq!(last, Some("terminal:ptyExit"));
        }
        // Writing to the (now closed) input is a typed error.
        let err = registry
            .write(&info.terminal_id, b"ls\r")
            .expect_err("closed input");
        assert!(err.to_string().contains("input closed"));

        // A live interactive shell accepts input and echoes it back (Windows
        // starts with a CPR handshake — answer before typing).
        #[cfg(windows)]
        let live_command = vec!["cmd".to_string()];
        #[cfg(not(windows))]
        let live_command = vec!["/bin/sh".to_string()];
        let live = registry
            .create(&params(&cwd, live_command))
            .unwrap();
        let mut live_ok = false;
        #[cfg(windows)]
        {
            let mut live_cpr = false;
            for _ in 0..200 {
                let out = sink.combined_output(&live.terminal_id);
                if !live_cpr && out.contains("\x1b[6n") {
                    registry.write(&live.terminal_id, b"\x1b[1;1R").unwrap();
                    live_cpr = true;
                    tokio::time::sleep(tokio::time::Duration::from_millis(300)).await;
                    registry
                        .write(&live.terminal_id, b"echo live-input-ok\r\n")
                        .unwrap();
                }
                if sink
                    .combined_output(&live.terminal_id)
                    .contains("live-input-ok")
                {
                    live_ok = true;
                    break;
                }
                tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
            }
        }
        #[cfg(not(windows))]
        {
            tokio::time::sleep(tokio::time::Duration::from_millis(150)).await;
            registry
                .write(&live.terminal_id, b"echo live-input-ok\n")
                .unwrap();
            for _ in 0..200 {
                if sink
                    .combined_output(&live.terminal_id)
                    .contains("live-input-ok")
                {
                    live_ok = true;
                    break;
                }
                tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
            }
        }
        registry.kill(&live.terminal_id).unwrap();
        assert!(live_ok, "interactive input echoed back through the PTY");
        // Bookkeeping: list shows both, kill recorded an exit.
        for _ in 0..50 {
            if registry.info(&live.terminal_id).unwrap().exit.is_some() {
                break;
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
        }
        let list = registry.list_for_thread("th-test");
        assert_eq!(list.len(), 2);
        assert!(registry.info(&live.terminal_id).unwrap().exit.is_some());
    }

    #[tokio::test]
    async fn resize_and_unknown_terminal_errors() {
        let sink = RecordingSink::new();
        let registry = PtyRegistry::new(Arc::clone(&sink) as Arc<dyn crate::runtime::EventSink>);
        let err = registry
            .write("pty-nope", b"hi")
            .expect_err("unknown terminal");
        assert!(err.to_string().contains("unknown terminal"));
        let err = registry.resize("pty-nope", 10, 10).expect_err("unknown");
        assert!(err.to_string().contains("unknown terminal"));
        #[cfg(windows)]
        let command = vec!["cmd".to_string()];
        #[cfg(not(windows))]
        let command = vec!["/bin/sh".to_string()];
        let live = registry
            .create(&params(&std::env::temp_dir(), command))
            .unwrap();
        registry
            .ensure_owner(&live.terminal_id, &live.thread_id)
            .unwrap();
        let err = registry
            .ensure_owner(&live.terminal_id, "foreign-thread")
            .expect_err("another thread must not drive this PTY");
        assert_eq!(err.code(), "terminal.foreign_owner");
        registry.resize(&live.terminal_id, 30, 120).unwrap();
        registry.kill(&live.terminal_id).unwrap();
    }

    #[test]
    fn default_shell_matches_target_os() {
        #[cfg(windows)]
        {
            let (program, args) = default_shell();
            assert_eq!(program, "powershell");
            assert_eq!(args, vec!["-NoLogo".to_string()]);
        }
        #[cfg(not(windows))]
        {
            let prev = std::env::var_os("SHELL");
            std::env::set_var("SHELL", "/bin/zsh");
            assert_eq!(default_shell(), ("/bin/zsh".to_string(), Vec::new()));
            std::env::remove_var("SHELL");
            assert_eq!(default_shell(), ("/bin/sh".to_string(), Vec::new()));
            match prev {
                Some(v) => std::env::set_var("SHELL", v),
                None => std::env::remove_var("SHELL"),
            }
        }
    }
}
