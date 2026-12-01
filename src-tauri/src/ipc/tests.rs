use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::{cap_ui_event_payloads, threads_delete_inner};
use crate::events::{now_millis, Event, EventKind};
use crate::runtime::{AgentRuntime, EventSink};
use crate::store::records::{RunRecord, ThreadRecord};
use crate::store::Store;

static SEQ: AtomicU64 = AtomicU64::new(0);

struct NoopSink;

impl EventSink for NoopSink {
    fn emit(&self, _event: &str, _payload: serde_json::Value) -> Result<(), String> {
        Ok(())
    }

    fn notify(&self, _title: &str, _body: &str) {}
}

#[tokio::test(flavor = "current_thread")]
async fn blocking_ipc_work_allows_another_async_task_to_run() {
    let (started, did_start) = tokio::sync::oneshot::channel();
    let (release, wait_for_release) = std::sync::mpsc::channel();
    let work = tokio::spawn(super::run_blocking("test worker", move || {
        started.send(()).unwrap();
        wait_for_release
            .recv_timeout(std::time::Duration::from_secs(2))
            .map_err(|error| crate::PultError::internal(error.to_string()))
    }));

    did_start.await.unwrap();
    release.send(()).unwrap();
    work.await.unwrap().unwrap();
}

struct TempRepo(PathBuf);

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git_sync(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .expect("git spawn");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_repo() -> TempRepo {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("pult-ipc-wt-test-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir repo");
    git_sync(&dir, &["init", "-q", "-b", "main"]);
    git_sync(&dir, &["config", "user.email", "t@t"]);
    git_sync(&dir, &["config", "user.name", "t"]);
    git_sync(&dir, &["config", "core.autocrlf", "false"]);
    std::fs::write(dir.join("tracked.txt"), "base\n").expect("write tracked");
    git_sync(&dir, &["add", "."]);
    git_sync(&dir, &["commit", "-q", "-m", "base"]);
    let info_dir = dir.join(".git").join("info");
    std::fs::create_dir_all(&info_dir).expect("mkdir .git/info");
    std::fs::write(info_dir.join("exclude"), ".pult/\n").expect("write exclude");
    TempRepo(dir)
}

fn add_worktree(repo: &Path, name: &str) -> PathBuf {
    let wt_dir = repo.join(".pult").join("worktrees").join(name);
    std::fs::create_dir_all(wt_dir.parent().unwrap()).expect("mkdir worktrees");
    let branch = format!("pult/{name}");
    let wt_str = wt_dir.to_string_lossy().into_owned();
    git_sync(repo, &["worktree", "add", "-q", "-b", &branch, &wt_str]);
    wt_dir
}

fn seed_worktree_thread(
    runtime: &AgentRuntime,
    id: &str,
    repo: &Path,
    wt_name: &str,
    wt_dir: &Path,
) {
    let now = now_millis();
    let record = ThreadRecord {
        id: id.to_string(),
        project_id: None,
        title: format!("Thread {id}"),
        status: "draft".to_string(),
        pinned: false,
        created_at: now,
        updated_at: now,
        workspace: Some(wt_dir.to_string_lossy().into_owned()),
        main_repo: Some(repo.to_string_lossy().into_owned()),
        worktree_name: Some(wt_name.to_string()),
        parent_thread_id: None,
        parent_run_id: None,
        depth: 0,
        lineage_kind: None,
        child_role: None,
    };
    runtime
        .store()
        .create_thread(&record)
        .expect("create thread");
}

#[tokio::test]
async fn threads_delete_refuses_dirty_worktree_without_force_and_preserves_thread_row() {
    let repo = init_repo();
    let store = Arc::new(Store::open_in_memory().expect("in-memory store"));
    let runtime = Arc::new(AgentRuntime::new(store, Arc::new(NoopSink)));

    // Safe mode refuses dirty worktree; keep mode drops row while leaving dir intact.
    let wt_keep_name = "wt-keep";
    let wt_keep_dir = add_worktree(&repo.0, wt_keep_name);
    let untracked_keep = wt_keep_dir.join("draft.txt");
    std::fs::write(&untracked_keep, "keep me\n").expect("write untracked");
    seed_worktree_thread(&runtime, "th-keep", &repo.0, wt_keep_name, &wt_keep_dir);
    seed_worktree_thread(&runtime, "th-other", &repo.0, wt_keep_name, &wt_keep_dir);
    for (thread_id, run_id) in [("th-keep", "run-keep"), ("th-other", "run-other")] {
        runtime
            .store()
            .create_run(&RunRecord {
                id: run_id.to_string(),
                thread_id: thread_id.to_string(),
                idx: 0,
                status: "done".to_string(),
                instance_id: "mock".to_string(),
                model: None,
                mode: None,
                effort: None,
                started_at: 0,
                stopped_at: Some(1),
                stop_reason: None,
                error: None,
            })
            .unwrap();
        git_sync(
            &repo.0,
            &[
                "update-ref",
                &format!("refs/pult/checkpoints/{run_id}"),
                "HEAD",
            ],
        );
    }
    git_sync(
        &repo.0,
        &[
            "update-ref",
            "refs/pult/checkpoints/restore-fixture",
            "HEAD",
        ],
    );

    let err = threads_delete_inner(&runtime, "th-keep", Some("safe"))
        .await
        .expect_err("safe mode must refuse dirty worktree");
    assert_eq!(err.code(), "git.worktree_dirty");
    assert!(
        runtime.store().get_thread("th-keep").is_ok(),
        "thread row must still exist after refused safe delete"
    );
    assert!(
        untracked_keep.exists(),
        "untracked file must still exist after refused safe delete"
    );
    assert!(crate::git::checkpoints_list(&repo.0)
        .await
        .unwrap()
        .iter()
        .any(|id| id == "run-keep"));

    threads_delete_inner(&runtime, "th-keep", Some("keep"))
        .await
        .expect("keep mode must delete thread row without touching worktree");
    assert!(
        runtime.store().get_thread("th-keep").is_err(),
        "thread row must be deleted in keep mode"
    );
    assert!(
        wt_keep_dir.exists(),
        "worktree dir must still exist in keep mode"
    );
    assert!(
        untracked_keep.exists(),
        "untracked file must still exist in keep mode"
    );
    let mut checkpoints = crate::git::checkpoints_list(&repo.0).await.unwrap();
    checkpoints.sort_unstable();
    assert_eq!(checkpoints, ["restore-fixture", "run-other"]);

    // force_remove deletes both the thread row and the dirty worktree directory.
    let wt_force_name = "wt-force";
    let wt_force_dir = add_worktree(&repo.0, wt_force_name);
    std::fs::write(wt_force_dir.join("discard.txt"), "discard me\n").expect("write untracked");
    seed_worktree_thread(&runtime, "th-force", &repo.0, wt_force_name, &wt_force_dir);

    threads_delete_inner(&runtime, "th-force", Some("force_remove"))
        .await
        .expect("force_remove must delete dirty worktree");
    assert!(
        runtime.store().get_thread("th-force").is_err(),
        "thread row must be deleted in force_remove mode"
    );
    assert!(
        !wt_force_dir.exists(),
        "worktree dir must be removed in force_remove mode"
    );
}

#[test]
fn cap_ui_event_payloads_enforces_total_history_budget() {
    let mut events: Vec<Event> = (0..20)
        .map(|i| {
            Event::new(
                "run-1",
                i,
                EventKind::ToolCall {
                    tool_call_id: format!("tc-{i}"),
                    title: "Read".to_string(),
                    kind: "read".to_string(),
                    status: "completed".to_string(),
                    locations: Vec::new(),
                    raw_input: Some(serde_json::json!({ "data": "A".repeat(1_500_000) })),
                    meta: None,
                },
            )
        })
        .collect();

    cap_ui_event_payloads(&mut events);

    let serialized_len = serde_json::to_string(&events)
        .expect("serialize capped events")
        .len();
    assert!(
        serialized_len < 16_000_000,
        "expected total serialized JSON < 16_000_000, got {serialized_len}"
    );
    match &events[0].kind {
        EventKind::ToolCall { raw_input, .. } => {
            assert_eq!(
                raw_input.as_ref().expect("truncated oldest")["truncated"],
                true
            );
        }
        other => panic!("unexpected kind: {other:?}"),
    }
    match &events[19].kind {
        EventKind::ToolCall { raw_input, .. } => {
            assert!(raw_input.as_ref().expect("newest payload")["truncated"].is_null());
        }
        other => panic!("unexpected kind: {other:?}"),
    }
}

#[derive(Default)]
struct RecordingSink(std::sync::Mutex<Vec<(String, serde_json::Value)>>);

impl EventSink for RecordingSink {
    fn emit(&self, event: &str, payload: serde_json::Value) -> Result<(), String> {
        self.0
            .lock()
            .expect("sink lock")
            .push((event.to_string(), payload));
        Ok(())
    }

    fn notify(&self, _title: &str, _body: &str) {}
}

#[tokio::test]
async fn refused_dirty_delete_keeps_thread_and_settles_status() {
    let repo = init_repo();
    let wt_dir = add_worktree(&repo.0, "wt-dirty-run");
    let untracked = wt_dir.join("untracked.txt");
    std::fs::write(&untracked, "keep me\n").expect("write untracked");

    let store = Arc::new(Store::open_in_memory().expect("in-memory store"));
    let sink = Arc::new(RecordingSink::default());
    let runtime = Arc::new(AgentRuntime::new(
        store,
        Arc::clone(&sink) as Arc<dyn EventSink>,
    ));
    runtime.set_instances_in_memory(vec![crate::config::mock_spec()]);

    seed_worktree_thread(&runtime, "th-dirty-run", &repo.0, "wt-dirty-run", &wt_dir);
    let thread = runtime
        .store()
        .get_thread("th-dirty-run")
        .expect("get thread");

    let run = runtime
        .dispatch(&thread, "hello mock", &[], "mock")
        .expect("dispatch mock run");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let parked = sink
            .0
            .lock()
            .expect("sink lock")
            .iter()
            .any(|(ev, payload)| {
                ev == "permission:request" && payload["runId"].as_str() == Some(run.id.as_str())
            });
        if parked {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "mock run did not reach permission:request within 8s"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    assert_eq!(
        runtime
            .store()
            .get_thread("th-dirty-run")
            .expect("thread while running")
            .status,
        "working"
    );

    runtime.begin_delete_thread("th-dirty-run");
    let err = threads_delete_inner(&runtime, "th-dirty-run", Some("safe"))
        .await
        .expect_err("safe delete must refuse dirty worktree");
    runtime.finish_delete_thread("th-dirty-run");

    assert_eq!(err.code(), "git.worktree_dirty");
    let after = runtime
        .store()
        .get_thread("th-dirty-run")
        .expect("thread row must remain after refused dirty delete");
    assert_ne!(after.status, "working", "refused delete must settle status");
    assert_eq!(after.status, "settled");
    assert!(untracked.exists(), "untracked file must still exist");

    let settled_emitted = sink
        .0
        .lock()
        .expect("sink lock")
        .iter()
        .any(|(ev, payload)| {
            ev == "thread:update"
                && payload["thread"]["id"].as_str() == Some("th-dirty-run")
                && payload["thread"]["status"].as_str() == Some("settled")
        });
    assert!(
        settled_emitted,
        "finalize_run must emit thread:update with settled status even while deleting"
    );
}

const PNG_BYTES: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];

fn image_fixture_workspace() -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("pult-img-ws-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir image workspace");
    dir
}

