use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_core::agent::ptc::{PtcOutcome, PtcToolInvoker};
use agistack_runtime::{EffectStack, EventEnvelope, HostEventBus, PrincipalContext, RuntimeError};
use tokio::sync::oneshot;

use super::*;

struct PingHost;
#[async_trait]
impl ToolHost for PingHost {
    fn list_tools(&self) -> Vec<String> {
        vec!["ping".into()]
    }
    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == "ping").then(|| ToolDefinition::new("ping", "ping", json!({})))
    }
    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        if name == "ping" {
            ToolRiskMetadata::read_only()
        } else {
            ToolRiskMetadata::fail_closed()
        }
    }
    async fn call(&self, _tool: &str, _input_json: &str) -> CoreResult<String> {
        Ok(r#"{"pong":true}"#.into())
    }
}

struct RunCodeAdvertiser;
#[async_trait]
impl ToolHost for RunCodeAdvertiser {
    fn list_tools(&self) -> Vec<String> {
        vec![RUN_CODE_TOOL.into()]
    }
    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == RUN_CODE_TOOL).then(CompositeToolHost::run_code_definition)
    }
    fn tool_risk(&self, _name: &str) -> ToolRiskMetadata {
        ToolRiskMetadata::elevated()
    }
    async fn call(&self, _tool: &str, _input_json: &str) -> CoreResult<String> {
        Err(CoreError::Tool("should dispatch via event bus".into()))
    }
}

struct StubPtc;
#[async_trait]
impl PtcRuntimePort for StubPtc {
    fn runtime_name(&self) -> &'static str {
        "stub-ptc"
    }

    async fn execute(
        &self,
        _req: &PtcRequest,
        invoker: &dyn PtcToolInvoker,
    ) -> CoreResult<PtcOutcome> {
        let rec = invoker.invoke_tool("sub-1", "ping", json!({})).await?;
        Ok(PtcOutcome {
            output: rec.output.clone(),
            output_truncated: false,
            tool_calls_used: 1,
            fuel_used: 10,
            tool_records: vec![rec],
            spill_id: None,
        })
    }
}

#[tokio::test]
async fn call_with_context_records_llm_call_id_as_ptc_parent_call_id() {
    let host = CompositeToolHost::new(
        "s-ptc",
        SessionLog::new("s-ptc"),
        Arc::new(ToolExecutionPipeline::default()),
    )
    .with_provider(Arc::new(PingHost))
    .with_ptc(Arc::new(StubPtc));

    let step = host.build_tool_step(&[]).unwrap();
    assert_eq!(step.risk_for("ping"), ToolRiskMetadata::read_only());
    assert_eq!(step.risk_for(RUN_CODE_TOOL), ToolRiskMetadata::elevated());

    host.call_with_context(
        "call-llm-99",
        RUN_CODE_TOOL,
        &json!({ "program_id": "prog-alias", "source": "await tools.ping({})" }).to_string(),
    )
    .await
    .unwrap();

    let records = host.drain_ptc_records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].0, "call-llm-99");
    assert_eq!(records[0].1.len(), 1);
}

#[test]
fn run_code_definition_documents_tools_dot_name_api() {
    let def = CompositeToolHost::run_code_definition();
    let desc = def.description.as_deref().unwrap_or("");
    assert!(
        desc.contains("tools.<name>(args)"),
        "expected tools.<name>(args) in description: {desc}"
    );
    assert!(
        !desc.contains("callTool"),
        "stale callTool doc string must not remain: {desc}"
    );
}

#[tokio::test]
async fn ptc_callback_guard_unregisters_handler_synchronously_on_future_drop_timeout() {
    let bus = HostEventBus::new();
    let fx = EffectStack::new();
    let (tx, rx) = oneshot::channel::<String>();
    let tx_slot = Arc::new(Mutex::new(Some(tx)));

    let tx_cb = Arc::clone(&tx_slot);
    bus.handle(
        "agistack.ptc-wasm",
        tool_invoke_topic(RUN_CODE_TOOL),
        Arc::new(move |env| {
            let tx_inner = Arc::clone(&tx_cb);
            Box::pin(async move {
                let topic = env.payload["callback_topic"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if let Some(sender) = tx_inner.lock().unwrap().take() {
                    let _ = sender.send(topic);
                }
                futures::future::pending::<()>().await;
                Ok(json!({}))
            })
        }),
        &fx,
    )
    .unwrap();

    let host = CompositeToolHost::new(
        "s-timeout",
        SessionLog::new("s-timeout"),
        Arc::new(ToolExecutionPipeline::default()),
    )
    .with_provider(Arc::new(PingHost))
    .with_provider(Arc::new(RunCodeAdvertiser))
    .with_event_bus(bus.clone(), PrincipalContext::local_desktop());

    let timed = tokio::time::timeout(
        Duration::from_millis(60),
        host.call_with_context(
            "call-timeout-1",
            RUN_CODE_TOOL,
            &json!({ "source": "await tools.ping({})" }).to_string(),
        ),
    )
    .await;
    assert!(timed.is_err(), "expected timeout dropping future mid-await");

    let topic = rx
        .await
        .expect("handler should have received callback_topic");
    assert!(topic.starts_with("ptc.callback."));

    // PtcCallbackGuard::drop MUST have unregistered the callback topic synchronously!
    let err = bus
        .request(EventEnvelope::new(
            topic,
            "agistack.ptc-wasm",
            &PrincipalContext::local_desktop(),
            json!({ "call_id": "c1", "tool": "ping", "arguments": {} }),
        ))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("no active plugin handles"),
        "expected unregistered callback topic after drop, got: {err}"
    );
    fx.dispose().await;
}

