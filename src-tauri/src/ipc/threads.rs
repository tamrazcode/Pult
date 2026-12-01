//! Thread and project IPC commands.

use std::sync::Arc;

use serde::Serialize;

use crate::events::Event;
use crate::runtime::AgentRuntime;
use crate::store::records::{ProjectRecord, QueueItem, RunRecord, ThreadRecord};
use crate::PultError;

use super::{history_payloads, run_blocking, run_blocking_mutation};

/// `threads.get` payload: thread + its runs + full event transcript + the
/// message queue still waiting to auto-dispatch.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadDetail {
    pub thread: ThreadRecord,
    pub runs: Vec<RunRecord>,
    pub events: Vec<Event>,
    pub queue: Vec<QueueItem>,
    /// The live run of this thread, if any. A DB run marked running WITHOUT
    /// this id is a zombie (the app restarted mid-run); the UI renders it as
    /// interrupted.
    pub active_run_id: Option<String>,
    /// Session mode the user picked for the next run (persisted setting).
    pub desired_mode: Option<String>,
    /// Session config picks for the next run (model, thought level, toggles).
    pub desired_config: crate::runtime::DesiredConfigMap,
    /// Effective permission ceiling of this thread (child threads inherit).
    pub permission_mode: String,
}

/// Monotonic counter so thread ids never collide within the same millisecond.
static THREAD_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PROJECT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Creates a thread. `workspace` pins the session cwd (must exist); with
/// `worktree` the thread instead works in a fresh `git worktree` of the
/// repo containing `workspace` (or the global root) — §8 M4 isolation.
#[tauri::command]
pub async fn threads_create(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    project_id: Option<String>,
    title: String,
    workspace: Option<String>,
    worktree: Option<bool>,
) -> Result<ThreadRecord, PultError> {
    create_thread_with_runtime(runtime.inner(), project_id, title, workspace, worktree).await
}

