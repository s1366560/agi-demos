//! Per-session read-before-write & stale-version (`FsVersion`) CAS observation policy.
//!
//! Registered on [`agistack_core::ToolExecutionPipeline`] as **both**:
//! - [`PreExecutePolicy`] (fail-closed pre-dispatch check running AFTER Plan Mode /
//!   EventBus policy / PermissionPresetPolicy), and
//! - [`AroundExecuteMiddleware`] (capturing `resolved` + `fs_version` BEFORE
//!   `finalize_success` can spill large outputs to `SpillStorePort`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use agistack_core::agent::tool_pipeline::{
    AroundExecuteMiddleware, PreExecutePolicy, PreToolDecision, ToolExecuteNext, ToolExecutionView,
};
use agistack_core::fs_port::workspace::{route, workspace_root_labels};
use agistack_core::fs_port::{
    FileSystemPort, FsError, FsInfo, FsObservation, FsResult, FsTarget, FsVersion, FsWriteIntent,
};
use agistack_core::ports::{CoreResult, ToolResult};
use agistack_runtime::{EventEnvelope, HostEventBus};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::event_bridge::session_tool_principal;
use crate::event_contracts::TOPIC_WORKSPACE_FILE_MUTATED;

#[path = "fs_observation_effects.rs"]
mod effects;
#[path = "fs_observation_local.rs"]
mod local;
use local::{
    check_intra_workspace_symlink, local_resolve_target, local_stat_target, normalize_alias_key,
};

/// Factory creating a workspace-scoped [`FileSystemPort`] adapter (injected by
/// `apps/host` so `crates/harness` stays decoupled from `crates/tools-builtin`).
pub type FsPortFactory = Arc<dyn Fn(&Path) -> Arc<dyn FileSystemPort> + Send + Sync>;

/// Defense-in-depth workspace-root authorization validator injected by `apps/host`
/// so `FsObservationPolicy` NEVER calls `stat()`, `open()`, or SHA-256 hashes any
/// file inside an unauthorized workspace root.
///
/// Arguments: `(workspace_root, current_default_workspace, caller_superadmin)`.
/// Returns `Ok(canonical_workspace_root)` when authorized, or `Err(reason)` when denied.
pub type WorkspaceAuthValidator =
    Arc<dyn Fn(&Path, Option<&Path>, bool) -> Result<PathBuf, String> + Send + Sync>;

#[derive(Default)]
struct SessionFsState {
    workspace_roots: Option<Vec<PathBuf>>,
    /// Owning session tenant used when publishing synchronous file mutation events.
    tenant_id: Option<String>,
    /// Fail-closed default (`false`) matching `session_tool_principal`.
    caller_superadmin: bool,
    /// Canonical `target_key` -> latest authoritative observation.
    observed: BTreeMap<String, FsObservation>,
    /// Fallback alias map (normalized raw path -> resolved `target_key`) when
    /// `workspace_root` is unset or does not exist on disk.
    aliases: BTreeMap<String, String>,
}

enum AuthorizedWorkspace {
    Authorized(PathBuf, String),
    Denied(String),
    NotOnDisk,
}

/// Thread-safe, per-session filesystem observation ledger & guardrails handle.
#[derive(Clone, Default)]
pub struct FsObservationPolicy {
    observer: Option<effects::LocalObserver>,
    capabilities: Option<agistack_runtime::CapabilityRegistry>,
    inner: Arc<RwLock<BTreeMap<String, SessionFsState>>>,
    default_workspace: Arc<RwLock<Option<PathBuf>>>,
    fs_factory: Arc<RwLock<Option<FsPortFactory>>>,
    workspace_validator: Arc<RwLock<Option<WorkspaceAuthValidator>>>,
    event_bus: Arc<RwLock<Option<HostEventBus>>>,
}

impl FsObservationPolicy {
    pub fn with_capability_registry(
        mut self,
        capabilities: agistack_runtime::CapabilityRegistry,
    ) -> Self {
        self.capabilities = Some(capabilities);
        self
    }