#[tokio::test]
async fn ptc_callback_rejects_spoofed_source_plugin_without_burning_quota() {
    let bus = HostEventBus::new();
    let fx = EffectStack::new();
    let bus_for_handler = bus.clone();

    bus.handle(
        "agistack.ptc-wasm",
        tool_invoke_topic(RUN_CODE_TOOL),
        Arc::new(move |env| {
            let bus_inner = bus_for_handler.clone();
            Box::pin(async move {
                let topic = env.payload["callback_topic"]
                    .as_str()
                    .unwrap()
                    .to_string();
                let caller = PrincipalContext::local_desktop();

                // 1. Three spoofed requests from a non-ptc-wasm plugin MUST be rejected
                // with PermissionDenied and MUST NOT burn the max_tool_calls=1 quota.
                for i in 0..3 {
                    let err = bus_inner
                        .request(EventEnvelope::new(
                            topic.clone(),
                            "ext.spoofed",
                            &caller,
                            json!({ "call_id": format!("spoof-{i}"), "tool": "ping", "arguments": {} }),
                        ))
                        .await
                        .unwrap_err();
                    assert!(
                        matches!(err, RuntimeError::PermissionDenied { .. }),
                        "expected PermissionDenied for spoofed source_plugin, got: {err}"
                    );
                }

                // 2. Genuine agistack.ptc-wasm call #1 succeeds (quota intact!).
                let rec = bus_inner
                    .request(EventEnvelope::new(
                        topic.clone(),
                        "agistack.ptc-wasm",
                        &caller,
                        json!({ "call_id": "real-1", "tool": "ping", "arguments": {} }),
                    ))
                    .await
                    .unwrap();

                // 3. Genuine agistack.ptc-wasm call #2 exceeds max_tool_calls=1.
                let quota_err = bus_inner
                    .request(EventEnvelope::new(
                        topic,
                        "agistack.ptc-wasm",
                        &caller,
                        json!({ "call_id": "real-2", "tool": "ping", "arguments": {} }),
                    ))
                    .await
                    .unwrap_err();
                assert!(
                    quota_err.to_string().contains("PTC_QUOTA"),
                    "expected PTC_QUOTA on second genuine call, got: {quota_err}"
                );

                Ok(json!({
                    "output": rec["output"],
                    "output_truncated": false,
                    "tool_calls_used": 1,
                    "fuel_used": 10,
                    "ptc_records": [rec],
                }))
            })
        }),
        &fx,
    )
    .unwrap();

    let host = CompositeToolHost::new(
        "s-spoof",
        SessionLog::new("s-spoof"),
        Arc::new(ToolExecutionPipeline::default()),
    )
    .with_provider(Arc::new(PingHost))
    .with_provider(Arc::new(RunCodeAdvertiser))
    .with_event_bus(bus.clone(), PrincipalContext::local_desktop());

    let out = host
        .call_with_context(
            "call-spoof-1",
            RUN_CODE_TOOL,
            &json!({
                "source": "await tools.ping({})",
                "allowed_tools": ["ping"],
                "max_tool_calls": 1
            })
            .to_string(),
        )
        .await
        .unwrap();
    assert!(out.output_json.contains("pong"));
    fx.dispose().await;
}

struct CapturingPtc {
    seen_allowed: Arc<Mutex<Vec<Vec<String>>>>,
    seen_max_calls: Arc<Mutex<Vec<usize>>>,
    attempt_ping: bool,
}

#[async_trait]
impl PtcRuntimePort for CapturingPtc {
    fn runtime_name(&self) -> &'static str {
        "capturing-ptc"
    }

    async fn execute(
        &self,
        req: &PtcRequest,
        invoker: &dyn PtcToolInvoker,
    ) -> CoreResult<PtcOutcome> {
        self.seen_allowed
            .lock()
            .unwrap()
            .push(req.allowed_tools.clone());
        self.seen_max_calls
            .lock()
            .unwrap()
            .push(req.quota.max_tool_calls);
        if self.attempt_ping {
            let rec = invoker.invoke_tool("sub-1", "ping", json!({})).await?;
            return Ok(PtcOutcome {
                output: rec.output.clone(),
                output_truncated: false,
                tool_calls_used: 1,
                fuel_used: 10,
                tool_records: vec![rec],
                spill_id: None,
            });
        }
        Ok(PtcOutcome {
            output: json!({"pure": true}),
            output_truncated: false,
            tool_calls_used: 0,
            fuel_used: 5,
            tool_records: vec![],
            spill_id: None,
        })
    }
}

