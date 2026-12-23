//! Provider-agnostic persistent workspace, external volume, VM snapshot, and validation types
//! implementing RFC 0002 (CubeSandbox provider-native persistent workspaces).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::provider::{SandboxProviderError, SandboxProviderResult};

/// Maximum length of a CubeSandbox volume ID or name (`^[a-zA-Z0-9_-]{1,128}$`).
pub const MAX_VOLUME_ID_LEN: usize = 128;

/// Maximum UTF-8 byte length of `POST /v2/volumes` `private_data` (CubeSandbox `>= 0.8.0`).
pub const MAX_VOLUME_PRIVATE_DATA_BYTES: usize = 1024;

/// Maximum length of a VM snapshot name (`^[a-zA-Z0-9_-]{1,128}$`, no `tpl-`/`snap-` prefix).
pub const MAX_VM_SNAPSHOT_NAME_LEN: usize = 128;

/// Persistence policy enforced by [`crate::SessionSandboxManager`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspacePersistenceMode {
    /// Cloud multi-replica durable mode: requires a provider advertising
    /// `supports_durable_workspace == true` (CubeSandbox) and forbids silent downgrade
    /// to ephemeral Docker/DinD or local OS execution.
    DurableVolume,
    /// Explicit local-development / single-node mode (e.g. DinD or local mock).
    /// Never reports cross-node durability.
    #[default]
    EphemeralLocalDev,
}

impl WorkspacePersistenceMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "durable_volume" | "durable" | "cubesandbox_volume" => Some(Self::DurableVolume),
            "ephemeral_local_dev" | "ephemeral" | "local_dev" | "dind" => {
                Some(Self::EphemeralLocalDev)
            }
            _ => None,
        }
    }
}

/// Mount specification attaching a persistent external Volume to a sandbox POSIX path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeMountSpec {
    /// Opaque provider volume identifier (sent as `volumeMounts[].name` on `POST /sandboxes`
    /// and `volumeID` on `POST /sandboxes/{id}/volumes`).
    pub volume_id: String,
    /// Clean absolute POSIX mount path inside the sandbox (e.g. `"/workspace"`).
    pub mount_path: String,
    /// Per-attachment read-only flag. Multiple sessions may mount read-only concurrently.
    #[serde(default)]
    pub read_only: bool,
}

/// Request specification for creating a persistent external Volume (`POST /volumes` or
/// `POST /v2/volumes` when `private_data` is set).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeCreateSpec {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    /// Optional dynamic per-volume JSON/text metadata (`<= 1024` UTF-8 BMP bytes, no plaintext
    /// credentials). Requires CubeSandbox `>= 0.8.0` (`POST /v2/volumes`); never falls back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_data: Option<String>,
}

/// Descriptor for a persistent external Volume returned by the sandbox provider.
///
/// Custom `Debug` and `Display` implementations redact `token` so volume secrets never
/// leak into structured logs or diagnostics.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeInfo {
    pub volume_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl fmt::Debug for VolumeInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VolumeInfo")
            .field("volume_id", &self.volume_id)
            .field("name", &self.name)
            .field("driver", &self.driver)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl fmt::Display for VolumeInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "VolumeInfo(id={}, name={}, driver={})",
            self.volume_id,
            self.name,
            self.driver.as_deref().unwrap_or("default")
        )
    }
}

/// Request specification for hot-attaching a Volume to a running sandbox (`>= 0.9.0`, no detach).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeAttachSpec {
    pub volume_id: String,
    pub mount_path: String,
    #[serde(default)]
    pub read_only: bool,
}

/// Request specification for `POST /volumes/{id}/content-url` (`>= 0.9.0` + plugin `presign` hook).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeContentUrlSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

/// Read-only pre-signed content URL returned by `POST /volumes/{id}/content-url`.
/// Redacts query parameters in `Debug` to avoid leaking pre-signed tokens in logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeContentUrl {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
}

impl fmt::Debug for VolumeContentUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sanitized = match self.url.split_once('?') {
            Some((base, _)) => format!("{base}?[REDACTED]"),
            None => self.url.clone(),
        };
        f.debug_struct("VolumeContentUrl")
            .field("url", &sanitized)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

/// Mode for CubeSandbox VM snapshots (`POST /sandboxes/{id}/snapshots`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VmSnapshotMode {
    /// Captures MicroVM memory + rootfs (never external Volumes).
    #[default]
    #[serde(rename = "full")]
    Full,
    /// Captures rootfs only (rejected by CubeSandbox with `409` if a writable Volume is mounted).
    #[serde(rename = "fs-only")]
    FsOnly,
}