    pub(crate) fn is_workspace_tools_provider(&self, provider_id: &str) -> bool {
        if let Some(caps) = &self.capabilities {
            let providers = caps.providers_for_capability("capability:workspace-tools");
            if !providers.is_empty() {
                return providers.iter().any(|p| p == provider_id);
            }
        }
        provider_id.ends_with(".tools-workspace")
    }

    pub fn new(default_workspace: Option<PathBuf>) -> Self {
        Self {
            capabilities: None,
            observer: None,
            inner: Arc::new(RwLock::new(BTreeMap::new())),
            default_workspace: Arc::new(RwLock::new(default_workspace)),
            fs_factory: Arc::new(RwLock::new(None)),
            workspace_validator: Arc::new(RwLock::new(None)),
            event_bus: Arc::new(RwLock::new(None)),
        }
    }

    pub fn set_event_bus(&self, bus: HostEventBus) {
        if let Ok(mut guard) = self.event_bus.write() {
            *guard = Some(bus);
        }
    }

    pub fn invalidate_workspace_observations(&self) {
        if let Ok(mut sessions) = self.inner.write() {
            for state in sessions.values_mut() {
                state.aliases.clear();
                state.observed.clear();
            }
        }
    }

    pub fn set_default_workspace(&self, ws: Option<PathBuf>) {
        if let Ok(mut guard) = self.default_workspace.write() {
            *guard = ws;
        }
    }

    pub fn set_fs_factory(&self, factory: FsPortFactory) {
        if let Ok(mut guard) = self.fs_factory.write() {
            *guard = Some(factory);
        }
    }

    pub fn set_workspace_validator(&self, validator: WorkspaceAuthValidator) {
        if let Ok(mut guard) = self.workspace_validator.write() {
            *guard = Some(validator);
        }
    }

    pub fn set_session_tenant(&self, session_id: &str, tenant_id: impl Into<String>) {
        if let Ok(mut guard) = self.inner.write() {
            let entry = guard.entry(session_id.to_string()).or_default();
            entry.tenant_id = Some(tenant_id.into());
        }
    }

    pub fn set_session_superadmin(&self, session_id: &str, is_superadmin: bool) {
        if let Ok(mut guard) = self.inner.write() {
            let entry = guard.entry(session_id.to_string()).or_default();
            entry.caller_superadmin = is_superadmin;
        }
    }

    pub fn set_session_workspace(&self, session_id: &str, workspace_root: PathBuf) {
        self.set_session_workspaces(session_id, vec![workspace_root]);
    }

    /// Bind the same ordered snapshot used by the execution provider. Even a
    /// label or ordering change invalidates read-before-write observations.
    pub fn set_session_workspaces(&self, session_id: &str, roots: Vec<PathBuf>) {
        if let Ok(mut guard) = self.inner.write() {
            let entry = guard.entry(session_id.to_string()).or_default();
            if entry.workspace_roots.as_ref() != Some(&roots) {
                entry.aliases.clear();
                entry.observed.clear();
                entry.workspace_roots = Some(roots);
            }
        }
    }

