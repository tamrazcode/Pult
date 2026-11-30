//! Git integration (§4.4): shells out to real `git` — never the git2 crate.
//! All paths are absolute; every operation resolves the repo toplevel first.
//!
//! The diff projection uses a throwaway index: copy the real index into a
//! temp file, mark untracked files intent-to-add, then `git diff` (or
//! `git diff HEAD`). The user's real index is never mutated, yet the output
//! is byte-exact `git diff` output including untracked files.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

use crate::events::now_millis;
use crate::PultError;

mod diff_summary;

/// Temp-index counter so concurrent diffs never share a scratch file.
static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StatusEntry {
    pub path: String,
    /// Rename/copy source when applicable.
    pub orig_path: Option<String>,
    /// Porcelain index status (X): ' ' staged-clean, M/A/D/R/C/U/?/!.
    pub index_status: String,
    /// Porcelain worktree status (Y).
    pub worktree_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GitStatus {
    pub repo_root: String,
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: i64,
    pub behind: i64,
    pub entries: Vec<StatusEntry>,
}

/// One `diff --git` section, split verbatim out of the raw diff text.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DiffFile {
    pub path: String,
    pub old_path: Option<String>,
    /// Exact substring of the raw diff for this file (byte-exact rendering).
    pub raw: String,
    pub added: u64,
    pub removed: u64,
    pub binary: bool,
    /// added | deleted | renamed | modified.
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GitDiff {
    pub repo_root: String,
    /// The ref the diff was taken against ("HEAD" or an explicit base).
    pub base: String,
    /// Full raw `git diff` output (byte-exact acceptance target).
    pub raw: String,
    pub files: Vec<DiffFile>,
}

/// Lightweight changed-file row for the diff panel (no patch body).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DiffFileSummary {
    pub path: String,
    pub old_path: Option<String>,
    pub added: u64,
    pub removed: u64,
    pub binary: bool,
    /// added | deleted | renamed | modified.
    pub status: String,
    /// Changes whenever the file's blob pair/status changes (never mtime/size).
    pub patch_hash: String,
}