impl VmSnapshotMode {
    pub fn as_wire_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::FsOnly => "fs-only",
        }
    }

    pub fn parse_wire(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("fs-only") | Some("fs_only") => Self::FsOnly,
            _ => Self::Full,
        }
    }
}

/// Cross-node remote persistence status reported by CubeSandbox (`remoteStatus` /
/// `pauseRemoteStatus`). Only [`Self::Ready`] indicates confirmed cross-node durability.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemotePersistenceStatus {
    Pending,
    InProgress,
    Ready,
    Failed,
    /// Empty/missing remote status (e.g. `xfs` local-only VM backend).
    #[default]
    LocalOnly,
    Unknown,
}

impl RemotePersistenceStatus {
    pub fn parse_wire(raw: Option<&str>) -> Self {
        let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::LocalOnly;
        };
        match trimmed.to_ascii_lowercase().as_str() {
            "pending" => Self::Pending,
            "inprogress" | "in_progress" | "uploading" => Self::InProgress,
            "ready" => Self::Ready,
            "failed" | "error" => Self::Failed,
            "local_only" | "local" => Self::LocalOnly,
            _ => Self::Unknown,
        }
    }

    pub fn is_cross_node_ready(self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// Request specification for creating a VM snapshot (`POST /sandboxes/{id}/snapshots`).
///
/// VM snapshots capture MicroVM memory/rootfs ONLY; external Volumes are never rolled back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmSnapshotCreateSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    #[serde(default)]
    pub mode: VmSnapshotMode,
}

/// Metadata for a CubeSandbox VM snapshot.
///
/// `covers_external_volume` is strictly `false` by invariant: CubeSandbox VM rollback never
/// reverts files inside external persistent Volumes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmSnapshotInfo {
    pub snapshot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_id: Option<String>,
    #[serde(default)]
    pub mode: VmSnapshotMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default)]
    pub remote_status: RemotePersistenceStatus,
    /// Always `false` for VM snapshots; external Volumes have an independent persistence lifecycle.
    pub covers_external_volume: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volume_mounts: Vec<VolumeMountSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<u64>,
}

impl VmSnapshotInfo {
    /// Returns `true` strictly when remote replication reached `ready` AND the VM backend
    /// is not node-local `xfs`.
    pub fn is_cross_node_ready(&self) -> bool {
        self.remote_status.is_cross_node_ready()
            && !self
                .backend
                .as_deref()
                .is_some_and(|b| b.eq_ignore_ascii_case("xfs"))
    }
}

const SCOPE_ID_PREFIX: &str = "ws-";
const FORBIDDEN_SECRET_KEYS: &[&str] = &[
    "secret_key",
    "secretkey",
    "secret_access_key",
    "aws_secret_access_key",
    "access_key_secret",
    "private_key",
    "privatekey",
    "password",
    "passwd",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "bearer_token",
    "client_secret",
];

fn is_valid_cube_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn scope_prefix_for(tenant_id: &str, project_id: &str) -> SandboxProviderResult<String> {
    let t = tenant_id.trim();
    let p = project_id.trim();
    if t.is_empty() || p.is_empty() {
        return Err(SandboxProviderError::InvalidConfig(
            "tenant_id and project_id must be non-empty for scoped volume IDs".into(),
        ));
    }
    let material = format!("agistack:workspace-volume:v1:{t}\0{p}");
    let hash = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, material.as_bytes())
        .simple()
        .to_string();
    Ok(format!("{SCOPE_ID_PREFIX}{}-", &hash[..12]))
}

/// Validate a CubeSandbox volume ID / name (`^[a-zA-Z0-9_-]{1,128}$`).
pub fn validate_volume_id(raw: &str) -> SandboxProviderResult<()> {
    if raw.is_empty() || raw.len() > MAX_VOLUME_ID_LEN {
        return Err(SandboxProviderError::InvalidConfig(format!(
            "volume id length must be in 1..={MAX_VOLUME_ID_LEN}, got {}",
            raw.len()
        )));
    }
    if !raw.bytes().all(is_valid_cube_ident_char) {
        return Err(SandboxProviderError::InvalidConfig(format!(
            "volume id '{raw}' must match ^[a-zA-Z0-9_-]{{1,{MAX_VOLUME_ID_LEN}}}$"
        )));
    }
    Ok(())
}

