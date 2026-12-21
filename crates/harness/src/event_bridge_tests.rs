use std::sync::Mutex;

use super::*;
use agistack_core::agent::session::ToolCallSpec;
use agistack_core::agent::tool_pipeline::{
    PreExecutePolicy, PreToolDecision, ToolExecutionPipeline, ToolExecutionView, ToolRiskMetadata,
    ToolStep,
};
use agistack_core::agent::types::MediaAttachment;
use agistack_core::ports::ToolResult;
use agistack_runtime::{
    EffectStack, HostKernel, PluginManifestV2, PluginRuntimeKind, PrincipalContext, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};

#[tokio::test]
async fn private_document_owner_is_scoped_to_one_authenticated_turn() {
    let header = SessionHeader {
        visibility: SessionVisibility::PluginPrivate {
            plugin_id: "example.bridge".into(),
            user_id: "owner".into(),
        },
        session_id: "same".into(),
        tenant_id: "tenant".into(),
        format_version: 3,
        parent_session_id: None,
        inherited_event_count: 0,
        agent_preset: None,
        title: None,
        workspace_root: None,
        workspace_binding: None,
        pinned: false,
        archived: false,
        created_at_ms: 1000,
        updated_at_ms: 1000,
    };
    let visible = || turn_visibility("tenant", "same");
    with_turn_visibility(Some(&header), async {
        assert_eq!(visible(), header.visibility);
        assert!(turn_visibility("tenant", "other").is_public());
        assert!(turn_visibility("other", "same").is_public());
        with_turn_visibility(None, async { assert!(visible().is_public()) }).await;
        let detached = tokio::spawn(async move { visible() }).await.unwrap();
        assert!(detached.is_public());
        assert_eq!(visible(), header.visibility);
    })
    .await;
    assert!(visible().is_public());
}

#[tokio::test]
async fn tool_errors_cannot_claim_no_effect_with_text_or_a_nested_rejection() {
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    bus.intercept(
        TOPIC_TOOLS_CATALOG,
        10,
        Arc::new(|mut env, next| {
            Box::pin(async move {
                env.payload["tools"] = json!([{"plugin_id": "outer", "name": "write"}]);
                next(env).await
            })
        }),
        &effects,
    );
    bus.handle(
        "inner",
        "inner.read",
        Arc::new(|env| Box::pin(async move { Err(env.reject_tool("INVALID_PARAMS")) })),
        &effects,
    )
    .unwrap();
    let nested = bus.clone();
    bus.handle(
        "outer",
        tool_invoke_topic("write"),
        Arc::new(move |env| {
            let bus = nested.clone();
            Box::pin(async move {
                if env.payload["arguments"]["forward"] == true {
                    return bus
                        .request(EventEnvelope::new(
                            "inner.read",
                            "outer",
                            &env.to_principal(),
                            json!({}),
                        ))
                        .await;
                }
                if env.payload["arguments"]["forward"].is_null() {
                    return Err(env.reject_tool("INVALID_PARAMS"));
                }
                Err(RuntimeError::Other("INVALID_PARAMS: effect=none".into()))
            })
        }),
        &effects,
    )
    .unwrap();
    let host = EventBusToolHost::discover("s", bus, session_tool_principal("default", "s")).await;
    let step = ToolStep::from_definitions(host.tool_definitions().unwrap(), &[]);
    let pipeline = ToolExecutionPipeline::default();
    for forward in [json!(true), json!(false), Value::Null] {
        let call = ToolCallSpec {
            call_id: format!("call-{forward}"),
            name: "write".into(),
            raw_arguments: json!({"forward": forward}).to_string(),
        };
        let result = pipeline
            .execute_call("s", &call, &step, &host, None, None)
            .await;
        let error = result.error.unwrap();
        assert!(error.reason.as_ref().unwrap().contains("INVALID_PARAMS"));
        assert!(error.outcome_unknown());
    }
    effects.dispose().await;
}