/// Pure thread creation used by the IPC command and tests: resolves a
/// project's folder/worktree strategy, then persists the thread record.
pub(crate) async fn create_thread_with_runtime(
    runtime: &Arc<AgentRuntime>,
    project_id: Option<String>,
    title: String,
    workspace: Option<String>,
    worktree: Option<bool>,
) -> Result<ThreadRecord, PultError> {
    let project = match &project_id {
        Some(pid) => Some(runtime.store().get_project(pid).map_err(|_| {
            PultError::with_code("workspace.missing", format!("Project {pid} not found"))
        })?),
        None => None,
    };
    let seq = THREAD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id = format!("th-{}-{seq}", crate::events::now_millis());
    let mut workspace_value = match workspace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(ws) => {
            let path = std::path::PathBuf::from(ws);
            if !path.is_absolute() {
                return Err(PultError::with_code(
                    "workspace.missing",
                    format!("Folder must be an absolute path: {ws}"),
                ));
            }
            let canonical = path.canonicalize().map_err(|e| {
                PultError::with_code(
                    "workspace.missing",
                    format!("Folder not found: {} ({e})", path.display()),
                )
            })?;
            Some(
                crate::runtime::clean_verbatim(canonical)
                    .to_string_lossy()
                    .into_owned(),
            )
        }
        None => None,
    };
    if workspace_value.is_none() {
        if let Some(project) = &project {
            let root = std::path::PathBuf::from(&project.root_path);
            if !root.is_absolute() || !root.is_dir() {
                return Err(PultError::with_code(
                    "workspace.missing",
                    format!("Project or thread folder not found: {}", project.root_path),
                ));
            }
            workspace_value = Some(
                crate::runtime::clean_verbatim(root)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    let worktree = worktree.unwrap_or_else(|| {
        project
            .as_ref()
            .is_some_and(|p| p.worktree_strategy == "worktree")
    });
    let mut main_repo: Option<String> = None;
    let mut worktree_name: Option<String> = None;
    if worktree {
        let base = match &workspace_value {
            Some(ws) => std::path::PathBuf::from(ws),
            None => runtime.global_workspace_root()?,
        };
        let repo = crate::git::resolve_repo(&base).await?;
        let outcome = crate::git::worktree_create(&repo, &title).await?;
        worktree_name = Some(
            outcome
                .branch
                .strip_prefix("pult/")
                .unwrap_or(&outcome.branch)
                .to_string(),
        );
        main_repo = Some(repo.to_string_lossy().into_owned());
        workspace_value = Some(
            crate::runtime::clean_verbatim(std::path::PathBuf::from(outcome.path))
                .to_string_lossy()
                .into_owned(),
        );
    }
    // A project may be deleted while the worktree is being created: do not
    // persist a thread that the FK would reject, and clean the worktree.
    if let Some(pid) = &project_id {
        if runtime.store().get_project(pid).is_err() {
            if let (Some(repo), Some(name)) = (&main_repo, &worktree_name) {
                let _ = crate::git::worktree_remove(std::path::Path::new(repo), name, true).await;
            }
            return Err(PultError::with_code(
                "workspace.missing",
                format!("Project {pid} was deleted"),
            ));
        }
    }
    let record = ThreadRecord {
        id,
        project_id,
        title: title.trim().to_string(),
        status: "draft".to_string(),
        pinned: false,
        created_at: crate::events::now_millis(),
        updated_at: crate::events::now_millis(),
        workspace: workspace_value,
        main_repo,
        worktree_name,
        parent_thread_id: None,
        parent_run_id: None,
        depth: 0,
        lineage_kind: None,
        child_role: None,
    };
    runtime.store().create_thread(&record)?;
    runtime.emit_thread_updated(&record.id);
    Ok(record)
}

#[tauri::command]
pub async fn projects_list(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
) -> Result<Vec<ProjectRecord>, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("projects_list", move || runtime.store().list_projects()).await
}

#[tauri::command]
pub async fn projects_create(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    name: String,
    root_path: String,
    color: Option<String>,
    worktree_strategy: Option<String>,
) -> Result<ProjectRecord, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking_mutation("projects_create", move || {
        let name = name.trim();
        if name.is_empty() {
            return Err(PultError::with_code(
                "project.empty_name",
                "project name must not be empty",
            ));
        }
        let path = std::path::PathBuf::from(root_path.trim());
        if !path.is_absolute() || !path.is_dir() {
            return Err(PultError::with_code(
                "workspace.missing",
                format!("Folder not found: {}", path.display()),
            ));
        }
        let canonical = path.canonicalize().map_err(|e| {
            PultError::with_code(
                "workspace.missing",
                format!("Folder not found: {} ({e})", path.display()),
            )
        })?;
        let canonical = crate::runtime::clean_verbatim(canonical);
        let strategy = worktree_strategy.unwrap_or_else(|| "root".to_string());
        if strategy != "root" && strategy != "worktree" {
            return Err(PultError::internal(
                "worktree strategy must be root or worktree",
            ));
        }
        let seq = PROJECT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let project = ProjectRecord {
            id: format!("proj-{}-{seq}", crate::events::now_millis()),
            name: name.to_string(),
            root_path: canonical.to_string_lossy().into_owned(),
            color,
            worktree_strategy: strategy,
            pinned: false,
            created_at: crate::events::now_millis(),
        };
        runtime.store().create_project(&project)?;
        emit_projects(&runtime);
        Ok(project)
    })
    .await
}

#[tauri::command]
pub async fn projects_update(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    id: String,
    name: Option<String>,
    color: Option<String>,
    worktree_strategy: Option<String>,
    pinned: Option<bool>,
) -> Result<ProjectRecord, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking_mutation("projects_update", move || {
        if let Some(name) = name.as_deref() {
            if name.trim().is_empty() {
                return Err(PultError::with_code(
                    "project.empty_name",
                    "project name must not be empty",
                ));
            }
        }
        if let Some(strategy) = worktree_strategy.as_deref() {
            if strategy != "root" && strategy != "worktree" {
                return Err(PultError::internal(
                    "worktree strategy must be root or worktree",
                ));
            }
        }
        let project = runtime.store().update_project(
            &id,
            name.as_deref(),
            color.as_deref(),
            worktree_strategy.as_deref(),
            pinned,
        )?;
        emit_projects(&runtime);
        Ok(project)
    })
    .await
}

