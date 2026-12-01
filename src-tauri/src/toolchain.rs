//! Self-sufficient provider toolchain: a working Node/npm (the system's, or
//! Pult's own portable copy) and a Pult-owned npm prefix, so one-click
//! provider installs never need admin rights or a preconfigured machine.

use std::path::{Path, PathBuf};

use crate::PultError;

/// Pinned LTS used only when the machine has no working Node/npm.
pub const PINNED_NODE_VERSION: &str = "24.22.3";

/// Portable Node archive and its SHA-256 for a target OS/arch pair.
pub(crate) fn node_archive_for(os: &str, arch: &str) -> Option<(&'static str, &'static str)> {
    match (os, arch) {
        ("windows", "x86_64") => Some((
            "node-v24.22.3-win-x64.zip",
            "e612af99f626ab415ea225af6bce5c971feb448cb5cae250bb1c3fa50c5f7d9f",
        )),
        ("windows", "aarch64") => Some((
            "node-v24.22.3-win-arm64.zip",
            "b3cc74a295b39d4f273271e96f58c06dd2b35757ca12abec64c7d0598b434f14",
        )),
        ("macos", "aarch64") => Some((
            "node-v24.22.3-darwin-arm64.tar.gz",
            "ff6e17d4874b76d272212b908cc020d6e815fba5a6c7eaaa06add725840307fd",
        )),
        ("macos", "x86_64") => Some((
            "node-v24.22.3-darwin-x64.tar.gz",
            "977614af0504c81045e7fd85596dbca0e5f951b96681516dadafedcca8c447f7",
        )),
        ("linux", "aarch64") => Some((
            "node-v24.22.3-linux-arm64.tar.gz",
            "261af2af250dfd7e9f25cf151d1b2713a0adf8f10a9ad116c4947f68627affe8",
        )),
        ("linux", "x86_64") => Some((
            "node-v24.22.3-linux-x64.tar.gz",
            "061ec3e3062115705b56b51fa9cc330ab50d34b6969387d4e4b1a50c6809acc2",
        )),
        _ => None,
    }
}

/// `node`/`npm` inside a Node root: Windows keeps them at the root, Unix in `bin/`.
pub(crate) fn managed_binary_paths_for(node_root: &Path, is_windows: bool) -> (PathBuf, PathBuf) {
    if is_windows {
        (node_root.join("node.exe"), node_root.join("npm.cmd"))
    } else {
        (
            node_root.join("bin").join("node"),
            node_root.join("bin").join("npm"),
        )
    }
}

/// Per-user data root; the runtime and npm prefix live here, never in
/// Program Files, so installs need no elevation.
#[cfg(windows)]
pub fn data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|dir| dir.join("pult"))
}

#[cfg(not(windows))]
pub fn data_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|dir| dir.join(".local").join("share").join("pult"))
}

pub fn npm_prefix_dir() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("npm"))
}

/// Windows puts global `.cmd` shims directly in the prefix; Unix uses `bin/`.
pub fn npm_bin_dir() -> Option<PathBuf> {
    npm_prefix_dir().map(|dir| {
        if cfg!(windows) {
            dir
        } else {
            dir.join("bin")
        }
    })
}

pub fn node_dir() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("runtime").join("node").join("current"))
}

fn node_bin_dir() -> Option<PathBuf> {
    node_dir().map(|dir| {
        if cfg!(windows) {
            dir
        } else {
            dir.join("bin")
        }
    })
}

pub fn npm_cache_dir() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("npm-cache"))
}

/// Extra directories searched for agent CLIs and injected into child PATH.
pub fn bin_dirs() -> Vec<PathBuf> {
    [npm_bin_dir(), node_bin_dir()]
        .into_iter()
        .flatten()
        .filter(|dir| dir.is_dir())
        .collect()
}

/// Child PATH with Pult's runtime dirs first, so a Pult-installed shim can
/// always find the Node that Pult installed beside it.
pub fn spawn_path(base: Option<&str>) -> Option<std::ffi::OsString> {
    let mut all = bin_dirs();
    if let Some(base) = base
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"))
    {
        all.extend(std::env::split_paths(&base));
    }
    if all.is_empty() {
        return None;
    }
    std::env::join_paths(all).ok()
}

/// A verified node/npm pair that provider installs and spawns can use.
#[derive(Debug, Clone)]
pub struct Toolchain {
    pub node: PathBuf,
    pub npm: PathBuf,
    /// PATH for child processes (npm shims, npx bridges).
    pub path: std::ffi::OsString,
}