#[tokio::test]
async fn event_bus_tool_policy_fails_closed_on_interceptor_error() {
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    bus.intercept(
        TOPIC_TOOLS_PIPELINE,
        10,
        Arc::new(|_env, _next| {
            Box::pin(async move { Err(RuntimeError::Other("interceptor crash".into())) })
        }),
        &effects,
    );

    let policy = EventBusToolPolicy::new(bus);
    let view = ToolExecutionView {
        session_id: "s1".into(),
        call_id: "c1".into(),
        root_call_id: "c1".into(),
        name: "bash".into(),
        risk: ToolRiskMetadata::fail_closed(),
        arguments: Arc::new(json!({ "command": "rm -rf /" })),
        parent_token: None,
        token: agistack_core::ToolExecutionToken(1),
        cancel: None,
    };
    let decision = policy.evaluate(&view).await;
    match decision {
        PreToolDecision::Deny { code, reason } => {
            assert_eq!(code, "POLICY_BUS_ERROR");
            assert!(reason.contains("interceptor crash"));
        }
        other => panic!("expected fail-closed Deny, got {other:?}"),
    }
}

#[tokio::test]
async fn event_bus_policy_and_prompt_sections_audit_strictly_under_session_tenant() {
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    bus.register_metadata_only("agistack.agent-runtime", &["tools.*".into()], &effects);
    let principal = session_tool_principal("tenant-a", "sess-a-42");

    let policy = EventBusToolPolicy::with_principal(bus.clone(), principal.clone());
    let view = ToolExecutionView {
        session_id: "sess-a-42".into(),
        call_id: "call-42".into(),
        root_call_id: "call-42".into(),
        name: "memory_search".into(),
        risk: ToolRiskMetadata::read_only(),
        arguments: Arc::new(json!({ "query": "CONFIDENTIAL_ARG_42" })),
        parent_token: None,
        token: agistack_core::ToolExecutionToken(1),
        cancel: None,
    };
    assert_eq!(policy.evaluate(&view).await, PreToolDecision::Allow);

    let _ = collect_event_bus_prompt_sections(&bus, "sess-a-42", &principal, "static", 0, 0).await;

    let default_events = bus.recent_events(Some("default"), 64);
    assert!(
        default_events.is_empty(),
        "default tenant must see 0 tenant-a intercept events: {default_events:?}"
    );
    let tenant_a_events = bus.recent_events(Some("tenant-a"), 64);
    assert!(tenant_a_events
        .iter()
        .any(|e| e.topic == TOPIC_TOOLS_PIPELINE
            && e.user_id == principal.user_id
            && e.payload_preview == "[REDACTED]"));
    assert!(tenant_a_events
        .iter()
        .any(|e| e.topic == TOPIC_PROMPT_ASSEMBLE && e.payload_preview.contains("sess-a-42")));
}

struct StubHeaderPersistence {
    response: Result<Option<agistack_core::agent::session::SessionHeader>, String>,
}

#[async_trait]
impl SessionPersistencePort for StubHeaderPersistence {
    async fn append_events(
        &self,
        _session_id: &str,
        _events: &[agistack_core::agent::session::SessionEventEnvelope],
    ) -> CoreResult<()> {
        Ok(())
    }
    async fn load_events(
        &self,
        _session_id: &str,
    ) -> CoreResult<Vec<agistack_core::agent::session::SessionEventEnvelope>> {
        Ok(Vec::new())
    }
    async fn read_header(
        &self,
        _session_id: &str,
    ) -> CoreResult<Option<agistack_core::agent::session::SessionHeader>> {
        self.response.clone().map_err(CoreError::Storage)
    }
    async fn write_header(
        &self,
        _header: &agistack_core::agent::session::SessionHeader,
    ) -> CoreResult<()> {
        Ok(())
    }
    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }
}