    pub fn clear_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.remove(session_id);
        }
    }

    pub fn record_present(&self, session_id: &str, target_key: String, version: FsVersion) {
        if let Ok(mut guard) = self.inner.write() {
            let entry = guard.entry(session_id.to_string()).or_default();
            entry
                .observed
                .insert(target_key, FsObservation::Present { version });
        }
    }

    pub fn record_absent(&self, session_id: &str, target_key: String) {
        if let Ok(mut guard) = self.inner.write() {
            let entry = guard.entry(session_id.to_string()).or_default();
            entry.observed.insert(target_key, FsObservation::Absent);
        }
    }

    fn record_alias(&self, session_id: &str, raw_path: &str, target_key: String) {
        let norm = normalize_alias_key(raw_path);
        if let Ok(mut guard) = self.inner.write() {
            let entry = guard.entry(session_id.to_string()).or_default();
            entry.aliases.insert(norm, target_key);
        }
    }

    pub fn observation(&self, session_id: &str, target_key: &str) -> Option<FsObservation> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.get(session_id)?.observed.get(target_key).cloned())
    }

    fn session_is_superadmin(&self, session_id: &str) -> bool {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.get(session_id).map(|st| st.caller_superadmin))
            .unwrap_or(false)
    }

    fn current_validator(&self) -> Option<WorkspaceAuthValidator> {
        self.workspace_validator.read().ok().and_then(|g| g.clone())
    }

    fn current_default_workspace(&self) -> Option<PathBuf> {
        self.default_workspace.read().ok().and_then(|g| g.clone())
    }

    fn effective_workspaces(
        &self,
        session_id: &str,
        override_ws: Option<&str>,
    ) -> Option<Vec<PathBuf>> {
        let active = self
            .inner
            .read()
            .ok()
            .and_then(|guard| guard.get(session_id)?.workspace_roots.clone());
        if let Some(ws) = override_ws.map(str::trim).filter(|s| !s.is_empty()) {
            let root = PathBuf::from(ws);
            if active.as_ref().and_then(|roots| roots.first()) != Some(&root) {
                return Some(vec![root]);
            }
        }
        active.or_else(|| self.current_default_workspace().map(|root| vec![root]))
    }

    fn resolve_alias_key(&self, session_id: &str, raw_path: &str) -> String {
        let norm = normalize_alias_key(raw_path);
        if let Ok(guard) = self.inner.read() {
            if let Some(st) = guard.get(session_id) {
                if let Some(mapped) = st.aliases.get(&norm) {
                    return mapped.clone();
                }
            }
        }
        norm
    }

    fn current_factory(&self) -> Option<FsPortFactory> {
        self.fs_factory.read().ok().and_then(|g| g.clone())
    }

    /// Authorize every mount before routing the caller's path. Never skip a
    /// revoked or missing root, which would change labels or the primary root.
    async fn resolve_authorized_workspace(
        &self,
        session_id: &str,
        override_ws: Option<&str>,
        raw_path: &str,
    ) -> AuthorizedWorkspace {
        let Some(roots) = self.effective_workspaces(session_id, override_ws) else {
            return AuthorizedWorkspace::NotOnDisk;
        };
        let validator = self.current_validator();
        let default_ws = self.current_default_workspace();
        if roots.is_empty() {
            // A standalone event bus can supply its own tools without any host
            // filesystem. An empty snapshot from a managed host is a revocation.
            return if validator.is_none()
                && self.current_factory().is_none()
                && default_ws.is_none()
            {
                AuthorizedWorkspace::NotOnDisk
            } else {
                AuthorizedWorkspace::Denied("Workspace provider unavailable".into())
            };
        }
        let is_superadmin = self.session_is_superadmin(session_id);
        let raw = raw_path.to_string();
        tokio::task::spawn_blocking(move || {
            let mut canonical = Vec::new();
            for ws in &roots {
                let canon = if let Some(validate) = &validator {
                    match validate(ws, default_ws.as_deref(), is_superadmin) {
                        Ok(path) => path,
                        Err(reason) => return AuthorizedWorkspace::Denied(reason),
                    }
                } else {
                    if roots.len() == 1 && !ws.is_dir() {
                        return AuthorizedWorkspace::NotOnDisk;
                    }
                    let path = match std::fs::canonicalize(ws) {
                        Ok(path) if path.is_dir() => path,
                        _ => {
                            return AuthorizedWorkspace::Denied("Workspace root unavailable".into())
                        }
                    };
                    if let Err(reason) =
                        crate::session_workspace::validate_session_workspace_root_syntax(
                            &path.to_string_lossy(),
                        )
                    {
                        return AuthorizedWorkspace::Denied(reason);
                    }
                    path
                };
                if roots.len() > 1 && &canon != ws {
                    return AuthorizedWorkspace::Denied("Mounted workspace root changed".into());
                }
                if !canonical.contains(&canon) {
                    canonical.push(canon);
                }
            }
            if canonical.len() == 1 {
                return AuthorizedWorkspace::Authorized(canonical.remove(0), raw);
            }
            match route(&workspace_root_labels(&canonical), &raw) {
                Ok((idx, relative)) => AuthorizedWorkspace::Authorized(
                    canonical.swap_remove(idx),
                    relative.to_string(),
                ),
                Err(e) => AuthorizedWorkspace::Denied(e.to_string()),
            }
        })
        .await
        .unwrap_or_else(|e| {
            AuthorizedWorkspace::Denied(format!("workspace authorization task failed: {e}"))
        })
    }

    async fn resolve_target(&self, ws: &Path, raw_path: &str) -> FsResult<FsTarget> {
        if let Some(factory) = self.current_factory() {
            let fs = factory(ws);
            return fs.resolve(raw_path, None).await;
        }
        let ws_owned = ws.to_path_buf();
        let raw_owned = raw_path.to_string();
        tokio::task::spawn_blocking(move || local_resolve_target(&ws_owned, &raw_owned))
            .await
            .map_err(|e| FsError::Io {
                path: raw_path.to_string(),
                message: format!("resolve task failed: {e}"),
            })?
    }

    async fn resolve_and_stat(
        &self,
        ws: &Path,
        raw_path: &str,
    ) -> FsResult<(FsTarget, Option<FsInfo>)> {
        if let Some(factory) = self.current_factory() {
            let fs = factory(ws);
            let target = fs.resolve(raw_path, None).await?;
            let info = fs.stat(&target).await?;
            return Ok((target, info));
        }
        let ws_owned = ws.to_path_buf();
        let raw_owned = raw_path.to_string();
        tokio::task::spawn_blocking(move || {
            let target = local_resolve_target(&ws_owned, &raw_owned)?;
            let info = local_stat_target(&target)?;
            Ok((target, info))
        })
        .await
        .map_err(|e| FsError::Io {
            path: raw_path.to_string(),
            message: format!("stat task failed: {e}"),
        })?
    }

    /// Derive the backend CAS [`FsWriteIntent`] to attach onto `tools.invoke.<tool>`
    /// payloads (`"fs_guard"`) so `LocalFileSystemAdapter` atomically re-verifies the
    /// exact observed version inside its 64-stripe critical section.
    pub async fn derive_write_intent(
        &self,
        session_id: &str,
        workspace_override: Option<&str>,
        tool: &str,
        arguments: &Value,
    ) -> Option<FsWriteIntent> {
        if !matches!(tool, "write" | "edit" | "patch") {
            return None;
        }
        let raw_path = arguments
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())?;

        let target_key = match self
            .resolve_authorized_workspace(session_id, workspace_override, raw_path)
            .await
        {
            AuthorizedWorkspace::Authorized(root, relative) => {
                match self.resolve_target(&root, &relative).await {
                    Ok(target) => target.target_key,
                    Err(_) => return Some(FsWriteIntent::CreateIfAbsent),
                }
            }
            AuthorizedWorkspace::Denied(_) => return Some(FsWriteIntent::CreateIfAbsent),
            AuthorizedWorkspace::NotOnDisk => self.resolve_alias_key(session_id, raw_path),
        };

        let obs = self.observation(session_id, &target_key);
        FsWriteIntent::guarded(tool, obs)
    }
}