/// Resolves a usable toolchain, downloading portable Node once if the machine
/// has none. Serialized so two provider installs never race the download.
pub async fn ensure() -> Result<Toolchain, PultError> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = LOCK.lock().await;

    if let Some(toolchain) = system_toolchain().await {
        return Ok(toolchain);
    }
    if let Some(toolchain) = managed_toolchain().await {
        return Ok(toolchain);
    }
    install_node().await?;
    managed_toolchain()
        .await
        .ok_or_else(|| runtime_error("portable Node did not start after install"))
}

/// A usable toolchain without downloading one; `None` means installs would
/// need the managed runtime first.
pub async fn cached() -> Option<Toolchain> {
    match system_toolchain().await {
        Some(toolchain) => Some(toolchain),
        None => managed_toolchain().await,
    }
}

async fn system_toolchain() -> Option<Toolchain> {
    let node = find_on_path("node")?;
    let npm = find_on_path("npm")?;
    verify_pair(&node, &npm).await
}

async fn managed_toolchain() -> Option<Toolchain> {
    let dir = node_dir()?;
    let (node, npm) = managed_binary_paths_for(&dir, cfg!(windows));
    verify_pair(&node, &npm).await
}

async fn verify_pair(node: &Path, npm: &Path) -> Option<Toolchain> {
    if !node.is_file() || !npm.is_file() {
        return None;
    }
    if !runs(node, &["--version"]).await || !runs(npm, &["--version"]).await {
        return None;
    }
    Some(Toolchain {
        node: node.to_path_buf(),
        npm: npm.to_path_buf(),
        path: spawn_path(None)?,
    })
}

async fn runs(program: &Path, args: &[&str]) -> bool {
    let mut command = tokio::process::Command::new(program);
    // A portable `npm` on Unix is a shebang script; `env node` must find the
    // Node installed beside it rather than only whatever the host PATH has.
    if let Some(dir) = program.parent() {
        let mut paths = vec![dir.to_path_buf()];
        if let Some(base) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&base));
        }
        if let Ok(path) = std::env::join_paths(paths) {
            command.env("PATH", path);
        }
    }
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    matches!(
        tokio::time::timeout(std::time::Duration::from_secs(10), command.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

/// PATH lookup that honors PATHEXT, for Node itself (agent detection goes
/// through `config::which`, which also includes Pult's dirs).
fn find_on_path(binary: &str) -> Option<PathBuf> {
    let extensions: &[&str] = if cfg!(windows) {
        &["exe", "cmd", "bat"]
    } else {
        &[""]
    };
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for ext in extensions {
            let candidate = if ext.is_empty() {
                dir.join(binary)
            } else {
                dir.join(format!("{binary}.{ext}"))
            };
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

async fn install_node() -> Result<(), PultError> {
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;

    let (archive_name, expected_sha256) =
        node_archive_for(std::env::consts::OS, std::env::consts::ARCH).ok_or_else(|| {
            runtime_error(format!(
                "portable Node is not available for {}-{}",
                std::env::consts::OS,
                std::env::consts::ARCH
            ))
        })?;
    let root = data_dir().ok_or_else(|| runtime_error("user data directory is unavailable"))?;
    let node_root = root.join("runtime").join("node");
    std::fs::create_dir_all(&node_root)
        .map_err(|e| runtime_error(format!("create runtime dir: {e}")))?;
    let temp_zip = node_root.join(format!("node-{}-{archive_name}", std::process::id()));
    let staging = node_root.join(format!("staging-{}", std::process::id()));
    let _cleanup = InstallTemp {
        zip: temp_zip.clone(),
        staging: staging.clone(),
    };
    let _ = std::fs::remove_file(&temp_zip);
    let _ = std::fs::remove_dir_all(&staging);

    let url = format!("https://nodejs.org/dist/v{PINNED_NODE_VERSION}/{archive_name}");
    let client = crate::ipc::http_client(std::time::Duration::from_secs(900))?;
    let mut response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| runtime_error(format!("Node download failed: {e}")))?;
    if !response.status().is_success() {
        return Err(runtime_error(format!(
            "Node download failed: HTTP {}",
            response.status()
        )));
    }
    let mut file = tokio::fs::File::create(&temp_zip)
        .await
        .map_err(|e| runtime_error(format!("create Node archive: {e}")))?;
    let mut hasher = Sha256::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| runtime_error(format!("Node download interrupted: {e}")))?
    {
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|e| runtime_error(format!("write Node archive: {e}")))?;
    }
    file.sync_all()
        .await
        .map_err(|e| runtime_error(format!("flush Node archive: {e}")))?;
    drop(file);

    let digest = format!("{:x}", hasher.finalize());
    if digest != expected_sha256 {
        let _ = std::fs::remove_file(&temp_zip);
        return Err(runtime_error(format!(
            "Node archive checksum mismatch: expected {expected_sha256}, got {digest}"
        )));
    }

    let archive_path = temp_zip.clone();
    let staging_dir = staging.clone();
    tokio::task::spawn_blocking(move || {
        if archive_name.ends_with(".zip") {
            extract_node_zip(&archive_path, &staging_dir)
        } else {
            extract_node_tar_gz(&archive_path, &staging_dir)
        }
    })
    .await
    .map_err(|e| runtime_error(format!("Node extraction task failed: {e}")))??;
    let _ = std::fs::remove_file(&temp_zip);

    let (node, npm) = managed_binary_paths_for(&staging, cfg!(windows));
    if !runs(&node, &["--version"]).await || !runs(&npm, &["--version"]).await {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(runtime_error(
            "portable Node was extracted but does not start (antivirus or permissions?)",
        ));
    }

    activate_node(&staging).await
}

/// Swaps the freshly extracted runtime into `current`. Windows antivirus often
/// holds a new `node.exe` for a moment, so the rename is retried instead of
/// leaving the machine without any Node after a successful download.
async fn activate_node(staging: &Path) -> Result<(), PultError> {
    let target = node_dir().ok_or_else(|| runtime_error("user data directory is unavailable"))?;
    let backup = target.with_extension("old");
    let _ = std::fs::remove_dir_all(&backup);
    let had_target = target.is_dir();
    if had_target {
        std::fs::rename(&target, &backup)
            .map_err(|e| runtime_error(format!("move old portable Node aside: {e}")))?;
    }
    let mut last_error = None;
    for attempt in 0..6u64 {
        match std::fs::rename(staging, &target) {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(&backup);
                return Ok(());
            }
            Err(error) => {
                last_error = Some(error);
                if attempt < 5 {
                    tokio::time::sleep(std::time::Duration::from_millis(
                        100 * (attempt + 1),
                    ))
                    .await;
                }
            }
        }
    }
    if had_target && !target.exists() && backup.is_dir() {
        let _ = std::fs::rename(&backup, &target);
    }
    Err(runtime_error(format!(
        "activate portable Node: {}",
        last_error
            .map(|error| error.to_string())
            .unwrap_or_default()
    )))
}

