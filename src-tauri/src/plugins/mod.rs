//! Declarative plugin discovery. Plugins live in `~/.pult/plugins/<id>/` and
//! describe themselves with `pult-plugin.json`. The Rust side validates
//! metadata and serves entry scripts confined to the plugin directory; plugin
//! code itself only runs inside the frontend's sandboxed iframe.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::runtime::AgentRuntime;
use crate::PultError;

/// A single entry script may not exceed this size.
pub const MAX_PLUGIN_SCRIPT_BYTES: usize = 256 * 1024;

const PLUGIN_ENTRY_TIMEOUT_MS: u64 = 1_000;
const SLOT_MOUNTS: [&str; 4] = [
    "sidebar.footer",
    "chat.header",
    "composer.toolbar",
    "rightPanel.tab",
];
const OUTPUT_FIELDS: [&str; 4] = ["badge", "text", "items", "actions"];
const MAX_BADGE_CHARS: usize = 64;
const MAX_TEXT_CHARS: usize = 1_000;
const MAX_ITEMS: usize = 32;
const MAX_ITEM_CHARS: usize = 200;
const MAX_ACTIONS: usize = 16;
const MAX_ACTION_CHARS: usize = 512;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub author: Option<String>,
    pub path: String,
    pub enabled: bool,
    pub commands: Vec<String>,
    pub slots: Vec<String>,
    #[serde(default)]
    pub command_defs: Vec<PluginCommandDef>,
    #[serde(default)]
    pub slot_defs: Vec<PluginSlotDef>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginList {
    pub dir: String,
    pub plugins: Vec<PluginInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginEntryKind {
    Command,
    Slot,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginCommandDef {
    pub id: String,
    pub title: Option<String>,
    pub entry: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSlotDef {
    pub id: String,
    pub mount: Option<String>,
    pub entry: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginEntryBundle {
    pub plugin_id: String,
    pub entry_id: String,
    pub kind: PluginEntryKind,
    pub mount: Option<String>,
    pub script: String,
    pub timeout_ms: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAction {
    #[serde(rename = "type")]
    pub kind: String,
    pub message: Option<String>,
    pub text: Option<String>,
}

#[derive(Debug, Default, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PluginRenderOutput {
    pub badge: Option<String>,
    pub text: Option<String>,
    pub items: Vec<String>,
    pub actions: Vec<PluginAction>,
}

fn plugins_dir() -> PathBuf {
    crate::pult_home().join("plugins")
}

fn enabled_map(runtime: &AgentRuntime) -> serde_json::Map<String, serde_json::Value> {
    runtime
        .store()
        .get_setting("plugins_state")
        .ok()
        .flatten()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn valid_id(id: &str) -> bool {
    id != "."
        && id != ".."
        && !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' || c == '.'
        })
}

fn string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value.get(key).and_then(|value| value.as_str()).map(str::to_owned)
}

fn contributions<'a>(manifest: &'a serde_json::Value, key: &str) -> &'a [serde_json::Value] {
    manifest
        .get("contributes")
        .and_then(|value| value.get(key))
        .and_then(|value| value.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn command_defs(manifest: &serde_json::Value) -> Vec<PluginCommandDef> {
    contributions(manifest, "commands")
        .iter()
        .filter_map(|item| {
            let id = item
                .as_str()
                .map(str::to_owned)
                .or_else(|| string_field(item, "id"))?;
            if id.is_empty() {
                return None;
            }
            Some(PluginCommandDef {
                id,
                title: string_field(item, "title"),
                entry: string_field(item, "entry"),
                description: string_field(item, "description"),
            })
        })
        .collect()
}

fn slot_defs(manifest: &serde_json::Value) -> Vec<PluginSlotDef> {
    contributions(manifest, "slots")
        .iter()
        .filter_map(|item| {
            let id = item
                .as_str()
                .map(str::to_owned)
                .or_else(|| string_field(item, "id"))?;
            if id.is_empty() {
                return None;
            }
            Some(PluginSlotDef {
                id,
                mount: string_field(item, "mount"),
                entry: string_field(item, "entry"),
            })
        })
        .collect()
}

/// Reads every plugin directory below `dir` whose manifest id matches its
/// folder name.
pub fn discover_plugins_in(
    dir: &Path,
    state: &serde_json::Map<String, serde_json::Value>,
) -> Vec<PluginInfo> {
    let mut seen = std::collections::HashSet::new();
    let mut plugins = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let plugin_dir = entry.path();
            if !plugin_dir.is_dir() {
                continue;
            }
            let manifest_path = plugin_dir.join("pult-plugin.json");
            let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let id = manifest.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if !valid_id(id) {
                continue;
            }
            if entry.file_name().to_str() != Some(id) || !seen.insert(id.to_owned()) {
                continue;
            }
            let enabled = state
                .get(id)
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            let commands = command_defs(&manifest);
            let slots = slot_defs(&manifest);
            plugins.push(PluginInfo {
                id: id.to_owned(),
                name: string_field(&manifest, "name").unwrap_or_else(|| id.to_owned()),
                version: string_field(&manifest, "version")
                    .unwrap_or_else(|| "0.0.0".to_owned()),
                description: string_field(&manifest, "description"),
                author: string_field(&manifest, "author"),
                path: plugin_dir.display().to_string(),
                enabled,
                commands: commands.iter().map(|def| def.id.clone()).collect(),
                slots: slots.iter().map(|def| def.id.clone()).collect(),
                command_defs: commands,
                slot_defs: slots,
            });
        }
    }
    plugins.sort_by_key(|plugin| plugin.name.to_lowercase());
    plugins
}