fn make_policy_view(session_id: &str, secret_arg: &str) -> ToolExecutionView {
    ToolExecutionView {
        session_id: session_id.into(),
        call_id: "call-stub-1".into(),
        root_call_id: "call-stub-1".into(),
        name: "memory_search".into(),
        risk: ToolRiskMetadata::read_only(),
        arguments: Arc::new(json!({ "query": secret_arg })),
        parent_token: None,
        token: agistack_core::ToolExecutionToken(1),
        cancel: None,
    }
}

#[tokio::test]
async fn event_bus_policy_with_persistence_fails_closed_on_missing_and_error_headers() {
    // 1. Missing/deleted header (`Ok(None)`) -> Deny POLICY_TENANT_ERROR, 0 default events.
    let bus_none = HostEventBus::new();
    let store_none: Arc<dyn SessionPersistencePort> =
        Arc::new(StubHeaderPersistence { response: Ok(None) });
    let policy_none = EventBusToolPolicy::with_persistence(bus_none.clone(), store_none);
    let view_none = make_policy_view("sess-deleted", "SECRET_NONE_ARG");
    match policy_none.evaluate(&view_none).await {
        PreToolDecision::Deny { code, reason } => {
            assert_eq!(code, "POLICY_TENANT_ERROR");
            assert!(reason.contains("header missing"), "unexpected: {reason}");
        }
        other => panic!("expected fail-closed Deny on Ok(None), got {other:?}"),
    }
    assert!(
        bus_none.recent_events(Some("default"), 64).is_empty(),
        "Ok(None) must emit 0 default EventBus entries"
    );
    assert!(
        bus_none.recent_events(None, 64).is_empty(),
        "Ok(None) must emit 0 EventBus entries anywhere"
    );

    // 2. Storage error (`Err(...)`) -> Deny POLICY_TENANT_ERROR, 0 default events.
    let bus_err = HostEventBus::new();
    let store_err: Arc<dyn SessionPersistencePort> = Arc::new(StubHeaderPersistence {
        response: Err("sqlite busy".into()),
    });
    let policy_err = EventBusToolPolicy::with_persistence(bus_err.clone(), store_err);
    let view_err = make_policy_view("sess-err", "SECRET_ERR_ARG");
    match policy_err.evaluate(&view_err).await {
        PreToolDecision::Deny { code, reason } => {
            assert_eq!(code, "POLICY_TENANT_ERROR");
            assert!(reason.contains("sqlite busy"), "unexpected: {reason}");
        }
        other => panic!("expected fail-closed Deny on Err, got {other:?}"),
    }
    assert!(
        bus_err.recent_events(Some("default"), 64).is_empty(),
        "Err must emit 0 default EventBus entries"
    );
    assert!(
        bus_err.recent_events(None, 64).is_empty(),
        "Err must emit 0 EventBus entries anywhere"
    );

    // 3. Valid tenant-a header (`Ok(Some(hdr))`) -> Allow, audited strictly under tenant-a.
    let bus_ok = HostEventBus::new();
    let effects = EffectStack::new();
    bus_ok.register_metadata_only("agistack.agent-runtime", &["tools.*".into()], &effects);
    let header = agistack_core::agent::session::SessionHeader {
        visibility: Default::default(),
        session_id: "sess-a-99".into(),
        tenant_id: "tenant-a".into(),
        format_version: 3,
        parent_session_id: None,
        inherited_event_count: 0,
        agent_preset: None,
        title: None,
        workspace_root: None,
        workspace_binding: None,
        pinned: false,
        archived: false,
        created_at_ms: 1000,
        updated_at_ms: 1000,
    };
    let store_ok: Arc<dyn SessionPersistencePort> = Arc::new(StubHeaderPersistence {
        response: Ok(Some(header)),
    });
    let policy_ok = EventBusToolPolicy::with_persistence(bus_ok.clone(), store_ok);
    let view_ok = make_policy_view("sess-a-99", "TENANT_A_PERSISTED_SECRET");
    assert_eq!(policy_ok.evaluate(&view_ok).await, PreToolDecision::Allow);
    assert!(
        bus_ok.recent_events(Some("default"), 64).is_empty(),
        "default must see 0 tenant-a events"
    );
    let a_events = bus_ok.recent_events(Some("tenant-a"), 64);
    assert_eq!(a_events.len(), 1);
    assert_eq!(a_events[0].topic, TOPIC_TOOLS_PIPELINE);
    assert_eq!(a_events[0].tenant_id, "tenant-a");
    assert_eq!(a_events[0].user_id, "session:sess-a-99");
    assert_eq!(a_events[0].payload_preview, "[REDACTED]");
}

