//! Desktop operations always obtain a fresh binding from the named provider.
//! Lifecycle and workspace events can invalidate a read but cannot grant roots.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use agistack_dev_workspace_contracts::{
    RevertFileRequest, ReviewRequest, ReviewResponse, WorkspaceSnapshot, DEV_WORKSPACE_PLUGIN_ID,
    TOPIC_WORKSPACE_CHANGES, TOPIC_WORKSPACE_RELOAD, TOPIC_WORKSPACE_REVERT,
    TOPIC_WORKSPACE_SNAPSHOT, TOPIC_WORKSPACE_SWITCHED,
};
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpRequest, PluginHttpResponse, PrincipalContext, RuntimeError,
    RuntimeResult, ScopedHostApi,
};
use async_trait::async_trait;
use serde_json::json;

const ACTIVATED: &str = "host.plugin.activated";
const DEACTIVATED: &str = "host.plugin.deactivated";

/// Only for a profile whose root is fixed at boot. The adapter independently
/// validates the profile, the caller and the current route grant.
#[async_trait]
pub trait FixedWorkspaceReview: Send + Sync {
    async fn review(
        &self,
        host: &ScopedHostApi,
        principal: &PrincipalContext,
        file: Option<RevertFileRequest>,
    ) -> ReviewResponse;
}

pub(super) fn register(
    host: &ScopedHostApi,
    fixed: Arc<dyn FixedWorkspaceReview>,
) -> RuntimeResult<()> {
    let generation = Arc::new(AtomicU64::new(0));
    let desktop = matches!(host.runtime_profile(), "desktop" | "test");
    if desktop {
        for topic in [
            TOPIC_WORKSPACE_SWITCHED,
            TOPIC_WORKSPACE_RELOAD,
            ACTIVATED,
            DEACTIVATED,
        ] {
            let generation = generation.clone();
            host.events_subscribe(
                topic,
                "*",
                Arc::new(move |env| {
                    let invalidate = match topic {
                        ACTIVATED | DEACTIVATED => {
                            env.source_plugin == "host"
                                && env.payload["plugin_id"] == DEV_WORKSPACE_PLUGIN_ID
                        }
                        _ => {
                            env.source_plugin == DEV_WORKSPACE_PLUGIN_ID
                                && env.caller_superadmin
                                && env.tenant_id == "default"
                        }
                    };
                    if invalidate {
                        generation.fetch_add(1, Ordering::AcqRel);
                    }
                    Box::pin(async {})
                }),
            )?;
        }
    }
    for (method, path, write) in [("GET", "/changes", false), ("POST", "/revert", true)] {
        let fixed = fixed.clone();
        let scoped = host.clone();
        let generation = generation.clone();
        host.routes_register(
            method,
            path,
            route_handler(move |req: PluginHttpRequest| {
                let fixed = fixed.clone();
                let scoped = scoped.clone();
                let generation = generation.clone();
                async move {
                    let principal = &req.principal;
                    let permission = if write {
                        "agistack.deliverables:write"
                    } else {
                        "agistack.deliverables:read"
                    };
                    if !principal.is_platform_superadmin()
                        || (desktop && principal.tenant_id != "default")
                        || scoped
                            .check_principal_permission(principal, permission)
                            .is_err()
                        || scoped
                            .require_capability(
                                &principal.tenant_id,
                                &format!("route:register:{path}"),
                            )
                            .is_err()
                    {
                        return respond(ReviewResponse::Forbidden);
                    }
                    let file = if write {
                        match req.json_body::<RevertFileRequest>() {
                            Ok(body) if body.revision.is_none() || body.file_version.is_none() => {
                                return respond(ReviewResponse::Conflict)
                            }
                            Ok(body) => Some(body),
                            Err(e) => return PluginHttpResponse::error(400, e),
                        }
                    } else {
                        None
                    };
                    let result = if desktop {
                        match directed(
                            &scoped,
                            principal,
                            req.query_param("session_id"),
                            file,
                            &generation,
                        )
                        .await
                        {
                            Ok(result) => result,
                            Err(RuntimeError::PermissionDenied { .. }) => ReviewResponse::Forbidden,
                            Err(_) => ReviewResponse::Unavailable,
                        }
                    } else {
                        fixed.review(&scoped, principal, file).await
                    };
                    respond(result)
                }
            }),
        )?;
    }
    Ok(())
}

async fn directed(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    session_id: Option<&str>,
    file: Option<RevertFileRequest>,
    generation: &AtomicU64,
) -> RuntimeResult<ReviewResponse> {
    let before = generation.load(Ordering::Acquire);
    let raw = host
        .events_request_to(
            principal,
            DEV_WORKSPACE_PLUGIN_ID,
            TOPIC_WORKSPACE_SNAPSHOT,
            json!({}),
        )
        .await?;
    let snapshot: WorkspaceSnapshot = serde_json::from_value(raw)
        .map_err(|_| RuntimeError::Other("invalid workspace snapshot".into()))?;
    if snapshot.workspace_id.is_empty()
        || snapshot.revision == 0
        || !snapshot.roots.contains(&snapshot.root)
    {
        return Ok(ReviewResponse::Unavailable);
    }
    if before != generation.load(Ordering::Acquire)
        || file
            .as_ref()
            .is_some_and(|f| f.revision != Some(snapshot.revision))
    {
        return Ok(ReviewResponse::Conflict);
    }
    let write = file.is_some();
    let topic = if write {
        TOPIC_WORKSPACE_REVERT
    } else {
        TOPIC_WORKSPACE_CHANGES
    };
    let response = host
        .events_request_to(
            principal,
            DEV_WORKSPACE_PLUGIN_ID,
            topic,
            json!(ReviewRequest {
                session_id: session_id.map(str::to_owned),
                snapshot,
                file
            }),
        )
        .await?;
    if !write && before != generation.load(Ordering::Acquire) {
        return Ok(ReviewResponse::Conflict);
    }
    serde_json::from_value(response)
        .map_err(|_| RuntimeError::Other("invalid workspace response".into()))
}

fn respond(result: ReviewResponse) -> PluginHttpResponse {
    match result {
        ReviewResponse::Changes(items) => PluginHttpResponse::ok_json(&items),
        ReviewResponse::Reverted { path, reverted } => {
            PluginHttpResponse::ok_json(&json!({"path":path,"reverted":reverted}))
        }
        ReviewResponse::Conflict => {
            PluginHttpResponse::error(409, "workspace or file changed; refresh the review")
        }
        ReviewResponse::InvalidPath => {
            PluginHttpResponse::error(400, "invalid workspace file or folder")
        }
        ReviewResponse::Forbidden => {
            PluginHttpResponse::error(403, "workspace review requires platform authorization")
        }
        ReviewResponse::Unavailable => PluginHttpResponse::error(503, "workspace unavailable"),
    }
}
