//! Per-session `WorkspaceRootChanged` durable event emission, syntax validation,
//! effective workspace root projection, and host-default workspace switching.

use std::path::{Component, Path, PathBuf};

use agistack_core::agent::session::{SessionEventPayload, SessionMetaUpdate};
use agistack_core::ports::CoreResult;

use crate::session_actor::{HarnessEvent, HarnessRuntime};
use crate::session_ops::{normalize_tenant_id, WorkspaceReloadSummary};

const BLOCKED_SYSTEM_ROOTS: &[&str] = &[
    "/etc",
    "/private/etc",
    "/proc",
    "/sys",
    "/dev",
    "/boot",
    "/root",
    "/run",
    "/sbin",
    "/usr/sbin",
    "/var/run",
    "/private/var/run",
];

const BLOCKED_HOME_SUBDIRS: &[&str] = &[".ssh", ".gnupg", ".aws", ".kube"];

/// Validate session `workspace_root` metadata syntax and block sensitive system/credential roots.
///
/// Intentionally does NOT require `Path::is_dir()` at HTTP metadata create/update time so
/// synthetic test paths remain accepted until real tool execution validates directory existence.
pub fn validate_session_workspace_root_syntax(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("workspace_root cannot be empty".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c == '\0') {
        return Err("workspace_root contains invalid control characters".into());
    }
    let path = Path::new(trimmed);
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err("workspace_root cannot contain '..' path traversal".into());
        }
    }
    if path.is_absolute() && path.parent().is_none() {
        return Err("workspace_root cannot be filesystem root '/'".into());
    }
    for blocked in BLOCKED_SYSTEM_ROOTS {
        let blocked_path = Path::new(blocked);
        if path == blocked_path || path.starts_with(blocked_path) {
            return Err(format!(
                "workspace_root '{trimmed}' points into blocked system directory '{blocked}'"
            ));
        }
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let first_seg = Path::new(rest)
            .components()
            .next()
            .and_then(|c| c.as_os_str().to_str());
        if let Some(seg) = first_seg {
            if BLOCKED_HOME_SUBDIRS.contains(&seg) {
                return Err(format!(
                    "workspace_root '{trimmed}' points into blocked sensitive directory '~/{seg}'"
                ));
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for sub in BLOCKED_HOME_SUBDIRS {
            let blocked_home = home.join(sub);
            if path == blocked_home || path.starts_with(&blocked_home) {
                return Err(format!(
                    "workspace_root '{trimmed}' points into blocked sensitive directory '~/{sub}'"
                ));
            }
        }
    }
    Ok(trimmed.to_string())
}

impl HarnessRuntime {
    /// Append and persist `SessionEventPayload::WorkspaceRootChanged` idempotently while
    /// the caller ALREADY holds the per-session live turn lock from `acquire_live_slot`.
    pub(crate) async fn append_workspace_root_changed_locked(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        workspace_root: &str,
        now_ms: u64,
    ) -> CoreResult<()> {
        let trimmed = workspace_root.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let mut log = self.load_session(session_id).await?;
        if log.events().is_empty() {
            self.fs_observations
                .set_session_workspace(session_id, PathBuf::from(trimmed));
            return Ok(());
        }
        if log.fold_workspace_root(None) == Some(trimmed) {
            self.fs_observations
                .set_session_workspace(session_id, PathBuf::from(trimmed));
            return Ok(());
        }
        let ev = log.append(
            SessionEventPayload::WorkspaceRootChanged {
                workspace_root: trimmed.to_string(),
            },
            now_ms,
            None,
            vec![],
            "harness-v2",
            false,
        )?;
        match expected_tenant {
            Some(tenant) => {
                self.persistence
                    .append_events_for_tenant(session_id, tenant, std::slice::from_ref(&ev))
                    .await?;
            }
            None => {
                self.persistence
                    .append_events(session_id, std::slice::from_ref(&ev))
                    .await?;
            }
        }
        self.fs_observations
            .set_session_workspace(session_id, PathBuf::from(trimmed));
        let stamped_tenant = expected_tenant.map(normalize_tenant_id);
        self.broadcast_event(HarnessEvent::SessionEvent {
            session_id: session_id.to_string(),
            tenant_id: stamped_tenant,
            event: ev,
        });
        Ok(())
    }

    pub async fn update_session_meta(
        &self,
        session_id: &str,
        update: &SessionMetaUpdate,
    ) -> CoreResult<bool> {
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let Some(ws_root) = update
            .workspace_root
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return self
                .persistence
                .update_session_meta(session_id, update, now_ms)
                .await;
        };
        let (slot, _turn_guard) = self.acquire_live_slot(session_id).await;
        let updated = self
            .persistence
            .update_session_meta(session_id, update, now_ms)
            .await?;
        if !updated {
            if self
                .persistence
                .read_header(session_id)
                .await
                .ok()
                .flatten()
                .is_none()
            {
                self.evict_slot_if_current(session_id, &slot).await;
            }
            return Ok(false);
        }
        let owner_tenant = self
            .persistence
            .read_header(session_id)
            .await
            .ok()
            .flatten()
            .map(|h| h.tenant_id);
        self.append_workspace_root_changed_locked(
            session_id,
            owner_tenant.as_deref(),
            ws_root,
            now_ms,
        )
        .await?;
        Ok(true)
    }

    pub async fn update_session_meta_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        update: &SessionMetaUpdate,
    ) -> CoreResult<bool> {
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let Some(ws_root) = update
            .workspace_root
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return self
                .persistence
                .update_session_meta_for_tenant(session_id, expected_tenant, update, now_ms)
                .await;
        };
        let (slot, _turn_guard) = self.acquire_live_slot(session_id).await;
        let updated = self
            .persistence
            .update_session_meta_for_tenant(session_id, expected_tenant, update, now_ms)
            .await?;
        if !updated {
            if self
                .persistence
                .read_header(session_id)
                .await
                .ok()
                .flatten()
                .is_none()
            {
                self.evict_slot_if_current(session_id, &slot).await;
            }
            return Ok(false);
        }
        self.append_workspace_root_changed_locked(
            session_id,
            Some(expected_tenant),
            ws_root,
            now_ms,
        )
        .await?;
        Ok(true)
    }

    /// Return the current active host-default workspace root (updated live by `switch_workspace`).
    pub fn default_workspace_root(&self) -> Option<PathBuf> {
        self.default_workspace_roots
            .read()
            .ok()
            .and_then(|g| g.first().cloned())
    }

    /// Return the explicit session binding only. None means ordered dynamic roots.
    pub async fn pinned_workspace_root(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<Option<String>> {
        let header = self
            .verify_session_tenant(session_id, expected_tenant)
            .await?;
        let log = self.load_session(session_id).await?;
        Ok(log
            .fold_workspace_root(header.workspace_root.as_deref())
            .map(str::to_string))
    }

    /// Compute the effective workspace root for `session_id`:
    /// latest durable `WorkspaceRootChanged` > `SessionHeader.workspace_root` > dynamic `default_workspace_root`.
    pub async fn effective_workspace_root(&self, session_id: &str) -> CoreResult<Option<String>> {
        let log = self.load_session(session_id).await?;
        let header = self.persistence.read_header(session_id).await?;
        let header_ws = header.as_ref().and_then(|h| h.workspace_root.as_deref());
        Ok(log
            .fold_workspace_root(header_ws)
            .map(str::to_string)
            .or_else(|| {
                self.default_workspace_root()
                    .map(|p| p.to_string_lossy().into_owned())
            }))
    }

    /// Rebind host-default workspace root (`default_workspace_root` + `FsObservationPolicy`)
    /// to `new_root` live and log an audit record. Per-session `WorkspaceRootChanged` roots
    /// remain isolated; plugin extensions react via `TOPIC_WORKSPACE_SWITCHED`.
    pub fn switch_workspace(&self, new_root: &Path) -> WorkspaceReloadSummary {
        self.switch_workspace_roots(new_root, &[])
    }

    /// Provider loss must revoke the previous dynamic roots before any subsequent turn.
    pub fn clear_workspace_roots(&self) {
        if let Ok(mut guard) = self.default_workspace_roots.write() {
            guard.clear();
            self.fs_observations.set_default_workspace(None);
            self.fs_observations.invalidate_workspace_observations();
        }
    }

    /// Replace the primary and additional host-authorized roots atomically.
    /// Active turns keep their original ordered snapshot.
    pub fn switch_workspace_roots(
        &self,
        new_root: &Path,
        additional: &[PathBuf],
    ) -> WorkspaceReloadSummary {
        let mut roots = vec![new_root.to_path_buf()];
        roots.extend_from_slice(additional);
        if let Ok(mut guard) = self.default_workspace_roots.write() {
            if *guard != roots {
                self.fs_observations.invalidate_workspace_observations();
            }
            *guard = roots;
        }
        self.fs_observations
            .set_default_workspace(Some(new_root.to_path_buf()));
        self.audit.record(crate::audit_log::AuditRecordInput {
            kind: "workspace_switch".into(),
            session_id: None,
            agent_id: "runtime".into(),
            tool_name: "workspace_switch".into(),
            verdict: new_root.to_string_lossy().into_owned(),
            rationale: "Switched host default workspace root.".into(),
            latency_ms: 0,
            payload: serde_json::json!({
                "path": new_root.to_string_lossy(),
                "additional_roots": additional,
            }),
        });
        WorkspaceReloadSummary {
            skills_count: 0,
            workflows_count: 0,
            rules_count: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agistack_adapters_mem::InMemorySessionPersistence;
    use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
    use agistack_core::agent::session::{
        ContentBlock, DerivedModelMessage, EpochHeader, SessionEventPayload, SessionMetaUpdate,
        StopReason,
    };
    use async_trait::async_trait;

    use super::*;
    use crate::HarnessConfig;

    struct OneShotModel;

    #[async_trait]
    impl SurfaceModelPort for OneShotModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text { text: "ack".into() }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    #[test]
    fn validates_workspace_root_syntax_and_blocks_sensitive_roots() {
        assert_eq!(
            validate_session_workspace_root_syntax(" /ws/alpha ").unwrap(),
            "/ws/alpha"
        );
        assert!(validate_session_workspace_root_syntax("").is_err());
        assert!(validate_session_workspace_root_syntax("/").is_err());
        assert!(validate_session_workspace_root_syntax("/etc").is_err());
        assert!(validate_session_workspace_root_syntax("/etc/passwd").is_err());
        assert!(validate_session_workspace_root_syntax("/proc/self").is_err());
        assert!(validate_session_workspace_root_syntax("/ws/../etc").is_err());
        assert!(validate_session_workspace_root_syntax("/ws/\0bad").is_err());
        assert!(validate_session_workspace_root_syntax("~/.ssh").is_err());
        assert!(validate_session_workspace_root_syntax("~/.aws/credentials").is_err());
        assert!(validate_session_workspace_root_syntax("~/.gnupg").is_err());
        assert!(validate_session_workspace_root_syntax("~/.kube").is_err());
    }

    #[tokio::test]
    async fn workspace_root_event_at_seq_0_preserves_system_message_and_idempotent_updates() {
        let store = Arc::new(InMemorySessionPersistence::new());
        let rt = HarnessRuntime::new(
            HarnessConfig::default(),
            Arc::clone(&store) as _,
            Arc::new(OneShotModel),
        );

        let created = rt
            .create_session_header_if_absent_for_tenant(
                "s-ws-1",
                "tenant-a",
                Some("Test".into()),
                None,
                Some("/ws/alpha".into()),
            )
            .await
            .unwrap();
        assert!(created);

        // Newly created session keeps events empty (so empty-parent fork still returns 409)
        // while effective_workspace_root immediately resolves from SessionHeader.
        let events_before = rt.load_session("s-ws-1").await.unwrap();
        assert_eq!(events_before.next_seq(), 0);
        assert_eq!(
            rt.effective_workspace_root("s-ws-1")
                .await
                .unwrap()
                .as_deref(),
            Some("/ws/alpha")
        );

        // Turn 1 writes leading SystemMessage at seq 0 (nodes[0]) AND durable WorkspaceRootChanged at seq 1!
        let outcome = rt.send_message("s-ws-1", "hello", None).await.unwrap();
        assert_eq!(outcome.final_text.as_deref(), Some("ack"));

        let after_turn = rt.load_session("s-ws-1").await.unwrap();
        let first_node_seq = after_turn.surface().nodes()[0];
        assert!(matches!(
            after_turn.event(first_node_seq).unwrap().payload,
            SessionEventPayload::SystemMessage { .. }
        ));
        assert_eq!(after_turn.fold_workspace_root(None), Some("/ws/alpha"));

        // Idempotent metadata update with same workspace_root appends zero duplicate events.
        let count_before = after_turn.next_seq();
        let updated_same = rt
            .update_session_meta_for_tenant(
                "s-ws-1",
                "tenant-a",
                &SessionMetaUpdate {
                    workspace_root: Some("/ws/alpha".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(updated_same);
        assert_eq!(
            rt.load_session("s-ws-1").await.unwrap().next_seq(),
            count_before
        );

        // Updating to /ws/beta appends one new WorkspaceRootChanged event and updates projection.
        let updated_new = rt
            .update_session_meta_for_tenant(
                "s-ws-1",
                "tenant-a",
                &SessionMetaUpdate {
                    workspace_root: Some("/ws/beta".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(updated_new);
        let after_update = rt.load_session("s-ws-1").await.unwrap();
        assert_eq!(after_update.next_seq(), count_before + 1);
        assert_eq!(after_update.fold_workspace_root(None), Some("/ws/beta"));
        assert_eq!(
            rt.effective_workspace_root("s-ws-1")
                .await
                .unwrap()
                .as_deref(),
            Some("/ws/beta")
        );
    }

    #[tokio::test]
    async fn switch_workspace_updates_default_workspace_for_sessions_without_explicit_root_while_isolating_explicit_sessions(
    ) {
        let ws1 = tempfile::tempdir().unwrap();
        let ws2 = tempfile::tempdir().unwrap();
        let ws_a = tempfile::tempdir().unwrap();

        let store = Arc::new(InMemorySessionPersistence::new());
        let cfg = HarnessConfig {
            default_workspace_root: Some(ws1.path().to_path_buf()),
            ..HarnessConfig::default()
        };
        let rt = HarnessRuntime::new(cfg, Arc::clone(&store) as _, Arc::new(OneShotModel));

        rt.create_session_header_if_absent_for_tenant(
            "sess-a",
            "default",
            None,
            None,
            Some(ws_a.path().to_string_lossy().into_owned()),
        )
        .await
        .unwrap();
        rt.create_session_header_if_absent_for_tenant("sess-b", "default", None, None, None)
            .await
            .unwrap();

        let primary = ws1.path().canonicalize().unwrap();
        assert_eq!(
            rt.default_workspace_root().as_deref(),
            Some(primary.as_path())
        );
        assert_eq!(
            rt.effective_workspace_root("sess-b")
                .await
                .unwrap()
                .as_deref(),
            Some(primary.to_string_lossy().as_ref())
        );

        rt.switch_workspace(ws2.path());

        assert_eq!(rt.default_workspace_root().as_deref(), Some(ws2.path()));
        assert_eq!(
            rt.effective_workspace_root("sess-b")
                .await
                .unwrap()
                .as_deref(),
            Some(ws2.path().to_string_lossy().as_ref())
        );
        assert_eq!(
            rt.effective_workspace_root("sess-a")
                .await
                .unwrap()
                .as_deref(),
            Some(ws_a.path().to_string_lossy().as_ref())
        );
    }
}
