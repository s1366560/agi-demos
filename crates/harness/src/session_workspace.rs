//! Per-session `WorkspaceRootChanged` durable event emission, syntax validation,
//! effective workspace root projection, and host-default workspace switching.

use std::path::{Path, PathBuf};

use agistack_core::agent::session::{
    SessionEventPayload, SessionMetaUpdate, SessionWorkspaceBinding,
};
use agistack_core::ports::{CoreError, CoreResult};

use crate::session_actor::{HarnessEvent, HarnessRuntime};
use crate::session_ops::{normalize_tenant_id, WorkspaceReloadSummary};

pub use agistack_workspace_policy::dev_workspace_fs::validate_session_workspace_root_syntax;

/// An initial host root does not grant access to desktop session bindings.
/// Only a versioned snapshot from the workspace provider activates them.
#[derive(Default)]
pub(crate) struct WorkspaceMounts {
    roots: Vec<PathBuf>,
    provider_active: bool,
}

impl WorkspaceMounts {
    pub(crate) fn startup(root: Option<&Path>) -> Self {
        Self {
            roots: root.into_iter().map(Path::to_path_buf).collect(),
            provider_active: false,
        }
    }
}

impl HarnessRuntime {
    /// Resolve the complete binding before recording user input or invoking a model.
    /// The first root mirrors the legacy header and durable root event.
    pub(crate) async fn resolve_turn_workspace(
        &self,
        tenant: &str,
        pinned: Option<&str>,
        binding: Option<&SessionWorkspaceBinding>,
    ) -> CoreResult<Vec<PathBuf>> {
        if let Some(binding) = binding {
            if binding.is_no_workspace() && pinned.is_none() {
                return Ok(Vec::new());
            }
            if tenant != "default"
                || !self
                    .workspace_mounts
                    .read()
                    .is_ok_and(|m| m.provider_active)
                || binding.folders.first().map(|f| f.path.as_str()) != pinned
            {
                return Err(CoreError::Tool("session workspace unavailable".into()));
            }
            let binding = binding.clone();
            return tokio::task::spawn_blocking(move || {
                agistack_workspace_policy::bound_workspace_roots(&binding).map_err(CoreError::Tool)
            })
            .await
            .map_err(|e| CoreError::Tool(format!("workspace verification failed: {e}")))?;
        }
        if let Some(path) = pinned {
            return Ok(vec![PathBuf::from(path)]);
        }
        self.workspace_mounts
            .read()
            .map_err(|_| CoreError::Tool("workspace registry unavailable".into()))
            .map(|mounts| mounts.roots.clone())
    }

    pub(crate) fn observe_session_workspace(
        &self,
        sid: &str,
        root: &str,
        binding: Option<&SessionWorkspaceBinding>,
    ) {
        if let Some(selection) = binding {
            self.fs_observations.set_session_workspaces(
                sid,
                selection
                    .folders
                    .iter()
                    .map(|folder| PathBuf::from(&folder.path))
                    .collect(),
            );
        } else {
            self.fs_observations.set_session_workspace(sid, root.into());
        }
    }

