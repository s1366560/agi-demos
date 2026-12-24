//! `agistack.cloud-edge` host-backed zero-privilege plugin implementation.

use std::sync::Arc;

use agistack_cloud_edge_contracts::{DispatchTaskRequest, ExecutionTarget};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_EXECUTION_CONTROL, TOPIC_AGENT_EXECUTION_DISPATCH, TOPIC_TOOLS_CATALOG,
};
use agistack_plugin_sdk::native::{
    PluginFactory, PluginManifestV2, RuntimeError, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::cloud_client::hub::HubRequest;
use crate::cloud_client::proxy::ExecutionRoute;
use crate::cloud_client::{CloudEdgeClient, RemoteTurn, SharedCloudEdgeClient};
use crate::device_registry::{DeviceRegistry, SharedDeviceRegistry};
use crate::relay::{spawn_relay_subscriber, DeviceTunnelRelayPort};
use crate::task_dispatcher::{SharedTaskDispatcher, TaskDispatcher};
use crate::tunnel_server::handle_device_tunnel;

/// Factory wired into `apps/host` as guest service `"cloud-edge"`.
pub struct CloudEdgeFactory {
    runtime_profile: String,
    tunnel_relay: Option<Arc<dyn DeviceTunnelRelayPort>>,
}

impl CloudEdgeFactory {
    pub fn new(runtime_profile: impl Into<String>) -> Self {
        Self {
            runtime_profile: runtime_profile.into(),
            tunnel_relay: None,
        }
    }

    pub fn with_tunnel_relay(mut self, relay: Arc<dyn DeviceTunnelRelayPort>) -> Self {
        self.tunnel_relay = Some(relay);
        self
    }
}

impl PluginFactory for CloudEdgeFactory {
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::manifest()
    }

    fn manifest(&self) -> PluginManifestV2 {
        let mut m = crate::manifest();
        m.runtime.parallel = false;
        m
    }

    fn legacy_guest_contract(
        &self,
        _profile: &str,
        base_version: &str,
    ) -> Option<PluginManifestV2> {
        if !matches!(base_version, "0.2.0" | "0.2.1") {
            return None;
        }
        let mut previous = self.guest_contract();
        previous.version = base_version.to_string();
        previous
            .permissions
            .required
            .retain(|cap| cap != "storage:journal:self");
        Some(previous)
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let mut plugin = CloudEdgePlugin::new(self.runtime_profile.clone());
        if let Some(relay) = &self.tunnel_relay {
            plugin = plugin.with_tunnel_relay(Arc::clone(relay));
        }
        Arc::new(plugin)
    }
}

pub struct CloudEdgePlugin {
    runtime_profile: String,
    tunnel_relay: Option<Arc<dyn DeviceTunnelRelayPort>>,
}

impl CloudEdgePlugin {
    pub fn new(runtime_profile: String) -> Self {
        Self {
            runtime_profile,
            tunnel_relay: None,
        }
    }

