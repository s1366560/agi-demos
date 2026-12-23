//! The baseline times only in-process compilation and mount. The isolated
//! variant includes signed package discovery on reboot. Both invoke the exact
//! same compiled guest, scoped route and event callback.
//! A first request starts with no running worker, after signed installation.
//! The reboot series uses one profile. Each post-install probe uses a fresh
//! profile and keeps its mount alive until both tenants have made one request.
use agistack_plugins::PluginTaskStatus;
use agistack_ptc_wasm::WasmModuleHost;
use agistack_runtime::{HostKernel, PluginRouteHandler};
use serde_json::Value;
use std::{process::Command, sync::Arc, time::Instant};

#[path = "../../../crates/plugins/tests/wasm_module_guest/fixture.rs"]
mod fixture;
use fixture::{request, Agent, Observer, ID};

const BOOTS: usize = 20;
const WARM_PER_BOOT: usize = 50;
const INSTALL_PROBES: usize = 5;

#[derive(Debug, PartialEq)]
struct Percentiles {
    p50: f64,
    p95: f64,
    p99: f64,
}

// Keep the original nearest-rank P95. With 20 boots, P99 is the maximum.
fn percentiles_us(samples: &[u128]) -> Percentiles {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let at = |p: usize| sorted[(sorted.len() * p).div_ceil(100) - 1] as f64 / 1000.0;
    Percentiles {
        p50: at(50),
        p95: at(95),
        p99: at(99),
    }
}

#[test]
fn nearest_rank_keeps_the_twentieth_boot_distinct_from_p95() {
    let samples: Vec<_> = (1..=20u128).rev().map(|n| n * 1_000).collect();
    assert_eq!(
        percentiles_us(&samples),
        Percentiles {
            p50: 10.0,
            p95: 19.0,
            p99: 20.0,
        }
    );
    assert_eq!(samples[0], 20_000);
}

#[cfg(target_os = "linux")]
fn rss_kib(expected_workers: usize) -> u64 {
    let workers = fixture::workers();
    assert_eq!(workers.len(), expected_workers);
    workers
        .into_iter()
        .chain([std::process::id()])
        .map(|pid| {
            let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
            status
                .lines()
                .find_map(|line| line.strip_prefix("VmRSS:"))
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<u64>()
                .unwrap()
        })
        .sum()
}

#[cfg(not(target_os = "linux"))]
fn rss_kib(expected_workers: usize) -> u64 {
    let out = Command::new("ps")
        .args(["-axo", "pid=,ppid=,rss=,comm="])
        .output()
        .unwrap();
    assert!(out.status.success());
    let me = std::process::id().to_string();
    let mut workers = 0;
    let mut rss = 0;
    for line in String::from_utf8(out.stdout).unwrap().lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(parent), Some(kib), Some(name)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next_back(),
        ) else {
            continue;
        };
        if pid == me {
            rss += kib.parse::<u64>().unwrap();
        } else if parent == me && name.ends_with("agistack-plugin-host") {
            workers += 1;
            rss += kib.parse::<u64>().unwrap();
        }
    }
    assert_eq!(workers, expected_workers);
    rss
}

async fn invoke(handler: &PluginRouteHandler, tenant: &str) -> u128 {
    let req = request("/audit", tenant);
    let now = Instant::now();
    let response = handler(req).await;
    let ns = now.elapsed().as_nanos();
    assert_eq!(response.status, 200);
    let body: Value = serde_json::from_slice(response.body.as_bytes().unwrap()).unwrap();
    assert_eq!(body["topic"], "agent.audit.list");
    assert_eq!(body["tenant"], tenant);
    assert_eq!(body["payload"]["limit"], 5);
    ns
}

