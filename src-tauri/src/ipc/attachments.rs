//! Attachment and image IPC commands.

use std::io::Read;
use std::sync::Arc;

use crate::runtime::AgentRuntime;
use crate::PultError;

use super::run_blocking;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentStatus {
    path: String,
    exists: bool,
    size: Option<u64>,
}

static ATTACHMENT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn attachment_dir() -> Result<std::path::PathBuf, PultError> {
    let dir = crate::pult_home().join("attachments");
    std::fs::create_dir_all(&dir)
        .map_err(|e| PultError::internal(format!("attachments dir: {e}")))?;
    Ok(dir)
}

fn attachment_stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

#[tauri::command]
pub async fn attachments_save_image(data: String, mime_type: String) -> Result<String, PultError> {
    run_blocking("attachments_save_image", move || {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let ext = match mime_type.as_str() {
            "image/png" => "png",
            "image/jpeg" | "image/jpg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            _ => {
                return Err(PultError::with_code(
                    "attachment.mime",
                    "unsupported image type",
                ))
            }
        };
        let bytes = STANDARD
            .decode(data.as_bytes())
            .map_err(|e| PultError::with_code("attachment.decode", format!("{e}")))?;
        if bytes.is_empty() {
            return Err(PultError::with_code("attachment.size", "image is empty"));
        }
        let dir = attachment_dir()?;
        let seq = ATTACHMENT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("img-{}-{seq}.{ext}", attachment_stamp()));
        std::fs::write(&path, bytes)
            .map_err(|e| PultError::internal(format!("attachment write: {e}")))?;
        Ok(path.display().to_string())
    })
    .await
}

#[tauri::command]
pub async fn attachments_save_text(name: String, text: String) -> Result<String, PultError> {
    run_blocking("attachments_save_text", move || {
        if text.len() > 8_000_000 {
            return Err(PultError::with_code(
                "attachment.size",
                "text attachment is larger than 8 MB",
            ));
        }
        let raw = std::path::Path::new(&name)
            .file_name()
            .and_then(|part| part.to_str())
            .unwrap_or("attachment.txt");
        let safe: String = raw
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | ' ') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let safe = if safe.trim().is_empty() {
            "attachment.txt".to_string()
        } else {
            safe
        };
        let dir = attachment_dir()?;
        let seq = ATTACHMENT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("{}-{seq}-{safe}", attachment_stamp()));
        std::fs::write(&path, text)
            .map_err(|e| PultError::internal(format!("attachment write: {e}")))?;
        Ok(path.display().to_string())
    })
    .await
}

#[tauri::command]
pub async fn attachments_check_paths(
    paths: Vec<String>,
) -> Result<Vec<AttachmentStatus>, PultError> {
    run_blocking("attachments_check_paths", move || {
        Ok(paths
            .into_iter()
            .map(|path| {
                if crate::workspace::network_path_blocked(None, std::path::Path::new(&path)) {
                    return AttachmentStatus {
                        path,
                        exists: false,
                        size: None,
                    };
                }
                let meta = std::fs::metadata(&path).ok();
                AttachmentStatus {
                    path,
                    exists: meta.is_some(),
                    size: meta.map(|m| m.len()),
                }
            })
            .collect())
    })
    .await
}

/// One file the user picked or dropped into the composer. Images carry a data
/// URL, text files carry their (truncated) contents; every failure is per-file
/// so one bad file does not drop the whole batch.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickedAttachment {
    pub name: String,
    pub size: u64,
    pub mime_type: String,
    pub text: Option<String>,
    pub data: Option<String>,
    pub truncated: bool,
    pub error: Option<String>,
}