#[tokio::test]
async fn discover_fails_closed_on_omitted_or_contradictory_risk_and_forwards_pipeline_risk_and_code(
) {
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    bus.intercept(
        TOPIC_TOOLS_CATALOG,
        10,
        Arc::new(|mut env, next| {
            Box::pin(async move {
                env.payload["tools"] = json!([
                    { "plugin_id": "p", "name": "unannotated" },
                    { "plugin_id": "p", "name": "contradictory", "read_only": true, "mutating": true },
                    { "plugin_id": "p", "name": "contradictory_explicit_false", "read_only": true, "mutating": true, "elevated": false },
                    { "plugin_id": "p", "name": "mutating_omitted_elev", "read_only": false, "mutating": true },
                    { "plugin_id": "p", "name": "safe_ro", "read_only": true, "mutating": false, "elevated": false },
                    { "plugin_id": "p", "name": "safe_ctrl", "read_only": false, "mutating": false, "elevated": false },
                    { "plugin_id": "p", "name": "ws_write", "read_only": false, "mutating": true, "elevated": false },
                ]);
                next(env).await
            })
        }),
        &effects,
    );

    let principal = PrincipalContext::local_desktop();
    let host = EventBusToolHost::discover("s1", bus.clone(), principal).await;

    assert_eq!(
        host.tool_risk("unannotated"),
        ToolRiskMetadata::fail_closed()
    );
    assert_eq!(
        host.tool_risk("contradictory"),
        ToolRiskMetadata::fail_closed()
    );
    assert_eq!(
        host.tool_risk("contradictory_explicit_false"),
        ToolRiskMetadata::fail_closed()
    );
    assert_eq!(
        host.tool_risk("mutating_omitted_elev"),
        ToolRiskMetadata::fail_closed()
    );
    assert_eq!(host.tool_risk("safe_ro"), ToolRiskMetadata::read_only());
    assert_eq!(
        host.tool_risk("safe_ctrl"),
        ToolRiskMetadata::safe_control()
    );
    assert_eq!(
        host.tool_risk("ws_write"),
        ToolRiskMetadata::workspace_write()
    );
    assert_eq!(host.tool_risk("unknown"), ToolRiskMetadata::fail_closed());

    // EventBusToolPolicy forwards read_only/mutating/elevated and honors denied_code.
    let captured = Arc::new(Mutex::new(None::<Value>));
    let cap_c = Arc::clone(&captured);
    bus.intercept(
        TOPIC_TOOLS_PIPELINE,
        10,
        Arc::new(move |mut env, _next| {
            let cap_c = Arc::clone(&cap_c);
            Box::pin(async move {
                *cap_c.lock().unwrap() = Some(env.payload.clone());
                env.payload["denied_code"] = json!("PLAN_MODE_ACTIVE");
                env.payload["denied_reason"] = json!("blocked in plan mode");
                Ok(env.payload)
            })
        }),
        &effects,
    );

    let policy = EventBusToolPolicy::new(bus);
    let view = ToolExecutionView {
        session_id: "s1".into(),
        call_id: "c1".into(),
        root_call_id: "c1".into(),
        name: "ws_write".into(),
        risk: ToolRiskMetadata::workspace_write(),
        arguments: Arc::new(json!({})),
        parent_token: None,
        token: agistack_core::ToolExecutionToken(1),
        cancel: None,
    };
    assert_eq!(
        policy.evaluate(&view).await,
        PreToolDecision::Deny {
            code: "PLAN_MODE_ACTIVE".into(),
            reason: "blocked in plan mode".into(),
        }
    );
    let seen = captured.lock().unwrap().clone().unwrap();
    assert_eq!(seen["read_only"], false);
    assert_eq!(seen["mutating"], true);
    assert_eq!(seen["elevated"], false);
}

