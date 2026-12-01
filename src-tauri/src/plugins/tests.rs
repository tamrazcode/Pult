use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    discover_plugins_in, read_sandboxed_entry_in, validate_sandbox_output, PluginEntryKind,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempPluginsDir(PathBuf);

impl TempPluginsDir {
    fn new() -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("pult-plugin-test-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir).expect("mkdir temp plugins");
        Self(dir)
    }
}

impl Drop for TempPluginsDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn legacy_string_manifest_stays_disabled_by_default_and_parses_strings() {
    let root = TempPluginsDir::new();
    let plugin_dir = root.0.join("hello-world");
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(
        plugin_dir.join("pult-plugin.json"),
        serde_json::json!({
            "id": "hello-world",
            "name": "Hello World",
            "version": "1.0.0",
            "contributes": {
                "commands": ["say-hello"],
                "slots": ["sidebar.footer"]
            }
        })
        .to_string(),
    )
    .unwrap();

    let state = serde_json::Map::new();
    let list = discover_plugins_in(&root.0, &state);
    assert_eq!(list.len(), 1);
    assert!(!list[0].enabled);
    assert_eq!(list[0].commands, vec!["say-hello".to_string()]);
    assert_eq!(list[0].slots, vec!["sidebar.footer".to_string()]);

    let err = read_sandboxed_entry_in(
        &root.0,
        &state,
        "hello-world",
        PluginEntryKind::Command,
        "say-hello",
    )
    .expect_err("disabled plugin must not load entry");
    assert_eq!(err.code(), "plugins.disabled");
}

#[test]
fn enabled_plugin_reads_confined_entry_and_rejects_traversal_unc_and_oversized() {
    let root = TempPluginsDir::new();
    let plugin_dir = root.0.join("safe-ui");
    fs::create_dir_all(plugin_dir.join("dist")).unwrap();
    fs::write(
        plugin_dir.join("dist").join("cmd.js"),
        "export default () => ({ text: 'ok' });",
    )
    .unwrap();
    fs::write(
        plugin_dir.join("dist").join("huge.js"),
        "x".repeat(300 * 1024),
    )
    .unwrap();
    fs::write(root.0.join("outside.js"), "evil()").unwrap();

    fs::write(
        plugin_dir.join("pult-plugin.json"),
        serde_json::json!({
            "id": "safe-ui",
            "name": "Safe UI",
            "version": "0.1.0",
            "contributes": {
                "commands": [
                    { "id": "ok-cmd", "title": "OK", "entry": "dist/cmd.js" },
                    { "id": "escape-cmd", "title": "Escape", "entry": "../outside.js" },
                    { "id": "unc-cmd", "title": "UNC", "entry": "\\\\attacker\\share\\evil.js" },
                    { "id": "huge-cmd", "title": "Huge", "entry": "dist/huge.js" }
                ],
                "slots": [
                    { "id": "badge", "mount": "sidebar.footer", "entry": "dist/cmd.js" }
                ]
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut state = serde_json::Map::new();
    state.insert("safe-ui".to_string(), serde_json::Value::Bool(true));

    let bundle = read_sandboxed_entry_in(
        &root.0,
        &state,
        "safe-ui",
        PluginEntryKind::Command,
        "ok-cmd",
    )
    .expect("valid confined entry must load when enabled");
    assert_eq!(bundle.plugin_id, "safe-ui");
    assert_eq!(bundle.entry_id, "ok-cmd");
    assert!(bundle.script.contains("text: 'ok'"));

    let slot_bundle = read_sandboxed_entry_in(
        &root.0,
        &state,
        "safe-ui",
        PluginEntryKind::Slot,
        "badge",
    )
    .expect("valid confined slot must load when enabled");
    assert_eq!(slot_bundle.mount.as_deref(), Some("sidebar.footer"));

    for bad in ["escape-cmd", "unc-cmd", "huge-cmd"] {
        assert!(
            read_sandboxed_entry_in(&root.0, &state, "safe-ui", PluginEntryKind::Command, bad)
                .is_err(),
            "{bad} must be rejected by sandbox entry loader"
        );
    }
}

#[test]
fn sandbox_output_validation_blocks_privileged_actions_and_raw_html() {
    let ok = validate_sandbox_output(serde_json::json!({
        "badge": "3 checks",
        "text": "Ready",
        "actions": [
            { "type": "notify", "message": "Done" },
            { "type": "insertDraft", "text": "/review" }
        ]
    }))
    .expect("safe declarative output must validate");
    assert_eq!(ok.badge.as_deref(), Some("3 checks"));
    assert_eq!(ok.actions.len(), 2);

    for dangerous in [
        serde_json::json!({ "actions": [{ "type": "shell", "command": "rm -rf /" }] }),
        serde_json::json!({ "actions": [{ "type": "ipc", "command": "settings_set" }] }),
        serde_json::json!({ "actions": [{ "type": "fs", "path": "/etc/passwd" }] }),
        serde_json::json!({ "actions": [{ "type": "network", "url": "https://evil.example" }] }),
    ] {
        assert!(
            validate_sandbox_output(dangerous).is_err(),
            "privileged action must be rejected"
        );
    }
}