#[tokio::test]
async fn direct_run_code_explicit_empty_allowed_tools_fails_closed() {
    let seen_allowed = Arc::new(Mutex::new(Vec::new()));
    let seen_max_calls = Arc::new(Mutex::new(Vec::new()));
    let host = CompositeToolHost::new(
        "s-empty-direct",
        SessionLog::new("s-empty-direct"),
        Arc::new(ToolExecutionPipeline::default()),
    )
    .with_provider(Arc::new(PingHost))
    .with_ptc(Arc::new(CapturingPtc {
        seen_allowed: Arc::clone(&seen_allowed),
        seen_max_calls: Arc::clone(&seen_max_calls),
        attempt_ping: true,
    }));

    // Explicit `allowed_tools: []` MUST pass an empty allowlist, zero max_tool_calls,
    // and deny nested `ping` invocation.
    let err = host
        .call_with_context(
            "call-empty-1",
            RUN_CODE_TOOL,
            &json!({ "source": "await tools.ping({})", "allowed_tools": [] }).to_string(),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("PTC_TOOL_NOT_ALLOWED"),
        "expected PTC_TOOL_NOT_ALLOWED for explicit empty allowed_tools, got: {err}"
    );
    assert_eq!(seen_allowed.lock().unwrap()[0], Vec::<String>::new());
    assert_eq!(seen_max_calls.lock().unwrap()[0], 0);

    // Omitting `allowed_tools` or passing `null` still inherits session tools (`ping`).
    let ok = host
        .call_with_context(
            "call-null-2",
            RUN_CODE_TOOL,
            &json!({ "source": "await tools.ping({})", "allowed_tools": null }).to_string(),
        )
        .await
        .unwrap();
    assert!(ok.output_json.contains("pong"));
    assert_eq!(seen_allowed.lock().unwrap()[1], vec!["ping".to_string()]);
    assert!(seen_max_calls.lock().unwrap()[1] >= 1);
}

#[tokio::test]
async fn event_bus_run_code_explicit_empty_allowed_tools_fails_closed() {
    let bus = HostEventBus::new();
    let fx = EffectStack::new();
    let bus_for_handler = bus.clone();
    let captured_payloads = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_cb = Arc::clone(&captured_payloads);

    bus.handle(
        "agistack.ptc-wasm",
        tool_invoke_topic(RUN_CODE_TOOL),
        Arc::new(move |env| {
            let bus_inner = bus_for_handler.clone();
            let cap = Arc::clone(&captured_cb);
            Box::pin(async move {
                cap.lock().unwrap().push(env.payload.clone());
                let topic = env.payload["callback_topic"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let caller = PrincipalContext::local_desktop();

                // Even if guest/plugin tries to invoke nested `ping` via callback when
                // `allowed_tools: []` was passed, the callback handler MUST reject it.
                if env.payload["host_allowed_tools"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
                {
                    let cb_err = bus_inner
                        .request(EventEnvelope::new(
                            topic,
                            "agistack.ptc-wasm",
                            &caller,
                            json!({ "call_id": "nested-1", "tool": "ping", "arguments": {} }),
                        ))
                        .await
                        .unwrap_err();
                    assert!(
                        cb_err.to_string().contains("PTC_QUOTA")
                            || cb_err.to_string().contains("PTC_TOOL_NOT_ALLOWED"),
                        "expected fail-closed nested callback denial, got: {cb_err}"
                    );
                }

                Ok(json!({
                    "output": { "ok": true },
                    "output_truncated": false,
                    "tool_calls_used": 0,
                    "fuel_used": 5,
                    "ptc_records": [],
                }))
            })
        }),
        &fx,
    )
    .unwrap();

    let host = CompositeToolHost::new(
        "s-empty-bus",
        SessionLog::new("s-empty-bus"),
        Arc::new(ToolExecutionPipeline::default()),
    )
    .with_provider(Arc::new(PingHost))
    .with_provider(Arc::new(RunCodeAdvertiser))
    .with_event_bus(bus.clone(), PrincipalContext::local_desktop());

    // 1. Explicit `allowed_tools: []` forwards empty `host_allowed_tools` & `max_tool_calls: 0`.
    host.call_with_context(
        "call-bus-empty",
        RUN_CODE_TOOL,
        &json!({ "source": "return 1;", "allowed_tools": [] }).to_string(),
    )
    .await
    .unwrap();

    // 2. Omitted `allowed_tools` still forwards `["ping"]` and non-zero `max_tool_calls`.
    host.call_with_context(
        "call-bus-omitted",
        RUN_CODE_TOOL,
        &json!({ "source": "return 2;" }).to_string(),
    )
    .await
    .unwrap();

    {
        let seen = captured_payloads.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0]["host_allowed_tools"], json!([]));
        assert_eq!(seen[0]["arguments"]["allowed_tools"], json!([]));
        assert_eq!(seen[0]["max_tool_calls"], json!(0));
        assert_eq!(seen[1]["host_allowed_tools"], json!(["ping"]));
        assert!(seen[1]["max_tool_calls"].as_u64().unwrap_or(0) >= 1);
    }

    fx.dispose().await;
}
