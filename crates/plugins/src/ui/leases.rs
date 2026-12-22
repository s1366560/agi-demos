//! A durable reference belongs to a principal and a panel, not a cookie.
//! Mutations serialize with installation, revocation and slot reclamation
//! under the profile lock. Hot-path lookups read strictly from the in-memory
//! `RwLock<UiLeaseTable>` cache without synchronous disk I/O.
use std::collections::BTreeMap;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use agistack_runtime::{PluginManifestV2, PluginRuntimeKind, PrincipalContext, SessionInvocation};
use serde::{Deserialize, Serialize};

use super::{ClientAssetIndex, ClientModules, UiAssemblySnapshot};
use crate::manager::PluginManager;
use crate::market_download::sha256_hex;

#[cfg(test)]
mod backend_concurrency_tests;
#[cfg(test)]
mod backend_tests;
#[cfg(test)]
mod cache_tests;
mod configs;
#[cfg(all(test, unix))]
mod desktop_tests;
mod graph;
mod reclaim;
mod revocation;
#[cfg(all(test, unix))]
mod revocation_tests;
mod session;
pub use reclaim::UiLeaseReclaimReport;
#[cfg(all(test, unix))]
mod test_support;
pub use session::UiLeaseRequest;

const TTL_MS: u64 = 24 * 60 * 60 * 1000;
const MAX_LEASES: usize = 2048;
const MAX_PER_OWNER: usize = 64;
pub const MAX_LEASES_PER_TENANT: usize = 256;

const UNAVAILABLE: &str = "plugin_manager/ui_leases_unavailable";

