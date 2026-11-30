//! Workspace file listing for composer `@` mentions. Paths are relative to
//! the workspace root and always joined from directory-entry names, never
//! from user input, so a result can't escape the root.

use std::collections::VecDeque;
use std::path::Path;

use crate::PultError;

/// True when `candidate` names a network path that must not reach the
/// filesystem. A UNC candidate is allowed only when the trusted workspace root
/// is a UNC path on the same server and share; no root (raw IPC input) never
/// authorizes one. Pure lexical check: no filesystem or network access.
#[cfg(windows)]
pub fn network_path_blocked(trusted_root: Option<&Path>, candidate: &Path) -> bool {
    use std::path::{Component, Prefix};

    match candidate.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                // `\\server/share` and friends parse as UNC but are ambiguous
                // mixed-separator forms; reject them before any fs call.
                let raw = prefix.as_os_str().to_string_lossy();
                if raw.contains('/') && raw.contains('\\') {
                    return true;
                }
                !same_unc_share(trusted_root, server, share)
            }
            // Local drives keep working, including rooted verbatim `\\?\C:\…`.
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => false,
            // Device/verbatim namespaces (`\\.\…`, `\\?\PIPE`, volume GUIDs)
            // are ambiguous and must not be probed.
            _ => true,
        },
        // `//`, `\\`, `\\server` without a share, and mixed leading
        // separators are network-like/ambiguous even when the parser keeps
        // them as a plain root component.
        _ => starts_with_separator_pair(candidate),
    }
}

/// POSIX treats only `/` as a separator; a leading `//` is the one
/// network-looking form to reject before filesystem work.
#[cfg(not(windows))]
pub fn network_path_blocked(_trusted_root: Option<&Path>, candidate: &Path) -> bool {
    candidate.as_os_str().to_string_lossy().starts_with("//")
}

#[cfg(windows)]
fn same_unc_share(
    trusted_root: Option<&Path>,
    server: &std::ffi::OsStr,
    share: &std::ffi::OsStr,
) -> bool {
    use std::path::{Component, Prefix};

    let Some(root_prefix) = trusted_root.and_then(|root| match root.components().next() {
        Some(Component::Prefix(prefix)) => Some(prefix.kind()),
        _ => None,
    }) else {
        return false;
    };
    let (root_server, root_share) = match root_prefix {
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => (server, share),
        _ => return false,
    };
    let (Some(server), Some(share), Some(root_server), Some(root_share)) = (
        server.to_str(),
        share.to_str(),
        root_server.to_str(),
        root_share.to_str(),
    ) else {
        return false;
    };
    !server.is_empty()
        && !share.is_empty()
        && server.eq_ignore_ascii_case(root_server)
        && share.eq_ignore_ascii_case(root_share)
}

#[cfg(windows)]
fn starts_with_separator_pair(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;

    let mut chars = path.as_os_str().encode_wide();
    let is_separator = |c: u16| c == u16::from(b'\\') || c == u16::from(b'/');
    matches!((chars.next(), chars.next()), (Some(a), Some(b)) if is_separator(a) && is_separator(b))
}

/// Directories that never belong in a mention list (VCS, build output, pult).
const IGNORED_DIRS: [&str; 11] = [
    ".git",
    "node_modules",
    "target",
    "dist",
    "test-results",
    ".pult",
    ".vite",
    "coverage",
    "build",
    ".next",
    "vendor",
];

/// Upper bound on directory entries visited per query.
const MAX_VISITED: usize = 3000;

/// Upper bound on returned paths (the menu shows a truncated tail anyway).
pub const MAX_RESULTS: usize = 200;

/// Lists workspace files whose relative path contains `query` (case-insensitive).
pub fn list_workspace_files(
    root: &Path,
    query: &str,
    limit: usize,
) -> Result<Vec<String>, PultError> {
    if !root.is_dir() {
        return Err(PultError::internal(format!(
            "workspace {} not found",
            root.display()
        )));
    }
    let needle = query.trim().to_lowercase();
    let limit = limit.clamp(1, MAX_RESULTS);
    let mut out: Vec<String> = Vec::new();
    // Breadth-first: the top levels (src/, docs/) must not lose the visit
    // budget to one deep subtree on a big repo.
    let mut queue = VecDeque::from([root.to_path_buf()]);
    let mut visited = 0usize;

    'walk: while let Some(dir) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if visited >= MAX_VISITED {
                break 'walk;
            }
            visited += 1;
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                let name = entry.file_name();
                if IGNORED_DIRS.contains(&name.to_string_lossy().as_ref()) {
                    continue;
                }
                queue.push_back(entry.path());
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let rel = entry
                .path()
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            if rel.is_empty() {
                continue;
            }
            if !needle.is_empty() && !rel.to_lowercase().contains(&needle) {
                continue;
            }
            out.push(rel);
            if out.len() >= limit {
                break 'walk;
            }
        }
    }

    out.sort();
    out.truncate(limit);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pult-workspace-{}-{}-{name}",
            std::process::id(),
            crate::events::now_millis()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lists_relative_paths_and_skips_ignored_dirs() {
        let root = temp_root("listing");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::create_dir_all(root.join("node_modules")).unwrap();
        std::fs::write(root.join("node_modules/a.js"), "x").unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref").unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::write(root.join("target/debug/bin"), "x").unwrap();

        let files = list_workspace_files(&root, "", MAX_RESULTS).unwrap();
        assert_eq!(files, vec!["src/main.rs".to_string()]);

        let filtered = list_workspace_files(&root, "MAIN", MAX_RESULTS).unwrap();
        assert_eq!(filtered, vec!["src/main.rs".to_string()]);
        assert!(list_workspace_files(&root, "nothing-here", MAX_RESULTS)
            .unwrap()
            .is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_a_missing_root_and_respects_the_limit() {
        let missing = std::env::temp_dir().join("pult-workspace-missing-xyz");
        assert!(list_workspace_files(&missing, "", MAX_RESULTS).is_err());

        let root = temp_root("limit");
        for i in 0..5 {
            std::fs::write(root.join(format!("f{i}.txt")), "x").unwrap();
        }
        let files = list_workspace_files(&root, "", 2).unwrap();
        assert_eq!(files.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }
}
