//! Workflow run listing, cancellation, and tracked background run execution
//! isolated from `plugin.rs` to stay well under the 800 LoC file cap.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agistack_agent_runtime_contracts::authorize_session_via_bus;
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpResponse, RuntimeResult, ScopedHostApi,
};
use serde_json::json;

use crate::WorkflowService;

#[derive(Clone, Default)]
pub(crate) struct ActiveRunTracker {
    handles: Arc<Mutex<BTreeMap<String, tokio::task::AbortHandle>>>,
}

impl ActiveRunTracker {
    pub(crate) fn register(&self, run_id: String, handle: tokio::task::AbortHandle) {
        if let Ok(mut guard) = self.handles.lock() {
            guard.retain(|_, h| !h.is_finished());
            guard.insert(run_id, handle);
        }
    }

    pub(crate) fn remove(&self, run_id: &str) {
        if let Ok(mut guard) = self.handles.lock() {
            guard.remove(run_id);
        }
    }

    pub(crate) fn abort(&self, run_id: &str) -> bool {
        if let Ok(mut guard) = self.handles.lock() {
            if let Some(handle) = guard.remove(run_id) {
                handle.abort();
                return true;
            }
        }
        false
    }

    pub(crate) fn abort_all(&self) {
        if let Ok(mut guard) = self.handles.lock() {
            for (_, handle) in std::mem::take(&mut *guard) {
                handle.abort();
            }
        }
    }
}

pub(crate) fn register_run_routes(
    host: &ScopedHostApi,
    service: WorkflowService,
    tracker: ActiveRunTracker,
) -> RuntimeResult<()> {
    {
        let cleanup = tracker.clone();
        host.on_dispose_sync(move || cleanup.abort_all());
    }
    {
        let svc = service.clone();
        let h = host.clone();
        host.routes_register(
            "GET",
            "/runs",
            route_handler(move |req| {
                let s = svc.clone();
                let h = h.clone();
                async move {
                    let limit = req
                        .query_param("limit")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(50)
                        .clamp(1, 200);
                    let filter_session = req.query_param("session_id").map(str::to_string);
                    let runs = s.list_runs(limit);
                    let mut authorized = Vec::new();
                    for run in runs {
                        if filter_session
                            .as_deref()
                            .is_some_and(|sid| sid != run.session_id)
                        {
                            continue;
                        }
                        if req.principal.is_platform_superadmin()
                            || authorize_session_via_bus(&h, &req.principal, &run.session_id)
                                .await
                                .is_ok()
                        {
                            authorized.push(run);
                        }
                    }
                    PluginHttpResponse::ok_json(&authorized)
                        .with_header("Cache-Control", "no-store")
                }
            }),
        )?;
    }
    {
        let svc = service;
        let h = host.clone();
        host.routes_register(
            "POST",
            "/runs/{id}/cancel",
            route_handler(move |req| {
                let s = svc.clone();
                let h = h.clone();
                let tracker = tracker.clone();
                async move {
                    let run_id = req.param("id").unwrap_or("").to_string();
                    if run_id.trim().is_empty() {
                        return PluginHttpResponse::error(400, "run_id required");
                    }
                    let existing = s.list_runs(200).into_iter().find(|r| r.run_id == run_id);
                    let Some(run) = existing else {
                        if tracker.abort(&run_id) {
                            return PluginHttpResponse::ok_json(&json!({
                                "run_id": run_id,
                                "status": "cancelled",
                            }));
                        }
                        return PluginHttpResponse::error(404, "workflow run not found");
                    };
                    if !req.principal.is_platform_superadmin() {
                        if let Err(resp) =
                            authorize_session_via_bus(&h, &req.principal, &run.session_id).await
                        {
                            return resp;
                        }
                    }
                    let aborted_live = tracker.abort(&run_id);
                    match s.cancel_run(&run_id) {
                        Ok(Some(updated)) => PluginHttpResponse::ok_json(&updated),
                        Ok(None) if aborted_live => PluginHttpResponse::ok_json(&json!({
                            "run_id": run_id,
                            "status": "cancelled",
                        })),
                        Ok(None) => PluginHttpResponse::error(409, "workflow run already settled"),
                        Err(err) => PluginHttpResponse::error(503, err.to_string()),
                    }
                }
            }),
        )?;
    }
    Ok(())
}
