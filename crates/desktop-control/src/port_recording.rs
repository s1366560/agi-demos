//! Managed artifact WebM recording storage and lifecycle coordination for
//! [`DesktopControlPort`].
//!
//! Security invariants:
//! - Duration is strictly clamped to `1..=15` seconds (`1_000..=15_000` ms).
//! - Payload is strictly silent `video/webm` (EBML header) and `<= 32 MiB`.
//! - Files are written strictly inside
//!   `<data_dir>/plugins/<plugin_id>/recordings/<timestamp>-<id>.webm`
//!   at mode `0o600` (POSIX) after strict `plugin_id` / `recording_id` validation
//!   and symlink-escape checks on every directory segment and the target file.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;
use std::time::{SystemTime, UNIX_EPOCH};

use agistack_runtime::DesktopLeaseScope;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};

use crate::port::DesktopControlPort;

pub const MIN_RECORDING_DURATION_MS: u64 = 1_000;
pub const MAX_RECORDING_DURATION_MS: u64 = 15_000;
pub const DEFAULT_RECORDING_DURATION_MS: u64 = 5_000;
pub const MIN_RECORDING_FPS: u16 = 1;
pub const MAX_RECORDING_FPS: u16 = 30;
pub const DEFAULT_RECORDING_FPS: u16 = 15;
pub const MAX_RECORDING_BYTES: usize = 32 * 1024 * 1024;
const MAX_RECORDING_BASE64_LEN: usize = MAX_RECORDING_BYTES.div_ceil(3) * 4 + 16;
const EBML_HEADER_MAGIC: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];

#[derive(Debug, Clone)]
pub(crate) struct ActiveRecordingEntry {
    pub(crate) plugin_id: String,
    pub(crate) generation: u64,
    pub(crate) display_id: Option<String>,
    pub(crate) window_id: Option<String>,
    pub(crate) max_duration_ms: u64,
}

#[derive(Default)]
pub(crate) struct RecordingRegistry {
    active: StdMutex<HashMap<String, ActiveRecordingEntry>>,
}

impl RecordingRegistry {
    pub(crate) fn new() -> Self {
        Self {
            active: StdMutex::new(HashMap::new()),
        }
    }

    pub(crate) fn register_active(&self, recording_id: String, entry: ActiveRecordingEntry) {
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(recording_id, entry);
    }

    pub(crate) fn verify_owner(
        &self,
        recording_id: &str,
        plugin_id: &str,
        generation: u64,
    ) -> Result<Option<ActiveRecordingEntry>, String> {
        let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get(recording_id) {
            if entry.plugin_id != plugin_id {
                return Err("desktop recording is owned by a different plugin".into());
            }
            if entry.generation != generation {
                return Err("desktop recording is owned by a different plugin generation".into());
            }
            return Ok(Some(entry.clone()));
        }
        Ok(None)
    }

    pub(crate) fn take(&self, recording_id: &str) -> Option<ActiveRecordingEntry> {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(recording_id)
    }

    pub(crate) fn clear_generation(&self, plugin_id: &str, generation: u64) {
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, v| !(v.plugin_id == plugin_id && v.generation == generation));
    }

    pub(crate) fn clear_plugin(&self, plugin_id: &str) {
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, v| v.plugin_id != plugin_id);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) fn validate_recording_plugin_id(plugin_id: &str) -> Result<(), String> {
    if plugin_id.is_empty() || plugin_id.len() > 128 {
        return Err("invalid_plugin_id: plugin_id must be 1..=128 characters".into());
    }
    if plugin_id == "."
        || plugin_id == ".."
        || plugin_id.contains("..")
        || plugin_id.contains('/')
        || plugin_id.contains('\\')
        || plugin_id.contains('\0')
    {
        return Err("invalid_plugin_id: path separators, NUL bytes, and '..' are forbidden".into());
    }
    let bytes = plugin_id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("invalid_plugin_id: unsupported characters in plugin_id".into());
    }
    Ok(())
}

pub(crate) fn validate_recording_id(recording_id: &str) -> Result<String, String> {
    if recording_id.is_empty() || recording_id.len() > 64 {
        return Err("invalid_recording_id: recording_id must be 1..=64 characters".into());
    }
    if !recording_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(
            "invalid_recording_id: only ASCII alphanumeric, '_' and '-' are allowed".into(),
        );
    }
    Ok(recording_id.to_string())
}

fn validate_or_generate_recording_id(raw: Option<&str>) -> Result<String, String> {
    match raw {
        Some(id) => validate_recording_id(id),
        None => Ok(format!("rec-{}", uuid::Uuid::new_v4().simple())),
    }
}