/// Validate and normalize a clean absolute POSIX mount path (rejects `/`, relative paths,
/// `.` / `..` traversal segments, empty `//` segments, and NUL/control bytes).
pub fn validate_volume_mount_path(raw: &str) -> SandboxProviderResult<String> {
    if raw.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) {
        return Err(SandboxProviderError::InvalidConfig(
            "volume mount path must not contain NUL or control characters".into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.starts_with('/') {
        return Err(SandboxProviderError::InvalidConfig(format!(
            "volume mount path '{raw}' must be a non-empty absolute POSIX path"
        )));
    }
    let stripped = trimmed.trim_end_matches('/');
    if stripped.is_empty() {
        return Err(SandboxProviderError::InvalidConfig(
            "volume mount path must not be root '/'".into(),
        ));
    }
    // Reject double slashes and `.` / `..` traversal segments.
    for seg in stripped[1..].split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(SandboxProviderError::InvalidConfig(format!(
                "volume mount path '{raw}' must be a clean absolute path without '.', '..', or '//'"
            )));
        }
    }
    Ok(stripped.to_string())
}

/// Validate a slice of [`VolumeMountSpec`] entries before sending `POST /sandboxes`:
/// checks every `volume_id` and `mount_path` and rejects duplicate volume IDs or mount paths.
pub fn validate_volume_mounts(
    mounts: &[VolumeMountSpec],
) -> SandboxProviderResult<Vec<VolumeMountSpec>> {
    let mut seen_vols = std::collections::HashSet::with_capacity(mounts.len());
    let mut seen_paths = std::collections::HashSet::with_capacity(mounts.len());
    let mut normalized = Vec::with_capacity(mounts.len());
    for m in mounts {
        validate_volume_id(&m.volume_id)?;
        let path = validate_volume_mount_path(&m.mount_path)?;
        if !seen_vols.insert(m.volume_id.clone()) {
            return Err(SandboxProviderError::InvalidConfig(format!(
                "duplicate volume '{}' in sandbox volumeMounts is not permitted",
                m.volume_id
            )));
        }
        if !seen_paths.insert(path.clone()) {
            return Err(SandboxProviderError::InvalidConfig(format!(
                "duplicate mount path '{path}' in sandbox volumeMounts is not permitted"
            )));
        }
        normalized.push(VolumeMountSpec {
            volume_id: m.volume_id.clone(),
            mount_path: path,
            read_only: m.read_only,
        });
    }
    Ok(normalized)
}

/// Enforce that a durable sandbox creation mounts at least one persistent external volume
/// covering the normalized workspace `workdir` (exact mount match or enclosing parent path).
pub fn ensure_durable_workdir_mount(
    mounts: &[VolumeMountSpec],
    workdir: &str,
) -> SandboxProviderResult<()> {
    let norm_workdir = validate_volume_mount_path(workdir).map_err(|e| {
        SandboxProviderError::DurabilityViolation(format!(
            "durable sandbox workdir '{workdir}' is invalid: {e}"
        ))
    })?;
    let covered = mounts.iter().any(|m| {
        m.mount_path == norm_workdir
            || norm_workdir
                .strip_prefix(&m.mount_path)
                .is_some_and(|rest| rest.starts_with('/'))
    });
    if !covered {
        return Err(SandboxProviderError::DurabilityViolation(format!(
            "durable sandbox creation requires a persistent external volume mounted at or above workdir '{norm_workdir}'"
        )));
    }
    Ok(())
}

/// Verify that a sandbox's actual reported `volume_mounts` strictly satisfy the requested
/// durable creation contract (valid mounts, covers `workdir`, exact set match on `volume_id`,
/// normalized `mount_path`, and `read_only`).
pub fn verify_durable_volume_mounts_contract(
    actual: &[VolumeMountSpec],
    expected: &[VolumeMountSpec],
    workdir: &str,
) -> SandboxProviderResult<Vec<VolumeMountSpec>> {
    let norm_expected = validate_volume_mounts(expected).map_err(|e| {
        SandboxProviderError::DurabilityViolation(format!("invalid expected durable mounts: {e}"))
    })?;
    if norm_expected.is_empty() {
        return Err(SandboxProviderError::DurabilityViolation(
            "durable sandbox contract requires at least one expected persistent volume mount"
                .into(),
        ));
    }
    if actual.is_empty() {
        return Err(SandboxProviderError::DurabilityViolation(
            "provider returned empty volumeMounts for durable sandbox creation; refusing to assume persistence".into(),
        ));
    }
    let norm_actual = validate_volume_mounts(actual).map_err(|e| {
        SandboxProviderError::DurabilityViolation(format!(
            "provider returned invalid durable volumeMounts: {e}"
        ))
    })?;
    ensure_durable_workdir_mount(&norm_actual, workdir)?;
    if norm_actual.len() != norm_expected.len()
        || !norm_expected.iter().all(|m| norm_actual.contains(m))
    {
        return Err(SandboxProviderError::DurabilityViolation(format!(
            "provider returned volumeMounts {:?} which do not match requested durable contract {:?}",
            norm_actual, norm_expected
        )));
    }
    Ok(norm_actual)
}

