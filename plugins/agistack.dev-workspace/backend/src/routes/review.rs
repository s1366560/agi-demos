//! The workspace provider alone resolves a review request to mounted paths.
use std::sync::Arc;

use super::WorkspaceRoutes;
use crate::{WorkspaceChangesService, WorkspaceFolderPort};
use agistack_deliverables_contracts::DELIVERABLES_PLUGIN_ID;
use agistack_dev_workspace_contracts::{
    ReviewRequest, ReviewResponse, TOPIC_WORKSPACE_CHANGES, TOPIC_WORKSPACE_REVERT,
};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeResult, ScopedHostApi};
use serde_json::json;

impl<P: WorkspaceFolderPort> WorkspaceRoutes<P> {
    pub(super) fn bind_review(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        for topic in [TOPIC_WORKSPACE_CHANGES, TOPIC_WORKSPACE_REVERT] {
            let scoped = host.clone();
            let provider = self.clone();
            host.events_handle(
                topic,
                Arc::new(move |env| {
                    let provider = provider.clone();
                    let host = scoped.clone();
                    Box::pin(async move {
                        if env.source_plugin != DELIVERABLES_PLUGIN_ID
                            || !env.caller_superadmin
                            || env.tenant_id != "default"
                        {
                            return Ok(json!(ReviewResponse::Forbidden));
                        }
                        let principal = env.to_principal();
                        let Ok(request) = serde_json::from_value::<ReviewRequest>(env.payload)
                        else {
                            return Ok(json!(ReviewResponse::InvalidPath));
                        };
                        if request.file.is_some() != (topic == TOPIC_WORKSPACE_REVERT) {
                            return Ok(json!(ReviewResponse::Forbidden));
                        }
                        // Resolve the session before acquiring the registry lock.
                        let selected = if let Some(sid) = &request.session_id {
                            let roots = match provider.state.read() {
                                Ok(state) => state.active_roots(),
                                Err(_) => return Ok(json!(ReviewResponse::Unavailable)),
                            };
                            match crate::workspace_sync::session_roots::<P>(
                                &host, roots, &principal, sid, false,
                            )
                            .await
                            {
                                Ok(paths) => Some(paths),
                                Err(_) => return Ok(json!(ReviewResponse::Forbidden)),
                            }
                        } else {
                            None
                        };
                        // A switch may be publishing notifications. Do not wait on
                        // its lock from a callback that could itself block publication.
                        // Read-only change reviews share the lock so parallel session
                        // reads succeed unless a workspace mutation or revert holds it.
                        let (read_guard, write_guard) = if request.file.is_some() {
                            let Ok(guard) = provider.mutations.clone().try_write_owned() else {
                                return Ok(json!(ReviewResponse::Conflict));
                            };
                            (None, Some(guard))
                        } else {
                            let Ok(guard) = provider.mutations.clone().try_read_owned() else {
                                return Ok(json!(ReviewResponse::Conflict));
                            };
                            (Some(guard), None)
                        };
                        let result = tokio::task::spawn_blocking(move || {
                            let (_read, _write) = (read_guard, write_guard);
                            provider.review_current(&host, &principal, topic, request, selected)
                        })
                        .await
                        .unwrap_or(ReviewResponse::Unavailable);
                        Ok(json!(result))
                    })
                }),
            )?;
        }
        Ok(())
    }

    fn review_current(
        &self,
        host: &ScopedHostApi,
        principal: &PrincipalContext,
        topic: &str,
        request: ReviewRequest,
        selected: Option<Vec<std::path::PathBuf>>,
    ) -> ReviewResponse {
        let (mut current, mut roots) = match self.state.read() {
            Ok(state) => (state.snapshot(), state.active_roots()),
            Err(_) => return ReviewResponse::Unavailable,
        };
        if current != request.snapshot {
            return ReviewResponse::Conflict;
        }
        if let (Some(sid), Some(selected)) = (&request.session_id, selected) {
            roots = selected;
            current.roots = roots
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let Some(root) = current.roots.first() else {
                return ReviewResponse::Forbidden;
            };
            current.root = root.clone();
            current.workspace_id = format!("session/{sid}");
        }
        let capability = format!("event:handle:{topic}");
        let permission = if request.file.is_some() {
            "agistack.dev-workspace:write"
        } else {
            "agistack.dev-workspace:read"
        };
        WorkspaceChangesService::from_snapshot(current).review(request.file.as_ref(), || {
            (request.file.is_none() || host.is_current())
                && host
                    .require_capability(&principal.tenant_id, &capability)
                    .is_ok()
                && host
                    .check_principal_permission(principal, permission)
                    .is_ok()
                && roots.iter().all(|r| P::mounted(r).is_ok())
        })
    }
}
