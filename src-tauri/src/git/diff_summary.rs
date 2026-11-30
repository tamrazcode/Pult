//! Metadata-only diff summary (roadmap P1-4).
//!
//! The real index and object database stay untouched: untracked paths come
//! from porcelain status, get synthetic entries in a scratch index backed by
//! the empty-blob OID (which need not exist as an object), and `git diff`
//! itself computes the worktree side against the effective base. Patch hashes
//! cover a chunked worktree fingerprint so same-size edits are visible and a
//! file keeps its hash when unstaged content is staged.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::PultError;

use super::{
    effective_base, git, git_with_input, internal, parse_summary, patch_hash, resolve_repo,
    temp_index_for, GitDiffSummary,
};

const FINGERPRINT_CHUNK: usize = 64 * 1024;
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

struct SyntheticEntry {
    mode: &'static str,
    oid: String,
    path: String,
}

enum UntrackedKind {
    File { executable: bool },
    Symlink,
    Dir { has_git: bool },
}

/// Metadata-only changed-file summary; never writes a blob and never mutates
/// the user's index.
pub(super) async fn summarize(dir: &Path, base: Option<&str>) -> Result<GitDiffSummary, PultError> {
    let repo = resolve_repo(dir).await?;
    let (base_arg, reported_base) = effective_base(&repo, base).await?;

    let probes = probe_untracked(repo.clone(), untracked_paths(&repo).await?).await?;
    let mut entries = Vec::new();
    let mut empty_blob = None;
    for (path, kind) in probes {
        match kind {
            Some(UntrackedKind::Symlink) => entries.push(SyntheticEntry {
                mode: "120000",
                oid: empty_blob_for(&repo, &mut empty_blob).await?,
                path,
            }),
            Some(UntrackedKind::File { executable }) => entries.push(SyntheticEntry {
                mode: if executable { "100755" } else { "100644" },
                oid: empty_blob_for(&repo, &mut empty_blob).await?,
                path,
            }),
            Some(UntrackedKind::Dir { has_git: true }) => {
                // `-uall` reports an untracked directory only for an embedded
                // repo; an unborn HEAD cannot be represented as a gitlink.
                if let Some(oid) = embedded_repo_head(&repo.join(&path)).await {
                    entries.push(SyntheticEntry {
                        mode: "160000",
                        oid,
                        path,
                    });
                }
            }
            Some(UntrackedKind::Dir { has_git: false }) | None => {}
        }
    }

    let temp = if entries.is_empty() {
        None
    } else {
        Some(temp_index_for(&repo).await?)
    };
    let index = temp.as_ref().map(|temp| temp.path());
    if let Some(index) = index {
        add_synthetic_entries(&repo, index, &entries).await?;
    }

    // One process: Git prints every raw record first, then every numstat one.
    let combined = git(
        &repo,
        &[
            "diff",
            "--raw",
            "--numstat",
            "--no-abbrev",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            &base_arg,
            "--",
        ],
        index,
    )
    .await?;
    let (raw, numstat) = match split_diff_output(&combined) {
        Some((raw, numstat)) => (Cow::Borrowed(raw), Cow::Borrowed(numstat)),
        // Git no longer prints all raw records first: keep the contract with
        // separate calls rather than misparse the combined stream.
        None => (
            Cow::Owned(
                git(
                    &repo,
                    &[
                        "diff",
                        "--raw",
                        "--no-abbrev",
                        "-z",
                        "--no-renames",
                        "--no-ext-diff",
                        &base_arg,
                        "--",
                    ],
                    index,
                )
                .await?,
            ),
            Cow::Owned(
                git(
                    &repo,
                    &[
                        "diff",
                        "--numstat",
                        "-z",
                        "--no-renames",
                        "--no-ext-diff",
                        &base_arg,
                        "--",
                    ],
                    index,
                )
                .await?,
            ),
        ),
    };
    let mut summary = parse_summary(&repo, &reported_base, &numstat, &raw)?;
    apply_fingerprints(&repo, &raw, &mut summary).await?;
    summary.files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(summary)
}

/// NUL-delimited porcelain keeps paths with spaces, Unicode and newlines
/// intact; `--no-renames` avoids the extra source record.
async fn untracked_paths(repo: &Path) -> Result<Vec<String>, PultError> {
    let status = git(
        repo,
        &["status", "--porcelain=v1", "-z", "-uall", "--no-renames"],
        None,
    )
    .await?;
    Ok(status
        .split('\0')
        .filter_map(|record| record.strip_prefix("?? "))
        .map(|path| path.trim_end_matches('/'))
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect())
}

