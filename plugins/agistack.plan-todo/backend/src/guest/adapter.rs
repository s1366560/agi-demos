//! The host binds the principal to an invocation. No actor or tenant is
//! supplied in document or agent request bodies.
use super::*;
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginManifestV2,
};

#[agistack_plugin(PlanTodoWasmFactory)]
#[derive(Default)]
pub struct PlanTodoGuest;

impl Port for GuestHostApi {
    async fn request(
        &self,
        target: &str,
        topic: &str,
        payload: Value,
    ) -> Result<Value, PluginError> {
        self.events_request_to(target, topic, payload).await
    }
    async fn publish(&self, topic: &str, payload: Value) {
        // A notification failure cannot roll back an already committed CAS.
        let _ = self.events_publish(topic, payload).await;
    }
    async fn legacy(&self, key: &str) -> Result<Option<Value>, PluginError> {
        self.storage_get(key).await
    }
}

#[async_trait(?Send)]
impl AgiStackPlugin for PlanTodoGuest {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }
    async fn activate(&mut self, _: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }
    async fn handle_route(
        &self,
        req: PluginHttpRequest,
        host: &GuestHostApi,
    ) -> Result<PluginHttpResponse, PluginError> {
        Ok(route(host, req).await)
    }
    async fn handle_event(
        &self,
        env: EventEnvelope,
        host: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        let actor = CallContext {
            tenant_id: env.tenant_id,
            user_id: env.user_id,
            role: env.caller_role,
        };
        event(host, &env.topic, env.payload, actor)
            .await
            .map_err(|Failure(code, detail)| {
                PluginError::new(
                    match code {
                        403 => "permission_denied",
                        404 => "not_found",
                        409 => "conflict",
                        503 => "unavailable",
                        _ => "invalid_request",
                    },
                    detail,
                )
            })
    }
}