    async fn require_legacy_workspace(&self, session_id: &str) -> CoreResult<()> {
        if self
            .persistence
            .read_header(session_id)
            .await?
            .is_some_and(|h| h.workspace_binding.is_some())
        {
            return Err(CoreError::Plan(
                "the session workspace is fixed at creation".into(),
            ));
        }
        Ok(())
    }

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
        self.require_legacy_workspace(session_id).await?;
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
        self.require_legacy_workspace(session_id).await?;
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
        self.workspace_mounts
            .read()
            .ok()
            .and_then(|g| g.roots.first().cloned())
    }

    /// Return the explicit session binding only. None means ordered dynamic roots.
    pub async fn pinned_workspace_root(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<Option<String>> {
        self.pinned_workspace(session_id, expected_tenant)
            .await
            .map(|(root, _)| root)
    }

    pub async fn pinned_workspace(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<(Option<String>, Option<SessionWorkspaceBinding>)> {
        let header = self
            .verify_session_tenant(session_id, expected_tenant)
            .await?;
        if let Some(binding) = &header.workspace_binding {
            if binding.is_no_workspace()
                && header.workspace_root.is_none()
                && !header.visibility.is_public()
            {
                return Ok((None, header.workspace_binding));
            }
            if binding.folders.is_empty()
                || binding.folders.first().map(|f| &f.path) != header.workspace_root.as_ref()
            {
                return Err(CoreError::Storage(
                    "invalid session workspace binding".into(),
                ));
            }
            return Ok((header.workspace_root, header.workspace_binding));
        }
        let log = self.load_session(session_id).await?;
        Ok((
            log.fold_workspace_root(header.workspace_root.as_deref())
                .map(str::to_string),
            None,
        ))
    }

    /// Compute the effective workspace root for `session_id`:
    /// latest durable `WorkspaceRootChanged` > `SessionHeader.workspace_root` > dynamic `default_workspace_root`.
    pub async fn effective_workspace_root(&self, session_id: &str) -> CoreResult<Option<String>> {
        let log = self.load_session(session_id).await?;
        let header = self.persistence.read_header(session_id).await?;
        if header
            .as_ref()
            .and_then(|h| h.workspace_binding.as_ref())
            .is_some_and(SessionWorkspaceBinding::is_no_workspace)
        {
            return Ok(None);
        }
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
        if let Ok(mut guard) = self.workspace_mounts.write() {
            *guard = WorkspaceMounts::default();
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
        self.apply_workspace_snapshot(new_root, additional, 0)
    }

    pub fn apply_workspace_snapshot(
        &self,
        new_root: &Path,
        additional: &[PathBuf],
        revision: u32,
    ) -> WorkspaceReloadSummary {
        let mut roots = vec![new_root.to_path_buf()];
        roots.extend_from_slice(additional);
        if let Ok(mut guard) = self.workspace_mounts.write() {
            if guard.roots != roots {
                self.fs_observations.invalidate_workspace_observations();
            }
            *guard = WorkspaceMounts {
                roots,
                provider_active: revision > 0,
            };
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

    #[tokio::test]
    async fn private_agent_binding_is_atomic_and_cannot_be_replaced_or_dropped() {
        use agistack_core::agent::session::SessionWorkspaceFolder;
        let first = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let root = first.path().canonicalize().unwrap();
        let binding = SessionWorkspaceBinding {
            workspace_id: "selected".into(),
            revision: 5,
            folders: vec![SessionWorkspaceFolder {
                source_root: root.display().to_string(),
                path: root.display().to_string(),
                branch: None,
                head: None,
            }],
        };
        let rt = HarnessRuntime::new(
            HarnessConfig::default(),
            Arc::new(InMemorySessionPersistence::new()),
            Arc::new(OneShotModel),
        );
        rt.apply_workspace_snapshot(other.path(), &[], 6);
        for _ in 0..2 {
            rt.open_private_session_with_workspace(
                "private",
                "default",
                "bridge",
                "user",
                None,
                Some(binding.clone()),
            )
            .await
            .unwrap();
        }
        assert_eq!(
            rt.pinned_workspace("private", "default").await.unwrap().1,
            Some(binding.clone())
        );
        assert!(rt
            .open_private_session("private", "default", "bridge", "user")
            .await
            .is_err());
        let mut changed = binding.clone();
        changed.workspace_id = "other".into();
        assert!(rt
            .open_private_session_with_workspace(
                "private",
                "default",
                "bridge",
                "user",
                None,
                Some(changed)
            )
            .await
            .is_err());
        assert!(rt
            .open_private_session_with_workspace(
                "different",
                "tenant-b",
                "bridge",
                "user",
                None,
                Some(binding)
            )
            .await
            .is_err());
    }

    #[tokio::test]
    async fn managed_private_agent_keeps_authorized_root_without_a_desktop_registry() {
        let parent = tempfile::tempdir().unwrap();
        let alternate = tempfile::tempdir().unwrap();
        let authorized = parent.path().canonicalize().unwrap().display().to_string();
        let other = alternate
            .path()
            .canonicalize()
            .unwrap()
            .display()
            .to_string();
        let rt = HarnessRuntime::new(
            HarnessConfig::default(),
            Arc::new(InMemorySessionPersistence::new()),
            Arc::new(OneShotModel),
        );
        for _ in 0..2 {
            rt.open_private_session_with_workspace(
                "private",
                "team",
                "bridge",
                "user",
                Some(&authorized),
                None,
            )
            .await
            .unwrap();
        }
        rt.apply_workspace_snapshot(alternate.path(), &[], 1);
        assert_eq!(
            rt.pinned_workspace("private", "team").await.unwrap(),
            (Some(authorized), None)
        );
        for root in [Some(other.as_str()), None] {
            assert!(rt
                .open_private_session_with_workspace(
                    "private", "team", "bridge", "user", root, None
                )
                .await
                .is_err());
        }
    }

    #[tokio::test]
    async fn workspace_binding_stays_fixed_across_turns_and_child_sessions() {
        use crate::subagent_tools::SubagentSpawnRequest;
        use agistack_core::agent::session::SessionWorkspaceFolder;
        use agistack_core::agent::subagent::SubagentMode;

        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let paths = [first.path(), second.path()].map(|p| p.canonicalize().unwrap());
        let binding = SessionWorkspaceBinding {
            workspace_id: "workspace".into(),
            revision: 9,
            folders: paths
                .iter()
                .map(|path| SessionWorkspaceFolder {
                    source_root: path.display().to_string(),
                    path: path.display().to_string(),
                    branch: None,
                    head: None,
                })
                .collect(),
        };
        let rt = HarnessRuntime::new(
            HarnessConfig::default(),
            Arc::new(InMemorySessionPersistence::new()),
            Arc::new(OneShotModel),
        )
        .into_arc();
        rt.apply_workspace_snapshot(&paths[0], &paths[1..], 9);
        assert!(rt
            .create_bound_session_if_absent("bound", "default", None, None, binding.clone())
            .await
            .unwrap());
        rt.send_message("bound", "first turn", None).await.unwrap();
        rt.apply_workspace_snapshot(other.path(), &[], 10);
        rt.send_message("bound", "second turn", None).await.unwrap();
        assert_eq!(
            rt.resolve_turn_workspace("default", paths[0].to_str(), Some(&binding))
                .await
                .unwrap(),
            paths
        );
        assert!(rt
            .update_session_meta(
                "bound",
                &SessionMetaUpdate {
                    workspace_root: Some(other.path().display().to_string()),
                    ..Default::default()
                }
            )
            .await
            .is_err());
        for mode in [SubagentMode::Spawn, SubagentMode::Fork] {
            let mut req = SubagentSpawnRequest::simple("bound", "child task", None, 1);
            req.mode = mode;
            let child = rt
                .spawn_subagent_managed(req, Some("default"))
                .await
                .unwrap();
            assert_eq!(
                rt.pinned_workspace(&child.child_session_id, "default")
                    .await
                    .unwrap()
                    .1
                    .as_ref(),
                Some(&binding)
            );
        }
        let before = rt.load_session("bound").await.unwrap().next_seq();
        rt.clear_workspace_roots();
        assert!(rt.send_message("bound", "revoked", None).await.is_err());
        rt.apply_workspace_snapshot(other.path(), &[], 11);
        drop(second);
        assert!(rt.send_message("bound", "missing", None).await.is_err());
        assert_eq!(rt.load_session("bound").await.unwrap().next_seq(), before);
    }
}