#[async_trait]
impl PreExecutePolicy for FsObservationPolicy {
    async fn evaluate(&self, exec: &ToolExecutionView) -> PreToolDecision {
        let is_mutating_fs = matches!(exec.name.as_str(), "write" | "edit" | "patch");
        let is_read_fs = matches!(exec.name.as_str(), "read" | "list" | "glob" | "grep");
        if !is_mutating_fs && !is_read_fs {
            return PreToolDecision::Allow;
        }

        let raw_path = exec
            .arguments
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let authorized_ws = match self
            .resolve_authorized_workspace(&exec.session_id, None, raw_path.unwrap_or("."))
            .await
        {
            AuthorizedWorkspace::Authorized(canon, relative) => Some((canon, relative)),
            AuthorizedWorkspace::Denied(reason) => {
                return PreToolDecision::Deny {
                    code: "FS_PERMISSION_DENIED".into(),
                    reason: format!("WORKSPACE_ROOT_DENIED: {reason}"),
                }
            }
            AuthorizedWorkspace::NotOnDisk => None,
        };
        if is_read_fs {
            return PreToolDecision::Allow;
        }
        let Some(raw_path) = raw_path else {
            return PreToolDecision::Allow;
        };

        if let Some((canon_ws, relative)) = authorized_ws {
            if let Some(deny) =
                check_intra_workspace_symlink(canon_ws.clone(), relative.clone()).await
            {
                return deny;
            }
            let (target, disk_info) = match self.resolve_and_stat(&canon_ws, &relative).await {
                Ok(pair) => pair,
                // Only pass through PathEscape so tool returns canonical PATH_ESCAPE_DENIED / SYMLINK_ESCAPE_DENIED.
                Err(FsError::PathEscape { .. }) => return PreToolDecision::Allow,
                // Fail closed on Io, PermissionDenied, or any unexpected filesystem error.
                Err(err) => {
                    return PreToolDecision::Deny {
                        code: err.code().into(),
                        reason: err.to_string(),
                    };
                }
            };
            let obs = self.observation(&exec.session_id, &target.target_key);
            return match FsWriteIntent::validate(
                &exec.name,
                raw_path,
                obs.as_ref(),
                disk_info.as_ref(),
            ) {
                Ok(()) => PreToolDecision::Allow,
                Err(e) => PreToolDecision::Deny {
                    code: e.code().into(),
                    reason: e.to_string(),
                },
            };
        }

        // Fallback when no on-disk workspace root is configured (e.g. mock plugin tests).
        let key = self.resolve_alias_key(&exec.session_id, raw_path);
        let obs = self.observation(&exec.session_id, &key);
        match (exec.name.as_str(), obs) {
            ("edit" | "patch", None) => PreToolDecision::Deny {
                code: "FS_NOT_OBSERVED".into(),
                reason: format!(
                    "FS_NOT_OBSERVED: must read '{}' before calling {}",
                    raw_path, exec.name
                ),
            },
            ("edit" | "patch", Some(FsObservation::Absent)) => PreToolDecision::Deny {
                code: "FS_NOT_FOUND".into(),
                reason: format!("FS_NOT_FOUND: '{}' was observed absent", raw_path),
            },
            ("write" | "edit" | "patch", Some(FsObservation::Present { version })) => {
                let target_path = PathBuf::from(&key);
                if target_path.is_absolute() {
                    let target = FsTarget {
                        target_key: key.clone(),
                        display_path: raw_path.to_string(),
                    };
                    match tokio::task::spawn_blocking(move || {
                        if !target_path.is_file() {
                            return Ok(None);
                        }
                        local_stat_target(&target)
                    })
                    .await
                    {
                        Ok(Ok(Some(info))) => {
                            if info.version != version {
                                return PreToolDecision::Deny {
                                    code: "FS_STALE_VERSION".into(),
                                    reason: format!(
                                        "FS_STALE_VERSION: '{}' changed on disk since last read; re-read before {}",
                                        raw_path, exec.name
                                    ),
                                };
                            }
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(err)) => {
                            return PreToolDecision::Deny {
                                code: err.code().into(),
                                reason: err.to_string(),
                            };
                        }
                        Err(err) => {
                            return PreToolDecision::Deny {
                                code: "FS_IO_ERROR".into(),
                                reason: format!("FS_IO_ERROR: stat task failed: {err}"),
                            };
                        }
                    }
                }
                PreToolDecision::Allow
            }
            ("write", None | Some(FsObservation::Absent)) => PreToolDecision::Allow,
            _ => PreToolDecision::Allow,
        }
    }
}

