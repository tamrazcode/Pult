//! Provider install, model-preference and update IPC commands.

use std::sync::Arc;

use crate::runtime::{AgentRuntime, InstanceInfo};
use crate::PultError;

use super::{http_client, run_blocking, run_blocking_mutation};

/// config.toml read/parse failure (None when the file is healthy/missing).
#[tauri::command]
pub fn providers_config_status(runtime: tauri::State<'_, Arc<AgentRuntime>>) -> Option<String> {
    runtime.config_error()
}

#[tauri::command]
pub fn providers_instances_list(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
) -> Result<Vec<InstanceInfo>, PultError> {
    Ok(runtime.instances())
}

/// Known agent CLIs found on PATH (§4.3 providers.detectInstalled, M6).
/// Detection can adopt the Antigravity server into Pult's folder; concurrent
/// scans must not copy the same files into it at once.
static PROVIDER_DETECT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[tauri::command]
pub async fn providers_detect_installed() -> Result<Vec<crate::config::DetectedAgent>, PultError> {
    run_blocking("providers_detect_installed", || {
        let _guard = PROVIDER_DETECT_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(crate::config::detect_installed())
    })
    .await
}

/// Installs a known provider CLI into Pult's own npm prefix (fixed package
/// map). A missing Node is bootstrapped on demand, so no admin rights and no
/// global npm prefix are involved.
#[tauri::command]
pub async fn providers_install(provider: String) -> Result<String, PultError> {
    let package = match provider.as_str() {
        "claude-code" | "claude" => "@anthropic-ai/claude-code",
        "codex" => "@openai/codex",
        "gemini-cli" | "gemini" => "@google/gemini-cli",
        "opencode" | "opencode-ai" => "opencode-ai",
        _ => {
            return Err(PultError::with_code(
                "provider.install_unsupported",
                format!("no automatic installer for {provider}"),
            ));
        }
    };
    if !valid_npm_package(package) {
        return Err(PultError::with_code(
            "provider.install_invalid",
            format!("refusing to install unexpected package: {package}"),
        ));
    }
    let prefix = crate::toolchain::npm_prefix_dir()
        .ok_or_else(|| crate::toolchain::runtime_error("no per-user data directory"))?;
    std::fs::create_dir_all(&prefix)
        .map_err(|e| crate::toolchain::runtime_error(format!("create npm prefix: {e}")))?;
    let toolchain = crate::toolchain::ensure().await?;

    let mut command = tokio::process::Command::new(&toolchain.npm);
    command
        .arg("install")
        .arg("-g")
        .arg("--no-fund")
        .arg("--no-audit")
        .arg("--include=optional")
        .arg("--prefix")
        .arg(&prefix)
        .arg("--")
        .arg(package)
        .env("PATH", &toolchain.path)
        .kill_on_drop(true);
    if let Some(cache) = crate::toolchain::npm_cache_dir() {
        command.env("npm_config_cache", cache);
    }
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let output = tokio::time::timeout(std::time::Duration::from_secs(600), command.output())
        .await
        .map_err(|_| PultError::with_code("provider.install_timeout", "npm install timed out"))?
        .map_err(|e| PultError::internal(format!("npm install failed to start: {e}")))?;
    let stdout = crate::toolchain::decode_console(&output.stdout);
    let stderr = crate::toolchain::decode_console(&output.stderr);
    if !output.status.success() {
        let detail = format!("npm install {package} failed:\n{stderr}\n{stdout}");
        let detail = crate::toolchain::redact_output(&detail);
        let detail = match crate::toolchain::failure_hint(&detail) {
            Some(hint) => format!("{detail}\n{hint}"),
            None => detail,
        };
        return Err(PultError::with_code("provider.install_failed", detail));
    }
    // npm 11 can skip install scripts (or the user's npm config can set
    // ignore-scripts). opencode-ai then leaves a 479-byte launcher that exits
    // immediately; run its postinstall explicitly and prove the CLI starts.
    let postinstall = run_provider_postinstall(&toolchain, &prefix, package).await?;
    verify_provider_binary(&toolchain, package).await?;
    Ok(format!("{stdout}\n{stderr}\n{postinstall}")
        .trim()
        .to_string())
}

