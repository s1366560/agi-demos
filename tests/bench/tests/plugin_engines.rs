//! All four measurements include the same scoped event bus, authorization,
//! payload conversion and waterfall continuation. Compilation is outside P95.
use std::{path::Path, sync::Arc, time::Instant};

use agistack_bench_guest::{Increment, IncrementFactory};
use agistack_plugins::WasmPluginToolHost;
use agistack_ptc_wasm::{WasmModuleHost, WasmtimePtcRuntime};
use agistack_runtime::{
    scoped_api::guest::bind_guest, EventEnvelope, HostKernel, PluginFactory, PluginManifestV2,
    PluginRuntimeKind, PrincipalContext, RuntimeResult, ScopedHostApi, Volatile,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

const COUNT: usize = 1_000;

struct Js {
    manifest: PluginManifestV2,
    warm: bool,
}

#[async_trait]
impl ZeroPrivilegePlugin for Js {
    fn manifest(&self) -> PluginManifestV2 {
        self.manifest.clone()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let code = Path::new(env!("CARGO_MANIFEST_DIR")).join("guest/backend");
        let executor = Arc::new(WasmtimePtcRuntime::new());
        let config = Arc::new(Volatile::new(json!({})));
        let id = &self.manifest.id;
        let spec = &self.manifest.runtime;
        let js = if self.warm {
            WasmPluginToolHost::from_runtime_spec(id, &code, spec, executor, config)
        } else {
            WasmPluginToolHost::from_runtime_spec_source(id, &code, spec, executor, config)
        }
        .unwrap();
        let js = Arc::new(js.with_host(host.clone()));
        let plugin = js.clone();
        let warm = self.warm;
        host.on_dispose_async(move || async move {
            if warm {
                let stats = plugin.warm_stats().expect("warm executor");
                assert_eq!(stats.max_memory_bytes, 16 * 1024 * 1024);
                assert!(
                    stats.peak_memory_bytes > 0
                        && stats.peak_memory_bytes <= stats.max_memory_bytes
                );
                assert!(stats.reused >= (2 * COUNT - 1) as u64);
                assert_eq!(stats.discarded, 0);
                println!(
                    "QuickJS peak linear memory = {} bytes",
                    stats.peak_memory_bytes
                );
            }
            plugin.dispose().await;
        });
        bind_guest(host, js)
    }
}

fn rss_kib() -> u64 {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        return status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))
            .and_then(|line| line.split_whitespace().next()?.parse().ok())
            .expect("read VmRSS");
    }
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("read process RSS");
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn p95_us(mut samples: Vec<u128>) -> f64 {
    assert_eq!(samples.len(), COUNT);
    samples.sort_unstable();
    samples[COUNT * 95 / 100 - 1] as f64 / 1000.
}

async fn measure(label: &str, plugin: Arc<dyn ZeroPrivilegePlugin>) -> [f64; 2] {
    let kernel = HostKernel::new("desktop");
    kernel.mount_plugin(plugin, None, None).await.unwrap();
    let caller = PrincipalContext::local_desktop();
    let mut tools = Vec::new();
    let mut intercept = Vec::new();
    for i in 0..COUNT {
        let env = EventEnvelope::new(
            "tools.invoke.increment",
            "bench",
            &caller,
            json!({"arguments":{"n":i}}),
        );
        let start = Instant::now();
        let result = kernel.events().request(env).await.unwrap();
        tools.push(start.elapsed().as_nanos());
        let output: Value = serde_json::from_str(result["output"].as_str().unwrap()).unwrap();
        assert_eq!(output, json!({"n": i+1}));
    }
    for i in 0..COUNT {
        let env = EventEnvelope::new("bench.before", "bench", &caller, json!({"n":i}));
        let start = Instant::now();
        let result = kernel
            .events()
            .run_intercept(env, Arc::new(|e| Box::pin(async move { Ok(e.payload) })))
            .await
            .unwrap();
        intercept.push(start.elapsed().as_nanos());
        assert_eq!(result, json!({"n":i+1}));
    }
    let (tool, event) = (p95_us(tools), p95_us(intercept));
    let rss = rss_kib();
    assert!(rss > 0);
    println!("{label} n={COUNT} each, tool P95={tool:.2} us, intercept P95={event:.2} us, VmRSS={rss} KiB");
    if label == "wasm_module" {
        let mut samples = Vec::with_capacity(COUNT);
        for i in 0..COUNT {
            let caller = PrincipalContext::anonymous(format!("tenant-{}", i % 2));
            let env = EventEnvelope::new(
                "tools.invoke.increment",
                "bench",
                &caller,
                json!({"arguments":{"n":i}}),
            );
            let start = Instant::now();
            let result = kernel.events().request(env).await.unwrap();
            samples.push(start.elapsed().as_nanos());
            let output: Value = serde_json::from_str(result["output"].as_str().unwrap()).unwrap();
            assert_eq!(output, json!({"n": i+1}));
        }
        println!(
            "wasm_module alternating tenants n={COUNT}, tool P95={:.2} us, VmRSS={} KiB",
            p95_us(samples),
            rss_kib()
        );
    }
    kernel.dispose().await;
    [tool, event]
}

#[tokio::test]
#[ignore = "requires release wasm32 SDK guest built by make bench"]
async fn scoped_tool_and_interceptor_in_native_and_both_wasm_engines() {
    let mut manifest = Increment::build_manifest();
    let path = std::env::var_os("AGISTACK_BENCH_GUEST").expect("run make bench");
    let guest = std::fs::read(path).unwrap();
    let wasm = WasmModuleHost::compile(&guest, manifest.clone().into_wasm_module()).unwrap();
    manifest.runtime.kind = PluginRuntimeKind::WasmJs;
    manifest.runtime.entry = Some("increment.js".into());
    measure("in-host", IncrementFactory.build()).await;
    measure("wasm_module", Arc::new(wasm)).await;
    let cold = measure(
        "QuickJS source",
        Arc::new(Js {
            manifest: manifest.clone(),
            warm: false,
        }),
    )
    .await;
    let hot = measure(
        "QuickJS warm",
        Arc::new(Js {
            manifest,
            warm: true,
        }),
    )
    .await;
    for (index, name) in ["tool", "intercept"].into_iter().enumerate() {
        let gain = 1. - hot[index] / cold[index];
        println!("QuickJS {name} P95 reduction={:.2}%", 100. * gain);
        assert!(
            gain >= 0.80,
            "QuickJS {name} must reduce P95 by at least 80%"
        );
    }
}