#[tauri::command]
pub fn plugins_list(
    runtime: tauri::State<'_, std::sync::Arc<AgentRuntime>>,
) -> Result<PluginList, PultError> {
    let dir = plugins_dir();
    let state = enabled_map(&runtime);
    Ok(PluginList {
        plugins: discover_plugins_in(&dir, &state),
        dir: dir.display().to_string(),
    })
}

#[tauri::command]
pub fn plugins_set_enabled(
    runtime: tauri::State<'_, std::sync::Arc<AgentRuntime>>,
    id: String,
    enabled: bool,
) -> Result<(), PultError> {
    if !valid_id(&id) {
        return Err(PultError::with_code("plugins.bad_id", "invalid plugin id"));
    }
    let mut state = enabled_map(&runtime);
    state.insert(id, serde_json::Value::Bool(enabled));
    runtime
        .store()
        .set_setting("plugins_state", &serde_json::Value::Object(state))
}

fn bad_id(message: impl Into<String>) -> PultError {
    PultError::with_code("plugins.bad_id", message)
}

fn not_found(id: &str) -> PultError {
    PultError::with_code("plugins.not_found", format!("plugin {id} not found"))
}

fn bad_entry(message: impl Into<String>) -> PultError {
    PultError::with_code("plugins.bad_entry", message)
}

fn entry_missing(entry_id: &str) -> PultError {
    PultError::with_code(
        "plugins.entry_missing",
        format!("plugin entry {entry_id} not found"),
    )
}

fn unsafe_output(message: impl Into<String>) -> PultError {
    PultError::with_code("plugins.unsafe_output", message)
}

fn unsafe_action(message: impl Into<String>) -> PultError {
    PultError::with_code("plugins.unsafe_action", message)
}

