use std::{io, time::Duration};

use agistack_plugin_abi::PluginManifestV2;
use agistack_runtime::WasmJsExecutorPort;
use serde_json::{json, Value};
use tokio::io::{duplex, split, DuplexStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::*;
use crate::wasm_module::tests::fixture_with_import;
use crate::WasmtimePtcRuntime;

pub(crate) fn manifest() -> PluginManifestV2 {
    serde_json::from_value(json!({
        "schema_version": "2.2",
        "id": "test.process", "name": "Reports", "version": "1.0.0",
        "runtime": {
            "kind": "wasm_module", "parallel": true, "entry": "backend/plugin.wasm",
            "execution": "process", "activation": "on_request",
            "limits": {"max_memory_bytes": 1_048_576}
        },
        "routes": [{"method": "GET", "path": "/summary"}],
        "permissions": {"required": ["route:register:/summary", "event:request:service.read"]}
    }))
    .unwrap()
}

fn init(manifest: PluginManifestV2, wasm: &[u8]) -> HostFrame {
    HostFrame::Init {
        version: VERSION,
        manifest: Box::new(manifest),
        config: json!({}),
        wasm: encode_wasm(wasm).unwrap(),
    }
}

fn invoke(id: u64) -> HostFrame {
    HostFrame::Invoke {
        id,
        kind: 2,
        config: json!({}),
        request: json!({}),
    }
}

async fn receive(pipe: &mut DuplexStream) -> WorkerFrame {
    timeout(Duration::from_secs(15), read_frame(pipe))
        .await
        .unwrap()
        .unwrap()
}

type Running = (DuplexStream, JoinHandle<io::Result<()>>);

async fn launch(frame: HostFrame) -> Running {
    launch_with(frame, serve).await
}

async fn launch_portable(frame: HostFrame) -> Running {
    launch_with(frame, worker::serve_portable).await
}

async fn launch_with<F>(
    frame: HostFrame,
    run: impl FnOnce(tokio::io::ReadHalf<DuplexStream>, tokio::io::WriteHalf<DuplexStream>) -> F,
) -> Running
where
    F: std::future::Future<Output = io::Result<()>> + Send + 'static,
{
    // Tiny pipes force partial reads across both the initialization and call frames.
    let (mut parent, worker) = duplex(73);
    let (reader, writer) = split(worker);
    let handle = tokio::spawn(run(reader, writer));
    write_frame(&mut parent, &frame).await.unwrap();
    (parent, handle)
}

#[tokio::test]
async fn validation_never_starts_guest_and_init_checks_version_manifest_and_activation() {
    let expected = manifest();
    let trap = fixture_with_import(
        &expected,
        "unreachable",
        "i64.const 0",
        "events_request",
        Value::Null,
    );
    assert!(WasmtimePtcRuntime::new()
        .compile_wasm_module(&trap, expected.clone())
        .is_err());
    let validate = HostFrame::Validate {
        version: VERSION,
        manifest: Box::new(expected.clone()),
        wasm: encode_wasm(&trap).unwrap(),
    };
    let (mut pipe, worker) = launch(validate).await;
    assert!(matches!(
        receive(&mut pipe).await,
        WorkerFrame::Ready { version: VERSION }
    ));
    worker.await.unwrap().unwrap();

    let bad_version = HostFrame::Validate {
        version: VERSION + 1,
        manifest: Box::new(expected),
        wasm: encode_wasm(&trap).unwrap(),
    };
    let (mut pipe, worker) = launch(bad_version).await;
    assert!(matches!(receive(&mut pipe).await, WorkerFrame::Rejected));
    worker.await.unwrap().unwrap();
    check_init_rejections(launch).await;
}

#[tokio::test]
async fn portable_init_rejects_mismatched_manifest_and_failed_activation() {
    check_init_rejections(launch_portable).await;
}

#[tokio::test]
async fn cold_process_prepares_bytecode_before_the_native_pool() {
    let expected = manifest();
    let code = fixture_with_import(&expected, "", "i64.const 0", "events_request", Value::Null);
    let engine = crate::ptc::worker_engine().unwrap();
    let mode = super::startup::Mode::Request { empty_cache: true };
    let first = super::startup::prepare(init(expected, &code), engine, mode)
        .await
        .unwrap()
        .unwrap();
    let native = first
        .promotion
        .expect("expected portable startup")
        .await
        .unwrap();
    assert!(native.matches_settings(&json!({})));
    first.module.shutdown().await;
    native.shutdown().await;
}

#[tokio::test]
async fn cold_process_preserves_in_flight_callbacks_across_compilation() {
    check_callback_cancellation(async |frame| {
        launch_with(frame, |input, output| serve_on_demand(input, output, true)).await
    })
    .await;
}

#[tokio::test]
async fn populated_cache_can_still_miss_and_serve_the_verified_module() {
    // A populated cache hint is not proof of a hit for the requested module.
    // The test engine has no machine-code cache.
    check_callback_cancellation(async |frame| {
        launch_with(frame, |input, output| serve_on_demand(input, output, false)).await
    })
    .await;
}

#[tokio::test]
async fn failure_and_cancellation_trigger_promotion_with_an_older_callback_in_flight() {
    for cancel in [false, true] {
        let m = manifest();
        let code = fixture_with_import(
            &m,
            "",
            "local.get 1 i32.load8_u i32.const 48 i32.eq if unreachable end call $request",
            "events_request",
            json!({"topic":"service.read","payload":{}}),
        );
        let mut running = startup::prepare(
            init(m, &code),
            crate::ptc::worker_engine().unwrap(),
            startup::Mode::Request { empty_cache: true },
        )
        .await
        .unwrap()
        .unwrap();
        let promote = running.promotion.take().unwrap();
        let (done, promoted) = tokio::sync::oneshot::channel();
        running.promotion = Some(Box::pin(async move {
            let native = promote.await?;
            done.send(()).unwrap();
            Ok(native)
        }));
        let (mut pipe, child) = duplex(73);
        let (input, output) = split(child);
        let worker = tokio::spawn(worker::serve_ready(input, output, running));
        write_frame(&mut pipe, &invoke(1)).await.unwrap();
        assert!(matches!(
            receive(&mut pipe).await,
            WorkerFrame::Call { id: 1, .. }
        ));
        if cancel {
            write_frame(&mut pipe, &invoke(2)).await.unwrap();
            assert!(matches!(
                receive(&mut pipe).await,
                WorkerFrame::Call { id: 2, .. }
            ));
            write_frame(&mut pipe, &HostFrame::Cancel { id: 2 })
                .await
                .unwrap();
        } else {
            let trap = HostFrame::Invoke {
                id: 2,
                kind: 2,
                config: json!({}),
                request: json!(0),
            };
            write_frame(&mut pipe, &trap).await.unwrap();
            assert!(matches!(
                receive(&mut pipe).await,
                WorkerFrame::Response {
                    id: 2,
                    result: Err(_)
                }
            ));
        }
        timeout(Duration::from_secs(15), promoted)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(receive(&mut pipe).await, WorkerFrame::Promoted));
        write_frame(&mut pipe, &invoke(3)).await.unwrap();
        assert!(matches!(
            receive(&mut pipe).await,
            WorkerFrame::Call { id: 3, .. }
        ));
        for id in [3, 1] {
            let reply = HostFrame::Reply {
                id,
                call_id: 1,
                result: Ok(json!(id)),
            };
            write_frame(&mut pipe, &reply).await.unwrap();
            assert!(
                matches!(receive(&mut pipe).await, WorkerFrame::Response { id: owner, result: Ok(value) } if owner == id && value == json!(id))
            );
        }
        drop(pipe);
        worker.await.unwrap().unwrap();
    }
}