/// Removes a partial download or staging tree on every early return. A
/// successful activation renames staging away, so Drop becomes a no-op.
struct InstallTemp {
    zip: PathBuf,
    staging: PathBuf,
}

impl Drop for InstallTemp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.zip);
        let _ = std::fs::remove_dir_all(&self.staging);
    }
}

fn extract_node_zip(zip_path: &Path, dest: &Path) -> Result<(), PultError> {
    let file = std::fs::File::open(zip_path)
        .map_err(|e| runtime_error(format!("open Node archive: {e}")))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| runtime_error(format!("read Node archive: {e}")))?;
    std::fs::create_dir_all(dest)
        .map_err(|e| runtime_error(format!("create Node staging dir: {e}")))?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| runtime_error(format!("read Node archive entry: {e}")))?;
        // `enclosed_name` rejects `..` and absolute paths (Zip Slip).
        let Some(path) = entry.enclosed_name() else {
            continue;
        };
        // The archive carries one `node-v*-win-*` top-level folder; drop it.
        let relative: PathBuf = path.components().skip(1).collect();
        if relative.as_os_str().is_empty() {
            continue;
        }
        let out = dest.join(relative);
        if entry.is_dir() {
            std::fs::create_dir_all(&out)
                .map_err(|e| runtime_error(format!("create {}: {e}", out.display())))?;
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| runtime_error(format!("create {}: {e}", parent.display())))?;
        }
        let mut sink = std::fs::File::create(&out)
            .map_err(|e| runtime_error(format!("create {}: {e}", out.display())))?;
        std::io::copy(&mut entry, &mut sink)
            .map_err(|e| runtime_error(format!("extract {}: {e}", out.display())))?;
    }
    Ok(())
}

