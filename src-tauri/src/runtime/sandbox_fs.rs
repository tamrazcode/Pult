//! Sandboxed fs callbacks and the diff shown in the Changed files panel.

use std::path::{Path, PathBuf};

use crate::drivers::acp::{fs_error, ClientReply};
use crate::protocol::jsonrpc::{RpcError, ERR_RESOURCE_NOT_FOUND};
use crate::protocol::types::{ReadTextFileParams, ReadTextFileResult, WriteTextFileParams};

/// Hard cap for sandboxed read/write text files (10 MiB): one agent callback
/// must not read or replace an arbitrarily large file on a worker thread.
pub(super) const MAX_SANDBOX_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// Above this old+new size the diff is skipped: `similar` on huge inputs
/// burns worker time for a result the UI cannot show anyway.
const MAX_SANDBOX_DIFF_INPUT_BYTES: usize = 1024 * 1024;

/// Cap for the diff text persisted into `FileChanged`.
const MAX_SANDBOX_DIFF_BYTES: usize = 256 * 1024;

pub(super) fn read_file_sandboxed(root: &Path, params: &ReadTextFileParams) -> ClientReply {
    let path = safe_path(root, &params.path)?;
    let meta = std::fs::metadata(&path).map_err(|e| fs_error(format!("{}: {e}", params.path)))?;
    if meta.len() > MAX_SANDBOX_FILE_BYTES {
        return Err(fs_error(format!(
            "{}: {} bytes exceeds the {} MiB sandbox read limit",
            params.path,
            meta.len(),
            MAX_SANDBOX_FILE_BYTES / (1024 * 1024)
        )));
    }
    let content =
        std::fs::read_to_string(&path).map_err(|e| fs_error(format!("{}: {e}", params.path)))?;
    // Keep CRLF and the trailing newline intact: only slice when the agent
    // asked for a window, never rewrite what it will read back.
    let mut lines: Vec<&str> = content.split_inclusive('\n').collect();
    if let Some(line) = params.line {
        let start = line.saturating_sub(1) as usize;
        if start >= lines.len() {
            lines.clear();
        } else {
            lines = lines.split_off(start);
        }
    }
    if let Some(limit) = params.limit {
        lines.truncate(limit as usize);
    }
    serde_json::to_value(ReadTextFileResult {
        content: lines.concat(),
    })
    .map_err(|e| fs_error(e.to_string()))
}

/// `FileChanged` paths are workspace-relative with forward slashes, so the UI
/// groups changes by project instead of showing a machine-specific absolute path.
fn relative_display_path(root: &Path, path: &Path) -> String {
    let root = crate::runtime::clean_verbatim(root.to_path_buf());
    let path = crate::runtime::clean_verbatim(path.to_path_buf());
    match path.strip_prefix(&root) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => path.to_string_lossy().replace('\\', "/"),
    }
}

/// `fs/write_text_file`: sandboxed write plus the computed diff (В§5.4) вЂ”
/// the fs layer attaches old-vs-new to the thread's "Changed files".
pub(super) fn write_file_sandboxed(
    root: &Path,
    params: &WriteTextFileParams,
) -> (ClientReply, Option<(String, String, u64, u64)>) {
    let path = match safe_path(root, &params.path) {
        Ok(path) => path,
        Err(err) => return (Err(err), None),
    };
    // Refuse before touching the filesystem: a rejected write must leave the
    // existing file exactly as it was.
    if params.content.len() as u64 > MAX_SANDBOX_FILE_BYTES {
        return (
            Err(fs_error(format!(
                "{}: content is {} bytes, over the {} MiB sandbox write limit",
                params.path,
                params.content.len(),
                MAX_SANDBOX_FILE_BYTES / (1024 * 1024)
            ))),
            None,
        );
    }
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > MAX_SANDBOX_FILE_BYTES {
            return (
                Err(fs_error(format!(
                    "{}: existing file is {} bytes, over the {} MiB sandbox limit",
                    params.path,
                    meta.len(),
                    MAX_SANDBOX_FILE_BYTES / (1024 * 1024)
                ))),
                None,
            );
        }
    }
    // Missing file → empty old text. An existing non-UTF8 file is NOT empty:
    // overwriting it as if it were would silently destroy binary content.
    let old = match std::fs::read(&path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => {
                return (
                    Err(fs_error(format!(
                        "{}: not UTF-8 text; refusing to overwrite",
                        params.path
                    ))),
                    None,
                )
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return (Err(fs_error(format!("{}: {err}", params.path))), None),
    };
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return (Err(fs_error(format!("{}: {e}", params.path))), None);
        }
    }
    if let Err(e) = std::fs::write(&path, &params.content) {
        return (Err(fs_error(format!("{}: {e}", params.path))), None);
    }
    let shown_path = relative_display_path(root, &path);
    let (diff, added, removed) = sandbox_diff(&shown_path, &old, &params.content);
    let change = (shown_path, diff, added, removed);
    (Ok(serde_json::json!({})), Some(change))
}

