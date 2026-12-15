#![cfg(feature = "in-host")]

use agistack_observability::{ObservabilityFactory, OBSERVABILITY_PLUGIN_ID as ID};
use agistack_observability_contracts::TOPIC_AGENT_AUDIT_LIST;
use agistack_plugin_sdk::async_trait;
use agistack_runtime::*;
use futures::executor::block_on;
use serde_json::json;
use std::sync::Arc;

struct Agent;

#[async_trait]
impl ZeroPrivilegePlugin for Agent {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "test.agent",
            "Agent",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        m.provides.push("capability:agent-runtime".into());
        m.permissions
            .required
            .push(format!("event:handle:{TOPIC_AGENT_AUDIT_LIST}"));
        m
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_handle(
            TOPIC_AGENT_AUDIT_LIST,
            Arc::new(|env| {
                Box::pin(async move {
                    Ok(json!({"tenant":env.tenant_id,"user":env.user_id,"payload":env.payload}))
                })
            }),
        )
    }
}

#[test]
fn native_factory_preserves_request_identity_and_revocation() {
    block_on(async {
        let kernel = HostKernel::new("cloud");
        let factory = ObservabilityFactory;
        assert_eq!(factory.manifest().id, ID);
        assert!(kernel
            .mount_plugin(factory.build(), None, None)
            .await
            .is_err());
        kernel
            .mount_plugin(Arc::new(Agent), None, None)
            .await
            .unwrap();
        kernel
            .mount_plugin(factory.build(), None, None)
            .await
            .unwrap();
        let route = kernel.routes().match_route(ID, "GET", "/audit").unwrap();
        let request = || PluginHttpRequest {
            method: "GET".into(),
            plugin_id: ID.into(),
            relative_path: "/audit".into(),
            full_path: format!("/api/v1/p/{ID}/audit"),
            path_params: Default::default(),
            query: [("kind".to_owned(), "routing".to_owned())].into(),
            headers: Default::default(),
            body: vec![],
            principal: PrincipalContext::anonymous("tenant-a"),
            trace_id: String::new(),
        };
        let response = (route.handler)(request()).await;
        assert_eq!(response.status, 200);
        let PluginHttpBody::Bytes(body) = response.body else {
            panic!("expected JSON")
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            json!({"tenant":"tenant-a","user":"anonymous","payload":{"limit":100,"kind":"routing"}})
        );
        kernel
            .permissions()
            .set_plugin_grants(ID, vec!["route:register:/audit".into()]);
        assert_eq!((route.handler)(request()).await.status, 503);
        kernel.unload_plugin(ID, false).await.unwrap();
        assert!(kernel.routes().match_route(ID, "GET", "/audit").is_none());
        assert_eq!((route.handler)(request()).await.status, 403);
        kernel.dispose().await;
    });
}