#[tauri::command]
pub async fn projects_delete(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    id: String,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    run_blocking_mutation("projects_delete", move || {
        let project = runtime.store().get_project(&id)?;
        let affected: Vec<String> = runtime
            .store()
            .list_threads()?
            .into_iter()
            .filter(|thread| thread.project_id.as_deref() == Some(id.as_str()))
            .map(|thread| thread.id)
            .collect();
        runtime.store().delete_project(&id)?;
        runtime
            .pool
            .invalidate_root(&crate::runtime::clean_verbatim(std::path::PathBuf::from(
                &project.root_path,
            )));
        emit_projects(&runtime);
        for thread_id in affected {
            runtime.emit_thread_updated(&thread_id);
        }
        Ok(())
    })
    .await
}

/// One snapshot event keeps the sidebar consistent for create/update/delete.
fn emit_projects(runtime: &AgentRuntime) {
    if let Ok(projects) = runtime.store().list_projects() {
        runtime.emit("projects:update", &projects);
    }
}

#[tauri::command]
pub async fn threads_list(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
) -> Result<Vec<ThreadRecord>, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("threads_list", move || runtime.store().list_threads()).await
}

/// Historical event payloads can carry multi-megabyte tool output. Cap what
/// crosses the IPC boundary; the row itself stays in SQLite.
pub(crate) fn cap_ui_event_payloads(events: &mut [crate::events::Event]) {
    const MAX_BYTES: usize = 2_000_000;
    // The whole history crosses one IPC call: per-payload caps alone still let
    // 10k medium events freeze the WebView. Trim the oldest payloads until the
    // serialized history fits.
    const TOTAL_BUDGET: usize = 16_000_000;
    const TRIM_BYTES: usize = 4_096;
    let mut sizes: Vec<usize> = Vec::with_capacity(events.len());
    for event in events.iter_mut() {
        cap_event_payloads(event, MAX_BYTES);
        sizes.push(history_payloads::json_len(event));
    }
    let mut total: usize = sizes.iter().sum();
    if total > TOTAL_BUDGET {
        for (index, event) in events.iter_mut().enumerate() {
            if total <= TOTAL_BUDGET {
                break;
            }
            // Unchanged events keep their measured size: no second encode pass.
            if !cap_event_payloads(event, TRIM_BYTES) {
                continue;
            }
            let after = history_payloads::json_len(event);
            total = total.saturating_sub(sizes[index].saturating_sub(after));
            sizes[index] = after;
        }
    }
}

/// Legacy rows keep inline base64 after they were written. Cache the large
/// valid ones under the content-addressed attachment store before the payload
/// cap runs; a failed cache keeps the inline bytes for the cap to trim.
fn materialize_legacy_images(events: &mut [Event]) {
    let home = crate::pult_home();
    for event in events {
        let crate::events::EventKind::UserMessage { images, .. } = &mut event.kind else {
            continue;
        };
        for image in images {
            crate::history_images::materialize_inline(&home, image);
        }
    }
}