/// Diff for the Changed files panel. Above the input cap `similar` is skipped
/// entirely; otherwise stats are counted from the full diff and only the text
/// that reaches the event stream is truncated (on a char boundary).
fn sandbox_diff(path: &str, old: &str, new: &str) -> (String, u64, u64) {
    if old.len().saturating_add(new.len()) > MAX_SANDBOX_DIFF_INPUT_BYTES {
        return (
            format!(
                "--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n (diff omitted: exceeds size limit)\n"
            ),
            0,
            0,
        );
    }
    let diff = unified_diff(path, old, new);
    let (added, removed) = diff_stats(&diff);
    if diff.len() <= MAX_SANDBOX_DIFF_BYTES {
        return (diff, added, removed);
    }
    let mut cut = MAX_SANDBOX_DIFF_BYTES;
    while !diff.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut capped = diff[..cut].to_string();
    capped.push_str("\n... (diff truncated)\n");
    (capped, added, removed)
}

/// Unified diff of oldв†’new (3 context lines, same header style as git).
fn unified_diff(path: &str, old: &str, new: &str) -> String {
    similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{path}"), &format!("b/{path}"))
        .to_string()
}

/// Count +added/-removed lines from a unified diff body.
fn diff_stats(diff: &str) -> (u64, u64) {
    let mut added = 0u64;
    let mut removed = 0u64;
    for line in diff.lines() {
        match line.chars().next() {
            Some('+') if !line.starts_with("+++") => added += 1,
            Some('-') if !line.starts_with("---") => removed += 1,
            _ => {}
        }
    }
    (added, removed)
}

/// Reject paths escaping the workspace root (В§5.5: -32002-style typed error).
pub(crate) fn safe_path(root: &Path, raw: &str) -> Result<PathBuf, RpcError> {
    // Network paths can start an SMB connection just by being canonicalized.
    // Reject them lexically first; a UNC workspace root still allows its own
    // share (containment is checked below).
    if crate::workspace::network_path_blocked(Some(root), Path::new(raw)) {
        return Err(RpcError::new(
            ERR_RESOURCE_NOT_FOUND,
            "network path is outside workspace",
        ));
    }
    let escape = || {
        RpcError::new(
            ERR_RESOURCE_NOT_FOUND,
            format!("path escapes workspace: {raw}"),
        )
    };
    let candidate = Path::new(raw);
    // Rootless POSIX-style paths (/repo/src/main.rs) from an agent whose cwd
    // is the workspace resolve against the workspace root; drive paths are
    // taken as-is and must stay inside the root (checked below).
    let joined = match candidate.components().next() {
        // Only a fully rooted drive path (`C:\…`) is unambiguous. A
        // drive-relative path (`C:foo.txt`) resolves against the process's
        // per-drive cwd, which the sandbox cannot check.
        Some(std::path::Component::Prefix(_)) => {
            if !matches!(
                candidate.components().nth(1),
                Some(std::path::Component::RootDir)
            ) {
                return Err(escape());
            }
            candidate.to_path_buf()
        }
        Some(std::path::Component::RootDir) => {
            let rest: PathBuf = candidate.components().skip(1).collect();
            root.join(rest)
        }
        _ => root.join(candidate),
    };
    for component in joined.components() {
        if component == std::path::Component::ParentDir {
            return Err(escape());
        }
    }
    // Compare canonical against canonical: `canonicalize()` returns verbatim
    // `\?\вЂ¦` paths, and mixing that with a clean root makes `starts_with`
    // fail spuriously ("path escapes workspace" for `.`).
    let base = root.canonicalize().map_err(|_| escape())?;
    // New files and symlinked parents do not canonicalize themselves, so walk
    // up to the nearest existing ancestor: an absolute path outside the root
    // (`C:\evil.txt`) or a symlink pointing out of it must still be rejected.
    let mut ancestor = joined.as_path();
    loop {
        match ancestor.canonicalize() {
            Ok(real) if real.starts_with(&base) => break,
            Ok(_) => return Err(escape()),
            Err(_) => match ancestor.parent() {
                Some(parent) => ancestor = parent,
                None => return Err(escape()),
            },
        }
    }
    Ok(joined)
}
