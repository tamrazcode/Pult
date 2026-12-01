//! Git, checkpoint and workspace tree/file IPC commands.

use std::sync::Arc;

use crate::runtime::AgentRuntime;
use crate::PultError;

use super::run_blocking;

/// Workspace files for composer `@` mentions: relative POSIX paths, filtered
/// by `query`, capped in count and walk size. The walk runs off the async
/// thread so a huge repo never stalls the IPC worker.
#[tauri::command]
pub async fn workspace_files(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: Option<String>,
    workspace: Option<String>,
    query: Option<String>,
) -> Result<Vec<String>, PultError> {
    let root = match workspace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(ws) => std::path::PathBuf::from(ws)
            .canonicalize()
            .map_err(|e| PultError::internal(format!("workspace {ws} not found: {e}")))?,
        None => match thread_id.as_deref() {
            Some(id) => thread_git_dir(&runtime, id)?
                .canonicalize()
                .map_err(|e| PultError::internal(format!("workspace not found: {e}")))?,
            None => runtime.global_workspace_root()?,
        },
    };
    let query = query.unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        crate::workspace::list_workspace_files(&root, &query, crate::workspace::MAX_RESULTS)
    })
    .await
    .map_err(|e| PultError::internal(format!("workspace walk failed: {e}")))?
}

/// Resolves the directory git operations run against for a thread: its
/// pinned workspace (worktree threads), else the global root.
pub(crate) fn thread_git_dir(
    runtime: &AgentRuntime,
    thread_id: &str,
) -> Result<std::path::PathBuf, PultError> {
    let thread = runtime.store().get_thread(thread_id)?;
    runtime.workspace_root_for(&thread)
}

#[tauri::command]
pub async fn git_status(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
) -> Result<crate::git::GitStatus, PultError> {
    let dir = thread_git_dir(&runtime, &thread_id)?;
    crate::git::status(&dir).await
}

#[tauri::command]
pub async fn git_diff(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    base: Option<String>,
) -> Result<crate::git::GitDiff, PultError> {
    let dir = thread_git_dir(&runtime, &thread_id)?;
    crate::git::diff(&dir, base.as_deref()).await
}

/// Metadata-only diff rows for the panel (patch bodies load per file).
#[tauri::command]
pub async fn git_diff_summary(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    base: Option<String>,
) -> Result<crate::git::GitDiffSummary, PultError> {
    let dir = thread_git_dir(&runtime, &thread_id)?;
    crate::git::diff_summary(&dir, base.as_deref()).await
}

/// One file's byte-exact patch, fetched when its row expands.
#[tauri::command]
pub async fn git_diff_file(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    path: String,
    base: Option<String>,
) -> Result<crate::git::DiffFile, PultError> {
    let dir = thread_git_dir(&runtime, &thread_id)?;
    crate::git::diff_file(&dir, &path, base.as_deref()).await
}

#[tauri::command]
pub async fn git_commit(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    message: String,
) -> Result<crate::git::CommitOutcome, PultError> {
    let dir = thread_git_dir(&runtime, &thread_id)?;
    crate::git::commit(&dir, &message).await
}

#[tauri::command]
pub async fn git_push(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
) -> Result<crate::git::PushOutcome, PultError> {
    let dir = thread_git_dir(&runtime, &thread_id)?;
    crate::git::push(&dir).await
}

#[tauri::command]
pub async fn git_pr_create(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    title: String,
    body: String,
) -> Result<crate::git::PrOutcome, PultError> {
    let dir = thread_git_dir(&runtime, &thread_id)?;
    crate::git::pr_create(&dir, &title, &body).await
}

/// Whether `gh` is callable — the PR button explains itself when it is not.
#[tauri::command]
pub async fn git_gh_available() -> Result<bool, PultError> {
    Ok(crate::git::gh_available().await)
}