/// Returns whether any payload was replaced.
fn cap_event_payloads(event: &mut crate::events::Event, max: usize) -> bool {
    fn cap_value(slot: &mut Option<serde_json::Value>, max: usize) -> bool {
        let Some(value) = slot else { return false };
        let bytes = history_payloads::json_len(value);
        if bytes <= max {
            return false;
        }
        *slot = Some(serde_json::json!({
            "truncated": true,
            "bytes": bytes,
            "note": "large historical payload omitted",
        }));
        true
    }
    match &mut event.kind {
        crate::events::EventKind::ToolCall { raw_input, .. } => cap_value(raw_input, max),
        crate::events::EventKind::ToolCallUpdate {
            content,
            raw_output,
            ..
        } => {
            let content_capped = cap_value(content, max);
            let output_capped = cap_value(raw_output, max);
            content_capped || output_capped
        }
        crate::events::EventKind::AgentMessageDelta { delta } => {
            if delta.len() <= max {
                return false;
            }
            *delta = "\n\n_(large generated payload omitted)_\n\n".to_string();
            true
        }
        crate::events::EventKind::AgentThoughtDelta { delta, .. } => {
            if delta.len() <= max {
                return false;
            }
            *delta = "_(large thought payload omitted)_".to_string();
            true
        }
        crate::events::EventKind::UserMessage { images, .. } => {
            // Keep the image object: file-backed rows lose nothing, and a
            // legacy image that could not be cached keeps its metadata so the
            // UI can show an unavailable placeholder.
            let mut changed = false;
            for image in images {
                if image.data.len() > max {
                    // Drop the buffer rather than clear() it: the allocation
                    // must be gone before the response is serialized.
                    image.data = String::new();
                    changed = true;
                }
            }
            changed
        }
        crate::events::EventKind::FileChanged { diff, .. } if diff.len() > max => {
            *diff = "_(diff too large to display)_".to_string();
            true
        }
        _ => false,
    }
}

#[tauri::command]
pub async fn threads_get(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
) -> Result<ThreadDetail, PultError> {
    let runtime = runtime.inner().clone();
    tokio::task::spawn_blocking(move || -> Result<ThreadDetail, PultError> {
        let thread = runtime.store().get_thread(&thread_id)?;
        // Read the live-run id before the runs so a run finishing between the two
        // reads never looks like a zombie from a previous session.
        let active_run_id = runtime.active_run_for(&thread_id);
        let desired_mode = runtime.desired_mode(&thread_id);
        let desired_config = runtime.desired_config(&thread_id);
        let runs = runtime.store().list_runs(&thread_id)?;
        let mut events = runtime.store().load_thread_events(&thread_id)?;
        // The DB connection is released now. Legacy rows may still carry
        // multi-MB inline images: cache the large valid ones and hand the UI a
        // reference. SQLite is never rewritten, so a restart sees them again.
        materialize_legacy_images(&mut events);
        // Most of a long thread's events are text deltas the reducer glues into
        // one block per run. Merge them before the payload cap, so the budget is
        // spent on tool output the reader can actually see instead of on glue.
        // The live run is skipped: its deltas keep arriving and its ids matter
        // for dedupe.
        crate::events::coalesce_delta_events(&mut events, active_run_id.as_deref());
        // Historical rows may predate the live payload caps (multi-MB tool
        // output / base64 images). Truncate before crossing IPC: opening such a
        // thread must never freeze the WebView.
        cap_ui_event_payloads(&mut events);
        let queue = runtime.store().list_queue(&thread_id)?;
        let permission_mode = serde_json::to_value(runtime.permission_mode_for(&thread_id))
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_else(|| "supervised".to_string());
        Ok(ThreadDetail {
            thread,
            runs,
            events,
            queue,
            active_run_id,
            desired_mode,
            desired_config,
            permission_mode,
        })
    })
    .await
    .map_err(|e| PultError::internal(format!("threads_get: {e}")))?
}