/// An image preview is limited to the thread workspace even when the thread
/// is in FullAccess: the command must not become a general file reader.
#[test]
fn image_preview_is_limited_to_the_thread_workspace_in_full_access() {
    let store = Arc::new(Store::open_in_memory().expect("in-memory store"));
    let runtime = AgentRuntime::new(store, Arc::new(NoopSink));
    let ws = image_fixture_workspace();
    let now = now_millis();
    runtime
        .store()
        .create_thread(&ThreadRecord {
            id: "th-img".to_string(),
            project_id: None,
            title: "image".to_string(),
            status: "draft".to_string(),
            pinned: false,
            created_at: now,
            updated_at: now,
            workspace: Some(ws.to_string_lossy().into_owned()),
            main_repo: None,
            worktree_name: None,
            parent_thread_id: None,
            parent_run_id: None,
            depth: 0,
            lineage_kind: None,
            child_role: None,
        })
        .expect("create thread");
    runtime
        .set_permission_mode(
            "th-img",
            crate::runtime::permissions::PermissionMode::FullAccess,
        )
        .expect("set full access");
    let roots = super::image_roots(&runtime, Some("th-img"));

    let inside = ws.join("shot.png");
    std::fs::write(&inside, PNG_BYTES).expect("write workspace png");
    let data_url =
        super::image_data_url(&roots, &inside.to_string_lossy()).expect("workspace image");
    assert!(data_url.starts_with("data:image/png;base64,"));

    let outside = image_fixture_workspace().join("outside.png");
    std::fs::write(&outside, PNG_BYTES).expect("write outside png");
    assert!(
        super::image_data_url(&roots, &outside.to_string_lossy()).is_err(),
        "FullAccess must not lift the workspace restriction"
    );

    let renamed = ws.join("notes.png");
    std::fs::write(&renamed, b"just text, not an image").expect("write fake png");
    assert!(
        super::image_data_url(&roots, &renamed.to_string_lossy()).is_err(),
        "magic bytes that disagree with the extension must be rejected"
    );

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(outside.parent().expect("outside parent"));
}

