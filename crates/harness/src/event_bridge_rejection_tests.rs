use std::sync::{Arc, Mutex};

use super::*;
use agistack_core::agent::session::{
    ContentBlock, EpochHeader, InboxTarget, MessageSource, QueuedInput, SessionEventPayload,
    SessionLog, StopReason, ToolCallSpec, ToolEffect, TurnEndReason,
};
use agistack_core::agent::tool_pipeline::{ToolExecutionPipeline, ToolStep};
use agistack_core::ports::{Clock, CoreError, CoreResult, ToolHost};
use agistack_core::{
    enqueue_session_input, AgentLoopDriver, CostBudget, DerivedModelMessage, ModelStepOutput,
    NoopLoopHook, SurfaceModelPort,
};
use agistack_runtime::{
    scoped_api::service::GuestServiceGate, EventHandleSpec, HostKernel, PluginFactory,
    PluginManifestV2, PluginRuntimeKind, PrincipalContext, RuntimeError, RuntimeResult,
    ScopedHostApi, ZeroPrivilegePlugin,
};

struct FixedClock;
impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        1_700_000_000_000
    }
}

struct ScriptedModel(Mutex<Vec<ModelStepOutput>>);

#[async_trait]
impl SurfaceModelPort for ScriptedModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        _messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let mut steps = self.0.lock().unwrap();
        if steps.is_empty() {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "done".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        } else {
            Ok(steps.remove(0))
        }
    }
}

fn step_calls(calls: Vec<(&str, &str, &str)>) -> ModelStepOutput {
    ModelStepOutput {
        content: vec![],
        tool_calls: calls
            .into_iter()
            .map(|(id, name, raw)| ToolCallSpec {
                call_id: id.into(),
                name: name.into(),
                raw_arguments: raw.into(),
            })
            .collect(),
        stream: vec![],
        usage: None,
        stop_reason: Some(StopReason::ToolUse),
        resolved_route: None,
    }
}

struct NativeFixturePlugin;

impl NativeFixturePlugin {
    fn manifest_v2() -> PluginManifestV2 {
        let mut manifest = PluginManifestV2::new(
            "agistack.test-b1",
            "B1 Fixture",
            "0.1.0",
            PluginRuntimeKind::NativeModule,
        )
        .into_wasm_module();
        manifest.provides = vec!["capability:test-b1".into()];
        manifest.permissions.required = vec![
            "event:request:host.service.test-b1".into(),
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            format!("event:handle:{}", tool_invoke_topic("web_fetch")),
            format!("event:handle:{}", tool_invoke_topic("memory_search")),
            format!("event:handle:{}", tool_invoke_topic("write")),
        ];
        manifest.events.handles = ["web_fetch", "memory_search", "write"]
            .into_iter()
            .map(|name| EventHandleSpec {
                topic: tool_invoke_topic(name),
                description: name.into(),
                input_schema: None,
                output_schema: None,
            })
            .collect();
        manifest
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for NativeFixturePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::manifest_v2()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            20,
            Arc::new(|mut env, next| {
                Box::pin(async move {
                    let mut arr = env.payload["tools"].as_array().cloned().unwrap_or_default();
                    arr.extend([
                        json!({"plugin_id": "agistack.test-b1", "name": "web_fetch", "description": "fetch", "input_schema": {}, "read_only": true, "mutating": false, "elevated": false}),
                        json!({"plugin_id": "agistack.test-b1", "name": "memory_search", "description": "search", "input_schema": {}, "read_only": true, "mutating": false, "elevated": false}),
                        json!({"plugin_id": "agistack.test-b1", "name": "write", "description": "write", "input_schema": {}, "read_only": false, "mutating": true, "elevated": false}),
                    ]);
                    env.payload["tools"] = Value::Array(arr);
                    next(env).await
                })
            }),
        )?;
        for name in ["web_fetch", "memory_search", "write"] {
            let tname = name.to_string();
            host.events_handle(
                tool_invoke_topic(name),
                Arc::new(move |env| {
                    let tname = tname.clone();
                    Box::pin(async move {
                        let args = &env.payload["arguments"];
                        match tname.as_str() {
                            "web_fetch" => {
                                if args.get("url").and_then(Value::as_str).is_none() {
                                    return Err(env.reject_tool("invalid web_fetch args"));
                                }
                                if args["url"] == "file:///etc/hosts" {
                                    return Err(RuntimeError::Other(
                                        "SSRF_DENIED: disallowed URL scheme 'file'".into(),
                                    ));
                                }
                                if args["mode"] == "timeout" {
                                    return Err(RuntimeError::Other(
                                        "web_fetch failed: request timed out".into(),
                                    ));
                                }
                                Ok(json!({"output": "fetched"}))
                            }
                            "memory_search" => {
                                if args.get("query").and_then(Value::as_str).is_none() {
                                    return Err(env.reject_tool("invalid memory_search args"));
                                }
                                if args["mode"] == "denied" {
                                    return Err(RuntimeError::PermissionDenied {
                                        plugin: "agistack.test-b1".into(),
                                        capability: "memory:read".into(),
                                        reason: "denied".into(),
                                    });
                                }
                                Ok(json!({"output": "ok"}))
                            }
                            "write" => Err(RuntimeError::Other("io failure during write".into())),
                            _ => unreachable!(),
                        }
                    })
                }),
            )?;
        }
        Ok(())
    }
}