#[async_trait]
impl AroundExecuteMiddleware for FsObservationPolicy {
    async fn around(
        &self,
        exec: &ToolExecutionView,
        next: ToolExecuteNext<'_>,
    ) -> CoreResult<ToolResult> {
        let res = next().await;
        if !matches!(exec.name.as_str(), "read" | "write" | "edit" | "patch") {
            return res;
        }
        let raw_path = exec
            .arguments
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());

        match &res {
            Ok(tool_result) => {
                // Observe the complete, unspilled `output_json` BEFORE finalize_success
                // can spill large file reads into `SpillPreview`.
                let mut recorded = false;
                let mut resolved_key: Option<String> = None;
                if let Ok(val) = serde_json::from_str::<Value>(&tool_result.output_json) {
                    let resolved = val
                        .get("resolved")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());
                    let version = val
                        .get("fs_version")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(key) = resolved {
                        resolved_key = Some(key.to_string());
                    }
                    if let (Some(key), Some(ver)) = (resolved, version) {
                        self.record_present(&exec.session_id, key.to_string(), FsVersion::new(ver));
                        if let Some(raw) = raw_path {
                            self.record_alias(&exec.session_id, raw, key.to_string());
                        }
                        recorded = true;
                    }
                }
                if !recorded {
                    if let Some(raw) = raw_path {
                        if let AuthorizedWorkspace::Authorized(canon_ws, relative) = self
                            .resolve_authorized_workspace(&exec.session_id, None, raw)
                            .await
                        {
                            if let Ok((target, Some(info))) =
                                self.resolve_and_stat(&canon_ws, &relative).await
                            {
                                resolved_key = Some(target.target_key.clone());
                                self.record_present(
                                    &exec.session_id,
                                    target.target_key.clone(),
                                    info.version,
                                );
                                self.record_alias(&exec.session_id, raw, target.target_key);
                            }
                        }
                    }
                }
                if matches!(exec.name.as_str(), "write" | "edit" | "patch") {
                    let bus = self.event_bus.read().ok().and_then(|g| g.clone());
                    if let Some(bus) = bus {
                        let tenant_id = self
                            .inner
                            .read()
                            .ok()
                            .and_then(|g| g.get(&exec.session_id)?.tenant_id.clone())
                            .unwrap_or_else(|| "default".to_string());
                        let principal = session_tool_principal(&tenant_id, &exec.session_id);
                        let mutated_path = resolved_key
                            .or_else(|| raw_path.map(str::to_string))
                            .unwrap_or_default();
                        let _ = bus
                            .publish(EventEnvelope::new(
                                TOPIC_WORKSPACE_FILE_MUTATED,
                                agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
                                &principal,
                                json!({
                                    "session_id": exec.session_id,
                                    "tool": exec.name,
                                    "path": mutated_path,
                                    "raw_path": raw_path,
                                }),
                            ))
                            .await;
                    }
                }
            }
            Err(err) if exec.name == "read" => {
                let err_str = err.to_string();
                if err_str.contains("FS_NOT_FOUND") || err_str.contains("No such file") {
                    if let Some(raw) = raw_path {
                        if let AuthorizedWorkspace::Authorized(canon_ws, relative) = self
                            .resolve_authorized_workspace(&exec.session_id, None, raw)
                            .await
                        {
                            if let Ok(target) = self.resolve_target(&canon_ws, &relative).await {
                                self.record_absent(&exec.session_id, target.target_key.clone());
                                self.record_alias(&exec.session_id, raw, target.target_key);
                            }
                        }
                    }
                }
            }
            Err(_) => {}
        }

        res
    }
}

#[cfg(test)]
#[path = "fs_observation_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "fs_observation_roots_tests.rs"]
mod roots_tests;

#[path = "fs_observation_checkpoint.rs"]
mod checkpoint;