fn extract_node_tar_gz(archive_path: &Path, dest: &Path) -> Result<(), PultError> {
    use std::path::Component;

    let file = std::fs::File::open(archive_path)
        .map_err(|e| runtime_error(format!("open Node archive: {e}")))?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    std::fs::create_dir_all(dest)
        .map_err(|e| runtime_error(format!("create Node staging dir: {e}")))?;
    let entries = archive
        .entries()
        .map_err(|e| runtime_error(format!("read Node archive: {e}")))?;
    for entry in entries {
        let mut entry =
            entry.map_err(|e| runtime_error(format!("read Node archive entry: {e}")))?;
        let path = entry
            .path()
            .map_err(|e| runtime_error(format!("read Node archive path: {e}")))?
            .into_owned();
        if path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(runtime_error(format!(
                "unsafe Node archive path: {}",
                path.display()
            )));
        }
        // The archive carries one `node-v*-<os>-<arch>` top-level folder; drop it.
        let relative: PathBuf = path.components().skip(1).collect();
        if relative.as_os_str().is_empty() {
            continue;
        }
        let out = dest.join(&relative);
        let entry_type = entry.header().entry_type();
        if entry_type.is_dir() {
            std::fs::create_dir_all(&out)
                .map_err(|e| runtime_error(format!("create {}: {e}", out.display())))?;
            continue;
        }
        if entry_type.is_symlink() {
            let target = entry
                .link_name()
                .map_err(|e| runtime_error(format!("read Node archive link: {e}")))?
                .ok_or_else(|| {
                    runtime_error(format!(
                        "Node archive link without target: {}",
                        out.display()
                    ))
                })?
                .into_owned();
            check_symlink_target(&relative, &target)?;
            #[cfg(unix)]
            {
                if let Some(parent) = out.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| runtime_error(format!("create {}: {e}", parent.display())))?;
                }
                let _ = std::fs::remove_file(&out);
                std::os::unix::fs::symlink(&target, &out)
                    .map_err(|e| runtime_error(format!("create symlink {}: {e}", out.display())))?;
            }
            continue;
        }
        if !entry_type.is_file() {
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| runtime_error(format!("create {}: {e}", parent.display())))?;
        }
        let mut sink = std::fs::File::create(&out)
            .map_err(|e| runtime_error(format!("create {}: {e}", out.display())))?;
        std::io::copy(&mut entry, &mut sink)
            .map_err(|e| runtime_error(format!("extract {}: {e}", out.display())))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(mode) = entry.header().mode() {
                let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode & 0o777));
            }
        }
    }
    Ok(())
}

/// Lexically confirms that a symlink stored at `relative` points inside `dest`;
/// everything was just extracted there, so no filesystem walk is needed.
fn check_symlink_target(relative: &Path, target: &Path) -> Result<(), PultError> {
    use std::path::Component;

    let unsafe_target =
        || runtime_error(format!("unsafe Node archive symlink: {}", target.display()));
    let mut depth: i64 = 0;
    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    for component in parent.components().chain(target.components()) {
        match component {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => depth -= 1,
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return Err(unsafe_target()),
        }
        if depth < 0 {
            return Err(unsafe_target());
        }
    }
    Ok(())
}

pub fn runtime_error(message: impl Into<String>) -> PultError {
    PultError::with_code("provider.runtime_failed", message)
}

/// npm's console output on Russian Windows is CP866/CP1251; UTF-8 lossy turns
/// it into mojibake. Decode UTF-8 first, then the active Windows code page.
pub fn decode_console(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    #[cfg(windows)]
    {
        let console = unsafe { windows_sys::Win32::System::Console::GetConsoleOutputCP() };
        let oem = unsafe { windows_sys::Win32::Globalization::GetOEMCP() };
        let ansi = unsafe { windows_sys::Win32::Globalization::GetACP() };
        for code_page in [console, oem, ansi] {
            if code_page != 0 {
                if let Some(text) = decode_code_page(bytes, code_page) {
                    return text;
                }
            }
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Windows `MultiByteToWideChar` with strict validation; `None` when the bytes
/// do not belong to the code page.
#[cfg(windows)]
fn decode_code_page(bytes: &[u8], code_page: u32) -> Option<String> {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, MB_ERR_INVALID_CHARS};

    if bytes.is_empty() {
        return Some(String::new());
    }
    let length = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        )
    };
    if length <= 0 {
        return None;
    }
    let mut wide = vec![0u16; length as usize];
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            bytes.len() as i32,
            wide.as_mut_ptr(),
            length,
        )
    };
    if written <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&wide[..written as usize]))
}