fn now_ms() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .map_err(|_| UNAVAILABLE.into())
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Pin {
    artifact: String,
    installation: String,
    revision: u64,
    parallel: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Lease {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session: Option<session::DocumentScope>,
    owner: UiLeaseOwner,
    plugin_id: String,
    scope: String,
    entry: String,
    generation: String,
    expires_at_ms: u64,
    #[serde(default)]
    last_active_at_ms: u64,
    pins: BTreeMap<String, Pin>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    configs: BTreeMap<String, serde_json::Value>,
}

type Rows = BTreeMap<String, Lease>;

impl Lease {
    /// SessionLease uses crypto.randomUUID() for the lifetime of a renderer.
    /// Durable panels and unknown scope formats must survive a restart.
    fn renderer_scoped(&self) -> bool {
        let prefix = if self.session.is_some() {
            "session-"
        } else {
            "page-"
        };
        let Some(suffix) = self.scope.strip_prefix(prefix) else {
            return false;
        };
        uuid::Uuid::try_parse(suffix).is_ok_and(|id| {
            id.get_variant() == uuid::Variant::RFC4122
                && id.get_version() == Some(uuid::Version::Random)
                && id.hyphenated().to_string() == suffix
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

fn file_stamp(path: &Path) -> Result<Option<FileStamp>, String> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(Some(FileStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(unix)]
            ctime: meta.ctime(),
            #[cfg(unix)]
            ctime_nsec: meta.ctime_nsec(),
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(UNAVAILABLE.into()),
    }
}

struct UiLeaseTable {
    rows: Rows,
    corrupt: bool,
    disk_stamp: Option<FileStamp>,
}

fn load_from_disk(path: &Path) -> UiLeaseTable {
    let stamp = file_stamp(path).ok().flatten();
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Rows>(&bytes) {
            Ok(rows) => UiLeaseTable {
                rows,
                corrupt: false,
                disk_stamp: stamp,
            },
            Err(_) => UiLeaseTable {
                rows: Rows::new(),
                corrupt: true,
                disk_stamp: stamp,
            },
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => UiLeaseTable {
            rows: Rows::new(),
            corrupt: false,
            disk_stamp: None,
        },
        Err(_) => UiLeaseTable {
            rows: Rows::new(),
            corrupt: true,
            disk_stamp: stamp,
        },
    }
}

pub(crate) struct UiLeases {
    path: PathBuf,
    boot: uuid::Uuid,
    table: RwLock<UiLeaseTable>,
    backend: RwLock<Option<Arc<dyn super::UiLeaseBackend>>>,
    indexes: Mutex<BTreeMap<String, Arc<ClientAssetIndex>>>,
    #[cfg(test)]
    disk_reads: AtomicU64,
}

impl UiLeases {
    pub(crate) fn load(profile: &Path) -> Self {
        let path = profile.join("ui-leases.json");
        let initial = load_from_disk(&path);
        Self {
            path,
            boot: uuid::Uuid::new_v4(),
            table: RwLock::new(initial),
            backend: RwLock::new(None),
            indexes: Mutex::default(),
            #[cfg(test)]
            disk_reads: AtomicU64::new(0),
        }
    }

    pub(crate) fn attach_backend(&self, backend: Arc<dyn super::UiLeaseBackend>) {
        if let Ok(mut guard) = self.backend.write() {
            *guard = Some(backend);
        }
        if let Ok(mut table) = self.table.write() {
            table.rows.clear();
            table.corrupt = false;
            table.disk_stamp = None;
        }
    }

    fn backend(&self) -> Result<Option<Arc<dyn super::UiLeaseBackend>>, String> {
        self.backend
            .read()
            .map(|guard| guard.clone())
            .map_err(|_| UNAVAILABLE.into())
    }

    fn has_backend(&self) -> Result<bool, String> {
        self.backend
            .read()
            .map(|guard| guard.is_some())
            .map_err(|_| UNAVAILABLE.into())
    }

    fn generation(&self, lease: &Lease) -> String {
        if self.has_backend().unwrap_or(false) {
            format!("cloud-{}", lease.generation)
        } else {
            format!("{}-{}", self.boot, lease.generation)
        }
    }

    /// Hot-path in-memory lookup with zero filesystem syscalls when local,
    /// or single-row shared backend lookup when a multi-replica backend is attached.
    fn get_cached(&self, key: &str) -> Result<Option<Lease>, String> {
        let now = now_ms()?;
        if let Some(backend) = self.backend()? {
            let row = super::lease_backend::get_row::<Lease>(backend.as_ref(), key)
                .map_err(|_| UNAVAILABLE.to_string())?;
            return Ok(row.filter(|lease| lease.expires_at_ms > now));
        }
        let guard = self.table.read().map_err(|_| UNAVAILABLE)?;
        if guard.corrupt {
            return Err(UNAVAILABLE.into());
        }
        Ok(guard
            .rows
            .get(key)
            .filter(|row| row.expires_at_ms > now)
            .cloned())
    }

    /// Cold-path reference check synced with `FileStamp` (or shared backend) via
    /// `read_synced()` (fail-closed `true` on any I/O, poison, clock, or JSON error).
    fn has_pin_synced(&self, id: &str, artifact: &str) -> bool {
        let Ok(rows) = self.read_synced() else {
            return true;
        };
        rows.values()
            .any(|row| row.pins.get(id).is_some_and(|pin| pin.artifact == artifact))
    }

    /// Read active leases from the in-memory table (or shared backend when attached).
    #[cfg(test)]
    fn read(&self) -> Result<Rows, String> {
        if self.has_backend()? {
            return self.read_synced();
        }
        let now = now_ms()?;
        let guard = self.table.read().map_err(|_| UNAVAILABLE)?;
        if guard.corrupt {
            return Err(UNAVAILABLE.into());
        }
        let mut rows = guard.rows.clone();
        rows.retain(|_, row| row.expires_at_ms > now);
        Ok(rows)
    }

    /// Cold management read (under profile lock) that reloads from the shared
    /// backend when attached, or only when the on-disk file stamp changed externally.
    fn read_raw_synced(&self) -> Result<Rows, String> {
        if let Some(backend) = self.backend()? {
            return super::lease_backend::load_rows(backend.as_ref())
                .map_err(|_| UNAVAILABLE.into());
        }
        let current_stamp = file_stamp(&self.path)?;
        {
            let guard = self.table.read().map_err(|_| UNAVAILABLE)?;
            if !guard.corrupt && guard.disk_stamp == current_stamp {
                return Ok(guard.rows.clone());
            }
        }
        #[cfg(test)]
        self.disk_reads.fetch_add(1, Ordering::Relaxed);
        let reloaded = load_from_disk(&self.path);
        let corrupt = reloaded.corrupt;
        let rows = reloaded.rows.clone();
        let mut guard = self.table.write().map_err(|_| UNAVAILABLE)?;
        *guard = reloaded;
        if corrupt {
            return Err(UNAVAILABLE.into());
        }
        Ok(rows)
    }

    /// Cold management read (under profile lock), returning non-expired rows.
    fn read_synced(&self) -> Result<Rows, String> {
        let now = now_ms()?;
        let mut rows = self.read_raw_synced()?;
        rows.retain(|_, row| row.expires_at_ms > now);
        Ok(rows)
    }

    /// Management single-lease lookup: indexed single-row query on shared backends,
    /// or file-stamp-synced local reload on disk.
    fn get_synced(&self, key: &str) -> Result<Option<Lease>, String> {
        if self.has_backend()? {
            return self.get_cached(key);
        }
        Ok(self.read_synced()?.remove(key))
    }

    fn save(&self, rows: &Rows) -> Result<Vec<u8>, String> {
        let data = serde_json::to_vec(rows).map_err(|_| UNAVAILABLE)?;
        if let Some(backend) = self.backend()? {
            super::lease_backend::save_rows(backend.as_ref(), rows).map_err(|_| UNAVAILABLE)?;
            return Ok(data);
        }
        crate::agipkg::write_atomic(&self.path, &data).map_err(|_| UNAVAILABLE)?;
        let stamp = file_stamp(&self.path).ok().flatten();
        let mut guard = self.table.write().map_err(|_| UNAVAILABLE)?;
        *guard = UiLeaseTable {
            rows: rows.clone(),
            corrupt: false,
            disk_stamp: stamp,
        };
        Ok(data)
    }

    /// Atomic read-modify-write over raw (including expired) lease rows.
    /// When a shared backend is attached, runs inside `backend.transact(...)`
    /// under a distributed exclusive lock; otherwise uses the local profile lock.
    fn mutate_raw_synced<R, E, F>(&self, storage_err: impl Fn() -> E, mut f: F) -> Result<R, E>
    where
        F: FnMut(&mut Rows) -> Result<(bool, R), E> + Send,
        R: Send,
        E: Send,
    {
        if let Some(backend) = self.backend().map_err(|_| storage_err())? {
            return super::lease_backend::transact_rows(backend.as_ref(), storage_err, f);
        }
        let mut rows = self.read_raw_synced().map_err(|_| storage_err())?;
        let (dirty, value) = f(&mut rows)?;
        if dirty {
            self.save(&rows).map_err(|_| storage_err())?;
        }
        Ok(value)
    }

    /// Atomic read-modify-write over active (non-expired) lease rows.
    fn mutate_synced<R, E, F>(&self, storage_err: impl Fn() -> E + Sync, mut f: F) -> Result<R, E>
    where
        F: FnMut(&mut Rows, u64) -> Result<(bool, R), E> + Send,
        R: Send,
        E: Send,
    {
        let storage_err_ref = &storage_err;
        self.mutate_raw_synced(storage_err_ref, move |rows| {
            let now = now_ms().map_err(|_| storage_err_ref())?;
            rows.retain(|_, row| row.expires_at_ms > now);
            f(rows, now)
        })
    }

    pub(super) fn matches_persisted(&self, expected: &[u8]) -> bool {
        match self.has_backend() {
            Ok(true) => self
                .read_raw_synced()
                .ok()
                .and_then(|rows| serde_json::to_vec(&rows).ok())
                .is_some_and(|data| data == expected),
            Ok(false) => std::fs::read(&self.path).is_ok_and(|data| data == expected),
            Err(_) => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn disk_reads(&self) -> u64 {
        self.disk_reads.load(Ordering::Relaxed)
    }
}

impl PluginManager {
    /// Only the exclusive Electron host may call this, once before serving IPC.
    /// A previous renderer can no longer release its references after host exit.
    pub async fn reclaim_desktop_renderer_leases(&self, project_id: &str) -> Result<usize, String> {
        if self.profile_name() != "desktop" {
            return Ok(0);
        }
        let owner = UiLeaseOwner::new(project_id, &PrincipalContext::local_desktop(), "");
        let _guard = self.lock_lease_profile().await?;
        self.ui_leases.mutate_synced(
            || UNAVAILABLE.to_string(),
            |rows, _| {
                let before = rows.len();
                rows.retain(|_, row| row.owner != owner || !row.renderer_scoped());
                let removed = before - rows.len();
                Ok((removed > 0, removed))
            },
        )
    }

    /// Reuse only the parsed file index. Callers verify the complete package
    /// digest and signature separately. Grants and imports remain live checks.
    pub(crate) fn parallel_client_index(
        &self,
        dir: &Path,
        manifest: &PluginManifestV2,
        artifact: &str,
    ) -> Result<Option<Arc<ClientAssetIndex>>, String> {
        let mut indexes = self.ui_leases.indexes.lock().map_err(|_| UNAVAILABLE)?;
        if let Some(index) = indexes.get(artifact) {
            return Ok(Some(index.clone()));
        }
        let index = ClientAssetIndex::build(dir, manifest)?;
        if let Some(index) = &index {
            crate::agipkg::unchanged(dir, artifact)?;
            if indexes.len() >= 128 {
                indexes.pop_first();
            }
            indexes.insert(artifact.into(), index.clone());
        }
        Ok(index)
    }

    /// A corrupt store cannot prove that a slot is free.
    pub(crate) fn has_ui_references(&self, id: &str, artifact: &str) -> bool {
        self.ui_leases.has_pin_synced(id, artifact)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiLeaseOwner {
    account: String,
    session: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    tenant_hash: String,
}

impl PartialEq for UiLeaseOwner {
    fn eq(&self, other: &Self) -> bool {
        self.account == other.account
            && self.session == other.session
            && (self.tenant_hash.is_empty()
                || other.tenant_hash.is_empty()
                || self.tenant_hash == other.tenant_hash)
    }
}

impl Eq for UiLeaseOwner {}

impl UiLeaseOwner {
    pub fn new(project: &str, principal: &PrincipalContext, session: &str) -> Self {
        Self::from_parts(
            project,
            &principal.tenant_id,
            &principal.user_id,
            &principal.role,
            &principal.auth_method,
            session,
        )
    }

    pub fn from_parts(
        project: &str,
        tenant: &str,
        user: &str,
        role: &str,
        auth: &str,
        session: &str,
    ) -> Self {
        let bytes = serde_json::to_vec(&(project, tenant, user, role, auth))
            .expect("string tuple is serializable");
        let tenant_bytes =
            serde_json::to_vec(&(project, tenant)).expect("string tuple is serializable");
        Self {
            account: sha256_hex(&bytes),
            session: sha256_hex(session.as_bytes()),
            tenant_hash: sha256_hex(&tenant_bytes),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedUiLeaseTarget {
    pub lease_id: String,
    pub plugin_id: String,
    pub generation: String,
    pub session_invocation: Option<SessionInvocation>,
}

pub struct UiLeaseSnapshot {
    pub lease_id: String,
    pub plugin_id: String,
    pub scope: String,
    pub entry: String,
    pub expires_at_ms: u64,
    pub generation: String,
    pub modules: Vec<(String, ClientModules)>,
    pub configs: BTreeMap<String, serde_json::Value>,
    pub assembly: UiAssemblySnapshot,
}

#[derive(Debug)]
pub enum UiLeaseError {
    Missing,
    Invalid,
    Conflict,
    Capacity,
    Unavailable,
}

impl From<String> for UiLeaseError {
    fn from(_: String) -> Self {
        Self::Unavailable
    }
}

impl PluginManager {
    pub fn stream_ui(&self, id: &str) -> bool {
        self.kernel
            .active_manifest(id)
            .as_ref()
            .is_some_and(agistack_runtime::scoped_api::service::stream_service)
    }

    pub fn allows_parallel_ui(&self, id: &str) -> bool {
        !self.external_plugins_disabled()
            && self.kernel.active_manifest(id).is_some_and(|m| {
                m.runtime.parallel
                    && (m.runtime.kind == PluginRuntimeKind::Declarative
                        || m.runtime.kind == PluginRuntimeKind::WasmModule)
            })
            && self.parallel_entry(id).is_some()
            && self.client_modules(id).is_some()
    }

    pub async fn acquire_ui_lease(
        &self,
        owner: &UiLeaseOwner,
        principal: &PrincipalContext,
        request: UiLeaseRequest<'_>,
    ) -> Result<UiLeaseSnapshot, UiLeaseError> {
        let UiLeaseRequest {
            plugin_id: id,
            scope,
            entry,
            expected_lease_id,
            session_id,
        } = request;
        if scope.trim().is_empty()
            || scope.len() > 256
            || scope.chars().any(char::is_control)
            || entry.len() > 4096
            || !agistack_runtime::is_valid_plugin_id(id)
        {
            return Err(UiLeaseError::Invalid);
        }
        let _guard = self.lock_lease_profile().await?;
        let target = self.ui_document(id, principal, session_id).await?;
        self.ui_leases.mutate_synced(
            || UiLeaseError::Unavailable,
            |rows, now| {
                if let Some((key, row)) = rows.iter_mut().find(|(_, row)| {
                    row.owner.account == owner.account && row.plugin_id == id && row.scope == scope
                }) {
                    if expected_lease_id.is_some_and(|expected| expected != key) {
                        return Err(UiLeaseError::Missing);
                    }
                    row.validate_session(target.as_ref())?;
                    row.owner = owner.clone();
                    row.expires_at_ms = now + TTL_MS;
                    row.last_active_at_ms = now;
                    let snapshot = self.lease_snapshot(key, row).ok_or(UiLeaseError::Missing)?;
                    let bound = snapshot
                        .modules
                        .iter()
                        .any(|(name, module)| name == id && module.entry_path(id, entry).is_some());
                    if !bound
                        && self
                            .client_modules(id)
                            .is_none_or(|m| m.entry_path(id, entry).is_none())
                    {
                        return Err(UiLeaseError::Conflict);
                    }
                    return Ok((true, snapshot));
                }
                if expected_lease_id.is_some() || !self.allows_parallel_ui(id) {
                    return Err(UiLeaseError::Missing);
                }
                let owner_count = rows
                    .values()
                    .filter(|row| row.owner.account == owner.account)
                    .count();
                let tenant_count = if owner.tenant_hash.is_empty() {
                    0
                } else {
                    rows.values()
                        .filter(|row| row.owner.tenant_hash == owner.tenant_hash)
                        .count()
                };
                if rows.len() >= MAX_LEASES
                    || owner_count >= MAX_PER_OWNER
                    || (!owner.tenant_hash.is_empty() && tenant_count >= MAX_LEASES_PER_TENANT)
                {
                    return Err(UiLeaseError::Capacity);
                }
                let current = self.client_modules(id).ok_or(UiLeaseError::Missing)?;
                let entry_path = current
                    .entry_path(id, entry)
                    .ok_or(UiLeaseError::Conflict)?;
                let key = uuid::Uuid::new_v4().to_string();
                let mut pins = self.pin_ui_graph(id).ok_or(UiLeaseError::Conflict)?;
                let session = if let Some((ref doc_scope, ref digest)) = target {
                    pins.get_mut(id).ok_or(UiLeaseError::Conflict)?.artifact = digest.clone();
                    Some(doc_scope.clone())
                } else {
                    None
                };
                let row = Lease {
                    session,
                    owner: owner.clone(),
                    plugin_id: id.into(),
                    scope: scope.into(),
                    entry: entry_path.to_owned(),
                    generation: uuid::Uuid::new_v4().to_string(),
                    expires_at_ms: now + TTL_MS,
                    last_active_at_ms: now,
                    configs: self.capture_ui_configs(&pins, principal),
                    pins,
                };
                let snapshot = self
                    .lease_snapshot(&key, &row)
                    .ok_or(UiLeaseError::Conflict)?;
                rows.insert(key, row);
                Ok((true, snapshot))
            },
        )
    }

    pub async fn list_ui_leases(
        &self,
        owner: &UiLeaseOwner,
    ) -> Result<Vec<UiLeaseSnapshot>, UiLeaseError> {
        let _guard = self.lock_lease_profile().await?;
        let rows = self.ui_leases.read_synced()?;
        Ok(rows
            .iter()
            .filter(|(_, row)| &row.owner == owner)
            .filter_map(|(key, row)| self.lease_snapshot(key, row))
            .collect())
    }

    pub async fn ui_lease(
        &self,
        owner: &UiLeaseOwner,
        key: &str,
        renew: Option<&PrincipalContext>,
    ) -> Result<UiLeaseSnapshot, UiLeaseError> {
        let _guard = self.lock_lease_profile().await?;
        let Some(principal) = renew else {
            let row = self
                .ui_leases
                .get_synced(key)?
                .filter(|row| &row.owner == owner)
                .ok_or(UiLeaseError::Missing)?;
            return self.lease_snapshot(key, &row).ok_or(UiLeaseError::Missing);
        };
        let initial = self
            .ui_leases
            .get_synced(key)?
            .filter(|row| &row.owner == owner)
            .ok_or(UiLeaseError::Missing)?;
        self.verify_document(&initial, principal).await?;
        let expected_session = initial.session;
        self.ui_leases.mutate_synced(
            || UiLeaseError::Unavailable,
            |rows, now| {
                let row = rows
                    .get_mut(key)
                    .filter(|row| &row.owner == owner)
                    .ok_or(UiLeaseError::Missing)?;
                if row.session != expected_session {
                    return Err(UiLeaseError::Conflict);
                }
                row.owner = owner.clone();
                row.expires_at_ms = now + TTL_MS;
                row.last_active_at_ms = now;
                let snapshot = self.lease_snapshot(key, row).ok_or(UiLeaseError::Missing)?;
                Ok((true, snapshot))
            },
        )
    }

    pub async fn release_ui_leases(
        &self,
        owner: &UiLeaseOwner,
        key: Option<&str>,
    ) -> Result<(), UiLeaseError> {
        let _guard = self.lock_lease_profile().await?;
        self.ui_leases.mutate_synced(
            || UiLeaseError::Unavailable,
            |rows, _| {
                let before = rows.len();
                rows.retain(|id, row| &row.owner != owner || key.is_some_and(|k| k != id));
                if rows.len() != before {
                    Ok((true, ()))
                } else if key.is_some() {
                    Err(UiLeaseError::Missing)
                } else {
                    Ok((false, ()))
                }
            },
        )
    }

    pub async fn ui_lease_asset(
        &self,
        owner: &UiLeaseOwner,
        key: &str,
        id: &str,
        rev: &str,
        path: &str,
    ) -> Option<(String, Vec<u8>)> {
        let _guard = self.lock_lease_profile().await.ok()?;
        let lease = self.ui_leases.get_synced(key).ok()??;
        if &lease.owner != owner {
            return None;
        }
        let graph = self.resolve_ui_graph(&lease)?;
        let (_, modules) = graph
            .modules
            .iter()
            .find(|(name, m)| name == id && m.revision == rev)?;
        self.package_client_asset(graph.packages.get(id)?, modules, path)
    }

    /// Single-pass hot-path lease validation and optional session target resolution.
    /// Reads exclusively from in-memory `UiLeases` and `ArtifactCache` (zero disk I/O on hit).
    pub fn resolve_active_ui_lease(
        &self,
        owner: &UiLeaseOwner,
        key: &str,
        id: &str,
        generation: &str,
        session_id: Option<&str>,
    ) -> Option<ResolvedUiLeaseTarget> {
        let row = self.ui_leases.get_cached(key).ok()??;
        if &row.owner != owner || self.ui_leases.generation(&row) != generation {
            return None;
        }
        let pin = row.pins.get(id)?;
        let target_ok = self.current_ui_pin(id).as_ref() == Some(pin)
            || (row.plugin_id == id
                && ((row.session.is_some() && self.session_ui(id))
                    || (row.session.is_none()
                        && self.kernel.active_manifest(id).is_some_and(|m| {
                            m.runtime.parallel
                                && m.runtime.kind == PluginRuntimeKind::WasmModule
                                && !agistack_runtime::session_module(&m)
                        }))));
        if !target_ok || !self.validate_ui_lease_graph(&row) {
            return None;
        }
        let session_invocation = session_id.and_then(|sid| {
            let scope = row.session.as_ref()?;
            if row.plugin_id != id
                || sid != scope.id
                || self.parallel_installation(id).as_ref() != Some(&pin.installation)
            {
                return None;
            }
            Some(SessionInvocation {
                plugin: id.into(),
                session_id: sid.into(),
                incarnation: scope.incarnation.clone(),
                artifact: pin.artifact.clone(),
            })
        });
        Some(ResolvedUiLeaseTarget {
            lease_id: key.into(),
            plugin_id: id.into(),
            generation: generation.into(),
            session_invocation,
        })
    }

    /// A UI reference is not a backend grant. An SDK request may target
    /// only a member of this binding still routed to its original release.
    pub fn ui_lease_target_active(
        &self,
        owner: &UiLeaseOwner,
        key: &str,
        id: &str,
        generation: &str,
    ) -> bool {
        self.resolve_active_ui_lease(owner, key, id, generation, None)
            .is_some()
    }
}