/// Only plain npm package specs reach npm; shell metacharacters do not.
#[test]
fn npm_package_specs_are_allowlisted() {
    for ok in [
        "left-pad",
        "@anthropic-ai/claude-code",
        "@openai/codex",
        "@google/gemini-cli",
        "opencode@1.2.3",
        "@scope/pkg@0.1.0-rc.1",
    ] {
        assert!(super::valid_npm_package(ok), "{ok} must be accepted");
    }
    for bad in [
        "",
        "@",
        "@/pkg",
        "Pkg",
        "pkg@",
        "a; rm -rf /",
        "pkg && calc",
        "$(whoami)",
        "pkg\n--registry evil",
        "pkg --force",
        "@scope/pkg@1.0.0/../x",
    ] {
        assert!(!super::valid_npm_package(bad), "{bad} must be rejected");
    }
}

#[test]
fn generic_settings_reject_internal_keys() {
    assert!(super::require_public_setting("theme").is_ok());
    assert!(super::require_public_setting("unread_threads").is_ok());
    for key in [
        "remembered_permissions",
        "thread_mode:t1",
        "thread_config:t1",
        "plugins_state",
    ] {
        assert!(super::require_public_setting(key).is_err(), "{key}");
    }
}

#[test]
fn history_size_count_matches_json_for_escaped_and_unicode_fields() {
    let payload = serde_json::json!({
        "escaped": "quote \" newline \n null \0",
        "unicode": ["тест", "🧪"],
        "nested": { "number": -1.25, "flag": true }
    });
    assert_eq!(
        super::history_payloads::json_len(&payload),
        serde_json::to_vec(&payload).unwrap().len()
    );
}