/// Resolves and creates `<data_dir>/plugins/<plugin_id>/recordings`, rejecting
/// any symlink or escape outside the canonical `data_dir`.
pub(crate) fn resolve_managed_recordings_dir(
    data_dir: &Path,
    plugin_id: &str,
) -> Result<PathBuf, String> {
    validate_recording_plugin_id(plugin_id)?;
    let mut root_builder = fs::DirBuilder::new();
    root_builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        root_builder.mode(0o700);
    }
    if let Err(err) = root_builder.create(data_dir) {
        if err.kind() != ErrorKind::AlreadyExists {
            return Err(format!("failed to initialize desktop data_dir: {err}"));
        }
    }
    let canonical_root = fs::canonicalize(data_dir)
        .map_err(|e| format!("failed to canonicalize desktop data_dir: {e}"))?;

    let mut current = canonical_root.clone();
    for segment in ["plugins", plugin_id, "recordings"] {
        let candidate = current.join(segment);
        let mut dir_builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir_builder.mode(0o700);
        }
        match dir_builder.create(&candidate) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(format!(
                    "failed to create recordings directory '{segment}': {err}"
                ));
            }
        }
        let meta = fs::symlink_metadata(&candidate)
            .map_err(|err| format!("failed to inspect recordings directory '{segment}': {err}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "symlink_escape: refusing symlink at managed recordings segment '{segment}'"
            ));
        }
        if !meta.is_dir() {
            return Err(format!(
                "invalid_recordings_path: '{segment}' exists and is not a directory"
            ));
        }
        let canonical_next = fs::canonicalize(&candidate)
            .map_err(|e| format!("failed to canonicalize recordings segment '{segment}': {e}"))?;
        if !canonical_next.starts_with(&canonical_root)
            || canonical_next.parent() != Some(current.as_path())
        {
            return Err(format!(
                "symlink_escape: recordings segment '{segment}' escaped canonical data_dir"
            ));
        }
        current = canonical_next;
    }

    Ok(current)
}

pub(crate) fn decode_and_validate_webm(
    mime_type: Option<&str>,
    data_base64: &str,
) -> Result<Vec<u8>, String> {
    let mime = mime_type
        .unwrap_or("video/webm")
        .trim()
        .to_ascii_lowercase();
    if mime != "video/webm" && !mime.starts_with("video/webm;") {
        return Err(format!(
            "unsupported_recording_mime: expected 'video/webm', got '{mime}'"
        ));
    }
    let clean = data_base64.trim();
    if clean.is_empty() {
        return Err("empty_recording_payload: capture window returned no WebM bytes".into());
    }
    if clean.len() > MAX_RECORDING_BASE64_LEN {
        return Err("recording_size_exceeded: WebM payload exceeds 32 MiB limit".into());
    }
    let bytes = BASE64_STANDARD
        .decode(clean)
        .map_err(|e| format!("invalid_recording_base64: {e}"))?;
    if bytes.is_empty() {
        return Err("empty_recording_payload: decoded WebM payload is empty".into());
    }
    if bytes.len() > MAX_RECORDING_BYTES {
        return Err("recording_size_exceeded: decoded WebM payload exceeds 32 MiB limit".into());
    }
    if bytes.len() < EBML_HEADER_MAGIC.len() || bytes[..4] != EBML_HEADER_MAGIC {
        return Err("invalid_webm_payload: missing EBML header magic".into());
    }
    Ok(bytes)
}