pub(crate) fn provider_binary(package: &str) -> Option<&'static str> {
    match package {
        "opencode-ai" => Some("opencode"),
        "@openai/codex" => Some("codex"),
        "@anthropic-ai/claude-code" => Some("claude"),
        "@google/gemini-cli" => Some("gemini"),
        _ => None,
    }
}

/// Packages that ship a platform binary select it in a postinstall script.
/// npm may skip that script, so Pult runs it itself with the same Node it
/// installed the package with.
async fn run_provider_postinstall(
    toolchain: &crate::toolchain::Toolchain,
    prefix: &std::path::Path,
    package: &str,
) -> Result<String, PultError> {
    if package != "opencode-ai" {
        return Ok(String::new());
    }
    let dir = prefix.join("node_modules").join("opencode-ai");
    let script = dir.join("postinstall.mjs");
    if !script.is_file() {
        return Ok(String::new());
    }
    let mut command = tokio::process::Command::new(&toolchain.node);
    command
        .arg(&script)
        .current_dir(&dir)
        .env("PATH", &toolchain.path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let output = tokio::time::timeout(std::time::Duration::from_secs(300), command.output())
        .await
        .map_err(|_| {
            PultError::with_code(
                "provider.postinstall_timeout",
                "opencode postinstall timed out",
            )
        })?
        .map_err(|e| PultError::internal(format!("opencode postinstall failed to start: {e}")))?;
    let stdout = crate::toolchain::decode_console(&output.stdout);
    let stderr = crate::toolchain::decode_console(&output.stderr);
    if !output.status.success() {
        let detail = format!(
            "opencode postinstall failed (the package left a launcher instead of the CLI):\n{stderr}\n{stdout}"
        );
        return Err(PultError::with_code(
            "provider.postinstall_failed",
            crate::toolchain::redact_output(&detail),
        ));
    }
    Ok(format!("{stdout}\n{stderr}").trim().to_string())
}

/// Runs `--version` through the exact child PATH Pult will use at spawn time.
async fn verify_provider_binary(
    toolchain: &crate::toolchain::Toolchain,
    package: &str,
) -> Result<(), PultError> {
    let Some(binary) = provider_binary(package) else {
        return Ok(());
    };
    let path_var = toolchain.path.to_string_lossy();
    let Some(path) = crate::config::resolve_command_in(binary, Some(path_var.as_ref())) else {
        return Err(PultError::with_code(
            "provider.binary_missing",
            format!("{binary} was installed but Pult cannot find it on the provider PATH"),
        ));
    };
    let mut command = tokio::process::Command::new(&path);
    command
        .arg("--version")
        .env("PATH", &toolchain.path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), command.output())
        .await
        .map_err(|_| {
            PultError::with_code(
                "provider.binary_broken",
                format!("{binary} --version did not answer within 30 seconds"),
            )
        })?
        .map_err(|e| {
            PultError::with_code(
                "provider.binary_broken",
                format!("{binary} --version failed to start: {e}"),
            )
        })?;
    if output.status.success() {
        return Ok(());
    }
    let stdout = crate::toolchain::decode_console(&output.stdout);
    let stderr = crate::toolchain::decode_console(&output.stderr);
    Err(PultError::with_code(
        "provider.binary_broken",
        crate::toolchain::redact_output(&format!(
            "the installed {binary} cannot start ({}):\n{stderr}\n{stdout}\n\
             Hint: reinstall the provider; antivirus or an incompatible CPU build can block it.",
            output.status
        )),
    ))
}

/// Opens the provider's interactive login in a visible terminal (Claude now).
#[tauri::command]
pub async fn providers_login(provider: String) -> Result<(), PultError> {
    run_blocking("providers_login", move || {
        if provider != "claude" && provider != "claude-code" {
            return Err(PultError::with_code(
                "provider.login_unsupported",
                format!("no interactive login helper for {provider}"),
            ));
        }
        #[cfg(windows)]
        {
            std::process::Command::new("cmd.exe")
                .args([
                    "/d",
                    "/s",
                    "/c",
                    "start",
                    "cmd.exe",
                    "/k",
                    "claude auth login",
                ])
                .spawn()
                .map_err(|e| PultError::internal(format!("could not open Claude login: {e}")))?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(PultError::with_code(
                "provider.login_terminal",
                "run `claude auth login` in a terminal",
            ))
        }
    })
    .await
}

