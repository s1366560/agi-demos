use super::*;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::PluginRuntimeKind;
use std::path::PathBuf;

const PROGRAM: &str = r#"
    let calls = 0, changes = 0, active = 0, current;
    async function activate(host, cfg) { active++; current = cfg.prefix; }
    async function onConfigChange(next) { changes++; current = next.prefix; }
    function dispose() { if (active !== 1) throw Error("unbalanced"); }
    async function handleTool(tool, args) {
        if (args.oom) return new Uint8Array(24 * 1024 * 1024).length;
        if (args.loop) for (;;) {}
        if (args.orphan) host.storage.get("pending");
        console.log("call", calls);
        return [++calls, active, changes, current, input.args.n, typeof __ptc_start_tool];
    }
    function interceptEvent(env) { return {payload: [++calls, env.payload]}; }
"#;

struct Fixture {
    dir: PathBuf,
    manifest: PluginManifestV2,
    config: Arc<Volatile<Value>>,
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("agistack-hot-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("module.js"), PROGRAM).unwrap();
        let mut manifest =
            PluginManifestV2::new("demo.warm", "warm", "1.0.0", PluginRuntimeKind::WasmJs);
        manifest.runtime.entry = Some("module.js".into());
        manifest
            .runtime
            .tools
            .push(serde_json::from_value(json!({"name":"call"})).unwrap());
        Self {
            dir,
            manifest,
            config: Arc::new(Volatile::new(json!({"prefix":"A"}))),
        }
    }
    fn host(&self) -> WasmPluginToolHost {
        WasmPluginToolHost::from_manifest(
            &self.manifest,
            &self.dir,
            Arc::new(WasmtimePtcRuntime::new()),
            self.config.clone(),
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn call(
    host: &WasmPluginToolHost,
    who: &PrincipalContext,
    arg: Value,
) -> RuntimeResult<Value> {
    let out = host
        .call_tool_with_principal("call", &arg.to_string(), who.clone())
        .await?;
    Ok(serde_json::from_str(&out).unwrap())
}

#[tokio::test]
async fn reuses_one_context_per_mount_and_caller_and_closes_on_dispose() {
    let fixture = Fixture::new();
    let first = fixture.host();
    let second = fixture.host();
    let alice = PrincipalContext::local_desktop();
    let mut bob = alice.clone();
    bob.user_id = "bob".into();
    assert_eq!(
        call(&first, &alice, json!({"n":1})).await.unwrap(),
        json!([1, 1, 0, "A", 1, "undefined"])
    );
    assert_eq!(call(&first, &bob, json!({})).await.unwrap()[0], 1);
    assert_eq!(call(&second, &alice, json!({})).await.unwrap()[0], 1);
    fixture.config.set(json!({"prefix":"B"}));
    assert_eq!(
        call(&first, &alice, json!({"n":2})).await.unwrap(),
        json!([2, 1, 1, "B", 2, "undefined"])
    );
    assert_eq!(call(&first, &alice, json!({"n":3})).await.unwrap()[2], 1);
    bob.tenant_id = "other".into();
    assert_eq!(call(&first, &bob, json!({})).await.unwrap()[0], 1);
    let stats = first.warm_stats().unwrap();
    assert_eq!((stats.created, stats.reused), (3, 2));
    first.dispose().await;
    assert_eq!(first.warm_stats().unwrap().disposed, 3);
    assert!(call(&first, &alice, json!({})).await.is_err());
    assert_eq!(call(&second, &alice, json!({})).await.unwrap()[0], 2);
}

#[tokio::test]
async fn quota_and_orphaned_work_discard_stores_before_retry() {
    let mut fixture = Fixture::new();
    fixture.manifest.runtime.limits.max_wall_ms = Some(500);
    let host = fixture.host();
    let who = PrincipalContext::local_desktop();
    for arg in [
        json!({"oom":true}),
        json!({"loop":true}),
        json!({"orphan":true}),
    ] {
        assert!(call(&host, &who, arg).await.is_err());
        assert_eq!(call(&host, &who, json!({})).await.unwrap()[0], 1);
    }
    let stats = host.warm_stats().unwrap();
    assert_eq!(stats.max_memory_bytes, 16 * 1024 * 1024);
    assert!(stats.peak_memory_bytes > 0 && stats.peak_memory_bytes <= stats.max_memory_bytes);
    assert_eq!((stats.created, stats.discarded), (4, 3));
}

#[tokio::test]
async fn explicit_source_fallback_keeps_one_shot_behavior() {
    let fixture = Fixture::new();
    let host = WasmPluginToolHost::from_runtime_spec_source(
        "legacy",
        &fixture.dir,
        &fixture.manifest.runtime,
        Arc::new(WasmtimePtcRuntime::new()),
        fixture.config.clone(),
    )
    .unwrap();
    assert!(host.warm_stats().is_none());
    let who = PrincipalContext::local_desktop();
    for _ in 0..2 {
        assert_eq!(call(&host, &who, json!({})).await.unwrap()[0], 1);
    }
}

#[tokio::test]
async fn linear_memory_growth_traps_and_next_call_gets_a_fresh_store() {
    let mut fixture = Fixture::new();
    let limit = 2 * 1024 * 1024;
    fixture.manifest.runtime.limits.max_memory_bytes = Some(limit);
    let host = fixture.host();
    let who = PrincipalContext::local_desktop();
    assert_eq!(call(&host, &who, json!({})).await.unwrap()[0], 1);
    // Input is copied by ptc_alloc before QuickJS sees it, so this exercises
    // the Wasmtime linear-memory limiter independently of the JS heap cap.
    let too_large = json!({ "data": "x".repeat(limit) });
    assert!(call(&host, &who, too_large).await.is_err());
    assert_eq!(call(&host, &who, json!({})).await.unwrap()[0], 1);
    let stats = host.warm_stats().unwrap();
    assert_eq!(stats.max_memory_bytes, limit);
    assert!(stats.peak_memory_bytes < limit);
    assert_eq!((stats.created, stats.discarded), (2, 1));
}

#[tokio::test]
async fn unsigned_package_bytecode_is_ignored_and_grant_changes_do_not_reuse_state() {
    let mut fixture = Fixture::new();
    let mut source_manifest = serde_json::to_value(&fixture.manifest).unwrap();
    source_manifest["runtime"]["bytecode_entry"] = json!("module.qjsc");
    fixture.manifest = serde_json::from_value(source_manifest).unwrap();
    std::fs::write(fixture.dir.join("module.qjsc"), b"not trusted bytecode").unwrap();
    let host = fixture.host();
    let mut who = PrincipalContext::local_desktop();
    assert_eq!(call(&host, &who, json!({})).await.unwrap()[0], 1);
    who.permissions.clear();
    assert_eq!(call(&host, &who, json!({})).await.unwrap()[0], 1);
    for i in 0..4 {
        who.user_id = format!("caller-{i}");
        assert_eq!(call(&host, &who, json!({})).await.unwrap()[0], 1);
    }
    let stats = host.warm_stats().unwrap();
    assert_eq!((stats.created, stats.disposed), (6, 2));
    // The old principal was evicted, including all its module globals.
    assert_eq!(
        call(&host, &PrincipalContext::local_desktop(), json!({}))
            .await
            .unwrap()[0],
        1
    );
}