/// Native picker: the WebView2 file input is unreliable in the frameless
/// window, so the dialog runs in the plugin and the files are read here.
#[tauri::command]
pub async fn attachments_pick_files(
    app: tauri::AppHandle,
) -> Result<Vec<PickedAttachment>, PultError> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_files(move |paths| {
        let _ = tx.send(paths);
    });
    let picked = rx
        .await
        .map_err(|_| PultError::internal("file dialog closed"))?;
    let mut out = Vec::new();
    for file in picked.unwrap_or_default() {
        if let Ok(path) = file.into_path() {
            out.push(read_picked_attachment(&path));
        }
    }
    Ok(out)
}

/// Files dropped through Tauri's native drag-drop event. The paths come from
/// the OS drop, not from page script; reads are capped like the picker.
#[tauri::command]
pub async fn attachments_read_dropped(
    paths: Vec<String>,
) -> Result<Vec<PickedAttachment>, PultError> {
    tokio::task::spawn_blocking(move || {
        paths
            .iter()
            .map(|path| read_dropped_attachment(std::path::Path::new(path)))
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| PultError::internal(format!("dropped files read failed: {e}")))
}

/// Raw IPC input (unlike the native picker) must not touch a network path.
pub(crate) fn read_dropped_attachment(path: &std::path::Path) -> PickedAttachment {
    if crate::workspace::network_path_blocked(None, path) {
        return PickedAttachment {
            name: path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("attachment")
                .to_string(),
            size: 0,
            mime_type: String::new(),
            text: None,
            data: None,
            truncated: false,
            error: Some("network path is not supported".to_string()),
        };
    }
    read_picked_attachment(path)
}

pub(crate) fn read_picked_attachment(path: &std::path::Path) -> PickedAttachment {
    const MAX_TEXT_BYTES: u64 = 5_000_000;
    const MAX_TEXT_CHARS: usize = 200_000;

    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("attachment")
        .to_string();
    let meta = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => meta,
        _ => {
            return PickedAttachment {
                name,
                size: 0,
                mime_type: String::new(),
                text: None,
                data: None,
                truncated: false,
                error: Some("not a file".to_string()),
            }
        }
    };
    let size = meta.len();
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let image_mime = match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    };
    if let Some(mime) = image_mime {
        // Metadata size is the file's word, not its contents: reject an
        // already-known oversized file before opening it, then still bound the
        // read so a growing file cannot exceed the limit.
        if size > crate::history_images::MAX_IMAGE_BYTES {
            return PickedAttachment {
                name,
                size,
                mime_type: mime.to_string(),
                text: None,
                data: None,
                truncated: false,
                error: Some("image is larger than 10 MB".to_string()),
            };
        }
        let mut bytes = Vec::new();
        let read = std::fs::File::open(path).and_then(|file| {
            file.take(crate::history_images::MAX_IMAGE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map(|_| ())
        });
        if let Err(error) = read {
            return PickedAttachment {
                name,
                size,
                mime_type: mime.to_string(),
                text: None,
                data: None,
                truncated: false,
                error: Some(format!("image read failed: {error}")),
            };
        }
        if bytes.len() as u64 > crate::history_images::MAX_IMAGE_BYTES {
            return PickedAttachment {
                name,
                size,
                mime_type: mime.to_string(),
                text: None,
                data: None,
                truncated: false,
                error: Some("image is larger than 10 MB".to_string()),
            };
        }
        if !image_magic_ok(&ext, &bytes) {
            return PickedAttachment {
                name,
                size,
                mime_type: mime.to_string(),
                text: None,
                data: None,
                truncated: false,
                error: Some("file content does not match its image extension".to_string()),
            };
        }
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        return PickedAttachment {
            name,
            size,
            mime_type: mime.to_string(),
            text: None,
            data: Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes))),
            truncated: false,
            error: None,
        };
    }
    if size > MAX_TEXT_BYTES {
        return PickedAttachment {
            name,
            size,
            mime_type: "text/plain".to_string(),
            text: None,
            data: None,
            truncated: false,
            error: Some("text file is larger than 5 MB".to_string()),
        };
    }
    let bytes = std::fs::read(path).unwrap_or_default();
    if bytes.is_empty() || bytes.contains(&0) {
        return PickedAttachment {
            name,
            size,
            mime_type: "text/plain".to_string(),
            text: None,
            data: None,
            truncated: false,
            error: Some("only text and image files can be attached".to_string()),
        };
    }
    let raw = String::from_utf8_lossy(&bytes);
    let truncated = raw.chars().count() > MAX_TEXT_CHARS;
    let text: String = if truncated {
        raw.chars().take(MAX_TEXT_CHARS).collect()
    } else {
        raw.into_owned()
    };
    PickedAttachment {
        name,
        size,
        mime_type: "text/plain".to_string(),
        text: Some(text),
        data: None,
        truncated,
        error: None,
    }
}

