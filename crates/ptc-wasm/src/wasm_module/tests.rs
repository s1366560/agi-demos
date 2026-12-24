use super::*;
use agistack_runtime::{EventEnvelope, HostKernel, PluginRuntimeKind};

fn manifest() -> PluginManifestV2 {
    let mut expected = PluginManifestV2::new(
        "test.module",
        "Test",
        "1.0.0",
        PluginRuntimeKind::NativeModule,
    );
    expected = expected.into_wasm_module();
    expected.runtime.limits.max_memory_bytes = Some(MIB);
    expected.permissions.required = vec![
        "event:handle:test.run".into(),
        "projection:register:probe".into(),
        "event:request:service.read".into(),
    ];
    expected.projections =
        serde_json::from_value(json!([{"id":"probe","event_types":["add"]}])).unwrap();
    expected
        .events
        .handles
        .push(serde_json::from_value(json!({"topic":"test.run"})).unwrap());
    expected
}

fn packed(ptr: u64, len: usize) -> u64 {
    (ptr << 32) | len as u64
}

// Tiny wasm32 modules exercise the real engine without a Rust cross-compiler.
fn fixture(activation: &str, invocation: &str, request: Value) -> Vec<u8> {
    fixture_for(&manifest(), activation, invocation, request)
}

fn fixture_for(
    manifest: &PluginManifestV2,
    activation: &str,
    invocation: &str,
    request: Value,
) -> Vec<u8> {
    fixture_with_import(manifest, activation, invocation, "events_request", request)
}

pub(crate) fn fixture_with_import(
    manifest: &PluginManifestV2,
    activation: &str,
    invocation: &str,
    operation: &str,
    request: Value,
) -> Vec<u8> {
    let manifest = serde_json::to_string(manifest).unwrap();
    let request = request.to_string();
    let wat = format!(
        r#"
    (module
      (import "env" "__agistack_host_call" (func $host (param i32 i32 i32 i32) (result i64)))
      (memory (export "memory") 1)
      (global $count (mut i32) (i32.const 0))
      (global $ptr (mut i32) (i32.const 8192))
      (data (i32.const 32) "{{\"Ok\":null}}")
      (data (i32.const 64) "{{\"Ok\":1}}")
      (data (i32.const 96) "{{\"Ok\":2}}")
      (data (i32.const 128) {operation:?})
      (data (i32.const 160) {request:?})
      (data (i32.const 1024) {manifest:?})
      (func (export "__agistack_abi_version") (result i32) i32.const 1)
      (func (export "__agistack_alloc") (param $size i32) (result i32)
          global.get $ptr global.get $ptr local.get $size i32.add global.set $ptr)
      (func (export "__agistack_dealloc") (param i32 i32))
      (func (export "__agistack_manifest") (result i64) i64.const {manifest_ptr})
      (func $request (result i64)
          i32.const 128 i32.const {op_len} i32.const 160 i32.const {length} call $host)
      (func (export "__agistack_activate") (param i32 i32) (result i64)
          {activation} i64.const {ok})
      (func (export "__agistack_invoke") (param i32 i32 i32) (result i64)
          {invocation})
      (func (export "__agistack_dispose")))
    "#,
        manifest_ptr = packed(1024, manifest.len()),
        op_len = operation.len(),
        length = request.len(),
        ok = packed(32, 11)
    );
    wat::parse_str(wat).unwrap()
}

#[test]
fn module_rejects_ambient_imports_and_shared_memory() {
    for wat in [
        r#"(module (import "wasi_snapshot_preview1" "fd_read" (func)) (memory (export "memory") 1))"#,
        r#"(module (import "env" "other" (func)) (memory (export "memory") 1))"#,
        r#"(module (memory (export "memory") 1 1 shared))"#,
        r#"(module (memory (export "memory") i64 1))"#,
    ] {
        assert!(WasmModuleHost::compile(&wat::parse_str(wat).unwrap(), manifest()).is_err());
    }
}

#[tokio::test]
async fn activation_checks_manifest_and_does_not_expose_caller_or_unbounded_memory() {
    let mut wrong = manifest();
    wrong.id = "different.owner".into();
    let bytes = fixture("", "i64.const 0", Value::Null);
    let code = WasmModuleHost::compile(&bytes, wrong).unwrap();
    assert!(code
        .start(json!({}))
        .await
        .err()
        .unwrap()
        .to_string()
        .contains("manifest mismatch"));
    for activation in ["call $request drop", "i32.const 16 memory.grow drop"] {
        let bytes = fixture(
            activation,
            "i64.const 0",
            json!({"topic":"service.read","payload":{}}),
        );
        let code = WasmModuleHost::compile(&bytes, manifest()).unwrap();
        assert_eq!(code.limits.max_memory_bytes, MIB);
        assert!(code.start(json!({})).await.is_err(), "{activation}");
    }
}