/// Whole-repo diff metadata; patch bodies are fetched per file on expand.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GitDiffSummary {
    pub repo_root: String,
    pub base: String,
    pub total_added: u64,
    pub total_removed: u64,
    pub files: Vec<DiffFileSummary>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommitOutcome {
    pub sha: String,
    pub files_committed: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PushOutcome {
    pub output: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PrOutcome {
    pub url: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeOutcome {
    pub path: String,
    pub branch: String,
}

pub fn git_err(code: &str, message: impl Into<String>) -> PultError {
    PultError::Git {
        code: code.to_string(),
        message: message.into(),
    }
}

/// Windows: git/gh are console apps — without this flag every call pops a
/// console window on top of the user's screen (GUI parent, no console).
#[cfg(windows)]
fn hide_console(cmd: &mut tokio::process::Command) {
    cmd.creation_flags(0x0800_0000);
}
#[cfg(not(windows))]
fn hide_console(_cmd: &mut tokio::process::Command) {}

fn internal(message: impl Into<String>) -> PultError {
    PultError::internal(message)
}

/// Base `git` command: no console window, no optional locks, and killed if the
/// awaiting future is cancelled (dropped).
fn git_command(dir: &Path, index_file: Option<&Path>) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    hide_console(&mut cmd);
    cmd.current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .kill_on_drop(true);
    if let Some(idx) = index_file {
        cmd.env("GIT_INDEX_FILE", idx);
    }
    cmd
}

/// `git commit` reports "nothing to commit" on *stdout*, so both streams are
/// folded into the failure detail.
async fn run_commit(repo: &Path, message: &str) -> Result<String, PultError> {
    let out = git_command(repo, None)
        .args(["commit", "-m", message])
        .output()
        .await
        .map_err(|e| internal(format!("git spawn failed: {e}")))?;
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        return Err(internal(format!("git commit failed: {}", combined.trim())));
    }
    Ok(combined)
}

/// Runs `git` with `args` in `dir`; returns stdout. `index_file` sets
/// `GIT_INDEX_FILE` for scratch-index operations.
async fn git_run(
    dir: &Path,
    args: &[std::ffi::OsString],
    index_file: Option<&Path>,
) -> Result<String, PultError> {
    let out = git_command(dir, index_file)
        .args(args)
        .output()
        .await
        .map_err(|e| internal(format!("git spawn failed: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let first = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        return Err(internal(format!("git {first} failed: {stderr}")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn git(dir: &Path, args: &[&str], index_file: Option<&Path>) -> Result<String, PultError> {
    let owned: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
    git_run(dir, &owned, index_file).await
}

/// Like `git`, but writes a small bounded stdin payload (plumbing such as
/// `update-ref --stdin`). Stdout/stderr are drained concurrently with the
/// write so no pipe can deadlock; stdin is closed once the write completes.
async fn git_with_input(
    repo: &Path,
    args: &[&str],
    index_file: Option<&Path>,
    input: &[u8],
) -> Result<String, PultError> {
    let mut cmd = git_command(repo, index_file);
    cmd.args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| internal(format!("git spawn failed: {e}")))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let write = async move {
        stdin
            .write_all(input)
            .await
            .map_err(|e| internal(format!("git stdin write failed: {e}")))?;
        stdin
            .flush()
            .await
            .map_err(|e| internal(format!("git stdin flush failed: {e}")))?;
        drop(stdin); // EOF for git
        Ok::<(), PultError>(())
    };
    let wait = child.wait_with_output();
    let (written, output) = tokio::join!(write, wait);
    let out = output.map_err(|e| internal(format!("git wait failed: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(internal(format!("git {} failed: {stderr}", args.join(" "))));
    }
    // Prefer git's own failure detail above; a write error on success is real.
    written?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// True when `dir` sits inside a git work tree.
pub async fn is_repo(dir: &Path) -> bool {
    resolve_repo(dir).await.is_ok()
}

/// Resolves the repo toplevel containing `dir` (absolute paths only, §4.4).
pub async fn resolve_repo(dir: &Path) -> Result<PathBuf, PultError> {
    let dir = dir
        .canonicalize()
        .map_err(|e| git_err("git.not_a_repo", format!("{}: {e}", dir.display())))?;
    let raw = git(&dir, &["rev-parse", "--show-toplevel"], None)
        .await
        .map_err(|_| {
            git_err(
                "git.not_a_repo",
                format!("{} is not inside a git repository", dir.display()),
            )
        })?;
    let top = PathBuf::from(raw.trim());
    if !top.is_absolute() {
        // MSYS/git rarely returns relative here, but guard anyway.
        return Ok(dir.canonicalize().unwrap_or(dir));
    }
    Ok(top)
}

/// Scratch index owned by one operation. Dropping it — success, error or
/// cancellation — removes the scratch file and any git lock left beside it.
struct TempIndex {
    path: PathBuf,
}

impl TempIndex {
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let mut lock = self.path.clone().into_os_string();
        lock.push(".lock");
        let _ = std::fs::remove_file(PathBuf::from(lock));
    }
}

/// Scratch index: copy of the real index, or an empty one when the repo has
/// no index yet (fresh `git init` with nothing staged).
async fn temp_index_for(repo: &Path) -> Result<TempIndex, PultError> {
    let git_dir_raw = git(repo, &["rev-parse", "--absolute-git-dir"], None).await?;
    let git_dir = PathBuf::from(git_dir_raw.trim());
    let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Guard first: cancellation while the scratch file is being created must
    // still clean up the file.
    let temp = TempIndex {
        path: std::env::temp_dir().join(format!(
            "pult-index-{}-{}-{seq}",
            std::process::id(),
            now_millis()
        )),
    };
    let real = git_dir.join("index");
    if real.exists() {
        // Copy on the blocking pool. The guard moves into the closure, so a
        // cancelled await cannot drop it while the copy is still running; on
        // success it comes back and keeps owning the scratch file.
        return tokio::task::spawn_blocking(move || {
            std::fs::copy(&real, temp.path())
                .map(|_| temp)
                .map_err(|e| internal(format!("copy scratch index: {e}")))
        })
        .await
        .map_err(|e| internal(format!("copy scratch index task failed: {e}")))?;
    }
    let owned: Vec<std::ffi::OsString> = ["read-tree", "--empty"].iter().map(Into::into).collect();
    git_run(repo, &owned, Some(temp.path())).await?;
    Ok(temp)
}

const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

fn validate_base(base: Option<&str>) -> Result<Option<String>, PultError> {
    let Some(base) = base
        .map(str::trim)
        .filter(|base| !base.is_empty() && *base != "worktree")
    else {
        return Ok(None);
    };
    if base.starts_with('-') || base.contains('\0') || base.chars().any(char::is_whitespace) {
        return Err(git_err(
            "git.invalid_base",
            format!("invalid diff base: {base}"),
        ));
    }
    Ok(Some(base.to_string()))
}

/// (git argument, value reported to the UI). `worktree` keeps the existing
/// no-HEAD contract of `diff()`.
async fn effective_base(repo: &Path, base: Option<&str>) -> Result<(String, String), PultError> {
    if let Some(base) = validate_base(base)? {
        return Ok((base.clone(), base));
    }
    let head_ok = git(repo, &["rev-parse", "--verify", "-q", "HEAD"], None)
        .await
        .is_ok();
    if head_ok {
        Ok(("HEAD".to_string(), "HEAD".to_string()))
    } else {
        Ok((EMPTY_TREE.to_string(), "worktree".to_string()))
    }
}

fn validate_repo_relative_path(repo: &Path, path: &str) -> Result<PathBuf, PultError> {
    let invalid = || {
        git_err(
            "git.invalid_path",
            format!("invalid repo-relative path: {path:?}"),
        )
    };
    if path.is_empty() || path.contains('\0') {
        return Err(invalid());
    }
    let candidate = Path::new(path);
    if candidate.is_absolute()
        || path.starts_with('/')
        || path.starts_with('\\')
        || (path.len() >= 2 && path.as_bytes()[1] == b':')
    {
        return Err(invalid());
    }
    if path
        .split(['/', '\\'])
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(invalid());
    }
    if candidate
        .components()
        .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err(invalid());
    }

    let repo_canon = repo
        .canonicalize()
        .map_err(|e| internal(format!("repo canonicalize failed: {e}")))?;
    let joined = repo_canon.join(candidate);
    let mut existing = joined.clone();
    while !existing.exists() {
        if !existing.pop() {
            break;
        }
    }
    let existing = existing.canonicalize().map_err(|_| invalid())?;
    if !existing.starts_with(&repo_canon) {
        return Err(invalid());
    }
    Ok(joined)
}

fn status_word(letter: char) -> &'static str {
    match letter {
        'A' => "added",
        'D' => "deleted",
        'R' | 'C' => "renamed",
        _ => "modified",
    }
}

/// FNV-1a over the blob pair + status + path. Stable across processes and
/// changes on same-size edits because the blob SHA changes.
fn patch_hash(old_sha: &str, new_sha: &str, status: &str, path: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in old_sha
        .bytes()
        .chain(*b"|")
        .chain(new_sha.bytes())
        .chain(*b"|")
        .chain(status.bytes())
        .chain(*b"|")
        .chain(path.bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn parse_summary(
    repo: &Path,
    base: &str,
    numstat: &str,
    raw: &str,
) -> Result<GitDiffSummary, PultError> {
    let mut counts: std::collections::HashMap<String, (u64, u64, bool)> =
        std::collections::HashMap::new();
    for record in numstat.split('\0').filter(|record| !record.is_empty()) {
        let mut fields = record.splitn(3, '\t');
        let added = fields.next().unwrap_or("0");
        let removed = fields.next().unwrap_or("0");
        let Some(path) = fields.next() else {
            continue;
        };
        let binary = added == "-" || removed == "-";
        counts.insert(
            path.to_string(),
            (
                added.parse().unwrap_or(0),
                removed.parse().unwrap_or(0),
                binary,
            ),
        );
    }

    let mut files = Vec::new();
    let mut records = raw.split('\0');
    while let Some(header) = records.next() {
        if !header.starts_with(':') {
            continue;
        }
        let Some(path) = records.next() else {
            break;
        };
        let fields: Vec<&str> = header[1..].split(' ').collect();
        if fields.len() < 5 {
            continue;
        }
        let old_sha = fields[2];
        let new_sha = fields[3];
        let status = status_word(fields[4].chars().next().unwrap_or('M'));
        let (added, removed, binary) = counts.remove(path).unwrap_or((0, 0, false));
        files.push(DiffFileSummary {
            path: path.to_string(),
            old_path: Some(path.to_string()),
            added,
            removed,
            binary,
            status: status.to_string(),
            patch_hash: patch_hash(old_sha, new_sha, status, path),
        });
    }

    Ok(GitDiffSummary {
        repo_root: repo.to_string_lossy().into_owned(),
        base: base.to_string(),
        total_added: files.iter().map(|file| file.added).sum(),
        total_removed: files.iter().map(|file| file.removed).sum(),
        files,
    })
}

/// Metadata-only changed files (no patch bodies). The projection lives in
/// `diff_summary`: it reads untracked paths from status and never writes the
/// user's index or object database.
pub async fn diff_summary(dir: &Path, base: Option<&str>) -> Result<GitDiffSummary, PultError> {
    diff_summary::summarize(dir, base).await
}

/// One file's byte-exact patch, fetched lazily when its row is expanded.
pub async fn diff_file(dir: &Path, path: &str, base: Option<&str>) -> Result<DiffFile, PultError> {
    let repo = resolve_repo(dir).await?;
    let repo_rel = validate_repo_relative_path(&repo, path)?;
    let path_arg = path.to_string();
    let (base_arg, _reported_base) = effective_base(&repo, base).await?;
    let temp = temp_index_for(&repo).await?;
    if repo_rel.exists() {
        git(&repo, &["add", "-N", "--", &path_arg], Some(temp.path())).await?;
    }
    let raw = git(
        &repo,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            &base_arg,
            "--",
            &path_arg,
        ],
        Some(temp.path()),
    )
    .await?;
    parse_diff_files(&raw)
        .into_iter()
        .next()
        .ok_or_else(|| git_err("git.not_found", format!("no diff for {path}")))
}

/// Worktree-vs-HEAD diff rendered by git itself through a scratch index, so
/// untracked files appear and the bytes match `git diff` exactly.
pub async fn diff(dir: &Path, base: Option<&str>) -> Result<GitDiff, PultError> {
    let repo = resolve_repo(dir).await?;
    let temp = temp_index_for(&repo).await?;
    diff_with_temp_index(&repo, temp.path(), base).await
}

async fn diff_with_temp_index(
    repo: &Path,
    temp: &Path,
    base: Option<&str>,
) -> Result<GitDiff, PultError> {
    git(repo, &["add", "-N", "."], Some(temp)).await?;
    let head_ok = git(repo, &["rev-parse", "--verify", "-q", "HEAD"], None)
        .await
        .is_ok();
    let (base, resolved_base) = match validate_base(base)? {
        Some(base) => (base.clone(), base),
        _ if head_ok => ("HEAD".to_string(), "HEAD".to_string()),
        // Fresh repo without commits: diff against the empty tree so staged
        // and untracked files both appear, matching diff_summary/diff_file.
        _ => (EMPTY_TREE.to_string(), "worktree".to_string()),
    };
    let args: Vec<&str> = vec!["diff", "--no-color", "--no-ext-diff", "--no-renames", &base];
    let raw = git(repo, &args, Some(temp)).await?;
    let files = parse_diff_files(&raw);
    Ok(GitDiff {
        repo_root: repo.to_string_lossy().into_owned(),
        base: resolved_base,
        raw,
        files,
    })
}

/// Git C-quotes paths containing spaces/non-ASCII; decode them back to UTF-8.
fn unquote_git_path(value: &str) -> String {
    if !(value.starts_with('"') && value.ends_with('"') && value.len() >= 2) {
        return value.to_string();
    }
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 1;
    while i + 1 < bytes.len() {
        if bytes[i] != b'\\' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i + 1 > bytes.len() {
            break;
        }
        match bytes[i] {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'"' => out.push(b'"'),
            b'\\' => out.push(b'\\'),
            b'0'..=b'7' => {
                let mut value = 0u32;
                let mut digits = 0;
                while digits < 3 && i < bytes.len() && matches!(bytes[i], b'0'..=b'7') {
                    value = value * 8 + u32::from(bytes[i] - b'0');
                    digits += 1;
                    i += 1;
                }
                out.push(value as u8);
                continue;
            }
            other => out.push(other),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Reads one (possibly quoted) path token and returns the remaining input.
fn next_path_token(input: &str) -> Option<(String, &str)> {
    let input = input.trim_start();
    if input.is_empty() {
        return None;
    }
    if !input.starts_with('"') {
        let end = input.find(' ').unwrap_or(input.len());
        return Some((input[..end].to_string(), input[end..].trim_start()));
    }
    let mut escaped = false;
    let mut close = None;
    for (index, ch) in input.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            close = Some(index);
            break;
        }
    }
    let close = close?;
    Some((
        unquote_git_path(&input[..=close]),
        input[close + 1..].trim_start(),
    ))
}

fn header_paths(rest: &str) -> Option<(String, String)> {
    if !rest.starts_with('"') {
        let (old, new) = rest.split_once(" b/")?;
        return Some((
            old.strip_prefix("a/").unwrap_or(old).to_string(),
            new.to_string(),
        ));
    }
    let (old, rest) = next_path_token(rest)?;
    let (new, _) = next_path_token(rest)?;
    Some((
        old.strip_prefix("a/").unwrap_or(&old).to_string(),
        new.strip_prefix("b/").unwrap_or(&new).to_string(),
    ))
}

fn side_path(rest: &str, prefix: &str) -> Option<String> {
    let value = unquote_git_path(rest.trim());
    if value == "/dev/null" {
        return None;
    }
    Some(value.strip_prefix(prefix).unwrap_or(&value).to_string())
}

/// Splits raw `git diff` output into per-file verbatim slices.
fn parse_diff_files(raw: &str) -> Vec<DiffFile> {
    let mut files: Vec<DiffFile> = Vec::new();
    let mut current: Option<DiffFile> = None;
    let mut in_hunks = false;
    for line in raw.split_inclusive('\n') {
        let trimmed = line.strip_suffix('\n').unwrap_or(line);
        let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
        if trimmed.starts_with("diff --git ") {
            if let Some(done) = current.take() {
                files.push(done);
            }
            in_hunks = false;
            let mut file = DiffFile {
                path: String::new(),
                old_path: None,
                raw: String::new(),
                added: 0,
                removed: 0,
                binary: false,
                status: "modified".to_string(),
            };
            if let Some(paths) = trimmed.strip_prefix("diff --git ") {
                // Fallback identity; refined by ---/+++ lines below.
                if let Some((a, b)) = header_paths(paths) {
                    file.path = b;
                    file.old_path = Some(a);
                }
            }
            current = Some(file);
        }
        let Some(file) = current.as_mut() else {
            continue;
        };
        file.raw.push_str(line);
        if !in_hunks {
            if let Some(rest) = trimmed.strip_prefix("+++ ") {
                if let Some(path) = side_path(rest, "b/") {
                    file.path = path;
                }
            } else if let Some(rest) = trimmed.strip_prefix("--- ") {
                if let Some(path) = side_path(rest, "a/") {
                    file.old_path = Some(path);
                }
            }
        }
        if trimmed.starts_with("new file mode") {
            file.status = "added".to_string();
        } else if trimmed.starts_with("deleted file mode") {
            file.status = "deleted".to_string();
        } else if let Some(rest) = trimmed.strip_prefix("rename from ") {
            file.old_path = Some(unquote_git_path(rest));
            file.status = "renamed".to_string();
        } else if let Some(rest) = trimmed.strip_prefix("rename to ") {
            file.path = unquote_git_path(rest);
        } else if trimmed.starts_with("Binary files ") || trimmed.starts_with("GIT binary patch") {
            file.binary = true;
        } else if trimmed.starts_with("@@") {
            in_hunks = true;
        } else if in_hunks {
            if trimmed.starts_with('+') && !trimmed.starts_with("+++") {
                file.added += 1;
            } else if trimmed.starts_with('-') && !trimmed.starts_with("---") {
                file.removed += 1;
            }
        }
    }
    if let Some(done) = current.take() {
        files.push(done);
    }
    files
}

/// Porcelain v1 status with branch/ahead/behind (NUL-delimited, rename-safe).
pub async fn status(dir: &Path) -> Result<GitStatus, PultError> {
    let repo = resolve_repo(dir).await?;
    let raw = git(&repo, &["status", "--porcelain=v1", "-z", "--branch"], None).await?;
    parse_status(&repo, &raw)
}

fn parse_status(repo: &Path, raw: &str) -> Result<GitStatus, PultError> {
    let mut branch = None;
    let mut upstream = None;
    let mut ahead = 0i64;
    let mut behind = 0i64;
    let mut entries: Vec<StatusEntry> = Vec::new();
    let tokens = raw.split('\0').filter(|t| !t.is_empty());
    let mut expect_orig_path = false;
    for token in tokens {
        if let Some(branch_line) = token.strip_prefix("## ") {
            // "## main...origin/main [ahead 1, behind 2]" or "## HEAD (no branch)"
            let head = branch_line.split(" [").next().unwrap_or(branch_line);
            let (b, u) = head.split_once("...").unwrap_or((head, ""));
            branch = Some(b.trim().to_string());
            if !u.is_empty() {
                upstream = Some(u.trim().to_string());
            }
            if let Some(idx) = branch_line.find("ahead ") {
                ahead = branch_line[idx + 6..]
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .and_then(|d| d.parse().ok())
                    .unwrap_or(0);
            }
            if let Some(idx) = branch_line.find("behind ") {
                behind = branch_line[idx + 7..]
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .and_then(|d| d.parse().ok())
                    .unwrap_or(0);
            }
            continue;
        }
        if expect_orig_path {
            // The token after a rename/copy record is the original path.
            if let Some(last) = entries.last_mut() {
                last.orig_path = Some(token.to_string());
            }
            expect_orig_path = false;
            continue;
        }
        if token.len() < 4 {
            continue;
        }
        let x = token.as_bytes()[0] as char;
        let y = token.as_bytes()[1] as char;
        let path = token[3..].to_string();
        if x == 'R' || x == 'C' || y == 'R' || y == 'C' {
            expect_orig_path = true;
        }
        entries.push(StatusEntry {
            path,
            orig_path: None,
            index_status: x.to_string(),
            worktree_status: y.to_string(),
        });
    }
    Ok(GitStatus {
        repo_root: repo.to_string_lossy().into_owned(),
        branch,
        upstream,
        ahead,
        behind,
        entries,
    })
}

/// Stages everything (matching what the diff panel shows) and commits.
pub async fn commit(dir: &Path, message: &str) -> Result<CommitOutcome, PultError> {
    let repo = resolve_repo(dir).await?;
    let message = message.trim();
    if message.is_empty() {
        return Err(git_err("git.empty_message", "commit message is empty"));
    }
    git(&repo, &["add", "-A", "."], None).await?;
    let commit_result = run_commit(&repo, message).await;
    let stdout = match commit_result {
        Ok(out) => out,
        Err(err) => {
            if err.to_string().contains("nothing to commit") {
                return Err(git_err("git.nothing_to_commit", "nothing to commit"));
            }
            return Err(err);
        }
    };
    let sha = git(&repo, &["rev-parse", "HEAD"], None)
        .await?
        .trim()
        .to_string();
    // `git commit` short summary line, e.g. "3 files changed, 10 insertions(+)".
    let files_committed = stdout
        .lines()
        .find(|l| l.contains("file") && l.contains("changed"))
        .and_then(|l| l.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    Ok(CommitOutcome {
        sha,
        files_committed,
    })
}

/// Pushes the current branch; creates upstream via origin when missing.
pub async fn push(dir: &Path) -> Result<PushOutcome, PultError> {
    let repo = resolve_repo(dir).await?;
    let upstream_ok = git(
        &repo,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
        None,
    )
    .await
    .is_ok();
    let args: Vec<String> = if upstream_ok {
        vec!["push".into()]
    } else {
        vec!["push".into(), "-u".into(), "origin".into(), "HEAD".into()]
    };
    let out = git_command(&repo, None)
        .args(&args)
        .output()
        .await
        .map_err(|e| internal(format!("git push spawn: {e}")))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let combined = format!("{stdout}{stderr}");
        if combined.contains("does not appear to be a git repository")
            || combined.contains("No configured push destination")
            || combined.contains("No such remote")
        {
            return Err(git_err(
                "git.no_remote",
                "no remote to push to (origin is not configured)",
            ));
        }
        return Err(git_err(
            "git.push_failed",
            format!("git push failed: {}", combined.trim()),
        ));
    }
    Ok(PushOutcome {
        output: format!("{}{}", stdout, stderr).trim().to_string(),
    })
}

/// `gh pr create` with a title/body; resolves the PR URL from stdout.
pub async fn pr_create(dir: &Path, title: &str, body: &str) -> Result<PrOutcome, PultError> {
    let repo = resolve_repo(dir).await?;
    if !gh_available().await {
        return Err(git_err(
            "git.gh_missing",
            "gh CLI not found on PATH — install GitHub CLI to open PRs",
        ));
    }
    let mut cmd = tokio::process::Command::new(gh_program());
    hide_console(&mut cmd);
    cmd.args(["pr", "create", "--title", title, "--body", body])
        .current_dir(&repo)
        .kill_on_drop(true);
    let out = cmd
        .output()
        .await
        .map_err(|e| internal(format!("gh spawn: {e}")))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(git_err(
            "git.pr_failed",
            format!("gh pr create failed: {}", stderr.trim()),
        ));
    }
    let url = stdout
        .lines()
        .rev()
        .find(|l| l.trim().starts_with("http"))
        .map(|l| l.trim().to_string())
        .ok_or_else(|| git_err("git.pr_failed", "gh pr create printed no PR URL"))?;
    Ok(PrOutcome { url })
}

/// `PULT_GH` overrides the gh program (tests / wrapper scripts).
fn gh_program() -> String {
    std::env::var("PULT_GH").unwrap_or_else(|_| "gh".to_string())
}

pub async fn gh_available() -> bool {
    let mut gh_cmd = tokio::process::Command::new(gh_program());
    hide_console(&mut gh_cmd);
    gh_cmd
        .arg("--version")
        .kill_on_drop(true)
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn slugify(name: &str) -> String {
    let mut slug = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let trimmed = slug.trim_matches('-').to_string();
    trimmed.chars().take(32).collect()
}

/// Worktree per thread (§8 M4): `git worktree add` under `<repo>/.pult/worktrees/`.
pub async fn worktree_create(repo_dir: &Path, name: &str) -> Result<WorktreeOutcome, PultError> {
    let repo = resolve_repo(repo_dir).await?;
    let slug = slugify(name);
    if slug.is_empty() {
        return Err(git_err(
            "git.bad_name",
            "worktree name has no usable characters",
        ));
    }
    let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let worktree_name = format!("{slug}-{seq}");
    let path = repo.join(".pult").join("worktrees").join(&worktree_name);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| internal(format!("create worktrees dir: {e}")))?;
    }
    ensure_pult_ignored(&repo).await?;
    let branch = format!("pult/{worktree_name}");
    let branch_exists = git(
        &repo,
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/heads/{branch}"),
        ],
        None,
    )
    .await
    .is_ok();
    let path_string = path.to_string_lossy().into_owned();
    let args: Vec<String> = if branch_exists {
        vec!["worktree".into(), "add".into(), path_string, branch.clone()]
    } else {
        vec![
            "worktree".into(),
            "add".into(),
            "-b".into(),
            branch.clone(),
            path_string,
        ]
    };
    let owned: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
    git_run(&repo, &owned, None).await.map_err(|e| {
        let msg = e.to_string();
        if msg.contains("already exists") {
            git_err(
                "git.worktree_exists",
                format!("worktree already exists: {worktree_name}"),
            )
        } else {
            e
        }
    })?;
    let canonical = path.canonicalize().unwrap_or(path);
    Ok(WorktreeOutcome {
        path: canonical.to_string_lossy().into_owned(),
        branch,
    })
}

/// `.pult/` stays invisible to `git status`/`add` via the repo-local exclude
/// file (never touches the user's `.gitignore`). `--git-path` resolves the
/// right file for linked worktrees and submodules; the output may be relative
/// (normal repo) or absolute (linked worktree).
async fn ensure_pult_ignored(repo: &Path) -> Result<(), PultError> {
    let raw = git(repo, &["rev-parse", "--git-path", "info/exclude"], None).await?;
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(internal(
            "git rev-parse --git-path info/exclude printed no path",
        ));
    }
    let resolved = Path::new(raw);
    let exclude = if resolved.is_absolute() {
        resolved.to_path_buf()
    } else {
        repo.join(resolved)
    };
    if let Some(parent) = exclude.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| internal(format!("create {}: {e}", parent.display())))?;
    }
    let existing = match tokio::fs::read(&exclude).await {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(internal(format!("read {}: {err}", exclude.display()))),
    };
    if String::from_utf8_lossy(&existing)
        .lines()
        .any(|line| line.trim() == ".pult/")
    {
        return Ok(());
    }
    let mut payload = Vec::with_capacity(7);
    if !existing.is_empty() && !existing.ends_with(b"\n") {
        payload.push(b'\n');
    }
    payload.extend_from_slice(b".pult/\n");
    // Append instead of rewriting: existing bytes (even non-UTF-8) survive.
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&exclude)
        .await
        .map_err(|e| internal(format!("open {}: {e}", exclude.display())))?;
    file.write_all(&payload)
        .await
        .map_err(|e| internal(format!("write {}: {e}", exclude.display())))?;
    file.flush()
        .await
        .map_err(|e| internal(format!("write {}: {e}", exclude.display())))?;
    Ok(())
}