/// Normalizes a manifest entry path and rejects absolute, UNC, drive-prefixed
/// and parent-traversing values before any filesystem access.
fn relative_entry_path(entry: &str) -> Result<PathBuf, PultError> {
    let raw = entry.trim();
    if raw.is_empty() || raw.starts_with("\\\\") || raw.starts_with("//") {
        return Err(bad_entry("plugin entry must be a relative path"));
    }
    // Backslashes are normalized only after the UNC check above.
    let normalized = raw.replace('\\', "/");
    let path = Path::new(&normalized);
    let mut has_file = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_file = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(bad_entry("plugin entry escapes the plugin directory"));
            }
        }
    }
    if !has_file {
        return Err(bad_entry("plugin entry must be a file"));
    }
    let lower = normalized.to_ascii_lowercase();
    if !(lower.ends_with(".js") || lower.ends_with(".mjs")) {
        return Err(bad_entry("plugin entry must be a .js or .mjs file"));
    }
    Ok(PathBuf::from(normalized))
}

/// Reads one command/slot entry script after verifying the plugin is enabled
/// and the script stays inside the plugin directory.
pub fn read_sandboxed_entry_in(
    dir: &Path,
    state: &serde_json::Map<String, serde_json::Value>,
    id: &str,
    kind: PluginEntryKind,
    entry_id: &str,
) -> Result<PluginEntryBundle, PultError> {
    if !valid_id(id) {
        return Err(bad_id("invalid plugin id"));
    }
    let plugin_dir = dir.join(id);
    let manifest = std::fs::read_to_string(plugin_dir.join("pult-plugin.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .ok_or_else(|| not_found(id))?;
    if manifest.get("id").and_then(|value| value.as_str()) != Some(id) {
        return Err(not_found(id));
    }
    if state.get(id).and_then(|value| value.as_bool()) != Some(true) {
        return Err(PultError::with_code(
            "plugins.disabled",
            format!("plugin {id} is disabled"),
        ));
    }

    let (entry, mount) = match kind {
        PluginEntryKind::Command => {
            let def = command_defs(&manifest)
                .into_iter()
                .find(|def| def.id == entry_id)
                .ok_or_else(|| entry_missing(entry_id))?;
            (def.entry, None)
        }
        PluginEntryKind::Slot => {
            let def = slot_defs(&manifest)
                .into_iter()
                .find(|def| def.id == entry_id)
                .ok_or_else(|| entry_missing(entry_id))?;
            let mount = def
                .mount
                .filter(|mount| SLOT_MOUNTS.contains(&mount.as_str()))
                .ok_or_else(|| {
                    PultError::with_code(
                        "plugins.bad_mount",
                        format!("slot {entry_id} has an unsupported mount"),
                    )
                })?;
            (def.entry, Some(mount))
        }
    };

    let relative = relative_entry_path(entry.as_deref().unwrap_or_default())?;
    let canonical_dir = std::fs::canonicalize(&plugin_dir).map_err(|_| not_found(id))?;
    let candidate = plugin_dir.join(&relative);
    let canonical = std::fs::canonicalize(&candidate).map_err(|_| entry_missing(entry_id))?;
    if !canonical.starts_with(&canonical_dir) {
        return Err(bad_entry("plugin entry escapes the plugin directory"));
    }
    let metadata = std::fs::metadata(&canonical).map_err(|_| entry_missing(entry_id))?;
    if !metadata.is_file() {
        return Err(bad_entry("plugin entry must be a regular file"));
    }
    if metadata.len() > MAX_PLUGIN_SCRIPT_BYTES as u64 {
        return Err(PultError::with_code(
            "plugins.entry_too_large",
            format!("plugin entry exceeds {MAX_PLUGIN_SCRIPT_BYTES} bytes"),
        ));
    }
    let bytes = std::fs::read(&canonical).map_err(|_| entry_missing(entry_id))?;
    if bytes.len() > MAX_PLUGIN_SCRIPT_BYTES {
        return Err(PultError::with_code(
            "plugins.entry_too_large",
            format!("plugin entry exceeds {MAX_PLUGIN_SCRIPT_BYTES} bytes"),
        ));
    }
    let script = String::from_utf8(bytes).map_err(|_| bad_entry("plugin entry must be UTF-8"))?;

    Ok(PluginEntryBundle {
        plugin_id: id.to_owned(),
        entry_id: entry_id.to_owned(),
        kind,
        mount,
        script,
        timeout_ms: PLUGIN_ENTRY_TIMEOUT_MS,
    })
}

fn safe_text(
    value: Option<&serde_json::Value>,
    field: &str,
    max_chars: usize,
) -> Result<Option<String>, PultError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let text = value
        .as_str()
        .ok_or_else(|| unsafe_output(format!("{field} must be a string")))?;
    if text.chars().count() > max_chars {
        return Err(unsafe_output(format!("{field} is too long")));
    }
    Ok(Some(text.to_owned()))
}

/// Accepts only declarative render output; privileged actions are rejected.
pub fn validate_sandbox_output(
    value: serde_json::Value,
) -> Result<PluginRenderOutput, PultError> {
    let object = value
        .as_object()
        .ok_or_else(|| unsafe_output("plugin output must be an object"))?;
    if let Some(key) = object
        .keys()
        .find(|key| !OUTPUT_FIELDS.contains(&key.as_str()))
    {
        return Err(unsafe_output(format!("unsupported plugin output field: {key}")));
    }

    let badge = safe_text(object.get("badge"), "badge", MAX_BADGE_CHARS)?;
    let text = safe_text(object.get("text"), "text", MAX_TEXT_CHARS)?;

    let items = match object.get("items") {
        None => Vec::new(),
        Some(value) => {
            let array = value
                .as_array()
                .ok_or_else(|| unsafe_output("items must be an array"))?;
            if array.len() > MAX_ITEMS {
                return Err(unsafe_output("too many plugin output items"));
            }
            array
                .iter()
                .map(|item| {
                    let item = item
                        .as_str()
                        .ok_or_else(|| unsafe_output("items must be strings"))?;
                    if item.chars().count() > MAX_ITEM_CHARS {
                        return Err(unsafe_output("plugin output item is too long"));
                    }
                    Ok(item.to_owned())
                })
                .collect::<Result<Vec<_>, PultError>>()?
        }
    };

    let actions = match object.get("actions") {
        None => Vec::new(),
        Some(value) => {
            let array = value
                .as_array()
                .ok_or_else(|| unsafe_output("actions must be an array"))?;
            if array.len() > MAX_ACTIONS {
                return Err(unsafe_output("too many plugin actions"));
            }
            array
                .iter()
                .map(|item| {
                    let action = item
                        .as_object()
                        .ok_or_else(|| unsafe_action("plugin action must be an object"))?;
                    let kind = action
                        .get("type")
                        .and_then(|value| value.as_str())
                        .ok_or_else(|| unsafe_action("plugin action needs a type"))?;
                    if !matches!(kind, "notify" | "insertDraft") {
                        return Err(unsafe_action(format!("unsupported plugin action: {kind}")));
                    }
                    Ok(PluginAction {
                        kind: kind.to_owned(),
                        message: safe_text(action.get("message"), "message", MAX_ACTION_CHARS)?,
                        text: safe_text(action.get("text"), "text", MAX_ACTION_CHARS)?,
                    })
                })
                .collect::<Result<Vec<_>, PultError>>()?
        }
    };

    Ok(PluginRenderOutput {
        badge,
        text,
        items,
        actions,
    })
}

#[tauri::command]
pub async fn plugins_read_entry(
    runtime: tauri::State<'_, std::sync::Arc<AgentRuntime>>,
    id: String,
    kind: PluginEntryKind,
    entry_id: String,
) -> Result<PluginEntryBundle, PultError> {
    let dir = plugins_dir();
    let state = enabled_map(&runtime);
    tokio::task::spawn_blocking(move || read_sandboxed_entry_in(&dir, &state, &id, kind, &entry_id))
        .await
        .map_err(|error| PultError::internal(format!("plugin entry read failed: {error}")))?
}

#[cfg(test)]
mod tests;
