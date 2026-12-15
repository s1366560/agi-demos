//! Native plugins receive only a request-bound facade. An activation or guest
//! cannot supply its own caller or gain access to the kernel.
use agistack_runtime::scoped_api::guest::{bind_guest, GuestCallbacks, GuestEventKind};
use std::marker::PhantomData;
use std::sync::Arc;

use super::{async_trait, AgiStackPlugin, PluginError};
pub use agistack_plugin_abi::management;
pub use agistack_runtime::{
    journal, route_handler, validate_json_schema, EventEnvelope, EventRequestHandler,
    PluginHttpBody, PluginHttpRequest, PluginHttpResponse, PluginManifestV2, PluginRouteHandler,
    PluginWsSession, PrincipalContext, RouteAuthMode, RuntimeError, RuntimeResult, ScopedHostApi,
    WsFrame,
};
pub use agistack_runtime::{
    sandbox_duplex, EffectState, PluginFactory, PluginToolSpec, SandboxExecRequest,
    ZeroPrivilegePlugin,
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

    pub async fn events_request(&self, topic: &str, payload: Value) -> Result<Value, PluginError> {
        let principal = self.principal.as_ref().ok_or_else(|| {
            PluginError::new(
                "missing_caller",
                "event request requires an authenticated call context",
            )
        })?;
        self.scoped
            .events_request(principal, topic, payload)
            .await
            .map_err(|error| PluginError::new("event_request", error.to_string()))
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
        self.plugin
            .handle_tool(name, args, ctx, &api)
            .await
            .map_err(|error| RuntimeError::Other(error.to_string()))
    }

    async fn event(&self, _: GuestEventKind, env: EventEnvelope) -> RuntimeResult<Value> {
        let api = GuestHostApi {
            scoped: self.scoped.clone(),
            principal: Some(env.to_principal()),
        };
        self.plugin
            .handle_event(env.into(), &api)
            .await
            .map_err(|error| RuntimeError::Other(error.to_string()))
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