/// Uncommitted/untracked state of a worktree, used before a destructive
/// delete so the UI can warn instead of silently discarding user files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeDirtyStatus {
    pub dirty: bool,
    pub modified: usize,
    pub untracked: usize,
    /// Up to 20 sample paths (relative to the worktree root).
    pub entries: Vec<String>,
}

/// Reads `git status --porcelain -z -uall` inside a worktree. Cheap enough to
/// run on delete; never mutates the worktree.
pub async fn worktree_dirty_status(worktree_dir: &Path) -> Result<WorktreeDirtyStatus, PultError> {
    let raw = git(
        worktree_dir,
        &["status", "--porcelain=v1", "-z", "-uall"],
        None,
    )
    .await?;
    let mut chunks = raw.split('\0').filter(|chunk| !chunk.is_empty());
    let mut modified = 0usize;
    let mut untracked = 0usize;
    let mut entries = Vec::new();
    while let Some(chunk) = chunks.next() {
        // `XY path`; renames/copies append the original path as the next chunk.
        let (code, path) = chunk.split_at(chunk.len().min(2));
        let path = path.trim_start();
        if path.is_empty() {
            continue;
        }
        if code.contains('R') || code.contains('C') {
            let _ = chunks.next();
        }
        if code == "??" {
            untracked += 1;
        } else {
            modified += 1;
        }
        if entries.len() < 20 {
            entries.push(path.to_string());
        }
    }
    Ok(WorktreeDirtyStatus {
        dirty: modified + untracked > 0,
        modified,
        untracked,
        entries,
    })
}