#[test]
fn history_images_round_trip_as_references_and_reuse_legacy_bytes() {
    use crate::history_images::{materialize_inline, read_image, store_images};
    use crate::store::records::{ImageInput, TranscriptImage};
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    let home = TempRepo(std::env::temp_dir().join(format!(
        "pult-history-images-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )));
    let data = STANDARD.encode(vec![42; 4_096]);
    let input = ImageInput {
        data: data.clone(),
        mime_type: "image/png".to_string(),
        name: Some("shot.png".to_string()),
    };
    let images = store_images(&home.0, std::slice::from_ref(&input)).unwrap();
    let id = images[0].attachment_id.as_deref().unwrap();
    assert!(images[0].data.is_empty());
    assert_eq!(read_image(&home.0, id).unwrap(), data);
    assert!(read_image(&home.0, "../invalid").is_err());

    let encoded = serde_json::to_string(&EventKind::UserMessage {
        text: "see attached".into(),
        images: images.clone(),
    })
    .unwrap();
    assert!(!encoded.contains(&data));
    assert!(encoded.contains(id));

    let mut legacy: TranscriptImage = serde_json::from_value(serde_json::json!({
        "data": data,
        "mimeType": "image/png",
        "name": "shot.png"
    }))
    .unwrap();
    assert!(legacy.attachment_id.is_none());
    assert!(materialize_inline(&home.0, &mut legacy));
    assert_eq!(legacy, images[0]);
    assert_eq!(
        std::fs::read_dir(home.0.join("attachments"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn picked_attachments_read_text_and_images_and_reject_binaries() {
    let dir = std::env::temp_dir().join(format!(
        "pult-picked-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let text_path = dir.join("note.md");
    std::fs::write(&text_path, "hello attachment").unwrap();
    let text = super::read_picked_attachment(&text_path);
    assert_eq!(text.text.as_deref(), Some("hello attachment"));
    assert!(text.data.is_none());
    assert!(text.error.is_none());

    let png_path = dir.join("shot.png");
    std::fs::write(&png_path, [137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13]).unwrap();
    let image = super::read_picked_attachment(&png_path);
    assert!(
        image
            .data
            .as_deref()
            .unwrap_or_default()
            .starts_with("data:image/png;base64,"),
        "png must become a data URL"
    );

    let binary_path = dir.join("blob.bin");
    std::fs::write(&binary_path, [0, 1, 2, 3]).unwrap();
    let binary = super::read_picked_attachment(&binary_path);
    assert!(binary.error.is_some(), "NUL bytes are not text");

    // A PNG below the 10 MB limit still becomes an attachment.
    let large_path = dir.join("large.png");
    let mut large = vec![137u8, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13];
    large.resize(1_600_000, 0);
    std::fs::write(&large_path, large).unwrap();
    let large_image = super::read_picked_attachment(&large_path);
    assert!(
        large_image.data.is_some(),
        "an image below the limit must be accepted: {:?}",
        large_image.error
    );

    std::fs::OpenOptions::new()
        .write(true)
        .open(&large_path)
        .unwrap()
        .set_len(10_000_001)
        .unwrap();
    let oversized = super::read_picked_attachment(&large_path);
    assert!(oversized.data.is_none());
    assert!(
        oversized.error.is_some(),
        "an oversized image must be rejected"
    );

    let missing = super::read_picked_attachment(&dir.join("missing.txt"));
    assert!(missing.error.is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn provider_installers_map_to_their_binaries() {
    assert_eq!(super::provider_binary("opencode-ai"), Some("opencode"));
    assert_eq!(super::provider_binary("@openai/codex"), Some("codex"));
    assert_eq!(
        super::provider_binary("@anthropic-ai/claude-code"),
        Some("claude")
    );
    assert_eq!(super::provider_binary("@google/gemini-cli"), Some("gemini"));
    assert_eq!(super::provider_binary("some-other-package"), None);
}

#[test]
fn p2_4_ipc_submodules_and_reexports_exist() {
    let _ = crate::ipc::threads::threads_list;
    let _ = crate::ipc::threads_list;
    let _ = crate::ipc::providers::providers_instances_list;
    let _ = crate::ipc::providers_instances_list;
    let _ = crate::ipc::git::git_status;
    let _ = crate::ipc::git_status;
    let _ = crate::ipc::mcp::mcp_list_servers;
    let _ = crate::ipc::mcp_list_servers;
    let _ = crate::ipc::attachments::attachments_save_image;
    let _ = crate::ipc::attachments_save_image;
    assert_eq!(
        crate::ipc::providers::provider_binary("opencode-ai"),
        Some("opencode")
    );
}

#[test]
fn p3_2_plugin_sandbox_api_exists() {
    let _ = crate::plugins::read_sandboxed_entry_in;
    let _ = crate::plugins::validate_sandbox_output;
    let _ = crate::plugins::plugins_read_entry;
}

#[test]
fn p3_3_ci_workflow_runs_rust_tests_on_linux_macos_windows_with_node() {
    let ci_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.github/workflows/ci.yml");
    let raw = std::fs::read_to_string(&ci_path).expect("read ci.yml");
    for needle in [
        "ubuntu-latest",
        "macos-latest",
        "windows-latest",
        "actions/setup-node",
        "cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings",
        "cargo test --manifest-path src-tauri/Cargo.toml --lib",
        "libwebkit2gtk-4.1-dev",
    ] {
        assert!(raw.contains(needle), "ci.yml missing `{needle}`");
    }
    let rust_test_block = raw
        .split("rust-test:")
        .nth(1)
        .expect("ci.yml must define rust-test job");
    assert!(
        !rust_test_block.contains("runs-on: windows-latest"),
        "rust-test must use a cross-platform OS matrix, not a fixed windows-latest runner"
    );
}
