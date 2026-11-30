//! Content-addressed transcript images (P1-3).
//!
//! Prompt images travel to providers as base64 ([`ImageInput`]); the persisted
//! user message keeps only a small reference into `<home>/attachments`. Files
//! are named `history-<sha256>` so retries and repeated prompts reuse the same
//! bytes, and `threads_get` never carries the payload across IPC.
//!
//! Legacy rows still carry inline base64; `threads_get` materializes the large
//! ones through [`materialize_inline`] without rewriting SQLite.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use sha2::{Digest, Sha256};

use crate::store::records::{ImageInput, TranscriptImage};
use crate::PultError;

/// Largest decoded image the attachment store accepts.
pub const MAX_IMAGE_BYTES: u64 = 10_000_000;
/// Base64 length that can still decode to at most [`MAX_IMAGE_BYTES`].
const MAX_ENCODED_CHARS: usize = (MAX_IMAGE_BYTES as usize / 3 + 1) * 4;
const ID_PREFIX: &str = "history-";
const HASH_CHARS: usize = 64;
/// Legacy inline images at or below this length stay in the event.
const KEEP_INLINE_CHARS: usize = 4_096;

/// Writes every image under `<home>/attachments` and returns what the
/// transcript should store. An empty list touches no filesystem.
pub fn store_images(home: &Path, images: &[ImageInput]) -> Result<Vec<TranscriptImage>, PultError> {
    if images.is_empty() {
        return Ok(Vec::new());
    }
    let dir = attachments_dir(home, true)?;
    images
        .iter()
        .map(|image| store_image(&dir, image))
        .collect()
}

/// Reads one content-addressed image as raw base64. The id is validated
/// before any path is built, and the canonical file must stay inside the
/// attachment directory.
pub fn read_image(home: &Path, id: &str) -> Result<String, PultError> {
    if !valid_id(id) {
        return Err(invalid_id());
    }
    let dir = attachments_dir(home, false)?;
    let path = dir.join(id);
    // Refuse a symlink (or anything else) at the final component before any
    // canonicalize would follow it; only a regular stored file is read.
    let meta = std::fs::symlink_metadata(&path).map_err(|_| not_found())?;
    if !meta.is_file() {
        return Err(not_found());
    }
    let canonical = path.canonicalize().map_err(|_| not_found())?;
    if canonical.parent() != Some(dir.as_path()) {
        return Err(invalid_id());
    }
    if meta.len() > MAX_IMAGE_BYTES {
        return Err(too_large());
    }
    let file = std::fs::File::open(&canonical).map_err(|e| {
        PultError::with_code("image.read_failed", format!("attachment read failed: {e}"))
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            PultError::with_code("image.read_failed", format!("attachment read failed: {e}"))
        })?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(too_large());
    }
    Ok(STANDARD.encode(bytes))
}

/// Caches a legacy inline image when it is larger than the kept-inline
/// threshold and clears its base64 on success. A failure leaves the row
/// untouched so the transcript cap still applies.
pub(crate) fn materialize_inline(home: &Path, image: &mut TranscriptImage) -> bool {
    if image.attachment_id.is_some() || image.data.len() <= KEEP_INLINE_CHARS {
        return false;
    }
    let input = ImageInput {
        data: std::mem::take(&mut image.data),
        mime_type: image.mime_type.clone(),
        name: image.name.clone(),
    };
    let id = store_images(home, std::slice::from_ref(&input))
        .ok()
        .and_then(|stored| stored.into_iter().next())
        .and_then(|stored| stored.attachment_id);
    match id {
        Some(id) => {
            image.attachment_id = Some(id);
            true
        }
        None => {
            image.data = input.data;
            false
        }
    }
}

fn store_image(dir: &Path, image: &ImageInput) -> Result<TranscriptImage, PultError> {
    if image.data.len() > MAX_ENCODED_CHARS {
        return Err(too_large());
    }
    let bytes = STANDARD.decode(image.data.as_bytes()).map_err(|e| {
        PultError::with_code("image.invalid", format!("image is not valid base64: {e}"))
    })?;
    if bytes.is_empty() {
        return Err(PultError::with_code("image.empty", "image is empty"));
    }
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(too_large());
    }
    let id = format!("{ID_PREFIX}{:x}", Sha256::digest(&bytes));
    let target = dir.join(&id);
    match std::fs::symlink_metadata(&target) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            return Err(store_failed(format!(
                "attachment path is not a regular file: {}",
                target.display()
            )))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => publish(dir, &id, &bytes)?,
        Err(err) => return Err(store_failed(format!("attachment stat failed: {err}"))),
    }
    Ok(TranscriptImage {
        data: String::new(),
        mime_type: image.mime_type.clone(),
        name: image.name.clone(),
        attachment_id: Some(id),
    })
}

/// Publishes through a unique temp file so readers never see partial bytes.
fn publish(dir: &Path, id: &str, bytes: &[u8]) -> Result<(), PultError> {
    let temp = dir.join(format!(
        ".{id}-{}-{}-{}.tmp",
        std::process::id(),
        crate::events::now_millis(),
        temp_seq()
    ));
    // create_new marks the temp as owned by this call: a name collision must
    // never delete another writer's file.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| store_failed(format!("attachment temp create failed: {e}")))?;
    if let Err(err) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(&temp);
        return Err(store_failed(format!("attachment write failed: {err}")));
    }
    // Windows cannot rename over an open handle.
    drop(file);
    let target = dir.join(id);
    if let Err(err) = std::fs::rename(&temp, &target) {
        let _ = std::fs::remove_file(&temp);
        // A concurrent writer may have published the same content first.
        if std::fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_file()) {
            return Ok(());
        }
        return Err(store_failed(format!("attachment publish failed: {err}")));
    }
    Ok(())
}

fn temp_seq() -> u64 {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn attachments_dir(home: &Path, create: bool) -> Result<PathBuf, PultError> {
    if create {
        std::fs::create_dir_all(home)
            .map_err(|e| store_failed(format!("create pult home {}: {e}", home.display())))?;
    }
    let home = home.canonicalize().map_err(|e| {
        if create {
            store_failed(format!("open pult home {}: {e}", home.display()))
        } else {
            not_found()
        }
    })?;
    let dir = home.join("attachments");
    if create {
        std::fs::create_dir_all(&dir).map_err(|e| {
            store_failed(format!(
                "create attachment directory {}: {e}",
                dir.display()
            ))
        })?;
    }
    let canonical = dir.canonicalize().map_err(|e| {
        if create {
            store_failed(format!("open attachment directory {}: {e}", dir.display()))
        } else {
            not_found()
        }
    })?;
    // A direct child of the canonical home cannot be home itself or an
    // off-root link; anything else fails closed.
    if canonical.parent() != Some(home.as_path()) {
        return Err(containment_error());
    }
    Ok(canonical)
}

fn valid_id(id: &str) -> bool {
    let Some(hash) = id.strip_prefix(ID_PREFIX) else {
        return false;
    };
    hash.len() == HASH_CHARS
        && hash
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn too_large() -> PultError {
    PultError::with_code("image.too_large", "image is larger than 10 MB")
}

fn invalid_id() -> PultError {
    PultError::with_code("image.invalid_id", "invalid attachment id")
}

fn not_found() -> PultError {
    PultError::with_code("image.not_found", "attachment not found")
}

fn store_failed(message: impl Into<String>) -> PultError {
    PultError::with_code("image.store_failed", message)
}

fn containment_error() -> PultError {
    PultError::with_code(
        "image.path_escape",
        "attachment directory escapes the pult home",
    )
}