/// Removes the worktree and prunes its registration; the branch is kept
/// (checkpoints and any commits made inside remain reachable). Without
/// `force`, a dirty worktree is left untouched and `git.worktree_dirty` is
/// returned so the caller can ask the user first.
pub async fn worktree_remove(repo_dir: &Path, name: &str, force: bool) -> Result<(), PultError> {
    let repo = resolve_repo(repo_dir).await?;
    let path = repo.join(".pult").join("worktrees").join(name);
    if !force && path.exists() {
        let status = worktree_dirty_status(&path).await?;
        if status.dirty {
            return Err(git_err(
                "git.worktree_dirty",
                format!(
                    "worktree has {} modified and {} untracked file(s)",
                    status.modified, status.untracked
                ),
            ));
        }
    }
    let abs = path.canonicalize().unwrap_or(path.clone());
    let abs = abs.to_string_lossy().into_owned();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&abs);
    if let Err(err) = git(&repo, &args, None).await {
        if !force {
            // Keep the registration: the directory is still the user's data.
            return Err(err);
        }
        // Directory gone but still registered (or vice versa) — prune handles both.
        git(&repo, &["worktree", "prune"], None).await?;
        if path.exists() {
            tokio::fs::remove_dir_all(&path)
                .await
                .map_err(|e| internal(format!("remove worktree dir: {e}")))?;
        }
        return Ok(());
    }
    git(&repo, &["worktree", "prune"], None).await?;
    Ok(())
}