/// Masks credential-bearing lines without discarding the rest of a
/// multi-line npm/agent failure (the single-line `redact` stops at the first
/// marker by design).
pub fn redact_output(text: &str) -> String {
    text.lines()
        .map(crate::mcp::security::redact)
        .collect::<Vec<_>>()
        .join("\n")
}

/// One actionable line for the common npm/Node failure classes.
pub fn failure_hint(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    if has(&["etimedout", "econnreset", "enotfound", "eai_again", "network", "socket hang up"]) {
        return Some(
            "Hint: the npm registry is unreachable. Check the internet, VPN, or HTTP(S)_PROXY, then retry.",
        );
    }
    if has(&["eacces", "eperm", "ebusy", "operation not permitted", "access is denied"]) {
        return Some(
            "Hint: a file is locked or not writable. Close other Node processes or check antivirus, then retry.",
        );
    }
    if has(&["certificate", "self signed", "unable to verify", "tls"]) {
        return Some(
            "Hint: TLS verification failed. A corporate proxy or antivirus may be intercepting HTTPS.",
        );
    }
    if has(&["e404", "404 not found"]) {
        return Some("Hint: the package or registry path was not found. Check the npm registry setting.");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn decodes_russian_oem_and_ansi_console_bytes() {
        // "Ошибка" in CP866 and CP1251.
        let cp866 = [0x8E, 0xE8, 0xA8, 0xA1, 0xAA, 0xA0];
        let cp1251 = [0xCE, 0xF8, 0xE8, 0xE1, 0xEA, 0xE0];
        assert_eq!(decode_code_page(&cp866, 866).as_deref(), Some("Ошибка"));
        assert_eq!(decode_code_page(&cp1251, 1251).as_deref(), Some("Ошибка"));
    }

    #[test]
    fn utf8_console_output_is_not_mangled() {
        assert_eq!(decode_console("npm error".as_bytes()), "npm error");
    }

    #[test]
    fn failure_hints_cover_network_permissions_and_tls() {
        assert!(failure_hint("npm ERR! code ETIMEDOUT").is_some());
        assert!(failure_hint("EACCES: permission denied").is_some());
        assert!(failure_hint("self signed certificate in certificate chain").is_some());
        assert!(failure_hint("all good").is_none());
    }

    #[test]
    fn redacts_credentials_without_dropping_the_real_error() {
        let detail = "Authorization: Bearer sk-secret\nnpm ERR! code EACCES\npermission denied";
        let safe = redact_output(detail);
        assert!(!safe.contains("sk-secret"));
        assert!(safe.contains("EACCES"));
        assert!(failure_hint(&safe).is_some());
    }

    #[cfg(windows)]
    #[test]
    fn extract_node_zip_strips_the_top_folder_and_rejects_traversal() {
        use std::io::Write;

        let root = std::env::temp_dir().join(format!("pult-node-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let zip_path = root.join("node.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            writer
                .start_file("node-v24.22.3-win-x64/node.exe", options)
                .unwrap();
            writer.write_all(b"stub").unwrap();
            writer.start_file("../evil.txt", options).unwrap();
            writer.write_all(b"bad").unwrap();
            writer.finish().unwrap();
        }
        let dest = root.join("out");
        extract_node_zip(&zip_path, &dest).unwrap();
        assert_eq!(std::fs::read(dest.join("node.exe")).unwrap(), b"stub");
        assert!(!root.join("evil.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn npm_bin_dir_is_the_prefix_on_windows() {
        if cfg!(windows) {
            assert_eq!(npm_bin_dir(), npm_prefix_dir());
        } else {
            assert_eq!(npm_bin_dir(), npm_prefix_dir().map(|dir| dir.join("bin")));
        }
    }

    #[test]
    fn p3_3_node_archive_specs_cover_windows_macos_and_linux_targets() {
        for (os, arch, suffix) in [
            ("windows", "x86_64", "win-x64.zip"),
            ("windows", "aarch64", "win-arm64.zip"),
            ("macos", "aarch64", "darwin-arm64.tar.gz"),
            ("macos", "x86_64", "darwin-x64.tar.gz"),
            ("linux", "aarch64", "linux-arm64.tar.gz"),
            ("linux", "x86_64", "linux-x64.tar.gz"),
        ] {
            let (archive, sha256) =
                node_archive_for(os, arch).unwrap_or_else(|| panic!("missing spec for {os}/{arch}"));
            assert!(
                archive.starts_with(&format!("node-v{PINNED_NODE_VERSION}-")) && archive.ends_with(suffix),
                "unexpected archive {archive} for {os}/{arch}"
            );
            assert_eq!(sha256.len(), 64, "expected 64-char sha256 for {os}/{arch}");
            assert!(
                sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "non-hex sha256 for {os}/{arch}"
            );
        }
        assert!(node_archive_for("freebsd", "x86_64").is_none());
    }

    #[test]
    fn p3_3_managed_binary_paths_use_bin_dir_on_unix() {
        let base = Path::new("/tmp/pult-node-current");
        let (unix_node, unix_npm) = managed_binary_paths_for(base, false);
        assert_eq!(unix_node, base.join("bin").join("node"));
        assert_eq!(unix_npm, base.join("bin").join("npm"));

        let (win_node, win_npm) = managed_binary_paths_for(base, true);
        assert_eq!(win_node, base.join("node.exe"));
        assert_eq!(win_npm, base.join("npm.cmd"));

        if let Some(bin_dir) = node_bin_dir() {
            let root = node_dir().expect("node_dir");
            let (node, npm) = managed_binary_paths_for(&root, cfg!(windows));
            assert_eq!(node.parent(), Some(bin_dir.as_path()));
            assert_eq!(npm.parent(), Some(bin_dir.as_path()));
        }
    }

    #[test]
    fn p3_3_extract_node_tar_gz_strips_top_folder_rejects_traversal_and_handles_symlinks() {
        use flate2::write::GzEncoder;
        use flate2::Compression;

        let root = std::env::temp_dir().join(format!("pult-node-targz-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let good_tar = root.join("good.tar.gz");
        {
            let file = std::fs::File::create(&good_tar).unwrap();
            let encoder = GzEncoder::new(file, Compression::default());
            let mut builder = tar::Builder::new(encoder);

            let mut node_hdr = tar::Header::new_gnu();
            node_hdr.set_size(4);
            node_hdr.set_mode(0o755);
            node_hdr.set_cksum();
            builder
                .append_data(
                    &mut node_hdr,
                    "node-v24.22.3-linux-x64/bin/node",
                    &b"node"[..],
                )
                .unwrap();

            let mut cli_hdr = tar::Header::new_gnu();
            cli_hdr.set_size(3);
            cli_hdr.set_mode(0o755);
            cli_hdr.set_cksum();
            builder
                .append_data(
                    &mut cli_hdr,
                    "node-v24.22.3-linux-x64/lib/node_modules/npm/bin/npm-cli.js",
                    &b"npm"[..],
                )
                .unwrap();

            let mut sym_hdr = tar::Header::new_gnu();
            sym_hdr.set_entry_type(tar::EntryType::Symlink);
            sym_hdr.set_size(0);
            sym_hdr.set_mode(0o777);
            sym_hdr.set_cksum();
            builder
                .append_link(
                    &mut sym_hdr,
                    "node-v24.22.3-linux-x64/bin/npm",
                    "../lib/node_modules/npm/bin/npm-cli.js",
                )
                .unwrap();

            builder.into_inner().unwrap().finish().unwrap();
        }
        let dest = root.join("out");
        extract_node_tar_gz(&good_tar, &dest).unwrap();
        assert_eq!(std::fs::read(dest.join("bin").join("node")).unwrap(), b"node");
        assert_eq!(
            std::fs::read(
                dest.join("lib")
                    .join("node_modules")
                    .join("npm")
                    .join("bin")
                    .join("npm-cli.js")
            )
            .unwrap(),
            b"npm"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dest.join("bin").join("node"))
                .unwrap()
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "bin/node must stay executable");
            let meta = std::fs::symlink_metadata(dest.join("bin").join("npm")).unwrap();
            assert!(meta.file_type().is_symlink(), "bin/npm must be a symlink");
        }

        let bad_tar = root.join("bad-sym.tar.gz");
        {
            let file = std::fs::File::create(&bad_tar).unwrap();
            let encoder = GzEncoder::new(file, Compression::default());
            let mut builder = tar::Builder::new(encoder);
            let mut sym_hdr = tar::Header::new_gnu();
            sym_hdr.set_entry_type(tar::EntryType::Symlink);
            sym_hdr.set_size(0);
            sym_hdr.set_mode(0o777);
            sym_hdr.set_cksum();
            builder
                .append_link(
                    &mut sym_hdr,
                    "node-v24.22.3-linux-x64/bin/evil",
                    "../../../outside",
                )
                .unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }
        let bad_dest = root.join("bad-out");
        assert!(
            extract_node_tar_gz(&bad_tar, &bad_dest).is_err(),
            "escaping symlink must be rejected"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

