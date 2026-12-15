//! The workspace provider alone resolves a review request to mounted paths.
use super::*;
use agistack_deliverables_contracts::DELIVERABLES_PLUGIN_ID;
use agistack_dev_workspace::WorkspaceChangesService;
use agistack_dev_workspace_contracts::{
    ReviewRequest, ReviewResponse, WorkspaceSnapshot, TOPIC_WORKSPACE_CHANGES,
    TOPIC_WORKSPACE_REVERT,
};
use agistack_runtime::{EventHandleSpec, PrincipalContext};

const OPERATIONS: [(&str, &str); 2] = [
    (
        TOPIC_WORKSPACE_CHANGES,
        "Inspect the currently authorized workspace",
    ),
    (
        TOPIC_WORKSPACE_REVERT,
        "Revert a reviewed file in the active workspace",
    ),
];

pub(super) fn declare(manifest: &mut PluginManifestV2) {
    manifest
        .events
        .metadata_only_topics
        .push("workspace.*".into());
    for (topic, description) in OPERATIONS {
        manifest
            .permissions
            .required
            .push(format!("event:handle:{topic}"));
        manifest.events.handles.push(EventHandleSpec {
            topic: topic.into(),
            description: description.into(),
            input_schema: None,
            output_schema: None,
        });
    }
}

impl DevWorkspacePlugin {
    pub(super) fn bind_review(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        for (topic, _) in OPERATIONS {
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
                        // A switch may be publishing notifications. Do not wait on
                        // its lock from a callback that could itself block publication.
                        let Ok(serial) = provider.mutations.clone().try_lock_owned() else {
                            return Ok(json!(ReviewResponse::Conflict));
                        };
                        let result = tokio::task::spawn_blocking(move || {
                            let _serial = serial;
                            provider.review_current(&host, &principal, topic, request)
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
    ) -> ReviewResponse {
        let Ok(state) = self.state.read() else {
            return ReviewResponse::Unavailable;
        };
        let Ok(current) = serde_json::from_value::<WorkspaceSnapshot>(state.event_payload()) else {
            return ReviewResponse::Unavailable;
        };
        if current != request.snapshot {
            return ReviewResponse::Conflict;
        }
        let capability = format!("event:handle:{topic}");
        let permission = if request.file.is_some() {
            "agistack.dev-workspace:write"
        } else {
            "agistack.dev-workspace:read"
        };
        let roots = state.active_roots();
        WorkspaceChangesService::from_snapshot(current).review(request.file.as_ref(), || {
            host.require_capability(&principal.tenant_id, &capability)
                .is_ok()
                && host
                    .check_principal_permission(principal, permission)
                    .is_ok()
                && roots
                    .iter()
                    .all(|r| crate::plugins::dev_workspace_fs::validate_mounted_root(r).is_ok())
        })
    }
}