/// Hidden checkpoint ref `refs/pult/checkpoints/<run_id>` (§4.4) — commit-tree
/// through a scratch index so the user's real index is untouched.
pub async fn checkpoint(dir: &Path, run_id: &str) -> Result<String, PultError> {
    validate_run_id(run_id)?;
    let repo = resolve_repo(dir).await?;
    let temp = temp_index_for(&repo).await?;
    checkpoint_with_temp_index(&repo, temp.path(), run_id).await
}

async fn checkpoint_with_temp_index(
    repo: &Path,
    temp: &Path,
    run_id: &str,
) -> Result<String, PultError> {
    git(repo, &["add", "-A", "."], Some(temp)).await?;
    let tree = git(repo, &["write-tree"], Some(temp))
        .await?
        .trim()
        .to_string();
    let head_ok = git(repo, &["rev-parse", "--verify", "-q", "HEAD"], None)
        .await
        .is_ok();
    let message = format!("pult checkpoint {run_id}");
    let sha = if head_ok {
        git(
            repo,
            &[
                "-c",
                "user.name=pult",
                "-c",
                "user.email=pult@local",
                "commit-tree",
                &tree,
                "-p",
                "HEAD",
                "-m",
                &message,
            ],
            None,
        )
        .await?
    } else {
        git(
            repo,
            &[
                "-c",
                "user.name=pult",
                "-c",
                "user.email=pult@local",
                "commit-tree",
                &tree,
                "-m",
                &message,
            ],
            None,
        )
        .await?
    }
    .trim()
    .to_string();
    git(
        repo,
        &[
            "update-ref",
            &format!("refs/pult/checkpoints/{run_id}"),
            &sha,
        ],
        None,
    )
    .await?;
    Ok(sha)
}

