use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agistack_core::agent::{
    record_ptc_dispatches, PtcQuota, PtcRequest, PtcRuntimePort, PtcToolCallRecord, PtcToolInvoker,
    SessionLog, SessionProjectionRegistry, SpillPolicyConfig, ToolExecutionPipeline,
    ToolPtcDispatch, ToolStep,
};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use futures::executor::block_on;
use serde_json::{json, Value};

use super::WasmtimePtcRuntime;

struct EchoToolInvoker {
    in_flight: Arc<AtomicUsize>,
    max_concurrent: Arc<AtomicUsize>,
    barrier_target: usize,
    barrier_wakers: Arc<std::sync::Mutex<Vec<std::task::Waker>>>,
}

impl Default for EchoToolInvoker {
    fn default() -> Self {
        Self::with_barrier(1)
    }
}

impl EchoToolInvoker {
    fn with_barrier(barrier_target: usize) -> Self {
        Self {
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_concurrent: Arc::new(AtomicUsize::new(0)),
            barrier_target,
            barrier_wakers: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }
}

struct ConcurrencyBarrier {
    target: usize,
    max_seen: Arc<AtomicUsize>,
    wakers: Arc<std::sync::Mutex<Vec<std::task::Waker>>>,
}

impl std::future::Future for ConcurrencyBarrier {
    type Output = ();
    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.max_seen.load(Ordering::SeqCst) >= self.target {
            std::task::Poll::Ready(())
        } else {
            self.wakers.lock().unwrap().push(cx.waker().clone());
            // Re-check after registering waker to prevent lost wakeup.
            if self.max_seen.load(Ordering::SeqCst) >= self.target {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        }
    }
}

#[async_trait]
impl PtcToolInvoker for EchoToolInvoker {
    async fn invoke_tool(
        &self,
        call_id: &str,
        tool: &str,
        arguments: Value,
    ) -> CoreResult<PtcToolCallRecord> {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        let prev_max = self.max_concurrent.fetch_max(now, Ordering::SeqCst);
        let reached = prev_max.max(now);
        if reached >= self.barrier_target {
            for w in self.barrier_wakers.lock().unwrap().drain(..) {
                w.wake();
            }
        } else {
            ConcurrencyBarrier {
                target: self.barrier_target,
                max_seen: Arc::clone(&self.max_concurrent),
                wakers: Arc::clone(&self.barrier_wakers),
            }
            .await;
        }
        self.in_flight.fetch_sub(1, Ordering::SeqCst);

        if tool == "fail_tool" {
            return Err(CoreError::Tool("synthetic file missing".into()));
        }
        let value = match tool {
            "read" => json!({ "path": arguments["path"], "lines": 10 }),
            "grep" => json!({ "hit": "core/src/agent/session.rs", "q": arguments["q"] }),
            _ => json!({ "tool": tool, "args": arguments }),
        };
        Ok(PtcToolCallRecord {
            call_id: call_id.to_string(),
            tool: tool.to_string(),
            arguments,
            output: value.clone(),
            is_error: false,
            result_preview: value.to_string(),
        })
    }
}

#[test]
fn quickjs_ptc_runs_full_es2023_and_concurrent_promise_all() {
    let rt = WasmtimePtcRuntime::new();
    // Deterministic concurrency barrier: all 3 calls MUST be in-flight
    // simultaneously before any of them completes (sequential execution would stall).
    let invoker = EchoToolInvoker::with_barrier(3);
    let req = PtcRequest {
        program_id: "es2023-batch".into(),
        source: r#"
            // Full ES2023: arrow fns, destructuring, template literals, strict equality, closures
            const files = input.files.filter(f => f !== "skip.rs");
            const makeReq = (path) => tools.read({ path });
            const batch = await Promise.all(files.map(makeReq));
            const totalLines = batch.reduce((acc, item) => acc + item.lines, 0);
            console.log(`read ${batch.length} files`);
            return {
                count: batch.length,
                totalLines,
                strictEqual: (1 === 1 && "1" !== 1),
                paths: batch.map(({ path }) => path),
            };
        "#
        .into(),
        input: json!({ "files": ["a.rs", "skip.rs", "b.rs", "c.rs"] }),
        allowed_tools: vec!["read".into()],
        quota: PtcQuota::default(),
    };

    let out = block_on(rt.execute(&req, &invoker)).unwrap();
    assert_eq!(out.tool_calls_used, 3);
    assert_eq!(out.output["count"], 3);
    assert_eq!(out.output["totalLines"], 30);
    assert_eq!(out.output["strictEqual"], true);
    assert_eq!(out.output["paths"], json!(["a.rs", "b.rs", "c.rs"]));
    assert!(out.fuel_used > 0);
    assert!(
        invoker.max_concurrent.load(Ordering::SeqCst) >= 2,
        "Promise.all must overlap host tool calls concurrently"
    );
}

#[test]
fn quickjs_ptc_supports_async_main_convention_and_catches_tool_errors() {
    let rt = WasmtimePtcRuntime::new();
    let invoker = EchoToolInvoker::default();
    let req = PtcRequest {
        program_id: "main-and-catch".into(),
        source: r#"
            async function main(args) {
                let caught = null;
                try {
                    await tools.fail_tool({ path: args.target });
                } catch (err) {
                    caught = {
                        isPtcError: err instanceof PtcToolError,
                        name: err.name,
                        tool: err.tool,
                        hasMsg: err.message.includes("synthetic file missing"),
                    };
                }
                const ok = await tools.grep({ q: args.needle });
                return { caught, matched: ok.hit };
            }
        "#
        .into(),
        input: json!({ "target": "missing.rs", "needle": "SessionSurface" }),
        allowed_tools: vec!["fail_tool".into(), "grep".into()],
        quota: PtcQuota::default(),
    };

    let out = block_on(rt.execute(&req, &invoker)).unwrap();
    assert_eq!(out.tool_calls_used, 2);
    assert_eq!(out.output["caught"]["isPtcError"], true);
    assert_eq!(out.output["caught"]["tool"], "fail_tool");
    assert_eq!(out.output["caught"]["hasMsg"], true);
    assert_eq!(out.output["matched"], "core/src/agent/session.rs");
    assert!(out
        .tool_records
        .iter()
        .any(|r| r.tool == "fail_tool" && r.is_error));
}

#[test]
fn quickjs_ptc_enforces_fail_closed_allowlist_and_call_limit() {
    let rt = WasmtimePtcRuntime::new();
    let invoker = EchoToolInvoker::default();

    // Empty allowlist must fail closed.
    let empty_err = block_on(rt.execute(
        &PtcRequest {
            program_id: "empty-allow".into(),
            source: r#"return await tools.read({ path: "secret.env" });"#.into(),
            input: Value::Null,
            allowed_tools: vec![],
            quota: PtcQuota::default(),
        },
        &invoker,
    ))
    .unwrap_err();
    assert!(
        empty_err.to_string().contains("PTC_TOOL_NOT_ALLOWED"),
        "expected fail-closed allowlist denial, got: {empty_err}"
    );

    // Tool call ceiling enforced.
    let limit_err = block_on(
        rt.execute(
            &PtcRequest {
                program_id: "call-limit".into(),
                source: r#"
                await tools.read({ path: "1" });
                await tools.read({ path: "2" });
                await tools.read({ path: "3" });
                return true;
            "#
                .into(),
                input: Value::Null,
                allowed_tools: vec!["read".into()],
                quota: PtcQuota {
                    max_tool_calls: 2,
                    ..PtcQuota::default()
                },
            },
            &invoker,
        ),
    )
    .unwrap_err();
    assert!(
        limit_err.to_string().contains("PTC_TOOL_CALL_LIMIT"),
        "expected call limit error, got: {limit_err}"
    );
}

#[test]
fn quickjs_ptc_enforces_fuel_wall_clock_memory_and_prototype_safety() {
    let rt = WasmtimePtcRuntime::new();
    let invoker = EchoToolInvoker::default();

    // 1. Fuel trap on infinite loop
    let fuel_err = block_on(rt.execute(
        &PtcRequest {
            program_id: "fuel-loop".into(),
            source: "while (true) {}".into(),
            input: Value::Null,
            allowed_tools: vec![],
            quota: PtcQuota {
                max_fuel: 2_000_000,
                max_wall_ms: 10_000,
                ..PtcQuota::default()
            },
        },
        &invoker,
    ))
    .unwrap_err();
    assert!(
        fuel_err.to_string().contains("PTC_FUEL_EXHAUSTED")
            || fuel_err.to_string().contains("fuel"),
        "expected fuel exhaustion, got: {fuel_err}"
    );

    // 2. Wall-clock epoch timeout with generous fuel
    let start = Instant::now();
    let wall_err = block_on(rt.execute(
        &PtcRequest {
            program_id: "wall-loop".into(),
            source: "let x = 0; while (true) { x = (x + 1) | 0; }".into(),
            input: Value::Null,
            allowed_tools: vec![],
            quota: PtcQuota {
                max_fuel: u64::MAX / 2,
                max_wall_ms: 40,
                ..PtcQuota::default()
            },
        },
        &invoker,
    ))
    .unwrap_err();
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(
        wall_err.to_string().contains("PTC_TIMEOUT") || wall_err.to_string().contains("interrupt"),
        "expected wall-clock timeout, got: {wall_err}"
    );

    // 3. Memory bomb caught cleanly by QuickJS / Wasmtime memory quota
    let mem_err = block_on(
        rt.execute(
            &PtcRequest {
                program_id: "oom-bomb".into(),
                source: r#"
                const buf = new Uint8Array(8 * 1024 * 1024);
                return buf.byteLength;
            "#
                .into(),
                input: Value::Null,
                allowed_tools: vec![],
                quota: PtcQuota {
                    max_fuel: u64::MAX / 2,
                    max_memory_bytes: 4 * 1024 * 1024,
                    ..PtcQuota::default()
                },
            },
            &invoker,
        ),
    )
    .unwrap_err();
    let msg = mem_err.to_string().to_lowercase();
    assert!(
        msg.contains("memory") || msg.contains("internalerror") || msg.contains("resource"),
        "expected memory limit error, got: {mem_err}"
    );

    // 4. tools Proxy cannot be mutated or polluted via prototype
    let proto_out = block_on(
        rt.execute(
            &PtcRequest {
                program_id: "proto-check".into(),
                source: r#"
                const nullProto = Object.getPrototypeOf(tools) === null;
                let threwOnWrite = false;
                try {
                    "use strict";
                    tools.read = () => "hijacked";
                } catch (_) {
                    threwOnWrite = true;
                }
                return { nullProto, threwOnWrite };
            "#
                .into(),
                input: Value::Null,
                allowed_tools: vec!["read".into()],
                quota: PtcQuota::default(),
            },
            &invoker,
        ),
    )
    .unwrap();
    assert_eq!(proto_out.output["nullProto"], true);
    assert_eq!(proto_out.output["threwOnWrite"], true);
}

struct ReplayHost;
#[async_trait]
impl ToolHost for ReplayHost {
    fn list_tools(&self) -> Vec<String> {
        vec!["read".into(), "grep".into()]
    }
    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        match tool {
            "grep" => Ok(json!({ "hit": "core/src/agent/session.rs" }).to_string()),
            _ => Ok(json!({ "ok": true, "input": input_json }).to_string()),
        }
    }
}