/// Rewrites the agent matrix (settings UI): validates, persists to
/// config.toml, and swaps the live registry.
static PROVIDER_INSTANCES_SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[tauri::command]
pub async fn providers_instances_save(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    instances: Vec<crate::config::InstanceSpec>,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("providers_instances_save", move || {
        // Two saves read the same previous matrix and swap the live registry
        // out of order; serialize the full read-modify-write, not all readers.
        let _guard = PROVIDER_INSTANCES_SAVE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        runtime.set_instances(instances)
    })
    .await
}

#[tauri::command]
pub async fn providers_model_prefs_list(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
) -> Result<Vec<crate::store::ProviderModelPrefs>, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("providers_model_prefs_list", move || {
        runtime.store().list_provider_model_prefs()
    })
    .await
}

#[tauri::command]
pub async fn providers_model_prefs_get(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    instance_id: String,
) -> Result<Option<crate::store::ProviderModelPrefs>, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("providers_model_prefs_get", move || {
        runtime.store().get_provider_model_prefs(&instance_id)
    })
    .await
}

#[tauri::command]
pub async fn providers_model_prefs_set(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    prefs: crate::store::ProviderModelPrefs,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    run_blocking_mutation("providers_model_prefs_set", move || {
        runtime.store().set_provider_model_prefs(&prefs)
    })
    .await
}

#[tauri::command]
pub async fn providers_warmup(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    instance_id: String,
    workspace: Option<String>,
) -> Result<(), PultError> {
    runtime.warmup(&instance_id, workspace.as_deref()).await
}

/// One-click connect check (§4.3): spawn the agent, handshake, cache caps,
/// shut down. No prompt — free and session-safe.
#[tauri::command]
pub async fn providers_preflight(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    instance_id: String,
) -> Result<crate::runtime::PreflightReport, PultError> {
    runtime.preflight(&instance_id).await
}

/// Usage insights: latest ACP usage snapshot per run, grouped honestly.
#[tauri::command]
pub async fn usage_report(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
) -> Result<crate::store::usage::UsageReport, PultError> {
    let store = Arc::clone(runtime.store());
    tokio::task::spawn_blocking(move || store.usage_report())
        .await
        .map_err(|e| PultError::internal(format!("usage query failed: {e}")))?
}
/// One-click sign-in: authenticate an agent-managed method, then re-probe the
/// session. Terminal methods are rejected by the runtime.
#[tauri::command]
pub async fn providers_authenticate(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    instance_id: String,
    method_id: String,
) -> Result<crate::runtime::PreflightReport, PultError> {
    runtime.authenticate(&instance_id, &method_id).await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderUpdate {
    pub instance_id: String,
    pub display_name: String,
    pub package: Option<String>,
    pub current: Option<String>,
    pub latest: Option<String>,
    pub managed: bool,
}

/// npm package spec, optionally scoped and versioned, e.g.
/// `@anthropic-ai/claude-code` or `left-pad@1.3.0`. Anything a shell could
/// interpret is rejected before the spec reaches npm.
pub(crate) fn valid_npm_package(spec: &str) -> bool {
    fn start_ok(c: char) -> bool {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '~'
    }
    fn rest_ok(c: char) -> bool {
        start_ok(c) || c == '.' || c == '_'
    }
    let (name, version) = match spec.rfind('@') {
        Some(idx) if idx > 0 => (&spec[..idx], Some(&spec[idx + 1..])),
        _ => (spec, None),
    };
    let (scope, name) = match name.strip_prefix('@') {
        Some(scoped) => match scoped.split_once('/') {
            Some((scope, name)) => (Some(scope), name),
            None => return false,
        },
        None => (None, name),
    };
    if let Some(scope) = scope {
        if !scope.chars().next().is_some_and(start_ok) || !scope.chars().all(rest_ok) {
            return false;
        }
    }
    if !name.chars().next().is_some_and(start_ok) || !name.chars().all(rest_ok) {
        return false;
    }
    match version {
        Some(version) => {
            !version.is_empty()
                && version.chars().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-')
                })
        }
        None => true,
    }
}

/// npm only exists as a `.cmd` shim on Windows; Rust escapes batch arguments
/// itself (CVE-2024-24576), so no shell string is built here.
fn npm_program() -> &'static str {
    if cfg!(windows) {
        "npm.cmd"
    } else {
        "npm"
    }
}