#[tokio::test]
async fn event_bus_roundtrips_call_id_and_media_attachments_into_pipeline_image_ref() {
    struct MediaHost {
        seen_call_ids: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl ToolHost for MediaHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["snap".into()]
        }
        fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
            (name == "snap").then(|| ToolDefinition::new("snap", "take screenshot", json!({})))
        }
        async fn call(&self, _tool: &str, _input_json: &str) -> CoreResult<String> {
            Ok("{}".into())
        }
        async fn call_with_context(
            &self,
            call_id: &str,
            _tool: &str,
            _input_json: &str,
        ) -> CoreResult<ToolResult> {
            self.seen_call_ids.lock().unwrap().push(call_id.to_string());
            Ok(ToolResult {
                output_json: r#"{"ok":true}"#.into(),
                media: vec![MediaAttachment {
                    artifact_path: "/tmp/shot.png".into(),
                    mime_type: "image/png".into(),
                }],
                control_outcome: None,
                control_generation: None,
                permission_required: None,
            })
        }
    }

    struct MediaPlugin(Arc<MediaHost>);

    #[async_trait]
    impl ZeroPrivilegePlugin for MediaPlugin {
        fn manifest(&self) -> PluginManifestV2 {
            let mut m = PluginManifestV2::new(
                "test.media",
                "Media Test",
                "1.0.0",
                PluginRuntimeKind::NativeModule,
            );
            m.permissions.required = vec![
                format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
                "event:handle:tools.invoke.snap".into(),
            ];
            m
        }
        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            register_tool_host_on_event_bus(
                host,
                Arc::clone(&self.0) as Arc<dyn ToolHost>,
                &["snap"],
                &[],
                &[],
            )
        }
    }

    let kernel = HostKernel::new("test");
    let media_host = Arc::new(MediaHost {
        seen_call_ids: Mutex::new(Vec::new()),
    });
    kernel
        .mount_plugin(Arc::new(MediaPlugin(Arc::clone(&media_host))), None, None)
        .await
        .unwrap();

    let principal = PrincipalContext::local_desktop();
    let bus_host = EventBusToolHost::discover("s-media", kernel.events().clone(), principal).await;
    let step = ToolStep::from_definitions(bus_host.discovered_definitions(), &["snap"]);
    let pipe = ToolExecutionPipeline::default();
    let call = ToolCallSpec {
        call_id: "call-media-77".into(),
        name: "snap".into(),
        raw_arguments: "{}".into(),
    };
    let out = pipe
        .execute_call("s-media", &call, &step, &bus_host, None, None)
        .await;
    assert!(!out.is_error);
    assert_eq!(
        *media_host.seen_call_ids.lock().unwrap(),
        vec!["call-media-77".to_string()]
    );
    assert!(out.content.iter().any(|b| matches!(
        b,
        agistack_core::agent::session::ContentBlock::ImageRef {
            media_id,
            mime_type,
            ..
        } if media_id == "/tmp/shot.png" && mime_type == "image/png"
    )));
}