pub(crate) fn persist_managed_webm(
    data_dir: &Path,
    plugin_id: &str,
    recording_id: &str,
    bytes: &[u8],
) -> Result<(PathBuf, String, u64), String> {
    validate_recording_plugin_id(plugin_id)?;
    let safe_rec_id = validate_recording_id(recording_id)?;
    if bytes.is_empty() || bytes.len() > MAX_RECORDING_BYTES {
        return Err("recording_size_exceeded: WebM bytes must be 1..=32 MiB".into());
    }

    let recordings_dir = resolve_managed_recordings_dir(data_dir, plugin_id)?;
    let saved_at_ms = now_ms();
    let filename = format!("{saved_at_ms}-{safe_rec_id}.webm");
    let target_path = recordings_dir.join(&filename);

    let mut open_opts = OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.mode(0o600);
    }

    let mut file = open_opts.open(&target_path).map_err(|e| {
        if e.kind() == ErrorKind::AlreadyExists {
            "recording_collision: target recording file already exists".to_string()
        } else {
            format!("failed to create recording artifact: {e}")
        }
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = file.set_permissions(fs::Permissions::from_mode(0o600)) {
            drop(file);
            let _ = fs::remove_file(&target_path);
            return Err(format!("failed to secure recording permissions: {err}"));
        }
    }

    if let Err(err) = file
        .write_all(bytes)
        .and_then(|()| file.flush())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(&target_path);
        return Err(format!("failed to write recording artifact: {err}"));
    }
    drop(file);

    let meta = fs::symlink_metadata(&target_path)
        .map_err(|e| format!("failed to verify saved recording metadata: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        let _ = fs::remove_file(&target_path);
        return Err("symlink_escape: saved recording target is not a regular file".into());
    }
    let canonical_target = fs::canonicalize(&target_path).map_err(|e| {
        let _ = fs::remove_file(&target_path);
        format!("failed to canonicalize saved recording path: {e}")
    })?;
    if canonical_target.parent() != Some(recordings_dir.as_path())
        || !canonical_target.starts_with(&recordings_dir)
    {
        let _ = fs::remove_file(&target_path);
        return Err("symlink_escape: saved recording path escaped recordings directory".into());
    }

    Ok((canonical_target, filename, saved_at_ms))
}

impl DesktopControlPort {
    pub(crate) async fn execute_record_start(
        &self,
        scope: &DesktopLeaseScope,
        recording_id: Option<String>,
        display_id: Option<String>,
        window_id: Option<String>,
        fps: Option<u16>,
        max_duration_ms: Option<u64>,
    ) -> Result<Value, String> {
        validate_recording_plugin_id(&scope.plugin_id)?;
        let data_dir = self
            .data_dir
            .as_ref()
            .ok_or_else(|| "desktop recording storage data_dir is not configured".to_string())?
            .clone();
        let rec_id = validate_or_generate_recording_id(recording_id.as_deref())?;
        let effective_window = self
            .resolve_effective_capture_window(window_id.as_deref())
            .await?;

        // Validate and prepare the symlink-free recordings directory BEFORE invoking Electron.
        let plugin_id_for_dir = scope.plugin_id.clone();
        let data_dir_for_check = data_dir.clone();
        tokio::task::spawn_blocking(move || {
            resolve_managed_recordings_dir(&data_dir_for_check, &plugin_id_for_dir)
        })
        .await
        .map_err(|e| format!("recording directory task failed: {e}"))??;

        let clamped_ms = max_duration_ms
            .unwrap_or(DEFAULT_RECORDING_DURATION_MS)
            .clamp(MIN_RECORDING_DURATION_MS, MAX_RECORDING_DURATION_MS);
        let clamped_fps = fps
            .unwrap_or(DEFAULT_RECORDING_FPS)
            .clamp(MIN_RECORDING_FPS, MAX_RECORDING_FPS);

        if !self.bridge.is_connected() {
            return Err("desktop surface bridge is not connected".into());
        }

        let bridge_display_id = match (effective_window.as_deref(), display_id.as_deref()) {
            (None, Some(did)) => Some(self.resolve_bridge_display_id(scope, did).await?),
            _ => display_id.clone(),
        };

        let raw = self
            .bridge
            .request(
                "capture.record_start",
                Some(scope),
                json!({
                    "recording_id": rec_id,
                    "display_id": bridge_display_id,
                    "window_id": effective_window,
                    "fps": clamped_fps,
                    "max_duration_ms": clamped_ms,
                }),
            )
            .await?;

        let resolved_id = match raw.get("recording_id").and_then(Value::as_str) {
            Some(bridge_id) => validate_recording_id(bridge_id)?,
            None => rec_id,
        };

        // Support immediate completion if the bridge returned a finished WebM payload directly.
        if let Some(b64) = raw.get("data_base64").and_then(Value::as_str) {
            return self
                .finalize_recording_payload(FinalizeRecordingParams {
                    data_dir: &data_dir,
                    plugin_id: &scope.plugin_id,
                    recording_id: &resolved_id,
                    mime_type: raw.get("mime_type").and_then(Value::as_str),
                    data_base64: b64,
                    duration_ms: raw
                        .get("duration_ms")
                        .and_then(Value::as_u64)
                        .unwrap_or(clamped_ms),
                    display_id,
                    window_id: effective_window,
                })
                .await;
        }

        self.recordings.register_active(
            resolved_id.clone(),
            ActiveRecordingEntry {
                plugin_id: scope.plugin_id.clone(),
                generation: scope.generation,
                display_id: display_id.clone(),
                window_id: effective_window.clone(),
                max_duration_ms: clamped_ms,
            },
        );

        let duration_seconds = clamped_ms.div_ceil(1000).clamp(1, 15) as u8;
        Ok(json!({
            "recording_id": resolved_id,
            "status": "recording",
            "mime_type": "video/webm",
            "max_duration_ms": clamped_ms,
            "duration_seconds": duration_seconds,
            "fps": clamped_fps,
            "display_id": display_id,
            "window_id": effective_window,
            "source_id": raw.get("source_id").cloned().unwrap_or(Value::Null),
            "started_at_ms": raw.get("started_at_ms").and_then(Value::as_u64).unwrap_or_else(now_ms),
        }))
    }