/// One blocking pass for every untracked stat instead of one dispatch per file.
async fn probe_untracked(
    repo: PathBuf,
    paths: Vec<String>,
) -> Result<Vec<(String, Option<UntrackedKind>)>, PultError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    tokio::task::spawn_blocking(move || {
        paths
            .into_iter()
            .map(|path| {
                let kind = match std::fs::symlink_metadata(repo.join(&path)) {
                    Ok(meta) if meta.file_type().is_symlink() => Some(UntrackedKind::Symlink),
                    Ok(meta) if meta.is_file() => Some(UntrackedKind::File {
                        executable: is_executable(&meta),
                    }),
                    Ok(meta) if meta.is_dir() => Some(UntrackedKind::Dir {
                        has_git: repo.join(&path).join(".git").exists(),
                    }),
                    _ => None,
                };
                (path, kind)
            })
            .collect()
    })
    .await
    .map_err(|e| internal(format!("diff summary untracked probe failed: {e}")))
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

async fn empty_blob_for(repo: &Path, slot: &mut Option<String>) -> Result<String, PultError> {
    if let Some(oid) = slot {
        return Ok(oid.clone());
    }
    // Compute instead of hardcoding so SHA-256 repositories work; the object
    // is not written.
    let raw = git_with_input(repo, &["hash-object", "-t", "blob", "--stdin"], None, b"").await?;
    let oid = raw.trim();
    if oid.is_empty() {
        return Err(internal("git hash-object returned no empty blob id"));
    }
    *slot = Some(oid.to_string());
    Ok(oid.to_string())
}

/// HEAD of an untracked embedded repo. `--show-toplevel` must point at the
/// directory itself; a stray `.git` marker would otherwise resolve to the
/// enclosing repo and fabricate a gitlink.
async fn embedded_repo_head(abs: &Path) -> Option<String> {
    let top = git(abs, &["rev-parse", "--show-toplevel"], None)
        .await
        .ok()?;
    let top = tokio::fs::canonicalize(top.trim()).await.ok()?;
    let here = tokio::fs::canonicalize(abs).await.ok()?;
    if top != here {
        return None;
    }
    let head = git(abs, &["rev-parse", "--verify", "-q", "HEAD"], None)
        .await
        .ok()?;
    let oid = head.trim();
    if oid.is_empty() || oid.bytes().all(|byte| byte == b'0') {
        return None;
    }
    Some(oid.to_string())
}

/// One `update-index` call for the whole path payload: repeated batches would
/// rewrite the scratch index once per batch.
async fn add_synthetic_entries(
    repo: &Path,
    index: &Path,
    entries: &[SyntheticEntry],
) -> Result<(), PultError> {
    let capacity = entries
        .iter()
        .map(|entry| entry.mode.len() + entry.oid.len() + entry.path.len() + 3)
        .sum();
    let mut payload = String::with_capacity(capacity);
    for entry in entries {
        payload.push_str(entry.mode);
        payload.push(' ');
        payload.push_str(&entry.oid);
        payload.push('\t');
        payload.push_str(&entry.path);
        payload.push('\0');
    }
    if payload.is_empty() {
        return Ok(());
    }
    git_with_input(
        repo,
        &["update-index", "--add", "--replace", "-z", "--index-info"],
        Some(index),
        payload.as_bytes(),
    )
    .await
    .map(|_| ())
}

/// Raw headers start with `:`, numstat records start with a digit or `-`.
/// `None` means the sections are not raw-first/numstat-second as expected.
fn split_diff_output(combined: &str) -> Option<(&str, &str)> {
    let mut offset = 0;
    let mut records = combined.split_inclusive('\0');
    while let Some(record) = records.next() {
        if !record.starts_with(':') {
            break;
        }
        offset += record.len();
        let Some(path) = records.next() else {
            break;
        };
        offset += path.len();
    }
    let (raw, numstat) = combined.split_at(offset);
    let raw_records = raw.split('\0').filter(|record| !record.is_empty()).count();
    let numstat_records = numstat
        .split('\0')
        .filter(|record| !record.is_empty())
        .count();
    (raw_records == numstat_records * 2).then_some((raw, numstat))
}