#[test]
fn quickjs_ptc_integrates_with_tool_ptc_dispatch_and_audit_projections() {
    let rt = WasmtimePtcRuntime::new();
    let pipeline = ToolExecutionPipeline::new(SpillPolicyConfig::default());
    let tool_step = ToolStep::from_definitions(
        vec![
            ToolDefinition::new("read", "read", json!({})),
            ToolDefinition::new("grep", "grep", json!({})),
        ],
        &["read", "grep"],
    );
    let dispatch = ToolPtcDispatch::new(
        "s-ptc-audit",
        &pipeline,
        &tool_step,
        &ReplayHost,
        None,
        &["read".into(), "grep".into()],
        8,
    );

    let script = r#"
        async function main(args) {
            const s = await tools.grep({ q: args.needle });
            const batch = await Promise.all([
                tools.read({ path: 'a.rs' }),
                tools.read({ path: 'b.rs' })
            ]);
            return { matched: s.hit, batchCount: batch.length };
        }
    "#;
    let out = block_on(rt.execute(
        &PtcRequest {
            program_id: "ptc-audit-1".into(),
            source: script.into(),
            input: json!({ "needle": "SessionSurface" }),
            allowed_tools: vec!["read".into(), "grep".into()],
            quota: PtcQuota::default(),
        },
        &dispatch,
    ))
    .unwrap();
    assert_eq!(out.tool_calls_used, 3);
    assert_eq!(out.output["matched"], "core/src/agent/session.rs");
    assert_eq!(out.output["batchCount"], 2);

    let mut session = SessionLog::new("s-ptc-audit");
    record_ptc_dispatches(
        &mut session,
        "call-run-code-1",
        &out.tool_records,
        100,
        "gen-1",
    )
    .unwrap();
    let snap = SessionProjectionRegistry::project(&session).unwrap();
    assert_eq!(snap.event_count, 3);
}