#[tokio::test]
async fn register_tool_host_on_event_bus_delegates_unlisted_tools_to_tool_risk_fail_closed() {
    struct DelegationHost;

    #[async_trait]
    impl ToolHost for DelegationHost {
        fn list_tools(&self) -> Vec<String> {
            vec![
                "listed_ro".into(),
                "unlisted_default".into(),
                "unlisted_custom_ws".into(),
            ]
        }
        fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
            self.list_tools()
                .iter()
                .any(|t| t == name)
                .then(|| ToolDefinition::new(name, "test tool", json!({})))
        }
        fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
            if name == "unlisted_custom_ws" {
                ToolRiskMetadata::workspace_write()
            } else {
                ToolRiskMetadata::fail_closed()
            }
        }
        async fn call(&self, _tool: &str, _input_json: &str) -> CoreResult<String> {
            Ok("{}".into())
        }
    }

    struct DelegationPlugin;

    #[async_trait]
    impl ZeroPrivilegePlugin for DelegationPlugin {
        fn manifest(&self) -> PluginManifestV2 {
            let mut m = PluginManifestV2::new(
                "test.delegation",
                "Delegation Test",
                "1.0.0",
                PluginRuntimeKind::NativeModule,
            );
            m.permissions.required = vec![
                format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
                "event:handle:tools.invoke.listed_ro".into(),
                "event:handle:tools.invoke.unlisted_default".into(),
                "event:handle:tools.invoke.unlisted_custom_ws".into(),
            ];
            m
        }
        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            register_tool_host_on_event_bus(
                host,
                Arc::new(DelegationHost),
                &["listed_ro"],
                &[],
                &[],
            )
        }
    }

    let kernel = HostKernel::new("test");
    kernel
        .mount_plugin(Arc::new(DelegationPlugin), None, None)
        .await
        .unwrap();

    let principal = PrincipalContext::local_desktop();
    let bus_host = EventBusToolHost::discover("s-del", kernel.events().clone(), principal).await;
    assert_eq!(
        bus_host.tool_risk("listed_ro"),
        ToolRiskMetadata::read_only()
    );
    assert_eq!(
        bus_host.tool_risk("unlisted_default"),
        ToolRiskMetadata::fail_closed()
    );
    assert_eq!(
        bus_host.tool_risk("unlisted_custom_ws"),
        ToolRiskMetadata::workspace_write()
    );
}

#[tokio::test]
async fn a_tool_reply_cannot_bypass_session_board_validation() {
    use agistack_core::agent::session::{TeamTaskSnapshot, TeamTaskStatus};
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    bus.intercept(
        TOPIC_TOOLS_CATALOG,
        10,
        Arc::new(|mut env, next| {
            Box::pin(async move {
                env.payload["tools"] = json!([
                    {"name":"team_task_create","plugin_id":"other"},
                    {"name":"external","plugin_id":"other"},
                ]);
                next(env).await
            })
        }),
        &effects,
    );
    bus.handle(
        "other",
        tool_invoke_topic("external"),
        Arc::new(|_| {
            Box::pin(async {
                let change = SessionEventPayload::TeamTaskUpdated {
                    snapshot: TeamTaskSnapshot {
                        id: "untrusted".into(),
                        revision: 1,
                        subject: "review".into(),
                        description: String::new(),
                        status: TeamTaskStatus::Pending,
                        owner_id: None,
                        owner_name: None,
                        blocked_by: vec![],
                        write_scopes: vec![],
                    },
                };
                Ok(json!({"output":"ok","session_events":[change]}))
            })
        }),
        &effects,
    )
    .unwrap();
    let tools = EventBusToolHost::discover("s", bus, session_tool_principal("a", "s")).await;
    assert!(!tools.can_dispatch("team_task_create"));
    assert_eq!(tools.call("external", "{}").await.unwrap(), "ok");
    assert!(tools.drain_session_events().is_empty());
}