async fn check_init_rejections(launch: impl AsyncFn(HostFrame) -> Running) {
    let expected = manifest();
    let build = |activation: &str| {
        fixture_with_import(
            &expected,
            activation,
            "i64.const 0",
            "events_request",
            json!({"topic":"service.read","payload":{}}),
        )
    };
    let mut wrong = expected.clone();
    wrong.id = "test.mismatch".into();
    for frame in [
        init(wrong, &build("")),
        init(expected.clone(), &build("unreachable")),
        init(expected.clone(), &build("call $request drop")),
        init(expected.clone(), &build("i32.const 16 memory.grow drop")),
    ] {
        let (mut pipe, worker) = launch(frame).await;
        assert!(matches!(receive(&mut pipe).await, WorkerFrame::Rejected));
        worker.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn bound_callbacks_are_correlated_and_each_call_has_fresh_memory() {
    check_callback_cancellation(launch).await;
}

#[tokio::test]
async fn portable_callbacks_match_their_invocation_and_ignore_late_replies_after_cancel() {
    check_callback_cancellation(launch_portable).await;
}

async fn receive_call_or_response(pipe: &mut DuplexStream) -> WorkerFrame {
    loop {
        match receive(pipe).await {
            WorkerFrame::Promoted => continue,
            frame => return frame,
        }
    }
}

async fn check_callback_cancellation(launch: impl AsyncFn(HostFrame) -> Running) {
    let m = manifest();
    let code = fixture_with_import(
        &m,
        "",
        "global.get $count if unreachable end i32.const 1 global.set $count call $request",
        "events_request_bound",
        json!({"target_plugin_id":"test.service", "topic":"service.read", "payload":{"n":42}}),
    );
    let (mut pipe, worker) = launch(init(m, &code)).await;
    assert!(matches!(
        receive(&mut pipe).await,
        WorkerFrame::Ready { version: VERSION }
    ));
    for id in 1..=3 {
        write_frame(&mut pipe, &invoke(id)).await.unwrap();
        let WorkerFrame::Call {
            id: owner,
            call_id: 1,
            call:
                HostCall::EventsRequestBound {
                    target_plugin_id,
                    topic,
                    payload,
                },
        } = receive_call_or_response(&mut pipe).await
        else {
            panic!("expected bound callback")
        };
        assert_eq!(owner, id);
        assert_eq!(target_plugin_id, "test.service");
        assert_eq!(topic, "service.read");
        assert_eq!(payload, json!({"n": 42}));
    }
    write_frame(&mut pipe, &HostFrame::Cancel { id: 2 })
        .await
        .unwrap();
    for id in [3, 2, 1] {
        write_frame(
            &mut pipe,
            &HostFrame::Reply {
                id,
                call_id: 1,
                result: Ok(json!(id)),
            },
        )
        .await
        .unwrap();
        if id == 2 {
            continue;
        }
        let WorkerFrame::Response {
            id: owner,
            result: Ok(value),
        } = receive_call_or_response(&mut pipe).await
        else {
            panic!("expected response")
        };
        assert_eq!(owner, id);
        assert_eq!(value, json!(id));
    }
    write_frame(&mut pipe, &HostFrame::Shutdown).await.unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn pooled_stores_reset_memory_globals_and_never_bypass_activation_for_new_settings() {
    check_isolation(launch).await;
}

#[tokio::test]
async fn portable_calls_isolate_memory_globals_and_activation_after_success_and_cancellation() {
    check_isolation(launch_portable).await;
}

async fn check_isolation(launch: impl AsyncFn(HostFrame) -> Running) {
    let m = manifest();
    let code = fixture_with_import(
        &m,
        // Only the original object-shaped configuration should activate.
        "local.get 0 i32.load8_u i32.const 123 i32.ne if unreachable end",
        r#"
        global.get $count if unreachable end
        i32.const 6144 i32.load if unreachable end
        memory.size i32.const 1 i32.ne if unreachable end
        i32.const 1 global.set $count
        i32.const 6144 i32.const 19 i32.store
        i32.const 1 memory.grow drop
        call $request"#,
        "events_request",
        json!({"topic":"service.read","payload":{}}),
    );
    let (mut pipe, worker) = launch(init(m, &code)).await;
    assert!(matches!(
        receive(&mut pipe).await,
        WorkerFrame::Ready { .. }
    ));
    // Test a mismatched configuration before consuming the first ready
    // instance, and again after the worker has started preparing a spare.
    for id in 1..=(MAX_IN_FLIGHT as u64 + 4) {
        if id == 1 || id == 4 {
            let mut frame = invoke(id);
            if let HostFrame::Invoke { config, .. } = &mut frame {
                *config = json!(0);
            }
            write_frame(&mut pipe, &frame).await.unwrap();
            assert!(matches!(
                receive(&mut pipe).await,
                WorkerFrame::Response { id: actual, result: Err(_) } if actual == id
            ));
            continue;
        }
        write_frame(&mut pipe, &invoke(id)).await.unwrap();
        assert!(matches!(
            receive(&mut pipe).await,
            WorkerFrame::Call { id: actual, call_id: 1, .. } if actual == id
        ));
        if id == 6 {
            // The guest already dirtied its state before reaching the import.
            write_frame(&mut pipe, &HostFrame::Cancel { id })
                .await
                .unwrap();
            continue;
        }
        write_frame(
            &mut pipe,
            &HostFrame::Reply {
                id,
                call_id: 1,
                result: Ok(json!(id)),
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            receive(&mut pipe).await,
            WorkerFrame::Response { id: actual, result: Ok(value) }
                if actual == id && value == json!(id)
        ));
    }
    drop(pipe);
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn capability_requests_are_bounded_and_only_carry_declared_fields() {
    check_host_call_budget(launch).await;
}

#[tokio::test]
async fn portable_capability_requests_obey_the_same_host_call_budget() {
    check_host_call_budget(launch_portable).await;
}

async fn check_host_call_budget(launch: impl AsyncFn(HostFrame) -> Running) {
    let m = manifest();
    let code = fixture_with_import(
        &m,
        "",
        "(loop $ask call $request drop br $ask) unreachable",
        "events_request_capability_bound",
        json!({"capability":"capability:reports","topic":"service.read","payload":{"key":1}}),
    );
    let (mut pipe, worker) = launch(init(m, &code)).await;
    assert!(matches!(
        receive(&mut pipe).await,
        WorkerFrame::Ready { .. }
    ));
    write_frame(&mut pipe, &invoke(9)).await.unwrap();
    for expected in 1..=MAX_HOST_CALLS {
        let WorkerFrame::Call {
            id: 9,
            call_id,
            call:
                HostCall::EventsRequestCapabilityBound {
                    capability,
                    topic,
                    payload,
                },
        } = receive(&mut pipe).await
        else {
            panic!("expected capability callback")
        };
        assert_eq!(call_id, expected);
        assert_eq!(capability, "capability:reports");
        assert_eq!(topic, "service.read");
        assert_eq!(payload, json!({"key":1}));
        write_frame(
            &mut pipe,
            &HostFrame::Reply {
                id: 9,
                call_id,
                result: Ok(json!(["3", null])),
            },
        )
        .await
        .unwrap();
    }
    assert!(matches!(
        receive(&mut pipe).await,
        WorkerFrame::Response {
            id: 9,
            result: Err(_)
        }
    ));
    drop(pipe);
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn rejected_imports_never_reach_the_parent() {
    check_rejected_imports(launch).await;
}

#[tokio::test]
async fn portable_rejected_imports_never_reach_the_parent() {
    check_rejected_imports(launch_portable).await;
}

async fn check_rejected_imports(launch: impl AsyncFn(HostFrame) -> Running) {
    for (op, payload) in [
        ("storage_get", json!({"key":"key"})),
        (
            "events_request_to",
            json!({"target_plugin_id":"other", "topic":"service.read","payload":{}}),
        ),
        (
            "events_request",
            json!({"topic":"service.read", "payload":{}, "tenant_id":"forged"}),
        ),
        (
            "events_request_capability_bound",
            json!({"capability":"capability:reports","topic":"service.read","payload":{},"target_plugin_id":"fake"}),
        ),
    ] {
        let m = manifest();
        let code = fixture_with_import(&m, "", "call $request", op, payload);
        let (mut pipe, worker) = launch(init(m, &code)).await;
        assert!(matches!(
            receive(&mut pipe).await,
            WorkerFrame::Ready { .. }
        ));
        write_frame(&mut pipe, &invoke(1)).await.unwrap();
        assert!(matches!(
            receive(&mut pipe).await,
            WorkerFrame::Response {
                id: 1,
                result: Err(_)
            }
        ));
        drop(pipe);
        worker.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn pending_import_obeys_wall_budget_and_does_not_prevent_eof() {
    check_wall_timeout(launch).await;
}

#[tokio::test]
async fn portable_pending_import_obeys_wall_budget_and_does_not_prevent_eof() {
    check_wall_timeout(launch_portable).await;
}

async fn check_wall_timeout(launch: impl AsyncFn(HostFrame) -> Running) {
    let mut m = manifest();
    m.runtime.limits.max_wall_ms = Some(250);
    let code = fixture_with_import(
        &m,
        "",
        "call $request",
        "events_request",
        json!({"topic":"service.read","payload":{}}),
    );
    let (mut pipe, worker) = launch(init(m, &code)).await;
    assert!(matches!(
        receive(&mut pipe).await,
        WorkerFrame::Ready { .. }
    ));
    for id in [1, 2] {
        write_frame(&mut pipe, &invoke(id)).await.unwrap();
        assert!(matches!(
            receive(&mut pipe).await,
            WorkerFrame::Call {
                call: HostCall::EventsRequest { .. },
                ..
            }
        ));
        if id == 1 {
            assert!(matches!(receive(&mut pipe).await, WorkerFrame::Response {
                id: 1, result: Err(error)
            } if error.code == "timeout"));
        }
    }
    drop(pipe);
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn fuel_exhaustion_fails_only_the_expensive_invocation() {
    check_fuel(launch).await;
}

#[tokio::test]
async fn portable_fuel_refills_yield_and_stop_at_the_invocation_budget() {
    check_fuel(launch_portable).await;
}

async fn check_fuel(launch: impl AsyncFn(HostFrame) -> Running) {
    // The same finite workload must finish with enough fuel, including across
    // interpreter yields. The second request skips the loop and returns Ok(1).
    for (fuel, should_finish) in [(300_000, false), (10_000_000, true)] {
        let mut m = manifest();
        m.runtime.limits.max_fuel = Some(fuel);
        let code = fixture_with_import(
            &m,
            "",
            r#"
            local.get 1 i32.load8_u i32.const 123 i32.eq if
                i32.const 500000 global.set $count
                loop $burn
                    global.get $count i32.const 1 i32.sub global.set $count
                    global.get $count br_if $burn
                end
            end
            i64.const 0x4000000008"#,
            "events_request",
            Value::Null,
        );
        let (mut pipe, worker) = launch(init(m, &code)).await;
        assert!(matches!(
            receive(&mut pipe).await,
            WorkerFrame::Ready { .. }
        ));
        for (id, request) in [(1, json!({})), (2, json!(0))] {
            let frame = HostFrame::Invoke {
                id,
                kind: 2,
                config: json!({}),
                request,
            };
            write_frame(&mut pipe, &frame).await.unwrap();
            let WorkerFrame::Response { id: actual, result } = receive(&mut pipe).await else {
                panic!("expected a response without a host call")
            };
            assert_eq!(actual, id);
            if should_finish || id == 2 {
                assert_eq!(result.unwrap(), json!(1));
            } else {
                assert_eq!(result.unwrap_err().code, "unavailable");
            }
        }
        drop(pipe);
        worker.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn portable_cpu_bound_invocation_obeys_wall_budget_without_host_calls() {
    let mut m = manifest();
    m.runtime.limits.max_fuel = Some(500_000_000);
    m.runtime.limits.max_wall_ms = Some(50);
    let code = fixture_with_import(
        &m,
        "",
        "(loop $spin br $spin) unreachable",
        "events_request",
        Value::Null,
    );
    let (mut pipe, worker) = launch_portable(init(m, &code)).await;
    assert!(matches!(
        receive(&mut pipe).await,
        WorkerFrame::Ready { .. }
    ));
    write_frame(&mut pipe, &invoke(1)).await.unwrap();
    assert!(matches!(receive(&mut pipe).await, WorkerFrame::Response {
        id: 1, result: Err(error)
    } if error.code == "timeout"));
    drop(pipe);
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn portable_zero_callback_repeat_calls_isolate_memory_across_post_response_spares() {
    let m = manifest();
    // Traps if global $count was carried across invocations (proves fresh isolated store per call).
    let code = fixture_with_import(
        &m,
        "",
        "global.get $count if unreachable end i32.const 1 global.set $count i64.const 0x4000000008",
        "events_request",
        Value::Null,
    );
    let (mut pipe, worker) = launch_portable(init(m, &code)).await;
    assert!(matches!(
        receive(&mut pipe).await,
        WorkerFrame::Ready { .. }
    ));
    for id in 1..=5 {
        write_frame(&mut pipe, &invoke(id)).await.unwrap();
        let WorkerFrame::Response { id: actual, result } = receive(&mut pipe).await else {
            panic!("expected response for zero-callback call {id}");
        };
        assert_eq!(actual, id);
        assert_eq!(result.unwrap(), json!(1));
        tokio::task::yield_now().await;
    }
    drop(pipe);
    worker.await.unwrap().unwrap();
}