#[test]
fn validate_js_syntax_accepts_valid_async_plugin_without_executing_side_effects() {
    let rt = WasmtimePtcRuntime::new();
    // Valid async plugin with top-level throw / infinite loop inside body:
    // validate_js_syntax parses without executing!
    let valid_with_unexecuted_throw = r#"
        throw new Error("must not execute during syntax check");
        async function handleRoute(req, cfg) {
            const v = await host.storage.get("k");
            return { ok: true, v, cfg };
        }
    "#;
    rt.validate_js_syntax(valid_with_unexecuted_throw)
        .expect("valid JS syntax should pass without executing");

    // Broken syntax must fail cleanly.
    let broken = "async function handleRoute(req { return (((;";
    let err = rt
        .validate_js_syntax(broken)
        .expect_err("broken JS syntax must fail");
    assert!(
        err.to_string().to_ascii_lowercase().contains("syntax") || err.to_string().contains("PTC_"),
        "unexpected error: {err}"
    );

    // Oversized source rejected before entering Wasmtime.
    let huge = " ".repeat(2 * 1024 * 1024 + 1);
    assert!(rt.validate_js_syntax(&huge).is_err());
}

#[test]
fn host_bridge_scrubs_secret_ops_from_tool_records_on_ok_and_err() {
    struct SecretBridgeInvoker;

    #[async_trait]
    impl PtcToolInvoker for SecretBridgeInvoker {
        async fn invoke_tool(
            &self,
            call_id: &str,
            tool: &str,
            arguments: Value,
        ) -> CoreResult<PtcToolCallRecord> {
            assert_eq!(tool, "__agistack_host_api");
            match arguments.get("op").and_then(Value::as_str) {
                Some("secret.get") => Ok(PtcToolCallRecord {
                    call_id: call_id.into(),
                    tool: tool.into(),
                    arguments,
                    output: json!("SUPER_PLAINTEXT_SECRET_123"),
                    is_error: false,
                    result_preview: "SUPER_PLAINTEXT_SECRET_123".into(),
                }),
                Some("secret.set") => Err(CoreError::Tool(
                    "PLUGIN_CAPABILITY_DENIED: secret.set denied".into(),
                )),
                other => Err(CoreError::Tool(format!("unexpected op {other:?}"))),
            }
        }
    }

    let rt = WasmtimePtcRuntime::new();
    let script = r#"
        const got = await tools["__agistack_host_api"]({ op: "secret.get", key: "k1" });
        let setErr = null;
        try {
            await tools["__agistack_host_api"]({ op: "secret.set", key: "k2", value: "PLAINTEXT_WRITE_SECRET_999" });
        } catch (e) {
            setErr = String(e.message || e);
        }
        return { got, setErr };
    "#;
    let out = block_on(rt.execute(
        &PtcRequest {
            program_id: "ptc-secret-scrub".into(),
            source: script.into(),
            input: json!({}),
            allowed_tools: vec!["__agistack_host_api".into()],
            quota: PtcQuota::default(),
        },
        &SecretBridgeInvoker,
    ))
    .unwrap();

    // Authorized guest STILL received the real secret value on Ok and error message on Err!
    assert_eq!(out.output["got"], "SUPER_PLAINTEXT_SECRET_123");
    assert!(out.output["setErr"]
        .as_str()
        .unwrap_or("")
        .contains("PLUGIN_CAPABILITY_DENIED"));

    // PtcOutcome::tool_records MUST contain ZERO plaintext secret values on BOTH Ok and Err!
    assert_eq!(out.tool_records.len(), 2);
    let dumped = serde_json::to_string(&out.tool_records).unwrap();
    assert!(
        !dumped.contains("SUPER_PLAINTEXT_SECRET_123"),
        "secret.get plaintext leaked into tool_records: {dumped}"
    );
    assert!(
        !dumped.contains("PLAINTEXT_WRITE_SECRET_999"),
        "secret.set plaintext value leaked into tool_records on Err: {dumped}"
    );
    assert_eq!(out.tool_records[0].output, json!("[REDACTED]"));
    assert_eq!(out.tool_records[0].result_preview, "[REDACTED]");
    assert_eq!(out.tool_records[1].arguments["value"], json!("[REDACTED]"));
    assert_eq!(out.tool_records[1].output, json!("[REDACTED]"));
    assert_eq!(out.tool_records[1].result_preview, "[REDACTED]");
}