#[tokio::test]
async fn engine_interrupts_runaway_wasm_by_fuel_and_wall_clock() {
    let bytes = fixture("(loop $forever br $forever)", "i64.const 0", Value::Null);
    for (fuel, wall, trap) in [
        (1_000, 5_000, wasmtime::Trap::OutOfFuel),
        (u64::MAX / 2, 100, wasmtime::Trap::Interrupt),
    ] {
        let limits = WasmModuleLimits {
            max_fuel: fuel,
            max_wall_ms: wall,
            ..Default::default()
        };
        let code = WasmModuleHost::compile_with_limits(&bytes, manifest(), limits).unwrap();
        let error = code.start(json!({})).await.err().unwrap();
        assert_eq!(error.downcast_ref::<wasmtime::Trap>(), Some(&trap));
    }
}

async fn mount(bytes: &[u8]) -> HostKernel {
    let code = WasmModuleHost::compile(bytes, manifest()).unwrap();
    let kernel = HostKernel::new("test");
    kernel
        .mount_plugin(Arc::new(code), None, None)
        .await
        .unwrap();
    kernel
}

async fn invoke(kernel: &HostKernel, tenant: &str) -> RuntimeResult<Value> {
    kernel
        .events()
        .request(EventEnvelope::new(
            "test.run",
            "test",
            &PrincipalContext::anonymous(tenant),
            json!({}),
        ))
        .await
}

#[tokio::test]
async fn on_tool_preflights_then_uses_static_discovery_and_the_event_abi() {
    let manifest: PluginManifestV2 = serde_json::from_value(json!({
        "schema_version":"2.2","id":"demo.tools","name":"Tools","version":"1.0.0",
        "runtime":{"kind":"wasm_module","entry":"backend/plugin.wasm","parallel":true,
            "activation":"on_tool","tools":[{"name":"count","description":"Count items","read_only":true}]},
        "permissions":{"required":["event:intercept:tools.catalog","event:handle:tools.invoke.count"]},
        "provides":["tool:count"],
        "events":{"handles":[{"topic":"tools.invoke.count"}],"intercepts":[{"topic":"tools.catalog","priority":40}]}
    })).unwrap();
    // The guest traps on the generic tool ABI and counts every event it receives.
    let invocation = format!(
        r#"
        local.get 0 i32.const 3 i32.ne if unreachable end
        global.get $count i32.const 1 i32.add global.set $count
        i64.const {} i64.const {} global.get $count i32.const 1 i32.eq select"#,
        packed(64, 8),
        packed(96, 8)
    );
    let module = |start| {
        let bytes = fixture_for(&manifest, start, &invocation, Value::Null);
        Arc::new(WasmModuleHost::compile(&bytes, manifest.clone()).unwrap())
    };
    let kernel = HostKernel::new("desktop");
    assert!(kernel
        .mount_plugin(module("unreachable"), None, None)
        .await
        .is_err());
    kernel.mount_plugin(module(""), None, None).await.unwrap();
    let principal = PrincipalContext::anonymous("a");
    for expected in [1, 2] {
        let catalog = EventEnvelope::new(
            "tools.catalog",
            "test",
            &principal,
            json!({"tools":[{"name":"other"}]}),
        );
        let listing = kernel
            .events()
            .run_intercept(
                catalog,
                Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
            )
            .await
            .unwrap();
        assert_eq!(
            listing["tools"],
            json!([
                {"name":"other"},
                {"plugin_id":"demo.tools","name":"count","description":"Count items",
                    "input_schema":{"type":"object","properties":{}},
                    "read_only":true,"mutating":false,"elevated":false}
            ])
        );
        let request = EventEnvelope::new(
            "tools.invoke.count",
            "test",
            &principal,
            json!({"arguments":{}}),
        );
        assert_eq!(kernel.events().request(request).await.unwrap(), expected);
    }
    kernel.dispose().await;
}

#[tokio::test]
async fn reuses_only_the_same_principals_memory_and_discards_trapped_instances() {
    let invoke_body = format!(
        r#"
        global.get $count i32.const 1 i32.add global.set $count
        global.get $count i32.const 3 i32.eq if unreachable end
        i64.const {} i64.const {} global.get $count i32.const 1 i32.eq select"#,
        packed(64, 8),
        packed(96, 8)
    );
    let kernel = mount(&fixture("", &invoke_body, Value::Null)).await;
    assert_eq!(invoke(&kernel, "a").await.unwrap(), 1);
    assert_eq!(invoke(&kernel, "a").await.unwrap(), 2);
    assert_eq!(invoke(&kernel, "b").await.unwrap(), 1);
    assert_eq!(invoke(&kernel, "b").await.unwrap(), 2);
    assert!(invoke(&kernel, "b").await.is_err());
    assert_eq!(invoke(&kernel, "b").await.unwrap(), 1);
    kernel.dispose().await;
}