    pub(crate) async fn execute_record_stop(
        &self,
        scope: &DesktopLeaseScope,
        recording_id: String,
    ) -> Result<Value, String> {
        validate_recording_plugin_id(&scope.plugin_id)?;
        let safe_rec_id = validate_recording_id(&recording_id)?;
        let data_dir = self
            .data_dir
            .as_ref()
            .ok_or_else(|| "desktop recording storage data_dir is not configured".to_string())?
            .clone();

        let tracked =
            self.recordings
                .verify_owner(&safe_rec_id, &scope.plugin_id, scope.generation)?;

        if !self.bridge.is_connected() {
            self.recordings.take(&safe_rec_id);
            return Err("desktop surface bridge is not connected".into());
        }

        let raw_result = self
            .bridge
            .request(
                "capture.record_stop",
                Some(scope),
                json!({ "recording_id": safe_rec_id }),
            )
            .await;
        let active_entry = self.recordings.take(&safe_rec_id).or(tracked);
        let raw = raw_result?;

        let b64 = raw
            .get("data_base64")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                "capture.record_stop response missing 'data_base64' WebM payload".to_string()
            })?;
        let duration_ms = raw
            .get("duration_ms")
            .and_then(Value::as_u64)
            .or_else(|| active_entry.as_ref().map(|e| e.max_duration_ms))
            .unwrap_or(DEFAULT_RECORDING_DURATION_MS)
            .clamp(MIN_RECORDING_DURATION_MS, MAX_RECORDING_DURATION_MS);
        let display_id = raw
            .get("display_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| active_entry.as_ref().and_then(|e| e.display_id.clone()));
        let window_id = raw
            .get("window_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| active_entry.as_ref().and_then(|e| e.window_id.clone()));

        self.finalize_recording_payload(FinalizeRecordingParams {
            data_dir: &data_dir,
            plugin_id: &scope.plugin_id,
            recording_id: &safe_rec_id,
            mime_type: raw.get("mime_type").and_then(Value::as_str),
            data_base64: b64,
            duration_ms,
            display_id,
            window_id,
        })
        .await
    }

    async fn finalize_recording_payload(
        &self,
        params: FinalizeRecordingParams<'_>,
    ) -> Result<Value, String> {
        let bytes = decode_and_validate_webm(params.mime_type, params.data_base64)?;
        let byte_length = bytes.len();
        let data_dir_owned = params.data_dir.to_path_buf();
        let plugin_id_owned = params.plugin_id.to_string();
        let rec_id_owned = params.recording_id.to_string();

        let (saved_path, filename, saved_at_ms) = tokio::task::spawn_blocking(move || {
            persist_managed_webm(&data_dir_owned, &plugin_id_owned, &rec_id_owned, &bytes)
        })
        .await
        .map_err(|e| format!("recording persistence task failed: {e}"))??;

        let clamped_ms = params
            .duration_ms
            .clamp(MIN_RECORDING_DURATION_MS, MAX_RECORDING_DURATION_MS);
        let duration_seconds = clamped_ms.div_ceil(1000).clamp(1, 15) as u8;

        Ok(json!({
            "recording_id": params.recording_id,
            "status": "completed",
            "mime_type": "video/webm",
            "duration_ms": clamped_ms,
            "duration_seconds": duration_seconds,
            "byte_length": byte_length,
            "output_path": saved_path.to_string_lossy(),
            "filename": filename,
            "saved_at_ms": saved_at_ms,
            "display_id": params.display_id,
            "window_id": params.window_id,
            "reveal_allowed": true,
        }))
    }
}

struct FinalizeRecordingParams<'a> {
    data_dir: &'a Path,
    plugin_id: &'a str,
    recording_id: &'a str,
    mime_type: Option<&'a str>,
    data_base64: &'a str,
    duration_ms: u64,
    display_id: Option<String>,
    window_id: Option<String>,
}
