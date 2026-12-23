//! Native plugins receive only a request-bound facade. An activation or guest
//! cannot supply its own caller or gain access to the kernel.
use agistack_runtime::scoped_api::guest::{bind_guest, GuestCallbacks, GuestEventKind};
use std::marker::PhantomData;
use std::sync::Arc;

mod package_assets;
pub use package_assets::{package_dir, package_owner};

use super::{async_trait, AgiStackPlugin, PluginError};
pub use agistack_plugin_abi::management;
pub use agistack_runtime::{
    journal, route_handler, validate_json_schema, EventEnvelope, EventRequestHandler,
    PluginHttpBody, PluginHttpRequest, PluginHttpResponse, PluginManifestV2, PluginRouteHandler,
    PluginWsSession, PrincipalContext, RouteAuthMode, RuntimeError, RuntimeResult, ScopedHostApi,
    SessionSender, WsFrame,
};
pub use agistack_runtime::{
    sandbox_duplex, EffectState, ExecutionBinding, HostSandboxProviderMetadata, PluginFactory,
    PluginToolSpec, SandboxExecRequest, SandboxFsEntry, SandboxFsOp, SandboxFsRequest,
    SandboxFsResult, ZeroPrivilegePlugin,
};
use serde_json::Value;

pub struct GuestHostApi {
    scoped: ScopedHostApi,
    principal: Option<PrincipalContext>,
}

impl GuestHostApi {
    pub fn settings_get(&self) -> Value {
        self.scoped.settings_get()
    }

    fn require_principal(&self) -> Result<&PrincipalContext, PluginError> {
        self.principal.as_ref().ok_or_else(|| {
            PluginError::new(
                "missing_caller",
                "host call requires an authenticated call context",
            )
        })
    }

    pub async fn events_request(&self, topic: &str, payload: Value) -> Result<Value, PluginError> {
        let principal = self.require_principal()?;
        self.scoped
            .events_request(principal, topic, payload)
            .await
            .map_err(|error| PluginError::new("event_request", error.to_string()))
    }

    pub async fn events_request_bound(
        &self,
        target: &str,
        topic: &str,
        payload: Value,
    ) -> Result<(String, Value), PluginError> {
        self.scoped
            .events_request_bound(self.require_principal()?, target, topic, payload)
            .await
            .map_err(|e| PluginError::new("event_request_bound", e.to_string()))
    }

    /// Resolve a declared capability in this execution and return its provider's
    /// host-stamped activation ID alongside the reply.
    pub async fn events_request_capability_bound(
        &self,
        capability: &str,
        topic: &str,
        payload: Value,
    ) -> Result<(String, Value), PluginError> {
        self.scoped
            .events_request_capability_bound(self.require_principal()?, capability, topic, payload)
            .await
            .map_err(|e| PluginError::new("event_request_capability_bound", e.to_string()))
    }

    pub async fn events_request_to(
        &self,
        target_plugin_id: &str,
        topic: &str,
        payload: Value,
    ) -> Result<Value, PluginError> {
        let principal = self.require_principal()?;
        self.scoped
            .events_request_to(principal, target_plugin_id, topic, payload)
            .await
            .map_err(|error| PluginError::new("event_request_to", error.to_string()))
    }

    pub async fn events_publish(&self, topic: &str, payload: Value) -> Result<(), PluginError> {
        let principal = self.require_principal()?;
        self.scoped
            .events_publish(principal, topic, payload)
            .await
            .map(|_| ())
            .map_err(|error| PluginError::new("event_publish", error.to_string()))
    }

    pub async fn storage_get(&self, key: &str) -> Result<Option<Value>, PluginError> {
        let principal = self.require_principal()?;
        self.scoped
            .storage_get(&principal.tenant_id, key)
            .await
            .map_err(|error| PluginError::new("storage_get", error.to_string()))
    }

    pub async fn storage_append_once(
        &self,
        prefix: &str,
        item: &str,
        value: Value,
    ) -> Result<Value, PluginError> {
        let principal = self.require_principal()?;
        self.scoped
            .storage_append_once(&principal.tenant_id, prefix, item, value)
            .await
            .map_err(|e| PluginError::new("storage_append_once", e.to_string()))
    }

    pub async fn storage_set(&self, key: &str, value: Value) -> Result<(), PluginError> {
        let principal = self.require_principal()?;
        self.scoped
            .storage_set(&principal.tenant_id, key, value)
            .await
            .map_err(|error| PluginError::new("storage_set", error.to_string()))
    }

    pub async fn storage_delete(&self, key: &str) -> Result<bool, PluginError> {
        let principal = self.require_principal()?;
        self.scoped
            .storage_delete(&principal.tenant_id, key)
            .await
            .map_err(|error| PluginError::new("storage_delete", error.to_string()))
    }

    pub async fn storage_delete_many(&self, keys: &[String]) -> Result<(), PluginError> {
        let principal = self.require_principal()?;
        for key in keys {
            self.scoped
                .storage_delete(&principal.tenant_id, key)
                .await
                .map_err(|error| PluginError::new("storage_delete", error.to_string()))?;
        }
        Ok(())
    }