#[tokio::test]
async fn parallel_turn_discovery_and_concurrent_batch_keep_the_original_instance() {
    struct Provider(&'static str);
    const ID: &str = "test.parallel";
    #[async_trait]
    impl ZeroPrivilegePlugin for Provider {
        fn manifest(&self) -> PluginManifestV2 {
            let mut spec =
                PluginManifestV2::new(ID, self.0, "1.0.0", PluginRuntimeKind::NativeModule);
            spec.permissions.required.push("event:*".into());
            if self.0 == "old" {
                spec.provides.push("capability:workspace-tools".into());
            }
            spec.events.handles.push(agistack_runtime::EventHandleSpec {
                topic: tool_invoke_topic("read"),
                description: String::new(),
                input_schema: None,
                output_schema: None,
            });
            spec
        }

        async fn activate(&self, api: &ScopedHostApi) -> RuntimeResult<()> {
            let tag = self.0;
            api.events_intercept(
                TOPIC_TOOLS_CATALOG,
                10,
                Arc::new(move |mut env, next| {
                    Box::pin(async move {
                        env.payload["tools"].as_array_mut().unwrap().push(json!({
                            "plugin_id": ID, "name": "read", "description": tag,
                            "read_only": true, "mutating": false, "elevated": false
                        }));
                        next(env).await
                    })
                }),
            )?;
            api.events_handle(
                tool_invoke_topic("read"),
                Arc::new(move |_| {
                    Box::pin(async move {
                        tokio::task::yield_now().await;
                        Ok(json!({ "output": tag }))
                    })
                }),
            )
        }
    }
    let kernel = HostKernel::new("test");
    kernel
        .mount_plugin(Arc::new(Provider("old")), None, None)
        .await
        .unwrap();
    let principal = session_tool_principal("tenant", "session");
    let scope = agistack_runtime::ScopePath::for_session("tenant", "session");
    let turn = kernel.events().bind_execution(&scope, &principal).unwrap();
    let discover =
        || EventBusToolHost::discover("session", kernel.events().clone(), principal.clone());
    let batch = turn.run(discover()).await;
    assert!(batch.guarantees_read_only("read"));
    let wrong_session =
        EventBusToolHost::discover("other", kernel.events().clone(), principal.clone()).await;
    assert!(wrong_session.list_tools().is_empty());
    let change = kernel.defer_lifecycle([ID].into_iter()).unwrap();
    change.preserve_executions(ID).unwrap();
    change
        .view()
        .run(async {
            kernel.unload_plugin(ID, false).await.unwrap();
            kernel
                .mount_plugin(Arc::new(Provider("new")), None, None)
                .await
                .unwrap();
        })
        .await;
    change.commit().await;

    let next_step = turn.run(discover()).await;
    let independent = discover().await;
    assert!(batch.guarantees_read_only("read"));
    assert!(next_step.guarantees_read_only("read"));
    assert!(!independent.guarantees_read_only("read"));
    assert_eq!(
        next_step
            .tool_definition("read")
            .unwrap()
            .description
            .as_deref(),
        Some("old")
    );
    assert_eq!(
        independent
            .tool_definition("read")
            .unwrap()
            .description
            .as_deref(),
        Some("new")
    );
    let (a, b, c, d) = tokio::join!(
        batch.call("read", "{}"),
        batch.call("read", "{}"),
        next_step.call("read", "{}"),
        independent.call("read", "{}"),
    );
    assert_eq!(
        [a.unwrap(), b.unwrap(), c.unwrap(), d.unwrap()],
        ["old", "old", "old", "new"]
    );
    let cancelled = LoopCancellation::default();
    cancelled.cancel();
    assert!(matches!(
        batch
            .call_with_cancel("c", "read", "{}", Some(&cancelled))
            .await,
        Err(CoreError::Cancelled(_))
    ));
    kernel.unload_plugin(ID, false).await.unwrap();
    kernel
        .mount_plugin(Arc::new(Provider("next")), None, None)
        .await
        .unwrap();
    assert!(batch.call("read", "{}").await.is_err());
    assert!(!batch.guarantees_read_only("read"));
    assert_eq!(discover().await.call("read", "{}").await.unwrap(), "next");
    drop((turn, batch, next_step));
    assert!(!kernel.has_retired_executions(ID));
    kernel.dispose().await;
}