/// Hash the worktree value for every live file, not the index blob: raw
/// `git diff` zeroes the new OID for unstaged edits, so blob pairs alone
/// cannot tell a same-size edit apart — and they change when the same content
/// is staged. Deletions have nothing to fingerprint and keep their blob pair.
async fn apply_fingerprints(
    repo: &Path,
    raw: &str,
    summary: &mut GitDiffSummary,
) -> Result<(), PultError> {
    let worktree = raw_worktree_modes(raw);
    let mut old_shas: Vec<Option<&str>> = vec![None; summary.files.len()];
    let mut file_jobs = Vec::new();
    let mut gitlink_jobs = Vec::new();
    for (index, file) in summary.files.iter().enumerate() {
        let Some(&(old_sha, new_mode)) = worktree.get(file.path.as_str()) else {
            continue;
        };
        if new_mode == "000000" {
            continue;
        }
        old_shas[index] = Some(old_sha);
        let abs = repo.join(&file.path);
        if new_mode == "160000" {
            gitlink_jobs.push((index, abs));
        } else {
            file_jobs.push((index, abs, new_mode.to_string()));
        }
    }

    let (file_results, gitlink_results) = tokio::join!(
        fingerprint_files(file_jobs),
        fingerprint_gitlinks(gitlink_jobs),
    );
    for (index, fingerprint) in file_results?.into_iter().chain(gitlink_results) {
        let (Some(fingerprint), Some(old_sha)) = (fingerprint, old_shas[index]) else {
            continue;
        };
        let file = &mut summary.files[index];
        file.patch_hash = patch_hash(old_sha, &fingerprint, &file.status, &file.path);
    }
    Ok(())
}

fn raw_worktree_modes(raw: &str) -> HashMap<&str, (&str, &str)> {
    let mut modes = HashMap::new();
    let mut records = raw.split('\0');
    while let Some(header) = records.next() {
        if !header.starts_with(':') {
            continue;
        }
        let Some(path) = records.next() else {
            break;
        };
        let mut fields = header[1..].split(' ');
        let _old_mode = fields.next();
        let Some(new_mode) = fields.next() else {
            continue;
        };
        let Some(old_sha) = fields.next() else {
            continue;
        };
        modes.insert(path, (old_sha, new_mode));
    }
    modes
}

/// One blocking pass with one reused buffer for every file fingerprint.
async fn fingerprint_files(
    jobs: Vec<(usize, PathBuf, String)>,
) -> Result<Vec<(usize, Option<String>)>, PultError> {
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    tokio::task::spawn_blocking(move || {
        let mut buffer = vec![0_u8; FINGERPRINT_CHUNK];
        jobs.into_iter()
            .map(|(index, path, mode)| (index, fingerprint_file(&path, &mode, &mut buffer)))
            .collect()
    })
    .await
    .map_err(|e| internal(format!("diff summary fingerprint failed: {e}")))
}

/// Fixed-size chunked FNV-1a over the worktree value. Symlinks hash their
/// link text, never the target contents; a file that vanished mid-flight is
/// left with the blob-pair hash.
fn fingerprint_file(path: &Path, mode: &str, buffer: &mut [u8]) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let mut hash = FNV_OFFSET;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path).ok()?;
        fnv_update(&mut hash, target.to_string_lossy().as_bytes());
    } else if meta.is_file() {
        let mut file = std::fs::File::open(path).ok()?;
        loop {
            match file.read(buffer) {
                Ok(0) => break,
                Ok(read) => fnv_update(&mut hash, &buffer[..read]),
                Err(_) => return None,
            }
        }
    } else {
        return None;
    }
    Some(fingerprint_value(hash, mode))
}

/// Gitlink value is the nested repo's HEAD; rare enough for one child each.
async fn fingerprint_gitlinks(jobs: Vec<(usize, PathBuf)>) -> Vec<(usize, Option<String>)> {
    let mut results = Vec::with_capacity(jobs.len());
    for (index, path) in jobs {
        let fingerprint = match git(&path, &["rev-parse", "--verify", "-q", "HEAD"], None).await {
            Ok(head) => {
                let oid = head.trim();
                if oid.is_empty() {
                    None
                } else {
                    let mut hash = FNV_OFFSET;
                    fnv_update(&mut hash, oid.as_bytes());
                    Some(fingerprint_value(hash, "160000"))
                }
            }
            Err(_) => None,
        };
        results.push((index, fingerprint));
    }
    results
}

fn fingerprint_value(hash: u64, mode: &str) -> String {
    format!("fp{hash:016x}:{mode}")
}

fn fnv_update(hash: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *hash ^= u64::from(byte);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}