async fn measure(process: bool) {
    let observer = Observer::new();
    if process {
        let first = HostKernel::new("cloud");
        first
            .mount_plugin(Arc::new(Agent), None, None)
            .await
            .unwrap();
        let manager = observer.manager(&first);
        let install_started = Instant::now();
        let task = observer.install(&manager, &observer.manifest, true).await;
        let install_us = install_started.elapsed().as_secs_f64() * 1e6;
        assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
        first.dispose().await;
        println!(
            "Observability signed process pack + sign + install including preflight={install_us:.2} us (n=1)"
        );
    }
    let mut boot = Vec::new();
    let mut cold = Vec::new();
    let mut warm = Vec::new();
    let mut idle_rss = 0;
    let mut active_rss = 0;
    for _ in 0..BOOTS {
        let kernel = HostKernel::new("cloud");
        kernel
            .mount_plugin(Arc::new(Agent), None, None)
            .await
            .unwrap();
        let manager = observer.manager(&kernel);
        let now = Instant::now();
        if process {
            manager.bootstrap_installed_plugins().await;
        } else {
            // Use the low-level Wasmtime API solely for the in-process baseline.
            let guest =
                WasmModuleHost::compile(&observer.bytes, observer.manifest.clone()).unwrap();
            kernel
                .mount_plugin(Arc::new(guest), None, None)
                .await
                .unwrap();
        }
        boot.push(now.elapsed().as_nanos());
        let handler = kernel
            .routes()
            .match_route(ID, "GET", "/audit")
            .unwrap()
            .handler;
        idle_rss = idle_rss.max(rss_kib(0));
        cold.push(invoke(&handler, "bench").await);
        for _ in 0..WARM_PER_BOOT {
            warm.push(invoke(&handler, "bench").await);
        }
        active_rss = active_rss.max(rss_kib(usize::from(process)));
        kernel.dispose().await;
    }
    assert!(active_rss > 0 && idle_rss > 0);
    let mode = if process {
        "signed process"
    } else {
        "direct Wasmtime"
    };
    assert_eq!(cold.len(), BOOTS);
    assert_eq!(warm.len(), BOOTS * WARM_PER_BOOT);
    // Pair samples before computing quantiles. The RSS probe and route lookup
    // between boot and the first call are intentionally outside both timers.
    let paired: Vec<_> = boot.iter().zip(&cold).map(|(a, b)| a + b).collect();
    let boot_stats = percentiles_us(&boot);
    let cold_stats = percentiles_us(&cold);
    let warm_stats = percentiles_us(&warm);
    println!(
        "Observability {mode}: boot P95={:.2} us, first call P95={:.2} us (n={BOOTS}), warm P95={:.2} us (n={}), max sampled Host + worker RSS before/after requests={idle_rss}/{active_rss} KiB",
        boot_stats.p95, cold_stats.p95, warm_stats.p95, warm.len()
    );
    for (stage, stats, count) in [
        ("boot", boot_stats, BOOTS),
        ("first call", cold_stats, BOOTS),
        ("boot + first call", percentiles_us(&paired), BOOTS),
        ("warm", warm_stats, warm.len()),
        (
            "first call on later boots",
            percentiles_us(&cold[1..]),
            BOOTS - 1,
        ),
    ] {
        println!(
            "Observability {mode} {stage} P50={:.2} us P95={:.2} us P99={:.2} us (n={count})",
            stats.p50, stats.p95, stats.p99
        );
    }
    println!(
        "Observability {mode} first call on initial boot={:.2} us (n=1)",
        cold[0] as f64 / 1000.0
    );
}

/// Preflight and the first tenant can populate a mount-local compilation
/// cache when supported. Neither tenant has a running worker before its call.
async fn measure_after_install() {
    let mut first_tenant = Vec::with_capacity(INSTALL_PROBES);
    let mut second_tenant = Vec::with_capacity(INSTALL_PROBES);
    for _ in 0..INSTALL_PROBES {
        let observer = Observer::new();
        let kernel = HostKernel::new("cloud");
        kernel
            .mount_plugin(Arc::new(Agent), None, None)
            .await
            .unwrap();
        let manager = observer.manager(&kernel);
        let task = observer.install(&manager, &observer.manifest, true).await;
        assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
        let handler = kernel
            .routes()
            .match_route(ID, "GET", "/audit")
            .unwrap()
            .handler;
        // Each RSS sample asserts the actual number of child processes.
        rss_kib(0);
        first_tenant.push(invoke(&handler, "bench").await);
        rss_kib(1);
        second_tenant.push(invoke(&handler, "bench-other").await);
        rss_kib(2);
        kernel.dispose().await;
        rss_kib(0);
    }
    for (stage, samples) in [
        ("after signed install and preflight", first_tenant),
        ("same mount, fresh tenant", second_tenant),
    ] {
        println!(
            "Observability signed process first call {stage} P50={:.2} us (n={INSTALL_PROBES}, fresh worker, mount cache retained if available)",
            percentiles_us(&samples).p50
        );
    }
}