fn contains_forbidden_secret_key_in_json(val: &serde_json::Value) -> Option<&'static str> {
    match val {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                let norm = k.trim().to_ascii_lowercase().replace('-', "_");
                if let Some(&hit) = FORBIDDEN_SECRET_KEYS.iter().find(|&&f| norm == f) {
                    return Some(hit);
                }
                if let Some(hit) = contains_forbidden_secret_key_in_json(v) {
                    return Some(hit);
                }
            }
            None
        }
        serde_json::Value::Array(arr) => arr.iter().find_map(contains_forbidden_secret_key_in_json),
        _ => None,
    }
}

/// Validate `POST /v2/volumes` `private_data`: UTF-8 `<= 1024` bytes, no NUL, BMP-only
/// (`<= U+FFFF`), and no plaintext credential keys (use `cred_ref` instead).
pub fn validate_volume_private_data(raw: &str) -> SandboxProviderResult<()> {
    if raw.len() > MAX_VOLUME_PRIVATE_DATA_BYTES {
        return Err(SandboxProviderError::InvalidConfig(format!(
            "volume private_data exceeds {MAX_VOLUME_PRIVATE_DATA_BYTES} bytes (got {})",
            raw.len()
        )));
    }
    if raw.as_bytes().contains(&0) {
        return Err(SandboxProviderError::InvalidConfig(
            "volume private_data must not contain NUL bytes".into(),
        ));
    }
    if !raw.chars().all(|c| (c as u32) <= 0xFFFF) {
        return Err(SandboxProviderError::InvalidConfig(
            "volume private_data must contain Unicode BMP characters only (<= U+FFFF)".into(),
        ));
    }
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) {
        if let Some(hit) = contains_forbidden_secret_key_in_json(&parsed) {
            return Err(SandboxProviderError::InvalidConfig(format!(
                "volume private_data must not carry plaintext credential key '{hit}'; use cred_ref"
            )));
        }
    } else {
        let lower = raw.to_ascii_lowercase().replace('-', "_");
        for &key in FORBIDDEN_SECRET_KEYS {
            if lower.contains(&format!("{key}=")) || lower.contains(&format!("{key}:")) {
                return Err(SandboxProviderError::InvalidConfig(format!(
                    "volume private_data must not carry plaintext credential key '{key}'; use cred_ref"
                )));
            }
        }
    }
    Ok(())
}

/// Validate an optional VM snapshot name (`^[a-zA-Z0-9_-]{1,128}$`, rejecting `tpl-`/`snap-`).
pub fn validate_vm_snapshot_name(raw: &str) -> SandboxProviderResult<()> {
    if raw.is_empty() || raw.len() > MAX_VM_SNAPSHOT_NAME_LEN {
        return Err(SandboxProviderError::InvalidConfig(format!(
            "vm snapshot name length must be in 1..={MAX_VM_SNAPSHOT_NAME_LEN}"
        )));
    }
    if !raw.bytes().all(is_valid_cube_ident_char) {
        return Err(SandboxProviderError::InvalidConfig(format!(
            "vm snapshot name '{raw}' must match ^[a-zA-Z0-9_-]{{1,{MAX_VM_SNAPSHOT_NAME_LEN}}}$"
        )));
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("tpl-") || lower.starts_with("snap-") {
        return Err(SandboxProviderError::InvalidConfig(format!(
            "vm snapshot name '{raw}' must not start with reserved prefix 'tpl-' or 'snap-'"
        )));
    }
    Ok(())
}

/// Generate an opaque, unguessable tenant+project-scoped CubeSandbox volume ID:
/// `ws-<v5_scope_hash_12hex>-<v4_random_32hex>` (48 ASCII chars).
pub fn generate_scoped_volume_id(
    tenant_id: &str,
    project_id: &str,
) -> SandboxProviderResult<String> {
    let prefix = scope_prefix_for(tenant_id, project_id)?;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    Ok(format!("{prefix}{suffix}"))
}

/// Verify whether `volume_id` carries the deterministic `(tenant_id, project_id)` scope prefix.
pub fn volume_id_matches_scope(volume_id: &str, tenant_id: &str, project_id: &str) -> bool {
    let Ok(prefix) = scope_prefix_for(tenant_id, project_id) else {
        return false;
    };
    let Some(rest) = volume_id.strip_prefix(&prefix) else {
        return false;
    };
    rest.len() == 32 && rest.bytes().all(|b| b.is_ascii_hexdigit())
}