/// Run ids become a ref path segment, so only a safe alphabet is allowed —
/// `../` or a leading `-` could otherwise write outside `refs/pult/checkpoints/`.
pub fn validate_run_id(run_id: &str) -> Result<(), PultError> {
    let invalid = || {
        git_err(
            "git.invalid_checkpoint",
            format!("invalid checkpoint run id: {run_id:?}"),
        )
    };
    if run_id.is_empty() || run_id.starts_with('-') || run_id.contains("..") {
        return Err(invalid());
    }
    if !run_id
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err(invalid());
    }
    Ok(())
}

/// Deletes exactly the checkpoint refs for the supplied, ownership-confirmed
/// run ids in one batched `update-ref --stdin`. Missing refs are a no-op;
/// an empty list never spawns git. `no-deref` keeps a hostile symref from
/// deleting its target.
pub async fn delete_checkpoint_refs(repo: &Path, run_ids: &[String]) -> Result<(), PultError> {
    if run_ids.is_empty() {
        return Ok(());
    }
    let mut refs = std::collections::BTreeSet::new();
    for run_id in run_ids {
        validate_run_id(run_id)?;
        refs.insert(format!("refs/pult/checkpoints/{run_id}"));
    }
    let mut input = String::new();
    for target in &refs {
        input.push_str("delete ");
        input.push_str(target);
        input.push('\n');
    }
    git_with_input(
        repo,
        &["update-ref", "--no-deref", "--stdin"],
        None,
        input.as_bytes(),
    )
    .await?;
    Ok(())
}

