//! HTTP route handlers for `/api/v1/p/agistack.cua/*`.
use std::sync::Arc;

use agistack_adapters_cua::DshCuaEngine;
use agistack_cua_contracts::{
    CuaApplicationIdRequest, CuaPermissionActionRequest, SetSystemInputBlockedRequest,
};
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpResponse, RuntimeResult, ScopedHostApi,
};
use serde_json::{json, Value};

fn err_resp(status: u16, code: &str, message: &str) -> PluginHttpResponse {
    PluginHttpResponse::json(status, &json!({ "error": code, "message": message }))
}

pub(crate) fn register_routes(
    host: &ScopedHostApi,
    engine: Arc<DshCuaEngine>,
) -> RuntimeResult<()> {
    {
        let eng = Arc::clone(&engine);
        host.routes_register(
            "GET",
            "/status",
            route_handler(move |_| {
                let eng = Arc::clone(&eng);
                async move { PluginHttpResponse::ok_json(&eng.status().await) }
            }),
        )?;
    }
    {
        let eng = Arc::clone(&engine);
        host.routes_register(
            "GET",
            "/access/system",
            route_handler(move |_| {
                let eng = Arc::clone(&eng);
                async move {
                    match eng.system_status().await {
                        Ok(state) => PluginHttpResponse::ok_json(&state),
                        Err(err) => err_resp(503, err.code, &err.message),
                    }
                }
            }),
        )?;
    }
    {
        let eng = Arc::clone(&engine);
        host.routes_register(
            "GET",
            "/access/applications",
            route_handler(move |_| {
                let eng = Arc::clone(&eng);
                async move { PluginHttpResponse::ok_json(&eng.applications()) }
            }),
        )?;
    }
    {
        let eng = Arc::clone(&engine);
        host.routes_register(
            "GET",
            "/access/icons",
            route_handler(move |_| {
                let eng = Arc::clone(&eng);
                async move { PluginHttpResponse::ok_json(&eng.application_icons().await) }
            }),
        )?;
    }
    {
        let eng = Arc::clone(&engine);
        host.routes_register(
            "GET",
            "/access/system-input",
            route_handler(move |_| {
                let eng = Arc::clone(&eng);
                async move { PluginHttpResponse::ok_json(&eng.system_input_config()) }
            }),
        )?;
    }
    {
        let eng = Arc::clone(&engine);
        host.routes_register(
            "POST",
            "/access/system-input",
            route_handler(move |req| {
                let eng = Arc::clone(&eng);
                async move {
                    let parsed: SetSystemInputBlockedRequest =
                        match serde_json::from_slice(&req.body) {
                            Ok(v) => v,
                            Err(e) => {
                                return err_resp(400, "INVALID_BODY", &e.to_string());
                            }
                        };
                    match eng.set_system_input_blocked(parsed.blocked) {
                        Ok(cfg) => PluginHttpResponse::ok_json(&cfg),
                        Err(err) => err_resp(409, err.code, &err.message),
                    }
                }
            }),
        )?;
    }
    {
        let eng = Arc::clone(&engine);
        host.routes_register(
            "POST",
            "/access/request-permission",
            route_handler(move |req| {
                let eng = Arc::clone(&eng);
                async move {
                    let parsed: CuaPermissionActionRequest = match serde_json::from_slice(&req.body)
                    {
                        Ok(v) => v,
                        Err(e) => {
                            return err_resp(400, "INVALID_BODY", &e.to_string());
                        }
                    };
                    let locale = parsed.locale.as_deref().unwrap_or("en");
                    match eng.request_permission(parsed.permission, locale).await {
                        Ok(state) => PluginHttpResponse::ok_json(&state),
                        Err(err) => err_resp(500, err.code, &err.message),
                    }
                }
            }),
        )?;
    }
    {
        let eng = Arc::clone(&engine);
        host.routes_register(
            "POST",
            "/access/open-settings",
            route_handler(move |req| {
                let eng = Arc::clone(&eng);
                async move {
                    let parsed: CuaPermissionActionRequest = match serde_json::from_slice(&req.body)
                    {
                        Ok(v) => v,
                        Err(e) => {
                            return err_resp(400, "INVALID_BODY", &e.to_string());
                        }
                    };
                    let locale = parsed.locale.as_deref().unwrap_or("en");
                    match eng.open_settings(parsed.permission, locale).await {
                        Ok(()) => PluginHttpResponse::ok_json(&json!({ "opened": true })),
                        Err(err) => err_resp(500, err.code, &err.message),
                    }
                }
            }),
        )?;
    }
    {
        let eng = Arc::clone(&engine);
        host.routes_register(
            "POST",
            "/access/revoke",
            route_handler(move |req| {
                let eng = Arc::clone(&eng);
                async move {
                    let parsed: CuaApplicationIdRequest = match serde_json::from_slice(&req.body) {
                        Ok(v) => v,
                        Err(e) => {
                            return err_resp(400, "INVALID_BODY", &e.to_string());
                        }
                    };
                    match eng.revoke(&parsed.id) {
                        Ok(revoked) => PluginHttpResponse::ok_json(
                            &json!({ "revoked": revoked, "id": parsed.id }),
                        ),
                        Err(err) => err_resp(500, err.code, &err.message),
                    }
                }
            }),
        )?;
    }
    {
        let eng = Arc::clone(&engine);
        host.routes_register(
            "POST",
            "/access/retry-approval",
            route_handler(move |req| {
                let eng = Arc::clone(&eng);
                async move {
                    let parsed: CuaApplicationIdRequest = match serde_json::from_slice(&req.body) {
                        Ok(v) => v,
                        Err(e) => {
                            return err_resp(400, "INVALID_BODY", &e.to_string());
                        }
                    };
                    match eng.retry_approval(&parsed.id) {
                        Ok(cleared) => PluginHttpResponse::ok_json(
                            &json!({ "cleared": cleared, "id": parsed.id }),
                        ),
                        Err(err) => err_resp(500, err.code, &err.message),
                    }
                }
            }),
        )?;
    }
    {
        let eng = Arc::clone(&engine);
        host.routes_register(
            "POST",
            "/reset",
            route_handler(move |req| {
                let eng = Arc::clone(&eng);
                async move {
                    let body: Value =
                        serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
                    let session_id = body
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or("default");
                    match eng.reset_session(session_id).await {
                        Ok(res) => PluginHttpResponse::ok_json(&res),
                        Err(err) => err_resp(500, err.code, &err.message),
                    }
                }
            }),
        )?;
    }
    Ok(())
}
