use super::{policy, AgentRuntimePlugin};
use agistack_contracts::{PermissionPresetDto, PresetSummaryDto};
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpResponse, RuntimeResult, ScopedHostApi,
};
use std::sync::Arc;

impl AgentRuntimePlugin {
    pub(super) fn register_preset_routes(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        {
            let h = Arc::clone(&self.harness);
            let policy_host = host.clone();
            host.routes_register(
                "GET",
                "/presets",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let provider = policy_host.clone();
                    async move {
                        let Ok(ids) =
                            policy::presets(&provider, &req.principal, rt.presets(), None).await
                        else {
                            return PluginHttpResponse::error(503, "preset policy unavailable");
                        };
                        let list: Vec<PresetSummaryDto> = ids
                            .iter()
                            .filter_map(|id| rt.presets().get(id))
                            .map(|p| PresetSummaryDto {
                                id: p.id.clone(),
                                name: p.name.clone(),
                                display_name: p.display_name.clone(),
                                model: p.model.clone(),
                                max_iterations: p.max_iterations,
                                can_spawn: p.can_spawn,
                                allowed_tools: p.allowed_tools.clone(),
                            })
                            .collect();
                        PluginHttpResponse::ok_json(&list)
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "GET",
                "/permissions",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        PluginHttpResponse::ok_json(&PermissionPresetDto {
                            preset: rt.permission_preset().as_str().to_string(),
                            can_change: Some(req.principal.is_platform_superadmin()),
                        })
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let policy_host = host.clone();
            host.routes_register(
                "PUT",
                "/permissions",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let provider = policy_host.clone();
                    async move {
                        if !req.principal.is_platform_superadmin() {
                            return PluginHttpResponse::error(
                                403,
                                "forbidden: platform superadmin required to change global permission preset",
                            );
                        }
                        let body: PermissionPresetDto = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let Ok(parsed) = policy::permission(&provider, &req.principal, &body.preset).await else {
                            return PluginHttpResponse::error(
                                400,
                                format!("invalid preset '{}'", body.preset),
                            );
                        };
                        if !provider.is_current() {
                            return PluginHttpResponse::error(409, "agent version changed");
                        }
                        rt.set_permission_preset(parsed);
                        PluginHttpResponse::ok_json(&PermissionPresetDto {
                            preset: parsed.as_str().to_string(),
                            can_change: None,
                        })
                    }
                }),
            )?;
        }
        Ok(())
    }
}