/// Manual checkpoint trigger (auto ones fire on run finish, §4.4).
#[tauri::command]
pub async fn git_checkpoint(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    run_id: String,
) -> Result<String, PultError> {
    let dir = thread_git_dir(&runtime, &thread_id)?;
    crate::git::checkpoint(&dir, &run_id).await
}

/// Hidden checkpoint refs for the thread, oldest first.
#[tauri::command]
pub async fn git_checkpoints_list(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
) -> Result<Vec<String>, PultError> {
    let dir = thread_git_dir(&runtime, &thread_id)?;
    crate::git::checkpoints_list(&dir).await
}

/// What one checkpoint run changed (metadata only; patches load per file).
#[tauri::command]
pub async fn git_checkpoint_diff(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    run_id: String,
    base_run_id: Option<String>,
) -> Result<crate::git::GitDiffSummary, PultError> {
    let dir = thread_git_dir(&runtime, &thread_id)?;
    crate::git::checkpoint_diff_summary(&dir, &run_id, base_run_id.as_deref()).await
}

/// One file's patch inside a checkpoint diff.
#[tauri::command]
pub async fn git_checkpoint_diff_file(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    run_id: String,
    path: String,
    base_run_id: Option<String>,
) -> Result<crate::git::DiffFile, PultError> {
    let dir = thread_git_dir(&runtime, &thread_id)?;
    crate::git::checkpoint_diff_file(&dir, &run_id, &path, base_run_id.as_deref()).await
}

/// Rolls the worktree back to a checkpoint tree without touching HEAD.
/// Returns the safety checkpoint id that restores the pre-rollback files.
#[tauri::command]
pub async fn git_checkpoint_restore(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    run_id: String,
) -> Result<String, PultError> {
    let dir = thread_git_dir(&runtime, &thread_id)?;
    crate::git::checkpoint_restore(&dir, &run_id).await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEntry {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

const TREE_IGNORE: &[&str] = &[
    "node_modules",
    ".git",
    "target",
    "dist",
    ".next",
    ".cache",
    ".superpowers",
];

const MAX_TREE_ENTRIES: usize = 2000;
const MAX_TREE_DEPTH: usize = 6;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceTree {
    pub entries: Vec<WorkspaceEntry>,
    pub truncated: bool,
}

pub(crate) fn ignored(name: &str) -> bool {
    TREE_IGNORE.contains(&name)
}

/// Directory probes are bounded so a deep tree cannot stall the tree command.
const MAX_PROBE_DIRS: usize = 512;

/// True when a cut subtree still contains a file the user would see.
pub(crate) fn has_visible_content(dir: &std::path::Path) -> bool {
    has_visible_content_with_budget(dir, MAX_PROBE_DIRS)
}

/// Iterative probe; exhausting the budget counts as visible, since the tree is
/// truncated either way and a false negative would hide the notice.
pub(crate) fn has_visible_content_with_budget(dir: &std::path::Path, max_dirs: usize) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    let mut visited = 0usize;
    while let Some(current) = stack.pop() {
        if visited >= max_dirs {
            return true;
        }
        visited += 1;
        let Ok(read) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in read.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if ignored(&name) {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_file() => return true,
                Ok(kind) if kind.is_dir() => stack.push(entry.path()),
                _ => {}
            }
        }
    }
    false
}

pub(crate) fn walk_workspace(root: &std::path::Path) -> Result<WorkspaceTree, PultError> {
    walk_workspace_with_limits(root, MAX_TREE_ENTRIES, MAX_TREE_DEPTH)
}