#[tauri::command]
pub async fn threads_rename(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    title: String,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    run_blocking_mutation("threads_rename", move || {
        runtime.store().rename_thread(&thread_id, &title)?;
        runtime.emit_thread_updated(&thread_id);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn threads_set_status(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    status: String,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    run_blocking_mutation("threads_set_status", move || {
        runtime.store().set_thread_status(&thread_id, &status)?;
        runtime.emit_thread_updated(&thread_id);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn threads_set_pinned(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    pinned: bool,
) -> Result<(), PultError> {
    let runtime = runtime.inner().clone();
    run_blocking_mutation("threads_set_pinned", move || {
        runtime.store().set_thread_pinned(&thread_id, pinned)?;
        runtime.emit_thread_updated(&thread_id);
        Ok(())
    })
    .await
}

/// Uncommitted state of a thread's worktree (None when it has no worktree).
#[tauri::command]
pub async fn threads_worktree_status(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
) -> Result<Option<crate::git::WorktreeDirtyStatus>, PultError> {
    let thread = runtime.store().get_thread(&thread_id)?;
    let Some((repo, name)) = thread
        .main_repo
        .as_deref()
        .zip(thread.worktree_name.as_deref())
    else {
        return Ok(None);
    };
    let path = std::path::Path::new(repo)
        .join(".pult")
        .join("worktrees")
        .join(name);
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(crate::git::worktree_dirty_status(&path).await?))
}

/// Deletes a thread. `worktree_mode`: `"keep"` leaves the worktree on disk,
/// `"force_remove"` discards its files, omitted/`"safe"` refuses to delete a
/// dirty worktree (the row is kept so the files stay reachable).
#[tauri::command]
pub async fn threads_delete(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    worktree_mode: Option<String>,
) -> Result<(), PultError> {
    runtime.begin_delete_thread(&thread_id);
    let result = threads_delete_inner(&runtime, &thread_id, worktree_mode.as_deref()).await;
    runtime.finish_delete_thread(&thread_id);
    result
}

pub(crate) async fn threads_delete_inner(
    runtime: &Arc<AgentRuntime>,
    thread_id: &str,
    worktree_mode: Option<&str>,
) -> Result<(), PultError> {
    // Stop a live run and let it release the process before touching the
    // worktree: Windows refuses to remove directories still held open.
    runtime.orchestrator.cancel_subtree(thread_id, true);
    // Parked child sessions (and their bearers) belong to this tree too.
    let descendants = runtime.orchestrator.descendant_thread_ids(thread_id);
    for child in &descendants {
        runtime.pool.invalidate_thread(child);
    }
    if let Some(run_id) = runtime.active_run_for(thread_id) {
        let _ = runtime.cancel(&run_id);
        for _ in 0..40 {
            if runtime.active_run_for(thread_id).is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        // Still wedged: take the process down so the worktree can be removed.
        if runtime.active_run_for(thread_id).is_some() {
            runtime.kill_run_async(&run_id).await;
            for _ in 0..20 {
                if runtime.active_run_for(thread_id).is_none() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
    }
    runtime.pool.invalidate_thread(thread_id);
    // Panel shells are children of pult, not of the agent: without this they
    // keep the worktree open and the directory removal below fails.
    runtime.ptys().kill_thread(thread_id);
    runtime
        .orchestrator
        .cancel_background_subtree_and_wait(thread_id)
        .await;
    if worktree_mode != Some("keep") {
        let parent_worktree = runtime
            .store()
            .get_thread(thread_id)
            .ok()
            .and_then(|thread| thread.worktree_name);
        // Child worktrees are separate checkouts: deleting the parent row
        // would otherwise strand them on disk with no handle in the UI.
        // `shared` children point at the parent's worktree and are skipped.
        for child in &descendants {
            let Ok(thread) = runtime.store().get_thread(child) else {
                continue;
            };
            if thread.worktree_name == parent_worktree {
                continue;
            }
            if let (Some(main_repo), Some(name)) = (&thread.main_repo, &thread.worktree_name) {
                let force = worktree_mode == Some("force_remove");
                if let Err(err) =
                    crate::git::worktree_remove(std::path::Path::new(main_repo), name, force).await
                {
                    if err.code() == "git.worktree_dirty" {
                        return Err(err);
                    }
                    tracing::warn!(target: "pult::ipc", thread_id = %child,
                        error = %err, "child worktree cleanup failed; deleting anyway");
                }
            }
        }
        if let Ok(thread) = runtime.store().get_thread(thread_id) {
            // A `shared` child has no worktree of its own: its name matches
            // the parent's. Deleting the child must not delete the parent.
            let shared_with_parent = thread
                .parent_thread_id
                .as_deref()
                .and_then(|parent_id| runtime.store().get_thread(parent_id).ok())
                .is_some_and(|parent| parent.worktree_name == thread.worktree_name);
            if !shared_with_parent {
                if let (Some(main_repo), Some(name)) = (&thread.main_repo, &thread.worktree_name) {
                    let force = worktree_mode == Some("force_remove");
                    if let Err(err) =
                        crate::git::worktree_remove(std::path::Path::new(main_repo), name, force)
                            .await
                    {
                        // Never delete the row while the user's worktree files remain:
                        // the thread is the only handle back to them.
                        if err.code() == "git.worktree_dirty" {
                            return Err(err);
                        }
                        tracing::warn!(target: "pult::ipc", thread_id = %thread_id,
                        error = %err, "worktree cleanup failed; deleting thread anyway");
                    }
                }
            }
        }
    }
    // Ref ownership is read in the same blocking hop as the row delete, just
    // before the FK cascade: cancellation and worktree cleanup above can take
    // seconds, and the snapshot only needs the persisted rows being removed.
    let checkpoint_refs = {
        let runtime = Arc::clone(runtime);
        let thread_id = thread_id.to_string();
        let mut thread_ids = vec![thread_id.clone()];
        thread_ids.extend(descendants);
        run_blocking("threads_delete_checkpoint_refs", move || {
            let refs = owned_checkpoint_refs(&runtime, &thread_ids);
            runtime.store().delete_thread(&thread_id)?;
            Ok(refs)
        })
        .await?
    };
    // Refs go only after the row deletion committed: a refused safe delete
    // must keep the checkpoints reachable. Best effort and bounded so a wedged
    // git lock cannot hang the IPC delete.
    let cleanup = async {
        for (repo, run_ids) in checkpoint_refs {
            if let Err(err) = crate::git::delete_checkpoint_refs(&repo, &run_ids).await {
                if err.code() != "git.not_a_repo" {
                    tracing::warn!(target: "pult::ipc", repo = %repo.display(),
                        error = %err, "checkpoint ref cleanup failed; deleting anyway");
                }
            }
        }
    };
    if tokio::time::timeout(std::time::Duration::from_secs(10), cleanup)
        .await
        .is_err()
    {
        tracing::warn!(target: "pult::ipc", thread_id = %thread_id,
            "checkpoint ref cleanup timed out; deleting anyway");
    }
    let _ = runtime
        .store()
        .delete_setting(&format!("thread_mode:{thread_id}"));
    let _ = runtime
        .store()
        .delete_setting(&format!("thread_config:{thread_id}"));
    Ok(())
}

/// Checkpoint refs owned by a thread tree, grouped by repository. Run ids come
/// from the store, so unmanaged/manual refs in the same repo are not included.
fn owned_checkpoint_refs(
    runtime: &AgentRuntime,
    thread_ids: &[String],
) -> Vec<(std::path::PathBuf, Vec<String>)> {
    let mut repos: std::collections::HashMap<
        std::path::PathBuf,
        std::collections::BTreeSet<String>,
    > = std::collections::HashMap::new();
    for thread_id in thread_ids {
        let thread = match runtime.store().get_thread(thread_id) {
            Ok(thread) => thread,
            Err(err) => {
                // A descendant may have been deleted concurrently; log it
                // instead of silently losing the ownership check.
                tracing::info!(target: "pult::ipc", thread_id = %thread_id, error = %err,
                    "checkpoint ref cleanup: thread lookup failed; skipping");
                continue;
            }
        };
        let Some(repo) = crate::runtime::checkpoint_repo(&thread) else {
            continue;
        };
        let runs = match runtime.store().list_runs(thread_id) {
            Ok(runs) => runs,
            Err(err) => {
                tracing::warn!(target: "pult::ipc", thread_id = %thread_id, error = %err,
                    "checkpoint ref cleanup: run lookup failed; skipping");
                continue;
            }
        };
        repos
            .entry(repo)
            .or_default()
            .extend(runs.into_iter().map(|run| run.id));
    }
    repos
        .into_iter()
        .map(|(repo, run_ids)| (repo, run_ids.into_iter().collect()))
        .collect()
}