async fn measure_steady_after_promotion() {
    let observer = Observer::new();
    {
        let first = HostKernel::new("cloud");
        first
            .mount_plugin(Arc::new(Agent), None, None)
            .await
            .unwrap();
        let manager = observer.manager(&first);
        let task = observer.install(&manager, &observer.manifest, true).await;
        assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
        first.dispose().await;
    }

    // Clear any persistent code cache populated by install preflight so the restored
    // request worker genuinely starts on portable bytecode (Wasmi) with an empty cache.
    if let Some(home) = std::env::var_os("HOME") {
        let cache = std::path::PathBuf::from(home).join(".agistack-plugin-code-v1");
        let _ = std::fs::remove_dir_all(&cache);
    }

    let kernel = HostKernel::new("cloud");
    kernel
        .mount_plugin(Arc::new(Agent), None, None)
        .await
        .unwrap();
    let manager = observer.manager(&kernel);
    manager.bootstrap_installed_plugins().await;
    let handler = kernel
        .routes()
        .match_route(ID, "GET", "/audit")
        .unwrap()
        .handler;
    assert_eq!(manager.process_native_promotions(ID), 0);
    let first = invoke(&handler, "steady").await;
    // First call on an empty cache must complete on portable Wasmi before background
    // compilation even leaves CompileStart's quiet window.
    assert_eq!(
        manager.process_native_promotions(ID),
        0,
        "expected first call on empty cache to run on portable Wasmi before promotion"
    );
    let promo_wait = Instant::now();
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while manager.process_native_promotions(ID) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("worker did not report portable->native promotion within 30s");
    let promoted_ms = promo_wait.elapsed().as_secs_f64() * 1e3;
    let promotions = manager.process_native_promotions(ID);
    assert_eq!(promotions, 1);
    for _ in 0..20 {
        let _ = invoke(&handler, "steady").await;
    }
    let mut steady = Vec::with_capacity(1000);
    for _ in 0..1000 {
        steady.push(invoke(&handler, "steady").await);
    }
    let rss = rss_kib(1);
    let row = manager
        .list_plugins()
        .await
        .into_iter()
        .find(|r| r.id == ID)
        .unwrap();
    assert_eq!(row.execution.unwrap().start_count, 1);
    let stats = percentiles_us(&steady);
    println!(
        "Observability signed process post-promotion steady (verified portable->native): first(portable)={:.2} us, promoted_in={promoted_ms:.2} ms (promotions={promotions}), steady P50={:.2} us P95={:.2} us P99={:.2} us (n=1000, failures=0), Host + worker RSS={rss} KiB",
        first as f64 / 1000.0,
        stats.p50,
        stats.p95,
        stats.p99
    );
    kernel.dispose().await;
}

async fn measure_nonempty_cache_miss() {
    let observer = Observer::new();
    let first = HostKernel::new("cloud");
    first
        .mount_plugin(Arc::new(Agent), None, None)
        .await
        .unwrap();
    let manager = observer.manager(&first);
    let task = observer.install(&manager, &observer.manifest, true).await;
    assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
    first.dispose().await;

    let home = std::env::var_os("HOME").expect("set private HOME for nonempty_miss");
    let cache = std::path::PathBuf::from(home).join(".agistack-plugin-code-v1");
    let mut cold = Vec::with_capacity(BOOTS);
    let mut warm = Vec::with_capacity(BOOTS * WARM_PER_BOOT);
    let mut rss = 0;
    for _ in 0..BOOTS {
        // Keep the cache root non-empty (`modules/` exists) without compiled code for this module.
        let _ = std::fs::remove_dir_all(&cache);
        std::fs::create_dir_all(cache.join("modules")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::set_permissions(
                cache.join("modules"),
                std::fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        let kernel = HostKernel::new("cloud");
        kernel
            .mount_plugin(Arc::new(Agent), None, None)
            .await
            .unwrap();
        let manager = observer.manager(&kernel);
        manager.bootstrap_installed_plugins().await;
        let handler = kernel
            .routes()
            .match_route(ID, "GET", "/audit")
            .unwrap()
            .handler;
        cold.push(invoke(&handler, "miss").await);
        for _ in 0..WARM_PER_BOOT {
            warm.push(invoke(&handler, "miss").await);
        }
        rss = rss.max(rss_kib(1));
        kernel.dispose().await;
    }
    let cold_stats = percentiles_us(&cold);
    let warm_stats = percentiles_us(&warm);
    println!(
        "Observability signed process nonempty-cache-miss: first call P50={:.2} us P95={:.2} us P99={:.2} us (n={BOOTS}), warm P50={:.2} us P95={:.2} us P99={:.2} us (n={}, failures=0), max Host + worker RSS={rss} KiB",
        cold_stats.p50,
        cold_stats.p95,
        cold_stats.p99,
        warm_stats.p50,
        warm_stats.p95,
        warm_stats.p99,
        warm.len(),
    );
}

#[tokio::test]
#[ignore = "requires the release Plugin Host and Observability guest from make bench"]
async fn compare_observability_workers() {
    // Separate processes keep one engine's allocator/cache out of the other's RSS.
    const MODE: &str = "AGISTACK_BENCH_OBSERVABILITY_MODE";
    if let Ok(mode) = std::env::var(MODE) {
        assert!(matches!(
            mode.as_str(),
            "direct" | "process" | "steady" | "nonempty_miss"
        ));
        if mode == "steady" {
            measure_steady_after_promotion().await;
            return;
        }
        if mode == "nonempty_miss" {
            measure_nonempty_cache_miss().await;
            return;
        }
        measure(mode == "process").await;
        if mode == "process" {
            measure_after_install().await;
        }
        return;
    }
    for mode in ["direct", "process"] {
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "compare_observability_workers",
                "--nocapture",
            ])
            .env(MODE, mode)
            .status()
            .unwrap();
        assert!(result.success(), "{mode} failed: {result}");
    }
}