pub(crate) fn walk_workspace_with_limits(
    root: &std::path::Path,
    max_entries: usize,
    max_depth: usize,
) -> Result<WorkspaceTree, PultError> {
    let mut out = Vec::new();
    let mut truncated = false;
    #[allow(clippy::too_many_arguments)]
    fn visit(
        root: &std::path::Path,
        dir: &std::path::Path,
        depth: usize,
        max_entries: usize,
        max_depth: usize,
        out: &mut Vec<WorkspaceEntry>,
        truncated: &mut bool,
    ) {
        if *truncated {
            return;
        }
        if depth > max_depth {
            *truncated = has_visible_content(dir);
            return;
        }
        let Ok(read) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = read.flatten().collect();
        entries.sort_by_key(|entry| {
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            (!is_dir, entry.file_name().to_string_lossy().to_lowercase())
        });
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if ignored(&name) {
                continue;
            }
            if out.len() >= max_entries {
                *truncated = true;
                return;
            }
            let path = entry.path();
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let rel = rel.to_string_lossy().replace('\\', "/");
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            out.push(WorkspaceEntry {
                path: rel,
                name,
                is_dir,
                size,
            });
            if is_dir {
                visit(
                    root,
                    &path,
                    depth + 1,
                    max_entries,
                    max_depth,
                    out,
                    truncated,
                );
            }
        }
    }
    visit(
        root,
        root,
        1,
        max_entries,
        max_depth,
        &mut out,
        &mut truncated,
    );
    Ok(WorkspaceTree {
        entries: out,
        truncated,
    })
}

/// Lists a thread workspace (flattened, ignored build dirs, capped).
#[tauri::command]
pub async fn workspace_tree(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
) -> Result<WorkspaceTree, PultError> {
    let runtime = runtime.inner().clone();
    tokio::task::spawn_blocking(move || {
        let thread = runtime.store().get_thread(&thread_id)?;
        let root = runtime.workspace_root_for(&thread)?;
        walk_workspace(&root)
    })
    .await
    .map_err(|e| PultError::internal(format!("workspace tree failed: {e}")))?
}

/// Absolute root used for threads without a project (`PULT_WORKSPACE` or `~/pult-workspace`).
#[tauri::command]
pub async fn workspace_global_root(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
) -> Result<String, PultError> {
    let runtime = runtime.inner().clone();
    run_blocking("workspace_global_root", move || {
        runtime
            .global_workspace_root()
            .map(|root| root.to_string_lossy().into_owned())
    })
    .await
}

/// Reads a UTF-8 text file from the thread workspace for the Files preview.
#[tauri::command]
pub async fn workspace_read_text(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    path: String,
) -> Result<String, PultError> {
    let runtime = runtime.inner().clone();
    tokio::task::spawn_blocking(move || {
        let thread = runtime.store().get_thread(&thread_id)?;
        let root = runtime.workspace_root_for(&thread)?;
        let base = root
            .canonicalize()
            .map_err(|e| PultError::internal(format!("workspace: {e}")))?;
        if path.starts_with("\\\\")
            || path.starts_with("//")
            || std::path::Path::new(&path).is_absolute()
        {
            return Err(PultError::with_code(
                "workspace.path_escapes",
                "path escapes workspace",
            ));
        }
        let target = base.join(&path);
        let target = target
            .canonicalize()
            .map_err(|e| PultError::internal(format!("file not found: {e}")))?;
        if !target.starts_with(&base) || !target.is_file() {
            return Err(PultError::with_code(
                "workspace.path_escapes",
                "path escapes workspace",
            ));
        }
        let meta = std::fs::metadata(&target)
            .map_err(|e| PultError::internal(format!("file not readable: {e}")))?;
        if meta.len() > 512 * 1024 {
            return Err(PultError::with_code(
                "file.too_large",
                "file is too large to preview (max 512 KB)",
            ));
        }
        let bytes = std::fs::read(&target)
            .map_err(|e| PultError::internal(format!("file not readable: {e}")))?;
        if bytes.contains(&0) {
            return Err(PultError::with_code(
                "file.binary",
                "binary file cannot be previewed as text",
            ));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    })
    .await
    .map_err(|e| PultError::internal(format!("read text failed: {e}")))?
}

/// Reads an HTML file from the thread workspace for the browser surface.
#[tauri::command]
pub async fn workspace_read_html(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    thread_id: String,
    path: String,
) -> Result<String, PultError> {
    workspace_read_text(runtime, thread_id, path).await
}