/// Checkpoint run ids for the repo, oldest first. A non-repo workspace has no
/// checkpoints (auto checkpoints skip it too), so it is not an error.
pub async fn checkpoints_list(dir: &Path) -> Result<Vec<String>, PultError> {
    let repo = match resolve_repo(dir).await {
        Ok(repo) => repo,
        Err(PultError::Git { code, .. }) if code == "git.not_a_repo" => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let raw = git(
        &repo,
        &[
            "for-each-ref",
            "--sort=committerdate",
            "--format=%(refname:strip=3)",
            "refs/pult/checkpoints",
        ],
        None,
    )
    .await?;
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

/// Validates `run_id` and returns its ref, or `git.checkpoint_not_found`.
async fn checkpoint_ref(repo: &Path, run_id: &str) -> Result<String, PultError> {
    validate_run_id(run_id)?;
    let target = format!("refs/pult/checkpoints/{run_id}");
    if git(repo, &["rev-parse", "--verify", "-q", &target], None)
        .await
        .is_err()
    {
        return Err(git_err(
            "git.checkpoint_not_found",
            format!("checkpoint not found: {run_id}"),
        ));
    }
    Ok(target)
}

/// (target ref, base ref, base label for the UI). An explicit `base_run_id`
/// wins; otherwise the checkpoint's parent commit is the tree the run started
/// from, falling back to the empty tree for a parentless checkpoint.
async fn checkpoint_bases(
    repo: &Path,
    run_id: &str,
    base_run_id: Option<&str>,
) -> Result<(String, String, String), PultError> {
    let target = checkpoint_ref(repo, run_id).await?;
    if let Some(prev) = base_run_id.map(str::trim).filter(|prev| !prev.is_empty()) {
        let base = checkpoint_ref(repo, prev).await?;
        return Ok((target, base, prev.to_string()));
    }
    let parent = format!("{target}^");
    if git(repo, &["rev-parse", "--verify", "-q", &parent], None)
        .await
        .is_ok()
    {
        return Ok((target, parent, format!("{run_id}^")));
    }
    Ok((target, EMPTY_TREE.to_string(), "worktree".to_string()))
}

/// What a checkpoint changed relative to its base (parent commit or another
/// checkpoint), metadata only.
pub async fn checkpoint_diff_summary(
    dir: &Path,
    run_id: &str,
    base_run_id: Option<&str>,
) -> Result<GitDiffSummary, PultError> {
    let repo = resolve_repo(dir).await?;
    let (target, base, reported_base) = checkpoint_bases(&repo, run_id, base_run_id).await?;
    let numstat = git(
        &repo,
        &["diff", "--numstat", "--no-renames", "-z", &base, &target],
        None,
    )
    .await?;
    let raw = git(
        &repo,
        &[
            "diff",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "-z",
            &base,
            &target,
        ],
        None,
    )
    .await?;
    parse_summary(&repo, &reported_base, &numstat, &raw)
}

/// One file's patch inside a checkpoint diff.
pub async fn checkpoint_diff_file(
    dir: &Path,
    run_id: &str,
    path: &str,
    base_run_id: Option<&str>,
) -> Result<DiffFile, PultError> {
    let repo = resolve_repo(dir).await?;
    validate_repo_relative_path(&repo, path)?;
    let (target, base, _reported_base) = checkpoint_bases(&repo, run_id, base_run_id).await?;
    let raw = git(
        &repo,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            &base,
            &target,
            "--",
            path,
        ],
        None,
    )
    .await?;
    parse_diff_files(&raw)
        .into_iter()
        .next()
        .ok_or_else(|| git_err("git.not_found", format!("no diff for {path}")))
}

fn split_nul_paths(raw: &str) -> std::collections::BTreeSet<String> {
    raw.split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect()
}

/// Never deleted by a restore: git's own metadata and pult's worktrees.
fn is_protected_path(path: &str) -> bool {
    path == ".git" || path.starts_with(".git/") || path == ".pult" || path.starts_with(".pult/")
}

async fn prune_empty_parents(repo: &Path, path: &Path) {
    let mut parent = path.parent();
    while let Some(dir) = parent {
        if dir == repo || !dir.starts_with(repo) || tokio::fs::remove_dir(dir).await.is_err() {
            break;
        }
        parent = dir.parent();
    }
}

/// Restores the worktree to the checkpoint tree: modified and deleted files
/// come back, files absent from the snapshot are moved aside. HEAD, the real
/// index and git-ignored files/directories are left alone.
///
/// The current worktree is saved as a checkpoint first, and every removed path
/// is quarantined instead of deleted: a failed checkout puts the moves back,
/// and the returned run id can be passed to this same function to undo a
/// successful restore.
pub async fn checkpoint_restore(dir: &Path, run_id: &str) -> Result<String, PultError> {
    validate_run_id(run_id)?;
    let repo = resolve_repo(dir).await?;
    let target = checkpoint_ref(&repo, run_id).await?;
    let tree = split_nul_paths(
        &git(
            &repo,
            &["ls-tree", "-r", "--name-only", "-z", &target],
            None,
        )
        .await?,
    );
    let worktree = split_nul_paths(
        &git(
            &repo,
            &[
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-z",
            ],
            None,
        )
        .await?,
    );

    // Scratch index first: if it cannot be built (e.g. a copied index in a
    // merge-conflict state) the worktree is still untouched.
    let temp = temp_index_for(&repo).await?;

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let backup_id = format!("restore-{stamp}");
    checkpoint_with_temp_index(&repo, temp.path(), &backup_id).await?;

    let stale: Vec<String> = worktree
        .difference(&tree)
        .filter(|path| !is_protected_path(path))
        .cloned()
        .collect();

    // Reject ambiguous targets before any mutation: a real directory (a
    // submodule or a stray folder) is not something a file restore may remove.
    for path in &stale {
        let abs = repo.join(path);
        let Ok(meta) = tokio::fs::symlink_metadata(&abs).await else {
            continue;
        };
        if meta.is_dir() && !meta.file_type().is_symlink() {
            return Err(internal(format!(
                "restore refuses to remove directory {}",
                abs.display()
            )));
        }
    }

    let quarantine = repo.join(".pult").join(format!("restore-{stamp}"));
    let mut moved: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    let mut failure: Option<PultError> = None;

    for path in &stale {
        let abs = repo.join(path);
        if tokio::fs::symlink_metadata(&abs).await.is_err() {
            continue;
        }
        let dest = quarantine.join(path);
        if let Some(parent) = dest.parent() {
            if let Err(err) = tokio::fs::create_dir_all(parent).await {
                failure = Some(internal(format!("restore quarantine {}: {err}", parent.display())));
                break;
            }
        }
        match tokio::fs::rename(&abs, &dest).await {
            Ok(()) => moved.push((abs, dest)),
            Err(err) => {
                failure = Some(internal(format!("restore move {}: {err}", abs.display())));
                break;
            }
        }
    }

    if failure.is_none() {
        if let Err(err) = git(&repo, &["read-tree", &target], Some(temp.path())).await {
            failure = Some(err);
        }
    }
    if failure.is_none() && !tree.is_empty() {
        if let Err(err) = git(
            &repo,
            &["checkout-index", "--all", "--force"],
            Some(temp.path()),
        )
        .await
        {
            failure = Some(err);
        }
    }

    if let Some(err) = failure {
        let mut rollback_error: Option<String> = None;
        for (abs, dest) in moved.iter().rev() {
            if let Some(parent) = abs.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
            if let Err(move_err) = tokio::fs::rename(dest, abs).await {
                rollback_error = Some(format!("{}: {move_err}", abs.display()));
            }
        }
        if rollback_error.is_none() {
            let _ = tokio::fs::remove_dir_all(&quarantine).await;
        }
        return Err(match rollback_error {
            Some(detail) => internal(format!(
                "restore failed and could not put files back ({detail}); copies are in {}",
                quarantine.display()
            )),
            None => err,
        });
    }

    for (abs, _) in &moved {
        prune_empty_parents(&repo, abs).await;
    }
    let _ = tokio::fs::remove_dir_all(&quarantine).await;
    Ok(backup_id)
}

#[cfg(test)]
mod tests;
