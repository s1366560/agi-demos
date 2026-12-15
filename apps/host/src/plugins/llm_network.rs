//! Administration of model API DNS exceptions. Never accept a client-supplied
//! target, credential, address list or permission scope.
mod endpoints;
mod store;

use std::time::{Duration, Instant};

use super::{
    llm_and_tools::LLM_PLUGIN_ID, llm_catalog_dto::LlmRouteDeps,
    llm_catalog_routes::probe_error_http_status,
};
use agistack_contracts::llm::{
    LlmNetworkCheck, LlmNetworkPolicyDto, LlmNetworkResultDto, LlmNetworkUpdate,
};
use agistack_core::ports::CoreError;
use agistack_llm::{diagnose_network, probe_provider_models, LlmProviderConfig};
use agistack_runtime::{
    route_handler, PluginHttpRequest, PluginHttpResponse as Response, PluginManifestV2,
    PluginRouteSpec, PrincipalContext, RouteAuthMode, RuntimeResult, ScopedHostApi,
};
pub(super) use endpoints::bind_known_probe;
use endpoints::Targets;
pub(super) use store::NetworkSettings;

const POLICY: &str = "/network-policy";
const CHECK: &str = "/network-policy/check";
const ROUTES: [(&str, &str, &str); 3] = [
    ("GET", POLICY, "Inspect model network policy"),
    (
        "PUT",
        POLICY,
        "Grant or revoke a saved model endpoint's synthetic DNS permission",
    ),
    ("POST", CHECK, "Diagnose a saved model endpoint"),
];

pub(super) fn declare(manifest: &mut PluginManifestV2) {
    for path in [POLICY, CHECK] {
        manifest
            .permissions
            .required
            .push(format!("route:register:{path}"));
    }
    for (method, path, description) in ROUTES {
        let action = if method == "GET" { "read" } else { "configure" };
        manifest.routes.push(PluginRouteSpec {
            response_mode: Default::default(),
            method: method.into(),
            path: path.into(),
            auth: RouteAuthMode::Required,
            permission: Some(format!("{LLM_PLUGIN_ID}:{action}")),
            description: description.into(),
            request_schema: None,
            response_schema: None,
        });
    }
}

pub(super) fn register(host: &ScopedHostApi, deps: &LlmRouteDeps) -> RuntimeResult<()> {
    if !matches!(host.runtime_profile(), "desktop" | "cloud") {
        return Ok(());
    }
    for (method, path, _) in ROUTES {
        if host
            .require_capability("default", &format!("route:register:{path}"))
            .is_err()
        {
            continue;
        }
        let (api, router) = (host.clone(), deps.clone());
        host.routes_register(
            method,
            path,
            route_handler(move |req| {
                let (api, router) = (api.clone(), router.clone());
                async move {
                    handle(&api, &router, method, req)
                        .await
                        .unwrap_or_else(|e| e)
                }
            }),
        )?;
    }
    Ok(())
}

fn manager(profile: &str, p: &PrincipalContext) -> bool {
    match profile {
        "desktop" => {
            p.auth_method == "local_ipc"
                && p.tenant_id == "default"
                && p.user_id == "local-owner"
                && p.role == "owner"
        }
        "cloud" => p.auth_method == "jwt" && p.role == "superadmin",
        _ => false,
    }
}
fn can_manage(host: &ScopedHostApi, p: &PrincipalContext) -> bool {
    manager(host.runtime_profile(), p)
        && host
            .check_principal_permission(p, "agistack.llm-router:configure")
            .is_ok()
}

fn stale() -> Response {
    Response::error(409, "Model network policy or saved endpoint changed")
}
fn invalid() -> Response {
    Response::error(400, "Invalid model network request")
}