#[tauri::command]
pub async fn read_image_data_url(
    runtime: tauri::State<'_, Arc<AgentRuntime>>,
    path: String,
    thread_id: Option<String>,
) -> Result<String, PultError> {
    // The thread's own workspace, the global workspace and pult home are the
    // only readable roots, whatever the permission mode: a FullAccess thread
    // could read the file itself, but this command must not become a general
    // file reader for the UI.
    let roots = image_roots(runtime.inner(), thread_id.as_deref());
    tokio::task::spawn_blocking(move || image_data_url(&roots, &path))
        .await
        .map_err(|e| PultError::internal(format!("image read task failed: {e}")))?
}

#[tauri::command]
pub async fn read_history_image(attachment_id: String) -> Result<String, PultError> {
    run_blocking("read_history_image", move || {
        crate::history_images::read_image(&crate::pult_home(), &attachment_id)
    })
    .await
}

/// Resolved per call from one thread row, not by scanning every thread and
/// project.
pub(crate) fn image_roots(
    runtime: &AgentRuntime,
    thread_id: Option<&str>,
) -> Vec<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Some(thread) = thread_id.and_then(|id| runtime.store().get_thread(id).ok()) {
        if let Ok(root) = runtime.workspace_root_for(&thread) {
            roots.push(root);
        }
    }
    if let Ok(global) = runtime.global_workspace_root() {
        roots.push(global);
    }
    roots.push(crate::pult_home());
    roots
}

pub(crate) fn image_data_url(
    roots: &[std::path::PathBuf],
    path: &str,
) -> Result<String, PultError> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    // Never touch UNC paths: canonicalize would open an SMB connection.
    if path.starts_with("\\\\") || path.starts_with("//") {
        return Err(PultError::with_code(
            "image.unc_blocked",
            "network image paths are not allowed",
        ));
    }
    let canonical = std::path::PathBuf::from(path)
        .canonicalize()
        .map_err(|e| PultError::internal(format!("image not found: {path} ({e})")))?;
    let allowed = roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| canonical.starts_with(root));
    if !allowed {
        return Err(PultError::internal(
            "image is outside the project/thread workspace",
        ));
    }
    let meta = std::fs::metadata(&canonical)
        .map_err(|e| PultError::internal(format!("image not readable: {e}")))?;
    if !meta.is_file() || meta.len() > 8 * 1024 * 1024 {
        return Err(PultError::with_code(
            "image.too_large",
            "image must be a file up to 8 MB",
        ));
    }
    let ext = canonical
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => {
            return Err(PultError::with_code(
                "image.unsupported_type",
                "unsupported image type",
            ))
        }
    };
    let bytes = std::fs::read(&canonical)
        .map_err(|e| PultError::internal(format!("image read failed: {e}")))?;
    if !image_magic_ok(&ext, &bytes) {
        return Err(PultError::with_code(
            "image.unsupported_type",
            "file content does not match its image extension",
        ));
    }
    Ok(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

/// Extension and leading bytes must agree, so `notes.txt` renamed to `.png`
/// cannot be handed to the renderer as an image.
fn image_magic_ok(ext: &str, bytes: &[u8]) -> bool {
    match ext {
        "png" => bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
        "jpg" | "jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "webp" => bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}
