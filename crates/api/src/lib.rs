//! `agistack-api`: thin Zero-Privilege Host Axum HTTP + multiplexed 3-frame
//! WebSocket transport shell with automatic `ts-rs` TypeScript contract export.

pub mod contracts;
pub mod contracts_host;
pub mod contracts_llm;
pub mod contracts_plugins;
pub mod dynamic_router;
pub mod routes;
pub mod routes_host_admin;
pub mod routes_plugins;
pub mod state;
pub mod ws;
pub mod ws_ticket;

pub use routes::build_router;
pub use state::{ApiState, HostWsRegistry, PluginWsHandler, WsAuthOutcome};
pub use ws_ticket::WsTicketStore;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agistack_plugins::{PluginFactory, PluginManager};
    use agistack_ptc_wasm::WasmtimePtcRuntime;
    use agistack_runtime::{
        route_handler, DeclaredPermission, HostKernel, PluginHttpResponse, PluginManifestV2,
        PluginRouteSpec, PluginRuntimeKind, RouteAuthMode, RuntimeResult, ScopedHostApi,
        ZeroPrivilegePlugin,
    };
    use agistack_vault_auth::{TenantRole, TenantUserStore};
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use super::*;

    struct SamplePlugin;

    impl SamplePlugin {
        fn build_manifest() -> PluginManifestV2 {
            let mut m = PluginManifestV2::new(
                "demo.hello",
                "Demo Hello",
                "1.0.0",
                PluginRuntimeKind::NativeModule,
            );
            m.permissions.required = vec!["route:register:/greet".into()];
            m.permissions.declares.push(DeclaredPermission {
                id: "demo.hello:read".into(),
                description: "Read demo greeting".into(),
                default_roles: vec!["owner".into(), "admin".into(), "member".into()],
            });
            m.routes.push(PluginRouteSpec {
                method: "GET".into(),
                path: "/greet".into(),
                auth: RouteAuthMode::Required,
                permission: Some("demo.hello:read".into()),
                description: "Returns greeting with tenant".into(),
                request_schema: None,
                response_schema: None,
            });
            m
        }
    }

    #[async_trait]
    impl ZeroPrivilegePlugin for SamplePlugin {
        fn manifest(&self) -> PluginManifestV2 {
            Self::build_manifest()
        }

        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            host.routes_register(
                "GET",
                "/greet",
                route_handler(|req| async move {
                    PluginHttpResponse::ok_json(&json!({
                        "hello": req.principal.user_id,
                        "tenant": req.principal.tenant_id,
                    }))
                }),
            )?;
            Ok(())
        }
    }

    struct SampleFactory;
    impl PluginFactory for SampleFactory {
        fn manifest(&self) -> PluginManifestV2 {
            SamplePlugin::build_manifest()
        }
        fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
            Arc::new(SamplePlugin)
        }
    }

    #[tokio::test]
    async fn host_enforces_ipc_secret_dynamic_routes_and_rbac_permissions() {
        let dir = std::env::temp_dir().join(format!("agistack-api-host-{}", uuid::Uuid::new_v4()));
        let kernel = HostKernel::new("desktop");
        let pm = PluginManager::new(
            "desktop",
            &dir,
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm.register_native_plugin(Arc::new(SampleFactory));
        pm.bootstrap_all(&["demo.hello".into()]).await;

        let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
        let state =
            ApiState::new("desktop", kernel, pm, identity).with_ipc_secret("one-shot-secret-xyz");
        let app = build_router(state, None);

        // Unauthorized request MUST return 401.
        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/p/demo.hello/greet")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Authorized request dispatches strictly to /api/v1/p/demo.hello/greet.
        let ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/p/demo.hello/greet")
                    .header("authorization", "Bearer one-shot-secret-xyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(ok.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["tenant"], "default");

        // Disabling plugin immediately unregisters its route -> 503 plugin_disabled!
        let toggle = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/plugins/demo.hello/toggle")
                    .header("authorization", "Bearer one-shot-secret-xyz")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"enabled":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(toggle.status(), StatusCode::OK);

        let after = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/p/demo.hello/greet")
                    .header("authorization", "Bearer one-shot-secret-xyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(after.status(), StatusCode::SERVICE_UNAVAILABLE);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cloud_mode_enforces_tenant_rbac_on_plugin_declared_permissions() {
        let dir = std::env::temp_dir().join(format!("agistack-api-rbac-{}", uuid::Uuid::new_v4()));
        let kernel = HostKernel::new("cloud");
        let pm = PluginManager::new(
            "cloud",
            &dir,
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm.register_native_plugin(Arc::new(SampleFactory));
        pm.bootstrap_all(&["demo.hello".into()]).await;

        let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
        identity.ensure_tenant("acme", "Acme").unwrap();
        let (_, _) = identity
            .create_user(
                "viewer@acme.io",
                "Viewer",
                "pass1234",
                "acme",
                TenantRole::Viewer,
            )
            .unwrap();
        let (_, _) = identity
            .create_user(
                "member@acme.io",
                "Member",
                "pass1234",
                "acme",
                TenantRole::Member,
            )
            .unwrap();

        let state = ApiState::new("cloud", kernel, pm, identity)
            .with_require_auth(true)
            .with_jwt_secret(b"test-secret".to_vec());
        let app = build_router(state, None);

        // Login as Viewer -> lacks `demo.hello:read` -> 403 Forbidden!
        let login_viewer = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"email":"viewer@acme.io","password":"pass1234","tenant_id":"acme"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login_viewer.status(), StatusCode::OK);
        let viewer_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(login_viewer.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let viewer_tok = viewer_json["token"].as_str().unwrap();

        let denied = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/p/demo.hello/greet")
                    .header("authorization", format!("Bearer {viewer_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);

        // Login as Member -> has `demo.hello:read` -> 200 OK with tenant="acme"!
        let login_member = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"email":"member@acme.io","password":"pass1234","tenant_id":"acme"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let member_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(login_member.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let member_tok = member_json["token"].as_str().unwrap();

        let allowed = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/p/demo.hello/greet")
                    .header("authorization", format!("Bearer {member_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::OK);
        let allowed_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(allowed.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(allowed_json["tenant"], "acme");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_event_dto_text_excludes_thinking_and_redacted_blocks() {
        use agistack_core::agent::session::{
            ContentBlock, SessionEventEnvelope, SessionEventPayload,
        };

        use crate::contracts::SessionEventDto;

        let thinking_only = SessionEventEnvelope {
            seq: 1,
            timestamp_ms: 1000,
            ignorable: false,
            surface_op: None,
            source_event_seqs: vec![],
            generation_digest: String::new(),
            payload: SessionEventPayload::AssistantMessage {
                turn: 1,
                step: 1,
                content: vec![
                    ContentBlock::Thinking {
                        text: "private chain".into(),
                        signature: Some("sig_1".into()),
                        redacted: false,
                    },
                    ContentBlock::Thinking {
                        text: "OPAQUE_CIPHER".into(),
                        signature: None,
                        redacted: true,
                    },
                ],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                interrupted: false,
            },
        };
        let dto_only = SessionEventDto::from(&thinking_only);
        assert_eq!(dto_only.text, None);
        assert_eq!(dto_only.payload["data"]["content"][0]["kind"], "thinking");
        assert_eq!(dto_only.payload["data"]["content"][0]["signature"], "sig_1");

        let mixed = SessionEventEnvelope {
            seq: 2,
            timestamp_ms: 1001,
            ignorable: false,
            surface_op: None,
            source_event_seqs: vec![],
            generation_digest: String::new(),
            payload: SessionEventPayload::AssistantMessage {
                turn: 1,
                step: 2,
                content: vec![
                    ContentBlock::Thinking {
                        text: "private chain".into(),
                        signature: Some("sig_2".into()),
                        redacted: false,
                    },
                    ContentBlock::Text {
                        text: "visible text".into(),
                    },
                ],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                interrupted: false,
            },
        };
        let dto_mixed = SessionEventDto::from(&mixed);
        assert_eq!(dto_mixed.text.as_deref(), Some("visible text"));
    }
}