    pub fn with_tunnel_relay(mut self, relay: Arc<dyn DeviceTunnelRelayPort>) -> Self {
        self.tunnel_relay = Some(relay);
        self
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for CloudEdgePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = crate::manifest();
        m.runtime.parallel = false;
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let mut registry = DeviceRegistry::new(host.clone());
        if let Some(relay) = &self.tunnel_relay {
            registry = registry.with_tunnel_relay(Arc::clone(relay));
        }
        let devices: SharedDeviceRegistry = Arc::new(registry);
        let tasks: SharedTaskDispatcher =
            Arc::new(TaskDispatcher::new(host.clone(), Arc::clone(&devices)));
        let client: SharedCloudEdgeClient = Arc::new(CloudEdgeClient::new(
            host.clone(),
            self.runtime_profile.clone(),
        )?);
        let initial_settings = host.settings_get();
        if let Some(allow) = initial_settings
            .get("allow_remote_dispatch")
            .and_then(Value::as_bool)
        {
            client.set_allow_remote_dispatch(allow);
        }
        // A signed candidate cannot persist its identity and must not take
        // over the active tunnel before its generation is published.
        if !self.runtime_profile.eq_ignore_ascii_case("cloud") {
            let published = Arc::clone(&client);
            host.on_published(move || async move {
                if published.init_identity().await.is_err() {
                    published.set_tunnel_state(
                        "disconnected",
                        Some("device identity storage unavailable".into()),
                    );
                    return;
                }
                published.restore_binding().await;
            })?;
        }

        // Background stale device reaper (aborted cleanly when plugin disposes).
        let reaper_devices = Arc::clone(&devices);
        let reaper_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
            loop {
                interval.tick().await;
                let _ = reaper_devices
                    .reap_stale(reaper_devices.heartbeat_ttl_secs())
                    .await;
            }
        });
        let client_dispose = Arc::clone(&client);
        host.on_dispose_async(move || async move {
            reaper_task.abort();
            // CRITICAL: preserve persisted binding + vault secret across clean host restarts.
            client_dispose.shutdown().await;
        });

        // Cross-replica device tunnel relay subscriber (aborted cleanly via EffectStack on dispose).
        if let Some(relay) = &self.tunnel_relay {
            let rx = relay.subscribe().await?;
            let relay_task = spawn_relay_subscriber(Arc::clone(&devices), Arc::clone(relay), rx);
            host.on_dispose_sync(move || {
                relay_task.abort();
            });
        }

        // React to runtime settings updates (e.g. allow_remote_dispatch toggle).
        {
            let c = Arc::clone(&client);
            host.on_settings_change(move |val| {
                if let Some(allow) = val.get("allow_remote_dispatch").and_then(Value::as_bool) {
                    c.set_allow_remote_dispatch(allow);
                }
            });
        }

        // Forward local wire.* events for active Cloud-dispatched tasks over the reverse tunnel.
        {
            let c = Arc::clone(&client);
            let _ = host.events_subscribe(
                "wire.*",
                "*",
                Arc::new(move |env| {
                    let c = Arc::clone(&c);
                    Box::pin(async move {
                        c.forward_wire_frame(&env.topic, &env.payload);
                    })
                }),
            );
        }

        // ---- Goal 1: Bail hooks for Local vs. Cloud / Device execution routing ----
        {
            let c = Arc::clone(&client);
            let t = Arc::clone(&tasks);
            host.events_handle_bail_with_journal(
                TOPIC_AGENT_EXECUTION_DISPATCH,
                50,
                "agistack.cloud-edge:read",
                move |env, journal| {
                    let c = Arc::clone(&c);
                    let t = Arc::clone(&t);
                    async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let tenant_id = env
                            .payload
                            .get("tenant_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.tenant_id);
                        if sid.is_empty() || tenant_id != env.tenant_id {
                            return Err(RuntimeError::Other(
                                "execution target scope mismatch".into(),
                            ));
                        }
                        let target = c
                            .get_session_target(tenant_id, sid, journal.as_ref().ok())
                            .await?;
                        if target == ExecutionTarget::Local {
                            return Ok(None);
                        }
                        let route = ExecutionRoute {
                            client: &c,
                            tasks: &t,
                            journal,
                            principal: env.to_principal(),
                            sid,
                            target: &target,
                        };
                        let msg = env
                            .payload
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let preset = env.payload.get("preset_id").and_then(Value::as_str);
                        let operation = env.payload["operation_id"].as_str();
                        if !env.payload["operation_id"].is_null() && operation.is_none() {
                            return Err(RuntimeError::Other("invalid operation id".into()));
                        }
                        if env.payload["query_only"] == true
                            || env.payload["has_overrides"] == true
                            || env.payload["has_inline_attachments"] == true
                            || env.payload["attachment_ids"]
                                .as_array()
                                .is_some_and(|ids| !ids.is_empty())
                        {
                            return Err(RuntimeError::Other("unsupported remote request".into()));
                        }
                        let delegated = route
                            .turn(RemoteTurn::Dispatch {
                                message: msg,
                                preset_id: preset,
                                operation_id: operation,
                            })
                            .await?;
                        Ok(Some(delegated))
                    }
                },
            )?;
        }
        {
            let c = Arc::clone(&client);
            let t = Arc::clone(&tasks);
            host.events_handle_bail_with_journal(
                TOPIC_AGENT_EXECUTION_CONTROL,
                50,
                "agistack.cloud-edge:read",
                move |env, journal| {
                    let c = Arc::clone(&c);
                    let t = Arc::clone(&t);
                    async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let tenant_id = env
                            .payload
                            .get("tenant_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.tenant_id);
                        if sid.is_empty() || tenant_id != env.tenant_id {
                            return Err(RuntimeError::Other(
                                "execution target scope mismatch".into(),
                            ));
                        }
                        let target = c
                            .get_session_target(tenant_id, sid, journal.as_ref().ok())
                            .await?;
                        if target == ExecutionTarget::Local {
                            return Ok(None);
                        }
                        let route = ExecutionRoute {
                            client: &c,
                            tasks: &t,
                            journal,
                            principal: env.to_principal(),
                            sid,
                            target: &target,
                        };
                        if env.payload["action"] == "query_operation" {
                            let (Some(operation_id), Some(task_id)) = (
                                env.payload["operation_id"].as_str(),
                                env.payload["task_id"].as_str(),
                            ) else {
                                return Err(RuntimeError::Other(
                                    "remote receipt identity missing".into(),
                                ));
                            };
                            return route
                                .turn(RemoteTurn::Query {
                                    operation_id,
                                    task_id,
                                    include_final_text: env.source_plugin
                                        == "agistack.agent-runtime"
                                        && env.payload["include_final_text"] == true,
                                })
                                .await
                                .map(Some);
                        }
                        if !env.payload["expected_turn"].is_null()
                            || !env.payload["operation_id"].is_null()
                        {
                            return Err(RuntimeError::Other(
                                "remote control task unconfirmed".into(),
                            ));
                        }
                        let action = env
                            .payload
                            .get("action")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let message = env.payload.get("message").and_then(Value::as_str);
                        let res = route.control(action, message).await?;
                        Ok(Some(res))
                    }
                },
            )?;
        }

        // ---- Goal 2 & 3: Agent-First tools (list_user_devices, dispatch_device_task) ----
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            50,
            Arc::new(move |mut env, next| {
                Box::pin(async move {
                    let mut tools = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    tools.extend(TaskDispatcher::tool_definitions());
                    env.payload["tools"] = Value::Array(tools);
                    next(env).await
                })
            }),
        )?;

        {
            let c = Arc::clone(&client);
            let d = Arc::clone(&devices);
            host.events_handle_with_journal(
                "tools.invoke.list_user_devices",
                "agistack.cloud-edge:read",
                move |_env, journal| {
                    let c = Arc::clone(&c);
                    let d = Arc::clone(&d);
                    async move {
                        // Tool envelopes identify the session. The journal holds
                        // the authenticated user who actually started this turn.
                        let journal = journal?;
                        let principal = journal.bound_principal()?;
                        let value = match c.hub_tool(&principal, HubRequest::Devices).await? {
                            Some(value) => value,
                            None => json!({"devices":d.visible_devices(&principal, Some(&journal)).await?}),
                        };
                        Ok(json!({"output":value.to_string()}))
                    }
                },
            )?;
        }

        {
            let c = Arc::clone(&client);
            let t = Arc::clone(&tasks);
            host.events_handle_with_journal(
                "tools.invoke.dispatch_device_task",
                "agistack.cloud-edge:dispatch",
                move |env, journal| {
                    let c = Arc::clone(&c);
                    let t = Arc::clone(&t);
                    async move {
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let req: DispatchTaskRequest = serde_json::from_value(args)
                            .map_err(|e| RuntimeError::Other(format!("invalid arguments: {e}")))?;
                        let journal = journal?;
                        if let Some(value) = c
                            .hub_tool(&journal.bound_principal()?, HubRequest::Dispatch(&req))
                            .await?
                        {
                            return Ok(json!({"output":value.to_string()}));
                        }
                        let task = t
                            .dispatch_task(&journal.bound_principal()?, &journal, req)
                            .await?;
                        let out =
                            serde_json::to_string_pretty(&task).unwrap_or_else(|_| "{}".into());
                        Ok(json!({ "output": out }))
                    }
                },
            )?;
        }

        // ---- Cloud-side Reverse Device Tunnel WebSocket ----
        {
            let d = Arc::clone(&devices);
            let t = Arc::clone(&tasks);
            host.ws_register_with_journal("/device-tunnel", move |session, journal| {
                let d = Arc::clone(&d);
                let t = Arc::clone(&t);
                async move {
                    handle_device_tunnel(session, d, t, journal.ok()).await;
                }
            })?;
        }

        // ---- HTTP Routes ----
        crate::routes::register_routes(host, &self.runtime_profile, &devices, &tasks, &client)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "plugin_tests.rs"]
mod tests;
