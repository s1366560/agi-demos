//! A durable reference belongs to a principal and a panel, not a cookie.
//! Mutations serialize with installation, revocation and slot reclamation
//! under the profile lock. Always read the atomically published file.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use agistack_runtime::{PluginManifestV2, PluginRuntimeKind, PrincipalContext};
use serde::{Deserialize, Serialize};

use super::{ClientAssetIndex, ClientModules, UiAssemblySnapshot};
use crate::manager::PluginManager;
use crate::market_download::sha256_hex;

mod configs;
#[cfg(all(test, unix))]
mod desktop_tests;
mod graph;
mod revocation;
#[cfg(all(test, unix))]
mod revocation_tests;
mod session;
#[cfg(all(test, unix))]
mod test_support;
pub use session::UiLeaseRequest;

const TTL_MS: u64 = 24 * 60 * 60 * 1000;
const MAX_LEASES: usize = 2048;
const MAX_PER_OWNER: usize = 64;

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

pub(crate) struct UiLeases {
    path: PathBuf,
    boot: uuid::Uuid,
    indexes: Mutex<BTreeMap<String, Arc<ClientAssetIndex>>>,
}

impl UiLeases {
    pub(crate) fn load(profile: &Path) -> Self {
        Self {
            path: profile.join("ui-leases.json"),
            boot: uuid::Uuid::new_v4(),
            indexes: Mutex::default(),
        }
    }

    fn generation(&self, lease: &Lease) -> String {
        format!("{}-{}", self.boot, lease.generation)
    }

    fn read(&self) -> Result<Rows, String> {
        let now = now_ms()?;
        let mut rows: Rows = match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Rows::new(),
            Err(_) => return Err(UNAVAILABLE.into()),
        };
        rows.retain(|_, row| row.expires_at_ms > now);
        Ok(rows)
    }

    fn save(&self, rows: &Rows) -> Result<Vec<u8>, String> {
        let data = serde_json::to_vec(rows).map_err(|_| UNAVAILABLE)?;
        crate::agipkg::write_atomic(&self.path, &data).map_err(|_| UNAVAILABLE)?;
        Ok(data)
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
        let mut rows = self.ui_leases.read()?;
        let before = rows.len();
        rows.retain(|_, row| row.owner != owner || !row.renderer_scoped());
        let removed = before - rows.len();
        if removed > 0 {
            self.ui_leases.save(&rows)?;
        }
        Ok(removed)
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
        self.ui_leases.read().map_or(true, |rows| {
            rows.values()
                .any(|row| row.pins.get(id).is_some_and(|pin| pin.artifact == artifact))
        })
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiLeaseOwner {
    account: String,
    session: String,
}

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
        Self {
            account: sha256_hex(&bytes),
            session: sha256_hex(session.as_bytes()),
        }
    }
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
        let mut rows = self.ui_leases.read()?;
        let target = self.ui_document(id, principal, session_id).await?;
        if let Some((key, row)) = rows.iter_mut().find(|(_, row)| {
            row.owner.account == owner.account && row.plugin_id == id && row.scope == scope
        }) {
            if expected_lease_id.is_some_and(|expected| expected != key) {
                return Err(UiLeaseError::Missing);
            }
            row.validate_session(target.as_ref())?;
            row.owner = owner.clone();
            row.expires_at_ms = now_ms()? + TTL_MS;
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
            self.ui_leases.save(&rows)?;
            return Ok(snapshot);
        }
        if expected_lease_id.is_some() || !self.allows_parallel_ui(id) {
            return Err(UiLeaseError::Missing);
        }
        if rows.len() >= MAX_LEASES
            || rows
                .values()
                .filter(|row| row.owner.account == owner.account)
                .count()
                >= MAX_PER_OWNER
        {
            return Err(UiLeaseError::Capacity);
        }
        let current = self.client_modules(id).ok_or(UiLeaseError::Missing)?;
        let entry = current
            .entry_path(id, entry)
            .ok_or(UiLeaseError::Conflict)?;
        let key = uuid::Uuid::new_v4().to_string();
        let mut pins = self.pin_ui_graph(id).ok_or(UiLeaseError::Conflict)?;
        let session = if let Some((scope, digest)) = target {
            pins.get_mut(id).ok_or(UiLeaseError::Conflict)?.artifact = digest;
            Some(scope)
        } else {
            None
        };
        let row = Lease {
            session,
            owner: owner.clone(),
            plugin_id: id.into(),
            scope: scope.into(),
            entry: entry.to_owned(),
            generation: uuid::Uuid::new_v4().to_string(),
            expires_at_ms: now_ms()? + TTL_MS,
            configs: self.capture_ui_configs(&pins, principal),
            pins,
        };
        let snapshot = self
            .lease_snapshot(&key, &row)
            .ok_or(UiLeaseError::Conflict)?;
        rows.insert(key, row);
        self.ui_leases.save(&rows)?;
        Ok(snapshot)
    }

    pub async fn list_ui_leases(
        &self,
        owner: &UiLeaseOwner,
    ) -> Result<Vec<UiLeaseSnapshot>, UiLeaseError> {
        let _guard = self.lock_lease_profile().await?;
        let rows = self.ui_leases.read()?;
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
        let mut rows = self.ui_leases.read()?;
        let row = rows
            .get_mut(key)
            .filter(|row| &row.owner == owner)
            .ok_or(UiLeaseError::Missing)?;
        if let Some(principal) = renew {
            self.verify_document(row, principal).await?;
            row.expires_at_ms = now_ms()? + TTL_MS;
        }
        let snapshot = self.lease_snapshot(key, row).ok_or(UiLeaseError::Missing)?;
        if renew.is_some() {
            self.ui_leases.save(&rows)?;
        }
        Ok(snapshot)
    }

    pub async fn release_ui_leases(
        &self,
        owner: &UiLeaseOwner,
        key: Option<&str>,
    ) -> Result<(), UiLeaseError> {
        let _guard = self.lock_lease_profile().await?;
        let mut rows = self.ui_leases.read()?;
        let before = rows.len();
        rows.retain(|id, row| &row.owner != owner || key.is_some_and(|k| k != id));
        if rows.len() != before {
            self.ui_leases.save(&rows)?;
        } else if key.is_some() {
            return Err(UiLeaseError::Missing);
        }
        Ok(())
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
        let rows = self.ui_leases.read().ok()?;
        let lease = rows.get(key).filter(|row| &row.owner == owner)?;
        let graph = self.resolve_ui_graph(lease)?;
        let (_, modules) = graph
            .modules
            .iter()
            .find(|(name, m)| name == id && m.revision == rev)?;
        self.package_client_asset(graph.packages.get(id)?, modules, path)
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
        let Ok(rows) = self.ui_leases.read() else {
            return false;
        };
        let Some(row) = rows.get(key) else {
            return false;
        };
        &row.owner == owner
            && self.ui_leases.generation(row) == generation
            && row.pins.get(id).is_some_and(|pin| {
                self.current_ui_pin(id).as_ref() == Some(pin)
                    || (row.plugin_id == id
                        && ((row.session.is_some() && self.session_ui(id))
                            || (row.session.is_none()
                                && self.kernel.active_manifest(id).is_some_and(|m| {
                                    m.runtime.parallel
                                        && m.runtime.kind == PluginRuntimeKind::WasmModule
                                        && !agistack_runtime::session_module(&m)
                                }))))
            })
            && self.lease_snapshot(key, row).is_some()
    }
}
