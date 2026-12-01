//! Typed IPC surface (§4.3, M1 subset): threads, runs, providers, fs.
//! specta-generated bindings replace the hand-typed invoke wrappers once the
//! rc.29 API is verified against docs (DEVLOG M0.1 decision #2).

use std::sync::Arc;

use serde::Serialize;

use crate::runtime::{AgentRuntime, SendOutcome};
use crate::store::records::ImageInput;
use crate::PultError;

mod history_payloads;

pub mod attachments;
pub mod git;
pub mod mcp;
pub mod providers;
pub mod threads;

pub use attachments::*;
pub use git::*;
pub use mcp::*;
pub use providers::*;
pub use threads::*;

/// Runs disk/SQLite/process work off the async IPC worker. A dropped blocking
/// task becomes a typed error instead of a panic inside the command.
async fn run_blocking<T, F>(label: &'static str, work: F) -> Result<T, PultError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, PultError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| PultError::internal(format!("{label}: {e}")))?
}

/// Serializes read-modify-write metadata mutations (store write + event
/// emission) across concurrent IPC requests. The guard is acquired on the
/// async lane and moved into the blocking closure, so a cancelled caller
/// cannot release the gate while its write is still running.
async fn run_blocking_mutation<T, F>(label: &'static str, work: F) -> Result<T, PultError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, PultError> + Send + 'static,
{
    static MUTATION_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let guard = MUTATION_GATE.lock().await;
    run_blocking(label, move || {
        let _guard = guard;
        work()
    })
    .await
}

/// reqwest is built with `rustls-no-provider` (same as the updater); install
/// ring once before the first client exists.
pub(crate) fn http_client(timeout: std::time::Duration) -> Result<reqwest::Client, PultError> {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    reqwest::Client::builder()
        .timeout(timeout)
        .user_agent("pult")
        .build()
        .map_err(|e| PultError::internal(format!("http client: {e}")))
}

/// Queue-aware send: starts a run, or stores the message in the thread's
/// queue while a run is active (auto-dispatched on `run_finished`). Async so
/// the command runs on the tokio worker — `dispatch` spawns the run task.
#[tauri::command]
pub async fn runs_dispatch(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    text: String,
    images: Vec<ImageInput>,
    instance_id: String,
    mode: Option<String>,
    config_options: Option<crate::runtime::DesiredConfigMap>,
) -> Result<SendOutcome, PultError> {
    let thread = runtime.store().get_thread(&thread_id)?;
    runtime.clear_stale_provider_config(&thread_id, &instance_id)?;
    let mode = mode
        .map(|mode| mode.trim().to_string())
        .filter(|mode| !mode.is_empty());
    let config = config_options.unwrap_or_default();
    runtime.send(
        &thread,
        &text,
        &images,
        &instance_id,
        mode.as_deref(),
        &config,
    )
}

/// Switches one session config option (model, thought level, toggle). Applies
/// to the live run and is remembered for the next one.
#[tauri::command]
pub async fn runs_set_config_option(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    config_id: String,
    value: crate::protocol::types::ConfigOptionValue,
) -> Result<(), PultError> {
    runtime
        .set_config_option(&thread_id, &config_id, value)
        .await
}

/// Removes one message from the thread's queue (composer row ✕).
#[tauri::command]
pub async fn runs_queue_remove(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    queue_id: String,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    run_blocking_mutation("runs_queue_remove", move || {
        runtime.store().remove_queue_item(&queue_id)?;
        runtime.emit_queue_updated(&thread_id);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn runs_queue_update(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    queue_id: String,
    text: String,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    run_blocking_mutation("runs_queue_update", move || {
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err(PultError::with_code(
                "queue.empty_message",
                "queue message cannot be empty",
            ));
        }
        runtime.store().update_queue_item_text(&queue_id, &text)?;
        runtime.emit_queue_updated(&thread_id);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn runs_queue_reorder(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    queue_ids: Vec<String>,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    run_blocking_mutation("runs_queue_reorder", move || {
        runtime
            .store()
            .reorder_queue_items(&thread_id, &queue_ids)?;
        runtime.emit_queue_updated(&thread_id);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn runs_queue_steer(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    queue_id: String,
) -> Result<(), PultError> {
    runtime.steer(&thread_id, &queue_id).await
}

#[tauri::command]
pub async fn runs_cancel(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    run_id: String,
    force: Option<bool>,
) -> Result<(), PultError> {
    runtime.cancel_with_force(&run_id, force.unwrap_or(false))
}

/// Persisted allow_always decisions, for the Settings revoke list.
#[tauri::command]
pub async fn permissions_remembered_list(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
) -> Result<Vec<crate::runtime::RememberedPermission>, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("permissions_remembered_list", move || {
        Ok(runtime.list_remembered_permissions())
    })
    .await
}

/// Revokes remembered permissions; omitted filters clear everything.
#[tauri::command]
pub async fn permissions_remembered_clear(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    workspace: Option<String>,
    instance_id: Option<String>,
    tool_kind: Option<String>,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("permissions_remembered_clear", move || {
        runtime.clear_remembered_permission(
            workspace.as_deref(),
            instance_id.as_deref(),
            tool_kind.as_deref(),
        )
    })
    .await
}

#[tauri::command]
pub fn runs_respond_permission(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    run_id: String,
    request_id: String,
    option_id: Option<String>,
) -> Result<(), PultError> {
    runtime.respond_permission(&run_id, &request_id, option_id)
}

/// Answers a surfaced elicitation (§5.5): accept/decline/cancel + content.
#[tauri::command]
pub fn runs_respond_elicitation(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    run_id: String,
    request_id: String,
    action: String,
    content: Option<serde_json::Value>,
) -> Result<(), PultError> {
    let action = match action.as_str() {
        "accept" => crate::protocol::types::ElicitationAction::Accept,
        "decline" => crate::protocol::types::ElicitationAction::Decline,
        "cancel" => crate::protocol::types::ElicitationAction::Cancel,
        other => {
            return Err(crate::PultError::internal(format!(
                "unknown elicitation action: {other}"
            )))
        }
    };
    runtime.respond_elicitation(&run_id, &request_id, action, content)
}

/// Pending elicitations, so the UI can restore a question that was surfaced
/// while the event fan-in was detached.
#[tauri::command]
pub fn runs_pending_elicitations(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
) -> Vec<crate::runtime::ElicitationRequestPayload> {
    runtime.pending_elicitation_requests()
}

/// Switches the thread's permission mode (§5.7 pill; also stored as default).
#[tauri::command]
pub fn runs_set_permission_mode(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    mode: String,
) -> Result<(), PultError> {
    let mode: crate::runtime::permissions::PermissionMode =
        serde_json::from_value(serde_json::Value::String(mode))
            .map_err(|e| crate::PultError::internal(format!("unknown permission mode: {e}")))?;
    runtime.set_permission_mode(&thread_id, mode)
}

/// Switches the active run's session mode (§5.4; the agent echoes a
/// mode_change update that the timeline renders). Async: set_mode spawns on
/// the tokio runtime, and sync commands would run on the main thread.
#[tauri::command]
pub async fn runs_set_mode(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    mode_id: String,
) -> Result<(), PultError> {
    runtime.set_mode(&thread_id, &mode_id)
}

/// Diagnostics (§8 M6): last raw protocol frames of the instance's live
/// connection. No live session → typed error.
#[tauri::command]
pub fn diagnostics_frames(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    instance_id: String,
) -> Result<Vec<String>, PultError> {
    runtime.diagnostics_frames(&instance_id)
}

#[tauri::command]
pub async fn diagnostics_process_tree() -> Result<Vec<crate::processes::ProcessNode>, PultError> {
    run_blocking("diagnostics_process_tree", || {
        Ok(crate::processes::process_tree())
    })
    .await
}

#[tauri::command]
pub async fn diagnostics_kill_process(pid: u32) -> Result<(), PultError> {
    run_blocking("diagnostics_kill_process", move || {
        crate::processes::kill_process(pid)
    })
    .await
}

/// Keys the UI may touch through the generic settings bridge. Internal state
/// (`remembered_permissions`, `thread_mode:*`, `thread_config:*`,
/// `plugins_state`) is reachable only through its own typed commands.
const PUBLIC_SETTING_KEYS: &[&str] = &[
    "onboarding_completed",
    "theme",
    "accent_hue",
    "permission_mode",
    "keybindings",
    "favorite_models",
    "disabled_models",
    "model_order",
    "confirm_delete_thread",
    "send_key",
    "show_timestamps",
    "notifications_enabled",
    "notification_sound",
    "follow_streaming",
    "diff_view_mode",
    "preferred_editor",
    "glass_opacity",
    "time_format",
    "transcript_verbosity",
    "language",
    "profile",
    "unread_threads",
    "layout",
];

fn require_public_setting(key: &str) -> Result<(), PultError> {
    if PUBLIC_SETTING_KEYS.contains(&key) {
        Ok(())
    } else {
        Err(PultError::internal(format!(
            "setting {key:?} is not part of the public settings API"
        )))
    }
}

/// Reads one JSON setting (§4.5: theme, keybindings, notifications, …).
#[tauri::command]
pub async fn settings_get(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    key: String,
) -> Result<Option<serde_json::Value>, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("settings_get", move || {
        require_public_setting(&key)?;
        runtime.store().get_setting(&key)
    })
    .await
}

/// Writes one public JSON setting.
#[tauri::command]
pub async fn settings_set(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    key: String,
    value: serde_json::Value,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    run_blocking_mutation("settings_set", move || {
        require_public_setting(&key)?;
        runtime.store().set_setting(&key, &value)
    })
    .await
}

// ---- PTY terminals (M5) ----

/// Spawns a PTY in the thread workspace (default shell: powershell -NoLogo).
#[tauri::command]
pub async fn terminal_pty_create(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    command: Option<Vec<String>>,
    rows: Option<u16>,
    cols: Option<u16>,
) -> Result<crate::runtime::ptys::PtyInfo, PultError> {
    let cwd = thread_git_dir(&runtime, &thread_id)?;
    let params = crate::runtime::ptys::PtyCreateParams {
        thread_id,
        cwd,
        command,
        rows: rows.unwrap_or(24),
        cols: cols.unwrap_or(80),
    };
    runtime.ptys().create(&params)
}

#[tauri::command]
pub async fn terminal_pty_write(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    terminal_id: String,
    data: String,
) -> Result<(), PultError> {
    // Input arrives base64-encoded so arbitrary bytes (arrow keys, pastes)
    // survive the JSON bridge.
    runtime.ptys().ensure_owner(&terminal_id, &thread_id)?;
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data.as_bytes())
        .map_err(|e| PultError::internal(format!("terminal input: {e}")))?;
    runtime.ptys().write(&terminal_id, &bytes)
}

#[tauri::command]
pub async fn terminal_pty_resize(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    terminal_id: String,
    rows: u16,
    cols: u16,
) -> Result<(), PultError> {
    runtime.ptys().ensure_owner(&terminal_id, &thread_id)?;
    runtime.ptys().resize(&terminal_id, rows, cols)
}

#[tauri::command]
pub async fn terminal_pty_kill(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    terminal_id: String,
) -> Result<(), PultError> {
    runtime.ptys().ensure_owner(&terminal_id, &thread_id)?;
    runtime.ptys().kill(&terminal_id)
}

#[tauri::command]
pub fn terminal_pty_list(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
) -> Result<Vec<crate::runtime::ptys::PtyInfo>, PultError> {
    Ok(runtime.ptys().list_for_thread(&thread_id))
}

use crate::runtime::ThreadUpdatedPayload as _UnusedImport;
// (kept as a compile-time re-export check of the payload type used in events)
#[allow(unused_imports)]
use _UnusedImport as _;

/// External links (elicitation URL mode, PR links) may only be http(s). The
/// URL is passed as a single argv element, never through a shell.
pub fn validate_external_url(url: &str) -> Result<(), PultError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(PultError::with_code("url.empty", "empty URL"));
    }
    if trimmed.len() > 2048 {
        return Err(PultError::with_code("url.too_long", "URL is too long"));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '"' || c == '\'')
    {
        return Err(PultError::internal(
            "URL contains whitespace, quotes or control characters",
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(rest) = lower.strip_prefix("https://") {
        rest
    } else if let Some(rest) = lower.strip_prefix("http://") {
        rest
    } else {
        return Err(PultError::internal(
            "only http(s) links can be opened in the browser",
        ));
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.starts_with(':') {
        return Err(PultError::with_code("url.no_host", "URL has no host"));
    }
    Ok(())
}

/// Opens an http(s) link in the system browser (no in-app webview, no shell).
#[tauri::command]
pub async fn open_external_url(url: String) -> Result<(), PultError> {
    run_blocking("open_external_url", move || {
        validate_external_url(&url)?;
        let url = url.trim();
        #[cfg(target_os = "windows")]
        let mut command = {
            // explorer.exe launches the default browser without cmd/PowerShell
            // mangling query strings or percent escapes.
            let mut command = std::process::Command::new("explorer.exe");
            command.arg(url);
            command
        };
        #[cfg(target_os = "macos")]
        let mut command = {
            let mut command = std::process::Command::new("open");
            command.arg(url);
            command
        };
        #[cfg(all(unix, not(target_os = "macos")))]
        let mut command = {
            let mut command = std::process::Command::new("xdg-open");
            command.arg(url);
            command
        };
        command
            .spawn()
            .map_err(|e| PultError::internal(format!("could not open the browser: {e}")))?;
        Ok(())
    })
    .await
}

/// Opens a project folder in the user's editor (Zed / VS Code / Cursor) or the
/// OS file manager. The path is canonicalized and passed as one argv element,
/// never through a shell. UNC paths are rejected before any SMB lookup.
#[tauri::command]
pub async fn open_in_editor(path: String, editor: Option<String>) -> Result<(), PultError> {
    run_blocking("open_in_editor", move || {
        let raw = path.trim();
        if raw.is_empty() {
            return Err(PultError::with_code(
                "editor.empty_path",
                "empty editor path",
            ));
        }
        if raw.starts_with("\\\\") || raw.starts_with("//") {
            return Err(PultError::with_code(
                "editor.unc_blocked",
                "UNC paths are not allowed",
            ));
        }
        let target = std::path::Path::new(raw)
            .canonicalize()
            .map_err(|e| PultError::internal(format!("editor path not found: {e}")))?;
        let target = crate::runtime::clean_verbatim(target);

        // Allowlisted editors only; no user-provided executable names.
        let requested = editor.as_deref().unwrap_or("").to_ascii_lowercase();
        let editors: &[&str] = match requested.as_str() {
            "zed" => &["zed"],
            "vscode" => &["code", "cursor"],
            "antigravity" => &["antigravity", "agy"],
            "explorer" => &[],
            _ => &["zed", "code", "cursor"],
        };
        for name in editors {
            let Some(command) = crate::config::resolve_command(name) else {
                continue;
            };
            if std::process::Command::new(command)
                .arg(&target)
                .spawn()
                .is_ok()
            {
                return Ok(());
            }
        }

        #[cfg(target_os = "windows")]
        let mut command = {
            use std::os::windows::process::CommandExt;
            let mut command = std::process::Command::new("explorer.exe");
            if requested == "explorer" && target.is_file() {
                // Explorer needs /select,"path" as one raw token; normal arg
                // quoting puts the quote before /select.
                command.raw_arg(format!("/select,\"{}\"", target.display()));
            } else {
                command.arg(&target);
            }
            command
        };
        #[cfg(target_os = "macos")]
        let mut command = {
            let mut command = std::process::Command::new("open");
            command.arg(&target);
            command
        };
        #[cfg(all(unix, not(target_os = "macos")))]
        let mut command = {
            let mut command = std::process::Command::new("xdg-open");
            command.arg(&target);
            command
        };
        command
            .spawn()
            .map_err(|e| PultError::internal(format!("could not open the editor: {e}")))?;
        Ok(())
    })
    .await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserTarget {
    pub kind: String,
    pub target: String,
}

fn validate_browser_target(target: &str) -> Result<BrowserTarget, PultError> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(PultError::with_code("url.empty", "empty browser target"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        validate_external_url(trimmed)?;
        return Ok(BrowserTarget {
            kind: "url".to_string(),
            target: trimmed.to_string(),
        });
    }
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("file:")
        || trimmed.starts_with("\\\\")
        || trimmed.starts_with("//")
        || std::path::Path::new(trimmed).is_absolute()
        || trimmed.split(['/', '\\']).any(|part| part == "..")
        || !(lower.ends_with(".html") || lower.ends_with(".htm"))
    {
        return Err(PultError::internal(
            "only http(s) URLs or workspace HTML files can be previewed",
        ));
    }
    Ok(BrowserTarget {
        kind: "file".to_string(),
        target: trimmed.to_string(),
    })
}

#[tauri::command]
pub fn browser_validate_target(target: String) -> Result<BrowserTarget, PultError> {
    validate_browser_target(&target)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedCheck {
    pub embeddable: bool,
    pub reason: Option<String>,
}

#[tauri::command]
pub async fn browser_check_frame_headers(url: String) -> Result<EmbedCheck, PultError> {
    check_frame_headers(&url).await
}

fn parse_frame_headers(raw: &str) -> EmbedCheck {
    let headers = raw.replace("\r\n", "\n").to_ascii_lowercase();
    // Follow redirects and inspect the final response block only.
    let final_block = headers
        .split("\n\n")
        .filter(|block| !block.is_empty())
        .last()
        .unwrap_or("");
    let xfo = final_block
        .lines()
        .find(|line| line.starts_with("x-frame-options:"))
        .unwrap_or("");
    if xfo.contains("deny") || xfo.contains("sameorigin") {
        return EmbedCheck {
            embeddable: false,
            reason: Some("Blocked by X-Frame-Options".to_string()),
        };
    }
    let csp = final_block
        .lines()
        .find(|line| {
            line.starts_with("content-security-policy:") && line.contains("frame-ancestors")
        })
        .unwrap_or("");
    let mut allowed = true;
    if !csp.is_empty() {
        let directive = csp
            .split("frame-ancestors")
            .nth(1)
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        allowed = directive.split_whitespace().any(|token| token == "*");
    }
    if !allowed {
        return EmbedCheck {
            embeddable: false,
            reason: Some("Blocked by Content-Security-Policy frame-ancestors".to_string()),
        };
    }
    EmbedCheck {
        embeddable: true,
        reason: None,
    }
}

async fn check_frame_headers(url: &str) -> Result<EmbedCheck, PultError> {
    validate_external_url(url)?;
    // A probe that cannot reach the site stays optimistic; the browser
    // surface itself will show the failure.
    let Ok(client) = http_client(std::time::Duration::from_secs(5)) else {
        return Ok(EmbedCheck {
            embeddable: true,
            reason: None,
        });
    };
    let Ok(response) = client.get(url).send().await else {
        return Ok(EmbedCheck {
            embeddable: true,
            reason: None,
        });
    };
    let mut raw = String::new();
    for (name, value) in response.headers() {
        raw.push_str(name.as_str());
        raw.push_str(": ");
        raw.push_str(value.to_str().unwrap_or(""));
        raw.push('\n');
    }
    Ok(parse_frame_headers(&raw))
}

/// Pult's own update, distinct from provider/agent updates.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateInfo {
    pub current_version: String,
    pub version: String,
    pub body: Option<String>,
}

fn updater_for(app: &tauri::AppHandle) -> Result<tauri_plugin_updater::Updater, PultError> {
    use tauri_plugin_updater::UpdaterExt;

    let mut builder = app.updater_builder();
    let override_endpoint = std::env::var("PULT_UPDATE_ENDPOINT")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(endpoint) = override_endpoint {
        let url = endpoint
            .parse()
            .map_err(|e| PultError::internal(format!("bad update endpoint: {e}")))?;
        builder = builder
            .endpoints(vec![url])
            .map_err(|e| PultError::internal(format!("bad update endpoint: {e}")))?;
    } else if let Ok(config) = serde_json::to_value(&app.config().plugins) {
        let endpoint = config
            .get("updater")
            .and_then(|value| value.get("endpoints"))
            .and_then(|value| value.get(0))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if endpoint.contains("OWNER") || endpoint.contains("releases.pult.local") {
            return Err(PultError::with_code(
                "updater.unconfigured",
                "set the GitHub releases endpoint or PULT_UPDATE_ENDPOINT",
            ));
        }
    }
    builder
        .build()
        .map_err(|e| PultError::internal(format!("updater unavailable: {e}")))
}

#[tauri::command]
pub async fn app_update_check(app: tauri::AppHandle) -> Result<Option<AppUpdateInfo>, PultError> {
    let updater = updater_for(&app)?;
    let update = updater
        .check()
        .await
        .map_err(|e| PultError::internal(format!("update check failed: {e}")))?;
    Ok(update.map(|update| AppUpdateInfo {
        current_version: update.current_version,
        version: update.version,
        body: update.body,
    }))
}

#[tauri::command]
pub async fn app_update_install(app: tauri::AppHandle) -> Result<(), PultError> {
    use tauri::Emitter;

    let updater = updater_for(&app)?;
    let Some(update) = updater
        .check()
        .await
        .map_err(|e| PultError::internal(format!("update check failed: {e}")))?
    else {
        return Ok(());
    };
    let mut downloaded: u64 = 0;
    let mut last_emit = std::time::Instant::now() - std::time::Duration::from_secs(1);
    let progress_app = app.clone();
    update
        .download_and_install(
            move |chunk, total| {
                downloaded += chunk as u64;
                if last_emit.elapsed() >= std::time::Duration::from_millis(50) {
                    last_emit = std::time::Instant::now();
                    let _ = progress_app.emit(
                        "app:updateProgress",
                        serde_json::json!({ "downloaded": downloaded, "total": total }),
                    );
                }
            },
            || {},
        )
        .await
        .map_err(|e| PultError::internal(format!("update install failed: {e}")))?;
    app.restart();
}

/// Reads a local raster image the agent referenced and returns a data URL.
/// Capped and restricted to common raster formats; remote URLs are not fetched.
#[tauri::command]
pub fn app_notify(app: tauri::AppHandle, title: String, body: String) -> Result<(), PultError> {
    use tauri_plugin_notification::NotificationExt;
    app.notification()
        .builder()
        .title(title)
        .body(body)
        .show()
        .map_err(|e| PultError::internal(format!("notification failed: {e}")))
}

#[tauri::command]
pub async fn orchestrator_tasks_list(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
) -> Result<Vec<serde_json::Value>, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("orchestrator_tasks_list", move || {
        let tasks = runtime
            .store()
            .list_delegated_tasks_with_queued_count(&thread_id)?;
        Ok(tasks
            .into_iter()
            .map(|(task, queued)| {
                let mut value = serde_json::to_value(&task).unwrap_or(serde_json::Value::Null);
                if let Some(object) = value.as_object_mut() {
                    object.insert("queuedCount".to_string(), serde_json::json!(queued));
                }
                value
            })
            .collect())
    })
    .await
}

#[tauri::command]
// Must be async: cancel_with_force resolves a Tokio handle to send the graceful
// Agent Client Protocol cancel. A sync command runs outside Tauri's runtime, so
// the handle lookup fails and the agent is only force-killed (or not at all).
pub async fn orchestrator_cancel_task(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    task_id: String,
    force: Option<bool>,
) -> Result<serde_json::Value, PultError> {
    runtime
        .orchestrator
        .cancel_task_admin(&task_id, force.unwrap_or(false))
        .map_err(PultError::internal)
}

/// Stop button on the parent chat: children and grandchildren go first.
#[tauri::command]
// Same Tokio-context requirement as orchestrator_cancel_task.
pub async fn orchestrator_cancel_all(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    force: Option<bool>,
) -> Result<(), PultError> {
    runtime
        .orchestrator
        .cancel_subtree(&thread_id, force.unwrap_or(false));
    Ok(())
}

#[tauri::command]
// Must be async: dispatch() calls tokio::spawn, and a sync command runs on the
// IPC thread outside Tauri's async runtime (panic -> process abort).
pub async fn orchestrator_retry_task(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    task_id: String,
) -> Result<serde_json::Value, PultError> {
    runtime
        .orchestrator
        .retry_task(&task_id)
        .map_err(PultError::internal)
}

#[tauri::command]
// Same reason as retry: a follow-up turn goes through dispatch().
pub async fn orchestrator_steer_task(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    task_id: String,
    message: String,
    urgent: Option<bool>,
) -> Result<serde_json::Value, PultError> {
    runtime
        .orchestrator
        .steer_task_admin_urgent(&task_id, &message, urgent.unwrap_or(false))
        .map_err(PultError::internal)
}

#[cfg(test)]
mod external_url_tests {
    use super::validate_external_url;
    #[test]
    fn validate_external_url_allows_http_https_and_rejects_others() {
        assert!(validate_external_url("https://example.com/auth?a=1&b=2").is_ok());
        assert!(validate_external_url("  http://localhost:8080/callback  ").is_ok());
        assert!(validate_external_url("file:///C:/Windows").is_err());
        assert!(validate_external_url("javascript:alert(1)").is_err());
        assert!(validate_external_url("").is_err());
        assert!(validate_external_url("https://example.com/\nnext").is_err());
        assert!(validate_external_url("https://example.com/a b").is_err());
        assert!(validate_external_url("https://example.com/\"q\"").is_err());
    }
}

#[cfg(test)]
mod update_tests {
    use super::update_kind;
    use crate::config::InstanceSpec;

    fn spec(id: &str, name: &str, command: &str) -> InstanceSpec {
        InstanceSpec {
            id: id.into(),
            display_name: name.into(),
            driver: "acp".into(),
            command: command.into(),
            args: Vec::new(),
            env: Default::default(),
            secret_env_keys: Vec::new(),
            home_path: None,
            shadow_home_path: None,
            enabled: true,
        }
    }

    #[test]
    fn detects_self_updating_clis() {
        assert_eq!(update_kind(&spec("codex", "Codex", "codex")), Some("codex"));
        assert_eq!(
            update_kind(&spec("opencode", "OpenCode", "opencode")),
            Some("opencode")
        );
        assert_eq!(update_kind(&spec("mock", "Mock", "node")), None);
    }
}

#[cfg(test)]
mod payload_cap_tests {
    use super::cap_ui_event_payloads;
    use crate::events::{Event, EventKind};

    #[test]
    fn caps_oversized_historical_payloads() {
        let mut events = vec![Event::new(
            "run-1".to_string(),
            1,
            EventKind::ToolCallUpdate {
                tool_call_id: "t".to_string(),
                status: Some("completed".to_string()),
                content: None,
                raw_output: Some(serde_json::json!({ "data": "A".repeat(2_000_001) })),
                meta: None,
            },
        )];
        cap_ui_event_payloads(&mut events);
        match &events[0].kind {
            EventKind::ToolCallUpdate { raw_output, .. } => {
                assert_eq!(raw_output.as_ref().expect("payload")["truncated"], true);
            }
            other => panic!("unexpected kind: {other:?}"),
        }
    }
}

#[cfg(test)]
mod workspace_tree_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod security_regression_tests {
    use super::{open_in_editor, parse_frame_headers};

    #[test]
    fn open_in_editor_rejects_unc_paths_before_filesystem_lookup() {
        let err =
            tauri::async_runtime::block_on(open_in_editor("//server/share".to_string(), None))
                .expect_err("expected UNC forward-slash path to be rejected");
        assert!(
            err.to_string().contains("UNC paths are not allowed"),
            "got: {err}"
        );

        let err_backslash =
            tauri::async_runtime::block_on(open_in_editor("\\\\server\\share".to_string(), None))
                .expect_err("expected UNC backslash path to be rejected");
        assert!(
            err_backslash
                .to_string()
                .contains("UNC paths are not allowed"),
            "got: {err_backslash}"
        );
    }

    #[test]
    fn parse_frame_headers_blocks_x_frame_options_deny_and_sameorigin() {
        let deny = parse_frame_headers("HTTP/1.1 200 OK\r\nX-Frame-Options: DENY\r\n\r\n");
        assert!(!deny.embeddable);
        assert!(deny
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("X-Frame-Options"));

        let sameorigin =
            parse_frame_headers("HTTP/1.1 200 OK\r\nX-Frame-Options: SameOrigin\r\n\r\n");
        assert!(!sameorigin.embeddable);
        assert!(sameorigin
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("X-Frame-Options"));
    }

    #[test]
    fn parse_frame_headers_checks_csp_frame_ancestors_on_final_response_block_only() {
        let blocked_csp = parse_frame_headers(
            "HTTP/1.1 200 OK\r\nContent-Security-Policy: default-src 'self'; frame-ancestors 'none'\r\n\r\n",
        );
        assert!(!blocked_csp.embeddable);
        assert!(blocked_csp
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("frame-ancestors"));

        let wildcard_csp = parse_frame_headers(
            "HTTP/1.1 200 OK\r\nContent-Security-Policy: frame-ancestors *\r\n\r\n",
        );
        assert!(wildcard_csp.embeddable);

        let redirect_then_ok = parse_frame_headers(
            "HTTP/1.1 302 Found\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: frame-ancestors 'none'\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n",
        );
        assert!(redirect_then_ok.embeddable);

        let ok_then_blocked = parse_frame_headers(
            "HTTP/1.1 302 Found\r\nLocation: https://example.com\r\n\r\nHTTP/1.1 200 OK\r\nContent-Security-Policy: frame-ancestors 'self'\r\n\r\n",
        );
        assert!(!ok_then_blocked.embeddable);
    }

    #[test]
    fn parse_frame_headers_treats_host_wildcard_frame_ancestors_as_blocked() {
        let host_wildcard = parse_frame_headers(
            "HTTP/1.1 200 OK\r\nContent-Security-Policy: frame-ancestors *.example.com\r\n\r\n",
        );
        assert!(!host_wildcard.embeddable);
        assert!(host_wildcard
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("frame-ancestors"));

        let wildcard = parse_frame_headers(
            "HTTP/1.1 200 OK\r\nContent-Security-Policy: frame-ancestors *\r\n\r\n",
        );
        assert!(wildcard.embeddable);
    }
}

#[cfg(test)]
mod thread_open_bench {
    //! Ignored perf harness for `threads_get`'s data path on a real database.
    //!
    //! ```text
    //! PULT_BENCH_DB=%TEMP%\pult-bench.db PULT_BENCH_THREAD=th-... \
    //!   cargo test --release --lib thread_open_bench -- --ignored --nocapture
    //! ```
    //!
    //! Reports the snapshot as it is sent today versus after delta coalescing:
    //! event count, bytes crossing IPC, and how many events the 16 MB budget had
    //! to gut to make room.
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use crate::events::{coalesce_delta_events, Event, EventKind};
    use crate::store::Store;

    fn millis(samples: &[Duration]) -> f64 {
        let mut sorted: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        sorted[sorted.len() / 2]
    }

    fn wire_bytes(events: &[Event]) -> usize {
        serde_json::to_string(events)
            .map(|text| text.len())
            .unwrap_or(0)
    }

    /// True when the payload cap replaced a field with the "omitted" stub.
    fn gutted(event: &Event) -> bool {
        fn stubbed(value: &Option<serde_json::Value>) -> bool {
            value
                .as_ref()
                .and_then(|v| v.get("truncated"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        }
        match &event.kind {
            EventKind::ToolCall { raw_input, .. } => stubbed(raw_input),
            EventKind::ToolCallUpdate {
                content,
                raw_output,
                ..
            } => stubbed(content) || stubbed(raw_output),
            _ => false,
        }
    }

    #[test]
    #[ignore = "perf harness: needs PULT_BENCH_DB and PULT_BENCH_THREAD"]
    fn thread_open_before_after_coalescing() {
        let db = PathBuf::from(std::env::var("PULT_BENCH_DB").expect("PULT_BENCH_DB"));
        let thread_id = std::env::var("PULT_BENCH_THREAD").expect("PULT_BENCH_THREAD");
        let store = Store::open(&db).expect("open store");

        let (mut loads, mut before, mut after) = (vec![], vec![], vec![]);
        let (mut before_n, mut after_n) = (0usize, 0usize);
        let (mut before_bytes, mut after_bytes) = (0usize, 0usize);
        let (mut before_gutted, mut after_gutted) = (0usize, 0usize);

        for _ in 0..3 {
            let t = Instant::now();
            let baseline = store.load_thread_events(&thread_id).expect("load");
            loads.push(t.elapsed());

            let t = Instant::now();
            let mut plain = baseline.clone();
            super::cap_ui_event_payloads(&mut plain);
            before.push(t.elapsed());
            before_n = plain.len();
            before_bytes = wire_bytes(&plain);
            before_gutted = plain.iter().filter(|e| gutted(e)).count();

            let t = Instant::now();
            let mut merged = baseline;
            coalesce_delta_events(&mut merged, None);
            super::cap_ui_event_payloads(&mut merged);
            after.push(t.elapsed());
            after_n = merged.len();
            after_bytes = wire_bytes(&merged);
            after_gutted = merged.iter().filter(|e| gutted(e)).count();
        }

        println!("\n=== threads_get data path: {thread_id} ===");
        println!("load_thread_events: {:.0} ms", millis(&loads));
        println!(
            "before (today):     {} events, {:.2} MB, gutted {} events, cap pass {:.0} ms",
            before_n,
            before_bytes as f64 / 1_048_576.0,
            before_gutted,
            millis(&before)
        );
        println!(
            "after (coalesced):  {} events, {:.2} MB, gutted {} events, coalesce+cap {:.0} ms",
            after_n,
            after_bytes as f64 / 1_048_576.0,
            after_gutted,
            millis(&after)
        );
    }
}