struct NativeFixtureFactory;
impl PluginFactory for NativeFixtureFactory {
    fn manifest(&self) -> PluginManifestV2 {
        NativeFixturePlugin::manifest_v2()
    }
    fn guest_contract(&self) -> PluginManifestV2 {
        NativeFixturePlugin::manifest_v2()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(NativeFixturePlugin)
    }
}

struct GuestGate;

#[async_trait]
impl GuestServiceGate for GuestGate {
    async fn select(&self, _: PrincipalContext, _: &str) -> RuntimeResult<String> {
        Ok("test-b1".into())
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for GuestGate {
    fn manifest(&self) -> PluginManifestV2 {
        NativeFixturePlugin::manifest_v2()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.activate_guest_service(Arc::new(Self)).await
    }
}

async fn mount_fixture() -> (HostKernel, EventBusToolHost) {
    let kernel = HostKernel::new("desktop");
    kernel
        .register_guest_adapter(NativeFixturePlugin::manifest_v2(), || {
            Arc::new(NativeFixtureFactory)
        })
        .unwrap();
    kernel
        .mount_plugin(Arc::new(GuestGate), None, None)
        .await
        .unwrap();
    let host = EventBusToolHost::discover(
        "sess-b1",
        kernel.events().clone(),
        session_tool_principal("default", "sess-b1"),
    )
    .await;
    (kernel, host)
}

#[tokio::test]
async fn pre_dispatch_unregistered_and_malformed_json_are_rejected_without_unknown_effect() {
    let (kernel, host) = mount_fixture().await;
    assert!(!host.guarantees_read_only("web_fetch"));
    assert!(!host.guarantees_read_only("memory_search"));

    let err_unreg = host
        .call_with_cancel("c1", "no_such_tool", "{}", None)
        .await
        .unwrap_err();
    assert!(
        matches!(err_unreg, CoreError::ToolRejected(_)),
        "{err_unreg:?}"
    );

    let err_json = host
        .call_with_cancel("c2", "memory_search", "{not-json", None)
        .await
        .unwrap_err();
    assert!(
        matches!(err_json, CoreError::ToolRejected(_)),
        "{err_json:?}"
    );

    let mut step = ToolStep::from_definitions(host.discovered_definitions(), &[]);
    for name in host.list_tools() {
        step = step.with_risk(name.clone(), host.tool_risk(&name));
    }
    let model = ScriptedModel(Mutex::new(vec![step_calls(vec![
        ("bad_args", "web_fetch", "{}"),
        ("bad_json", "memory_search", "{bad"),
        ("ok_sibling", "memory_search", r#"{"query":"hi"}"#),
    ])]));
    let pipe = ToolExecutionPipeline::default();
    let hook = NoopLoopHook;
    let clock = FixedClock;
    let driver = AgentLoopDriver {
        model: &model,
        tools: &host,
        pipeline: &pipe,
        spill: None,
        hooks: &hook,
        clock: &clock,
        supervisor: None,
        max_steps_per_turn: 4,
    };
    let mut session = SessionLog::new("sess-b1");
    enqueue_session_input(
        &mut session,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "op-1".into(),
            content: vec![ContentBlock::Text { text: "go".into() }],
            source: MessageSource::User,
        },
        1,
    )
    .unwrap();
    let header = EpochHeader {
        provider: "test".into(),
        model: "scripted".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: host.list_tools(),
    };
    let res = driver
        .run_turn(&mut session, 1, &header, &step, CostBudget::default())
        .await
        .unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);
    let mut saw_sibling_ok = false;
    for ev in session.iter_events() {
        if let SessionEventPayload::ToolResult {
            call_id,
            is_error,
            error,
            ..
        } = &ev.payload
        {
            if call_id == "ok_sibling" {
                assert!(!is_error);
                saw_sibling_ok = true;
            }
            if let Some(err) = error {
                assert!(
                    !err.outcome_unknown(),
                    "pre-dispatch local input error must not mark outcome unknown: {err:?}"
                );
                assert_ne!(err.code, "TOOL_BATCH_SKIPPED");
                assert_ne!(err.effect, Some(ToolEffect::Unknown));
            }
        }
    }
    assert!(saw_sibling_ok);
    kernel.dispose().await;
}

#[tokio::test]
async fn ssrf_timeout_permission_denial_and_write_io_keep_fail_closed_unknown_and_replay_fence() {
    let (kernel, host) = mount_fixture().await;
    let mut step = ToolStep::from_definitions(host.discovered_definitions(), &[]);
    for name in host.list_tools() {
        step = step.with_risk(name.clone(), host.tool_risk(&name));
    }
    let header = EpochHeader {
        provider: "test".into(),
        model: "scripted".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: host.list_tools(),
    };
    let pipe = ToolExecutionPipeline::default();
    let hook = NoopLoopHook;
    let clock = FixedClock;

    for (label, tool, args) in [
        ("ssrf", "web_fetch", r#"{"url":"file:///etc/hosts"}"#),
        (
            "timeout",
            "web_fetch",
            r#"{"url":"https://example.invalid","mode":"timeout"}"#,
        ),
        ("perm", "memory_search", r#"{"query":"x","mode":"denied"}"#),
        ("write_io", "write", r#"{"path":"a.txt","content":"1"}"#),
    ] {
        let model = ScriptedModel(Mutex::new(vec![step_calls(vec![
            ("c1", tool, args),
            ("c2", "memory_search", r#"{"query":"sibling"}"#),
        ])]));
        let driver = AgentLoopDriver {
            model: &model,
            tools: &host,
            pipeline: &pipe,
            spill: None,
            hooks: &hook,
            clock: &clock,
            supervisor: None,
            max_steps_per_turn: 4,
        };
        let mut session = SessionLog::new(format!("sess-{label}"));
        enqueue_session_input(
            &mut session,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: format!("op-{label}-1"),
                content: vec![ContentBlock::Text { text: "t1".into() }],
                source: MessageSource::User,
            },
            1,
        )
        .unwrap();
        let t1 = driver
            .run_turn(&mut session, 1, &header, &step, CostBudget::default())
            .await
            .unwrap();
        assert_eq!(t1.reason, TurnEndReason::Error, "{label} must halt turn");
        assert!(
            session.iter_events().any(|ev| matches!(
                &ev.payload,
                SessionEventPayload::ToolResult {
                    call_id,
                    error: Some(e),
                    ..
                } if call_id == "c1" && e.outcome_unknown()
            )),
            "{label} must remain outcome_unknown"
        );
        assert!(
            session.iter_events().any(|ev| matches!(
                &ev.payload,
                SessionEventPayload::ToolResult {
                    call_id,
                    error: Some(e),
                    ..
                } if call_id == "c2" && e.code == "TOOL_BATCH_SKIPPED"
            )),
            "{label} must skip sibling call"
        );

        // Decision 2A: subsequent turn repeating the same call remains fenced.
        enqueue_session_input(
            &mut session,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: format!("op-{label}-2"),
                content: vec![ContentBlock::Text { text: "t2".into() }],
                source: MessageSource::User,
            },
            2,
        )
        .unwrap();
        let retry_model = ScriptedModel(Mutex::new(vec![step_calls(vec![("c3", tool, args)])]));
        let retry_driver = AgentLoopDriver {
            model: &retry_model,
            tools: &host,
            pipeline: &pipe,
            spill: None,
            hooks: &hook,
            clock: &clock,
            supervisor: None,
            max_steps_per_turn: 3,
        };
        let t2 = retry_driver
            .run_turn(&mut session, 2, &header, &step, CostBudget::default())
            .await
            .unwrap();
        assert_eq!(
            t2.reason,
            TurnEndReason::Error,
            "{label} Turn 2 replay must stay blocked under 2A"
        );
        assert!(
            session.iter_events().any(|ev| matches!(
                &ev.payload,
                SessionEventPayload::ToolResult {
                    turn: 2,
                    error: Some(e),
                    ..
                } if e.code == "TOOL_OUTCOME_UNKNOWN"
            )),
            "{label} Turn 2 must record TOOL_OUTCOME_UNKNOWN"
        );
    }

    kernel.dispose().await;
}