fn npm_command(args: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::new(npm_program());
    command.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

/// Which self-updater a configured agent has (no package replacement).
pub(crate) fn update_kind(instance: &crate::config::InstanceSpec) -> Option<&'static str> {
    let haystack = format!(
        "{} {} {}",
        instance.id, instance.display_name, instance.command
    )
    .to_ascii_lowercase();
    if haystack.contains("codex") {
        Some("codex")
    } else if haystack.contains("opencode") {
        Some("opencode")
    } else {
        None
    }
}

fn run_cli(program: &str, args: &[&str]) -> Result<std::process::Output, String> {
    let Some(resolved) = crate::config::resolve_command(program) else {
        return Err(format!("{program} not found on PATH"));
    };
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new("cmd");
        command.args(["/d", "/c"]).arg(&resolved).args(args);
        command.creation_flags(0x0800_0000);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = std::process::Command::new(&resolved);
        command.args(args);
        command
    };
    command
        .output()
        .map_err(|e| format!("{program} failed: {e}"))
}

fn cli_version(program: &str) -> Option<String> {
    let output = run_cli(program, &["--version"]).ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace()
        .last()
        .map(|value| value.trim_start_matches('v').to_string())
}

async fn npm_latest(package: &str) -> Option<String> {
    let package = package.to_string();
    let output =
        tokio::task::spawn_blocking(move || npm_command(&["view", &package, "version"]).output())
            .await
            .ok()?
            .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

async fn opencode_latest() -> Option<String> {
    let response = http_client(std::time::Duration::from_secs(10))
        .ok()?
        .get("https://api.github.com/repos/sst/opencode/releases/latest")
        .send()
        .await
        .ok()?;
    let value: serde_json::Value = response.json().await.ok()?;
    value
        .get("tag_name")?
        .as_str()
        .map(|tag| tag.trim_start_matches('v').to_string())
}

/// Checks the CLI's own update source; never reinstalls packages.
#[tauri::command]
pub async fn providers_update_check(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
) -> Result<Vec<ProviderUpdate>, PultError> {
    let instances = runtime.instances_spec();
    let mut updates = Vec::new();
    for instance in instances {
        let Some(kind) = update_kind(&instance) else {
            continue;
        };
        let (current, latest, package): (Option<String>, Option<String>, &str) = match kind {
            "codex" => (
                tokio::task::spawn_blocking(|| cli_version("codex"))
                    .await
                    .ok()
                    .flatten(),
                npm_latest("@openai/codex").await,
                "@openai/codex",
            ),
            "opencode" => (
                tokio::task::spawn_blocking(|| cli_version("opencode"))
                    .await
                    .ok()
                    .flatten(),
                opencode_latest().await,
                "opencode",
            ),
            _ => continue,
        };
        if latest.is_none() || current == latest {
            continue;
        }
        updates.push(ProviderUpdate {
            instance_id: instance.id,
            display_name: instance.display_name,
            package: Some(package.to_string()),
            current,
            latest,
            managed: true,
        });
    }
    Ok(updates)
}

/// Runs the provider's own updater (`codex update` / `opencode upgrade`).
#[tauri::command]
pub async fn providers_update_install(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    instance_id: String,
) -> Result<(), PultError> {
    let instances = runtime.instances_spec();
    let instance = instances
        .iter()
        .find(|instance| instance.id == instance_id)
        .ok_or_else(|| PultError::with_code("provider.unknown", "unknown instance"))?
        .clone();
    tokio::task::spawn_blocking(move || {
        let kind = update_kind(&instance).ok_or_else(|| {
            PultError::with_code(
                "provider.managed_externally",
                "this provider is managed externally",
            )
        })?;
        let args: &[&str] = match kind {
            "codex" => &["update"],
            "opencode" => &["upgrade"],
            _ => {
                return Err(PultError::with_code(
                    "provider.managed_externally",
                    "this provider is managed externally",
                ))
            }
        };
        let output = run_cli(kind, args).map_err(PultError::internal)?;
        if !output.status.success() {
            return Err(PultError::internal(format!(
                "{} update failed: {}",
                kind,
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        Ok(())
    })
    .await
    .map_err(|e| PultError::internal(format!("update install failed: {e}")))?
}