async fn handle(
    host: &ScopedHostApi,
    d: &LlmRouteDeps,
    method: &str,
    req: PluginHttpRequest,
) -> Result<Response, Response> {
    let profile = host.runtime_profile();
    let admin = can_manage(host, &req.principal);
    if !admin {
        if method != "GET" {
            return Err(Response::error(403, "Model network administrator required"));
        }
        return Ok(Response::ok_json(&LlmNetworkPolicyDto {
            profile: profile.into(),
            can_manage: false,
            revision: 0,
            managed: false,
            endpoints: vec![],
        }));
    }
    if !req.query.is_empty() {
        return Err(invalid());
    }
    let net = &d.network;
    if !net.available(host) {
        return Err(Response::error(503, "Network policy unavailable"));
    }
    match method {
        "GET" => {
            let targets = Targets::saved(host, d).await;
            Ok(Response::ok_json(&net.view(profile, targets).await))
        }
        "POST" => {
            let body: LlmNetworkCheck = req.json_body().map_err(|_| invalid())?;
            if !matches!(body.kind.as_str(), "dns" | "probe") {
                return Err(invalid());
            }
            let _permit = net.begin_check()?;
            let result = tokio::time::timeout(Duration::from_secs(20), check(host, d, &body))
                .await
                .map_err(|_| Response::error(504, "Model network check timed out"))??;
            tracing::info!(
                actor=%req.principal.user_id, endpoint=%result.endpoint_id,
                revision=result.revision,kind=%body.kind,status=%result.status,
                ms=result.latency_ms,diagnostic=%result.diagnostic_id,
                "model network check"
            );
            Ok(Response::ok_json(&result))
        }
        "PUT" => {
            let body: LlmNetworkUpdate = req.json_body().map_err(|_| invalid())?;
            if net.revision().await != body.revision {
                return Err(stale());
            }
            let grant = if body.enabled {
                if !body.confirmed {
                    return Err(invalid());
                }
                if net.managed() {
                    return Err(Response::error(403, "Network policy managed by deployment"));
                }
                let _permit = net.begin_check()?;
                let target = Targets::saved(host, d).await.take(&body.endpoint_id)?;
                if !target.eligible()
                    || diagnose_network(&target.base_url, d.allow_loopback)
                        .await
                        .kind
                        != "synthetic"
                {
                    return Err(Response::error(
                        422,
                        "Only synthetic DNS on a saved HTTPS domain is eligible",
                    ));
                }
                // DNS runs outside the commit lock. Re-resolve the opaque id against
                // current bindings before saving to avoid granting a changed target.
                target.revalidate(host, d).await?;
                Some(target.endpoint)
            } else {
                None
            };
            // SQLite work may finish after HTTP cancellation. Keep persistence
            // and publication in one task, even when the client disconnects.
            let writer = net.clone();
            let api = host.clone();
            tokio::spawn(async move { writer.commit(&api, &req.principal, &body, grant).await })
                .await
                .map_err(|_| Response::error(503, "Unable to commit network policy"))??;
            let targets = Targets::saved(host, d).await;
            Ok(Response::ok_json(&net.view(profile, targets).await))
        }
        _ => Err(invalid()),
    }
}

async fn check(
    host: &ScopedHostApi,
    d: &LlmRouteDeps,
    body: &LlmNetworkCheck,
) -> Result<LlmNetworkResultDto, Response> {
    let start = Instant::now();
    let target = Targets::saved(host, d).await.take(&body.endpoint_id)?;
    let (revision, enabled) = d.network.effective(&target.endpoint).await;
    let dns = diagnose_network(&target.base_url, d.allow_loopback).await;
    let mut status = match dns.kind {
        "synthetic" if enabled => "synthetic_allowed",
        "synthetic" => "synthetic_blocked",
        "dns_error" => "dns_failed",
        "invalid" => "denied",
        other => other,
    };
    if body.kind == "probe" && matches!(status, "public" | "local" | "synthetic_allowed") {
        if d.network.revision().await != revision {
            return Err(stale());
        }
        status = match target.probe_config(host, d).await? {
            Some(cfg) => probe(&cfg).await,
            None => "missing_key",
        };
    }
    if d.network.revision().await != revision {
        return Err(stale());
    }
    target.revalidate(host, d).await?;
    Ok(LlmNetworkResultDto {
        endpoint_id: body.endpoint_id.clone(),
        revision,
        status: status.into(),
        addresses: dns.addresses,
        latency_ms: start.elapsed().as_millis().min(u32::MAX as u128) as u32,
        diagnostic_id: format!("NET-{:016X}", uuid::Uuid::new_v4().as_u128() as u64),
    })
}

async fn probe(cfg: &LlmProviderConfig) -> &'static str {
    match probe_provider_models(cfg).await {
        Ok(models) if models.is_empty() => "catalog_only",
        Ok(_) => "connected",
        Err(err) => match probe_error_http_status(&err) {
            Some(401 | 403) => "credentials_rejected",
            Some(404 | 405) => "catalog_only",
            Some(429) => "rate_limited",
            Some(_) => "provider_error",
            None => match err {
                CoreError::ModelNetwork(e) => match e.code.as_str() {
                    "synthetic" => "synthetic_blocked",
                    "mixed" => "mixed",
                    "dns_error" => "dns_failed",
                    _ => "denied",
                },
                CoreError::Llm(s) if s.starts_with("TLS_FAILED:") => "tls_failed",
                _ => "unreachable",
            },
        },
    }
}