#[tokio::test]
async fn guest_cannot_supply_a_caller_or_return_out_of_bounds_buffers() {
    for body in [
        "call $request",
        "i64.const -1",
        "i64.const 0",
        "i32.const 128 i32.const 14 i32.const -1 i32.const 4 call $host",
    ] {
        let bytes = fixture(
            "",
            body,
            json!({"topic":"service.read","payload":{},"caller_superadmin":true,"tenant_id":"b"}),
        );
        let kernel = mount(&bytes).await;
        kernel
            .events()
            .handle(
                "service",
                "service.read",
                Arc::new(|_| panic!("forged guest request reached the provider")),
                kernel.context().effects(),
            )
            .unwrap();
        assert!(invoke(&kernel, "a").await.is_err());
        kernel.dispose().await;
    }
}

#[tokio::test]
async fn waiting_session_tool_allows_child_catalog_on_the_same_parallel_guest() {
    let mut expected = manifest();
    expected.runtime.parallel = true;
    expected.permissions.required.extend([
        "event:handle:tools.invoke.delegate".into(),
        "event:intercept:tools.catalog".into(),
    ]);
    expected
        .events
        .handles
        .push(serde_json::from_value(json!({"topic":"tools.invoke.delegate"})).unwrap());
    expected
        .events
        .intercepts
        .push(serde_json::from_value(json!({"topic":"tools.catalog","priority":30})).unwrap());
    let bytes = fixture_for(
        &expected,
        "",
        "call $request",
        json!({"topic":"service.read","payload":{}}),
    );
    let code = WasmModuleHost::compile(&bytes, expected).unwrap();
    let kernel = HostKernel::new("test");
    kernel
        .mount_plugin(Arc::new(code), None, None)
        .await
        .unwrap();
    let session = |id: &str| PrincipalContext {
        user_id: format!("session:{id}"),
        auth_method: "session_tool".into(),
        ..PrincipalContext::anonymous("a")
    };
    let bus = kernel.events().clone();
    kernel
        .events()
        .handle(
            "service",
            "service.read",
            Arc::new(move |env| {
                let bus = bus.clone();
                Box::pin(async move {
                    if env.user_id == "session:child" {
                        return Ok(json!({"caller":env.user_id}));
                    }
                    assert_eq!(env.user_id, "session:parent");
                    bus.run_intercept(
                        EventEnvelope::new(
                            "tools.catalog",
                            "agent",
                            &session("child"),
                            json!({"session_id":"child"}),
                        ),
                        Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
                    )
                    .await
                })
            }),
            kernel.context().effects(),
        )
        .unwrap();
    let result = kernel
        .events()
        .request(EventEnvelope::new(
            "tools.invoke.delegate",
            "agent",
            &session("parent"),
            json!({"session_id":"parent"}),
        ))
        .await
        .unwrap();
    assert_eq!(result, json!({"caller":"session:child"}));
    kernel.dispose().await;
}

#[tokio::test]
async fn async_host_request_cannot_outlive_wall_budget() {
    let bytes = fixture(
        "",
        "call $request",
        json!({"topic":"service.read","payload":{}}),
    );
    let limits = WasmModuleLimits {
        max_wall_ms: 100,
        ..Default::default()
    };
    let code = WasmModuleHost::compile_with_limits(&bytes, manifest(), limits).unwrap();
    let kernel = HostKernel::new("test");
    kernel
        .mount_plugin(Arc::new(code), None, None)
        .await
        .unwrap();
    let (entered, mut received) = tokio::sync::oneshot::channel();
    let entered = std::sync::Mutex::new(Some(entered));
    kernel
        .events()
        .handle(
            "service",
            "service.read",
            Arc::new(move |_| {
                entered.lock().unwrap().take().unwrap().send(()).unwrap();
                Box::pin(std::future::pending())
            }),
            kernel.context().effects(),
        )
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), invoke(&kernel, "a"))
            .await
            .unwrap()
            .is_err()
    );
    received.try_recv().unwrap();
    kernel.dispose().await;
}

#[tokio::test]
async fn projection_folds_use_abi_four_without_host_authority() {
    for (invocation, expected) in [
        (
            format!(
                "local.get 0 i32.const 4 i32.ne if unreachable end i64.const {}",
                packed(64, 8)
            ),
            json!(1),
        ),
        ("call $request".into(), json!({})),
    ] {
        let kernel = HostKernel::new("projection");
        let bytes = fixture(
            "",
            &invocation,
            json!({"topic":"service.read","payload":{}}),
        );
        let code = WasmModuleHost::compile(&bytes, manifest()).unwrap();
        kernel
            .mount_plugin(Arc::new(code), None, None)
            .await
            .unwrap();
        let units = kernel.events().session_projections();
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].fold(json!({}), &json!({"type":"add"})), expected);
    }
}