    pub async fn storage_list(&self, prefix: &str) -> Result<Vec<String>, PluginError> {
        let principal = self.require_principal()?;
        self.scoped
            .storage_list(&principal.tenant_id, prefix)
            .await
            .map_err(|error| PluginError::new("storage_list", error.to_string()))
    }

    pub async fn runtime_profile(&self) -> Result<String, PluginError> {
        let _ = self.require_principal()?;
        Ok(self.scoped.runtime_profile().to_owned())
    }

    pub async fn clock_now_ms(&self) -> Result<i64, PluginError> {
        let _ = self.require_principal()?;
        Ok(std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64)
    }
}

#[doc(hidden)]
pub struct NativePlugin<P>(PhantomData<P>);

impl<P: AgiStackPlugin + Send + Sync> NativePlugin<P> {
    pub fn build() -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(Self(PhantomData))
    }
}

#[async_trait]
impl<P: AgiStackPlugin + Send + Sync> ZeroPrivilegePlugin for NativePlugin<P> {
    fn manifest(&self) -> PluginManifestV2 {
        P::manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let mut plugin = P::default();
        plugin
            .activate(&GuestHostApi {
                scoped: host.clone(),
                principal: None,
            })
            .await
            .map_err(|err| RuntimeError::Other(err.to_string()))?;
        let plugin = Arc::new(plugin);
        for projection in &host.manifest().projections {
            let handler = plugin.clone();
            let id = projection.id.clone();
            host.register_projection(&projection.id, move |state, event| {
                handler
                    .fold_projection(&id, state, event)
                    .map_err(|err| RuntimeError::Other(err.to_string()))
            })?;
        }
        for route in &host.manifest().routes {
            if route.method.eq_ignore_ascii_case("WS") {
                return Err(RuntimeError::Other("guest requires an HTTP route".into()));
            }
            let handler = plugin.clone();
            let scoped = host.clone();
            host.routes_register(
                &route.method,
                &route.path,
                route_handler(move |req| {
                    let handler = handler.clone();
                    let scoped = scoped.clone();
                    async move {
                        let request = (&req).into();
                        let api = GuestHostApi {
                            scoped,
                            principal: Some(req.principal),
                        };
                        match handler.handle_route(request, &api).await {
                            Ok(response) => response.into(),
                            Err(error) => {
                                agistack_runtime::PluginHttpResponse::error(503, error.message)
                            }
                        }
                    }
                }),
            )?;
        }
        bind_guest(
            host,
            Arc::new(NativeMount {
                plugin,
                scoped: host.clone(),
            }),
        )
    }
}

struct NativeMount<P> {
    plugin: Arc<P>,
    scoped: ScopedHostApi,
}

fn map_plugin_error(plugin_id: &str, topic: &str, error: PluginError) -> RuntimeError {
    if error.code == "permission_denied"
        || error
            .message
            .to_ascii_lowercase()
            .contains("permission denied")
    {
        RuntimeError::PermissionDenied {
            plugin: plugin_id.to_owned(),
            capability: topic.to_owned(),
            reason: error.message,
        }
    } else {
        RuntimeError::Other(error.to_string())
    }
}

#[async_trait]
impl<P: AgiStackPlugin + Send + Sync> GuestCallbacks for NativeMount<P> {
    async fn tool(
        &self,
        name: &str,
        args: Value,
        principal: PrincipalContext,
    ) -> RuntimeResult<Value> {
        let ctx = (&principal).into();
        let api = GuestHostApi {
            scoped: self.scoped.clone(),
            principal: Some(principal),
        };
        let pid = self.scoped.plugin_id().to_owned();
        self.plugin
            .handle_tool(name, args, ctx, &api)
            .await
            .map_err(|error| map_plugin_error(&pid, name, error))
    }

    async fn event(&self, _: GuestEventKind, env: EventEnvelope) -> RuntimeResult<Value> {
        let topic = env.topic.clone();
        let pid = self.scoped.plugin_id().to_owned();
        let principal = agistack_runtime::scoped_api::guest::guest_principal(&self.scoped, &env);
        let api = GuestHostApi {
            scoped: self.scoped.clone(),
            principal: Some(principal),
        };
        self.plugin
            .handle_event(env.into(), &api)
            .await
            .map_err(|error| map_plugin_error(&pid, &topic, error))
    }
}

#[macro_export]
macro_rules! export_native {
    ($plugin:ty, $factory:ident) => {
        pub struct $factory;
        impl $crate::native::PluginFactory for $factory {
            fn manifest(&self) -> $crate::PluginManifestV2 {
                <$plugin as $crate::AgiStackPlugin>::manifest()
            }
            fn build(&self) -> ::std::sync::Arc<dyn $crate::native::ZeroPrivilegePlugin> {
                $crate::native::NativePlugin::<$plugin>::build()
            }
        }
    };
}
