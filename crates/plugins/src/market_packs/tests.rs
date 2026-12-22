use super::*;
use crate::{agipkg, PluginBootstrapOptions, PluginTaskStatus, TrustedPublisherStore};
use agistack_runtime::{HostKernel, PluginManifestV2, PluginRuntimeKind};
use serde_json::json;
use std::{fs, path::PathBuf};

struct Fixture {
    _dir: tempfile::TempDir,
    manager: Arc<PluginManager>,
    seed: PathBuf,
    key: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("seed");
        fs::create_dir(&seed).unwrap();
        let key = dir.path().join("publisher.key");
        agipkg::keygen(&key).unwrap();
        let manager = PluginManager::new(
            "desktop",
            dir.path(),
            HostKernel::new("desktop"),
            Arc::new(agistack_ptc_wasm::WasmtimePtcRuntime::new()),
        );
        // Never issue an external request, including for unknown or missing IDs.
        manager.replace_indexes(vec![]).unwrap();
        *manager.seed_plugins_dir.write().unwrap() = Some(seed.clone());
        TrustedPublisherStore::for_profile(&manager.profile_dir)
            .add(
                &fs::read_to_string(key.with_extension("pub")).unwrap(),
                None,
            )
            .unwrap();
        Self {
            _dir: dir,
            manager,
            key,
            seed,
        }
    }

    fn package(&self, id: &str, provides: &[&str], deps: serde_json::Value) -> PathBuf {
        let mut m = PluginManifestV2::new(
            id,
            format!("Name of {id}"),
            "3.1.4",
            PluginRuntimeKind::Declarative,
        );
        m.provides = provides.iter().map(|s| s.to_string()).collect();
        m.dependencies = serde_json::from_value(deps).unwrap();
        m.permissions.required.push("storage:kv:self".into());
        self.write(&m)
    }

    fn write(&self, manifest: &PluginManifestV2) -> PathBuf {
        self.write_with_payload(manifest, &[])
    }

    fn write_with_payload(&self, manifest: &PluginManifestV2, payload: &[u8]) -> PathBuf {
        let src = tempfile::tempdir().unwrap();
        if !payload.is_empty() {
            fs::create_dir(src.path().join("docs")).unwrap();
            fs::write(src.path().join("docs/payload.bin"), payload).unwrap();
        }
        fs::write(
            src.path().join("agistack-plugin.json"),
            serde_json::to_vec(manifest).unwrap(),
        )
        .unwrap();
        let path = self.seed.join(format!("{}.agipkg", manifest.id));
        agipkg::pack(src.path(), &path).unwrap();
        agipkg::sign(&path, &self.key).unwrap();
        path
    }

    async fn install(&self, ids: &[String]) -> BatchInstallResult {
        let plan = self.manager.resolve_install_plan(ids).await.unwrap();
        assert!(plan.unresolved.is_empty(), "{plan:?}");
        let result = self
            .manager
            .enqueue_batch_install_at_digest(ids, false, false, &plan.plan_sha256)
            .await
            .unwrap();
        for task in &result.enqueued_tasks {
            let done = self.manager.tasks.wait_for(&task.id, 15_000).await.unwrap();
            assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
        }
        result
    }
}

#[tokio::test]
async fn development_bootstrap_archives_cannot_shadow_online_pack_candidates() {
    let f = Fixture::new();
    let ids = ["acme.demo".to_owned()];
    f.package(&ids[0], &[], json!([]));
    let seeded = f.manager.resolve_install_plan(&ids).await.unwrap();
    assert_eq!(seeded.to_install_count, 1);
    f.manager.market().enable_local_dir(&f.seed).unwrap();
    assert_eq!(
        f.manager
            .resolve_install_plan(&ids)
            .await
            .unwrap()
            .unresolved,
        ids
    );
}

#[tokio::test]
async fn pack_uses_signed_metadata_and_orders_direct_and_capability_dependencies() {
    let f = Fixture::new();
    f.package(
        "agistack.llm-router",
        &[],
        json!([{"target":"capability:custom","version_range":"^3.0.0"}]),
    );
    f.package(
        "agistack.agent-runtime",
        &[],
        json!([{"target":"agistack.tools-workspace"},{"target":"absent","optional":true}]),
    );
    f.package(
        "agistack.tools-workspace",
        &[],
        json!([{"target":"capability:custom"}]),
    );
    f.package("third.provider", &["capability:custom"], json!([]));
    let ids = ["pack:core-agent".into(), "agistack.agent-runtime".into()];
    let plan = f.manager.resolve_install_plan(&ids).await.unwrap();
    assert_eq!(plan.to_install_count, 4, "{plan:?}");
    assert_eq!(
        plan.steps
            .iter()
            .map(|s| s.plugin_id.as_str())
            .collect::<Vec<_>>(),
        [
            "third.provider",
            "agistack.llm-router",
            "agistack.tools-workspace",
            "agistack.agent-runtime"
        ]
    );
    assert_eq!(
        plan.steps[0].required_by,
        ["agistack.llm-router", "agistack.tools-workspace"]
    );
    for step in &plan.steps {
        assert_eq!(step.runtime_kind, "declarative");
        assert_eq!(step.version, "3.1.4");
        assert_eq!(step.permissions, ["storage:kv:self"]);
        assert!(!step.official);
    }
    assert_eq!(f.install(&ids).await.enqueued_tasks.len(), 4);
    assert_eq!(f.manager.list_market_packs().await[0].installed_count, 3);
    let again = f.install(&ids).await;
    assert!(again.enqueued_tasks.is_empty());
    assert_eq!(again.skipped_already_installed.len(), 3);
}

#[tokio::test]
async fn first_boot_provisioner_skips_when_marker_already_completed() {
    let f = Fixture::new();
    let first = f.manager.provision_default_plugins(&[], None, false).await;
    assert!(first.completed);
    assert_eq!(first.status, crate::BootstrapStatus::Completed);
    f.package("agistack.llm-router", &[], json!([]));
    let next = f
        .manager
        .provision_default_plugins(&["agistack.llm-router".into()], Some(&f.seed), false)
        .await;
    assert!(next.completed);
    assert!(next.installed_plugins.is_empty());
    assert!(f.manager.tasks.list().is_empty());
}

#[tokio::test]
async fn existing_owner_satisfies_dependencies_without_being_replaced() {
    let f = Fixture::new();
    f.package("current", &["capability:provider"], json!([]));
    f.install(&["current".into()]).await;
    f.package("alternative", &["capability:provider"], json!([]));
    f.package("consumer", &[], json!([{"target":"capability:provider"}]));
    let plan = f
        .manager
        .resolve_install_plan(&["consumer".into()])
        .await
        .unwrap();
    assert_eq!(plan.to_install_count, 1);
    assert_eq!(plan.steps[0].plugin_id, "current");
    assert!(plan.steps[0].already_installed);
    assert_eq!(plan.steps[0].required_by, ["consumer"]);
    assert_eq!(plan.steps[1].plugin_id, "consumer");
    let blocked = f
        .manager
        .resolve_install_plan(&["alternative".into()])
        .await
        .unwrap();
    assert_eq!(blocked.unresolved, ["capability:provider"]);
    assert_eq!(blocked.to_install_count, 0);
}

#[tokio::test]
async fn cannot_swap_signed_seed_between_preview_and_confirmation() {
    let f = Fixture::new();
    let ids = ["first".into(), "second".into()];
    f.package("first", &[], json!([]));
    f.package("second", &[], json!([]));
    let plan = f.manager.resolve_install_plan(&ids).await.unwrap();
    assert_eq!(plan.to_install_count, 2);
    f.package("second", &["capability:extra"], json!([]));
    let err = f
        .manager
        .enqueue_batch_install_at_digest(&ids, false, false, &plan.plan_sha256)
        .await
        .unwrap_err();
    assert!(err.contains("plan changed"));
    assert!(f.manager.tasks.list().is_empty());
}

#[tokio::test]
async fn disabled_missing_invalid_and_cyclic_dependencies_block_the_entire_batch() {
    let f = Fixture::new();
    f.package("provider", &["capability:custom"], json!([]));
    f.install(&["provider".into()]).await;
    f.manager
        .toggle_plugin("provider", false, false)
        .await
        .unwrap();
    f.package("consumer", &[], json!([{"target":"capability:custom"}]));
    f.package("good", &[], json!([]));
    f.package("cycle.a", &[], json!([{"target":"cycle.b"}]));
    f.package("cycle.b", &[], json!([{"target":"cycle.a"}]));
    let disguised = f.package("original", &[], json!([]));
    fs::rename(disguised, f.seed.join("other.agipkg")).unwrap();
    let mut bad = PluginManifestV2::new(
        "service",
        "Missing service",
        "1.0.0",
        PluginRuntimeKind::Declarative,
    );
    bad.permissions
        .required
        .push("event:request:host.service.unavailable".into());
    f.write(&bad);
    for id in [
        "consumer",
        "other",
        "unknown",
        "service",
        "pack:bad",
        "cycle.a",
        "https://example.com/a.agipkg",
        "input.agipkg",
    ] {
        let result = f
            .manager
            .enqueue_batch_install(&["good".into(), id.into()], false, false)
            .await
            .unwrap();
        assert!(result.enqueued_tasks.is_empty(), "{id}");
        assert!(!result.unresolved.is_empty(), "{id}");
    }
    assert!(!f
        .manager
        .kernel
        .is_dependency_satisfied("capability:custom"));
    assert_eq!(f.manager.tasks.list().len(), 1);
}

#[tokio::test]
async fn cannot_guess_an_ambiguous_owner_or_ignore_a_version_range() {
    let f = Fixture::new();
    f.package("provider.a", &["capability:custom"], json!([]));
    f.package("provider.b", &["capability:custom"], json!([]));
    f.package("consumer", &[], json!([{"target":"capability:custom"}]));
    f.package(
        "outdated",
        &[],
        json!([{"target":"provider.a","version_range":"^4.0.0"}]),
    );
    for id in ["consumer", "outdated"] {
        let plan = f.manager.resolve_install_plan(&[id.into()]).await.unwrap();
        assert_eq!(plan.to_install_count, 0);
        assert!(!plan.unresolved.is_empty());
    }
}

#[tokio::test]
async fn safe_mode_and_untrusted_seeds_cannot_install() {
    let f = Fixture::new();
    let ids = [String::from("example.plugin")];
    let path = f.package(&ids[0], &[], json!([]));
    f.manager
        .bootstrap_with_options(
            &[],
            PluginBootstrapOptions {
                disable_external_plugins: true,
            },
        )
        .await;
    assert!(f
        .manager
        .enqueue_batch_install(&ids, false, false)
        .await
        .is_err());
    f.manager.bootstrap_all(&[]).await;
    let other_key = f.seed.join("other.key");
    agipkg::keygen(&other_key).unwrap();
    agipkg::sign(&path, &other_key).unwrap();
    assert_eq!(
        f.manager
            .resolve_install_plan(&ids)
            .await
            .unwrap()
            .unresolved,
        ids
    );
    assert!(f
        .manager
        .enqueue_batch_install(&ids, true, true)
        .await
        .is_err());
    assert!(f.manager.tasks.list().is_empty());
}

#[test]
fn default_remote_rejects_read_only_dsh_unsigned_insecure_and_unstable_entries() {
    let raw = json!({"version":1,"packages":[{
        "id":"acme.test","name":"Test","install_spec":"acme.test","versions":[{
            "version":"3.1.4","download_url":"https://example.org/installed.agipkg",
            "sha256":"a".repeat(64),"signer_key_id":official_key_id().unwrap()
        }]
    }]});
    let item = crate::parse_dsh_v1_index(&raw, "agistack-github", "https://example.org")
        .unwrap()
        .remove(0);
    assert!(official_remote(&item).is_ok());
    let mut read_only = item.clone();
    read_only.install_spec.clear();
    assert!(official_remote(&read_only).is_err());
    for (field, value) in [
        ("version", json!("1.0.0-rc.1")),
        ("download_url", json!("http://example.org/a.agipkg")),
        ("signer_key_id", json!("0".repeat(32))),
        ("sha256", json!("abc")),
        ("prerelease", json!(true)),
    ] {
        let mut malformed = raw.clone();
        malformed["packages"][0]["versions"][0][field] = value;
        let item = crate::parse_dsh_v1_index(&malformed, "agistack-github", "https://example.org")
            .unwrap()
            .remove(0);
        assert!(official_remote(&item).is_err(), "{field}");
    }
}

async fn seed_updates(fixture: &Fixture, ids: &[String], payload: &[u8]) {
    use crate::market::{MarketIndexConfig, MarketIndexKind};
    let pm = &fixture.manager;
    let index = MarketIndexConfig {
        id: "updates".into(),
        name: "Updates".into(),
        url: "https://example.invalid/updates.json".into(),
        kind: MarketIndexKind::DshV1,
        enabled: true,
        priority: 0,
        public_key: None,
    };
    pm.replace_indexes(vec![index.clone()]).unwrap();
    let mut packages = Vec::new();
    let mut archives = Vec::new();
    for id in ids {
        let mut m = PluginManifestV2::new(id, id, "1.0.0", PluginRuntimeKind::Declarative);
        let initial = pm
            .enqueue_install(PluginInstallRequest {
                spec: fixture
                    .write_with_payload(&m, payload)
                    .display()
                    .to_string(),
                allow_incompatible: false,
                accept_risk: false,
                risk_reason: None,
            })
            .unwrap();
        let done = pm.tasks().wait_for(&initial.id, 10000).await.unwrap();
        assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
        m.version = "1.1.0".into();
        m.permissions.required.push("storage:kv:self".into());
        m.schema_version = "2.1".into();
        m.ui = serde_json::from_value(json!({
            "isolation":"sandbox","notifications":{"types":["notice"]}
        }))
        .unwrap();
        m.permissions.optional.push("ui:notify".into());
        let archive = fs::read(fixture.write_with_payload(&m, payload)).unwrap();
        packages.push(json!({
            "id":id, "name":id, "versions":[{
                "version":m.version, "download_url":format!("https://example.invalid/{id}.agipkg"),
                "sha256":crate::market_download::sha256_hex(&archive),
            }]
        }));
        archives.push(archive);
    }
    let items = crate::market_parsers::parse_dsh_v1_index(
        &json!({"version":1, "packages":packages}),
        &index.id,
        &index.url,
    )
    .unwrap();
    let path = pm.market.cache_path(&index);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        json!({"fetched_at_secs": chrono::Utc::now().timestamp(), "items":items}).to_string(),
    )
    .unwrap();
    for (id, bytes) in ids.iter().zip(archives) {
        let remote = pm
            .market
            .resolve_remote_download(&format!("{id}@1.1.0"))
            .await
            .unwrap()
            .unwrap();
        pm.reviewed_archives.remember(&remote, bytes);
    }
}

#[tokio::test]
async fn one_confirmation_applies_two_signed_updates_with_distinct_notification_grants() {
    let fixture = Fixture::new();
    let pm = &fixture.manager;
    let ids = ["demo.one", "demo.two"].map(str::to_owned).to_vec();
    seed_updates(&fixture, &ids, &[]).await;
    let mut reviews = pm.preview_updates(ids.clone()).await.unwrap();
    assert_eq!(reviews.len(), 2);
    assert!(reviews
        .iter()
        .all(|r| r.missing_permissions == ["storage:kv:self"]));
    let mut altered = reviews.clone();
    altered[1].missing_permissions.clear();
    let before = pm.tasks().list().len();
    assert!(pm.enqueue_confirmed_updates(altered).await.is_err());
    assert_eq!(pm.tasks().list().len(), before);
    for row in &mut reviews {
        assert_eq!(row.notification_granted, Some(false));
        row.allow_notifications = Some(row.plugin_id == ids[0]);
    }
    let tasks = pm.enqueue_confirmed_updates(reviews).await.unwrap();
    assert_eq!(tasks.len(), 2);
    for task in tasks {
        let done = pm.tasks().wait_for(&task.id, 10000).await.unwrap();
        assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
        assert_eq!(pm.manifest_for(&task.plugin_id).unwrap().version, "1.1.0");
    }
    assert!(pm.check_updates(false).await.unwrap().is_empty());
    assert!(pm.notifications_granted(&ids[0]));
    assert!(!pm.notifications_granted(&ids[1]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn signed_batch_preflight_keeps_task_reads_live_on_one_worker() {
    use std::time::{Duration, Instant};
    let fixture = Fixture::new();
    let ids: Vec<_> = (0..8).map(|i| format!("demo.batch{i}")).collect();
    // Two full windows of signed packages without network or market timing.
    seed_updates(&fixture, &ids, &vec![37; 2 * 1024 * 1024]).await;
    let pm = fixture.manager.clone();
    let initial = pm.tasks().list().len();
    let preflight = tokio::spawn(async move {
        let catalog = pm.check_updates(false).await.unwrap();
        let reviews = pm.preview_updates(ids.clone()).await.unwrap();
        assert_eq!(reviews.len(), ids.len());
        assert!(reviews
            .iter()
            .map(|r| &r.plugin_id)
            .eq(catalog.iter().map(|c| &c.plugin_id)));
        let mut reversed = ids;
        reversed.reverse();
        let mut second = pm.preview_updates(reversed).await.unwrap();
        assert_eq!(second, reviews);
        // Fail the last item only after all other installed packages were checked.
        second.last_mut().unwrap().review_token.clear();
        assert!(pm.enqueue_confirmed_updates(second).await.is_err());
        assert_eq!(pm.tasks().list().len(), initial);

        let store = TrustedPublisherStore::for_profile(&pm.profile_dir);
        assert!(store.remove(&reviews[0].signer_key_id).unwrap());
        assert!(pm.enqueue_confirmed_updates(reviews).await.is_err());
        assert_eq!(pm.tasks().list().len(), initial);
    });

    // The test driver is outside the sole HTTP worker. Include scheduling
    // delay in each measurement so synchronous polls cannot hide a stall.
    let mut peak = Duration::ZERO;
    while !preflight.is_finished() {
        let pm = fixture.manager.clone();
        let start = Instant::now();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let count = tokio::spawn(async move { pm.tasks().list().len() })
            .await
            .unwrap();
        assert_eq!(count, initial);
        peak = peak.max(start.elapsed());
    }
    preflight.await.unwrap();
    assert!(
        peak < Duration::from_secs(1),
        "queue read stalled for {peak:?}"
    );
}

#[tokio::test]
async fn signed_install_plan_only_grants_selected_notification_permissions() {
    let f = Fixture::new();
    let ids = ["demo.one", "demo.two"].map(str::to_string);
    for id in &ids {
        let mut m = PluginManifestV2::new(id, id, "1.0.0", PluginRuntimeKind::Declarative);
        m.schema_version = "2.1".into();
        m.permissions.optional.push("ui:notify".into());
        m.ui = serde_json::from_value(json!({
            "isolation":"sandbox","notifications":{"types":["notice"]}
        }))
        .unwrap();
        f.write(&m);
    }
    let pm = &f.manager;
    let plan = pm.resolve_install_plan(&ids).await.unwrap();
    assert_eq!(plan.to_install_count, 2);
    assert!(plan
        .steps
        .iter()
        .all(|step| step.permissions_optional == ["ui:notify"]));
    for invalid in [vec![ids[0].clone(), ids[0].clone()], vec!["absent".into()]] {
        assert!(pm
            .enqueue_batch_install_with_notifications(
                &ids,
                false,
                false,
                &plan.plan_sha256,
                &invalid
            )
            .await
            .is_err());
        assert!(pm.tasks.list().is_empty());
    }
    let result = pm
        .enqueue_batch_install_with_notifications(&ids, false, false, &plan.plan_sha256, &ids[..1])
        .await
        .unwrap();
    for job in result.enqueued_tasks {
        let done = pm.tasks.wait_for(&job.id, 15000).await.unwrap();
        assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    }
    assert!(pm.notifications_granted(&ids[0]));
    assert!(!pm.notifications_granted(&ids[1]));
}

#[tokio::test]
async fn update_check_and_inspection_surface_an_unavailable_index() {
    use crate::market::{MarketIndexConfig, MarketIndexKind};
    use agistack_net_guard::{with_global_policy_async, GlobalNetworkPolicyConfig};
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let fixture = Fixture::new();
        let pm = &fixture.manager;
        let index = MarketIndexConfig {
            id: "staging".into(),
            name: "Staging".into(),
            url: "https://127.0.0.1/index.json?private=value".into(),
            kind: MarketIndexKind::DshV1,
            enabled: true,
            priority: 0,
            public_key: None,
        };
        pm.replace_indexes(vec![index]).unwrap();
        let _strict = agistack_net_guard::ScopedGlobalPolicyGuard::install(
            GlobalNetworkPolicyConfig::strict(),
        );
        let warning = pm.check_updates(true).await.unwrap_err();
        assert!(warning.contains("MARKET_NETWORK_DENIED: 127.0.0.1"));
        assert!(!warning.contains("private"));
        assert_eq!(
            pm.inspect_spec("demo.unknown@1.0.0").await.unwrap_err(),
            warning
        );
        assert_eq!(
            pm.preview_updates(vec!["demo.unknown".into()])
                .await
                .unwrap_err(),
            warning
        );
        assert_eq!(pm.enqueue_batch_update(None).await.unwrap_err(), warning);
        assert!(pm.tasks.list().is_empty());
    })
    .await;
}

#[tokio::test]
async fn plan_does_not_misreport_policy_denial_as_a_missing_dependency() {
    use agistack_net_guard::{
        with_global_policy_async, GlobalNetworkPolicyConfig, NetworkPolicyMode,
    };
    let fixture = Fixture::new();
    let pm = &fixture.manager;
    let defaults = crate::PluginMarketService::open(fixture.seed.as_path()).list_indexes();
    pm.replace_indexes(defaults).unwrap();
    let policy = GlobalNetworkPolicyConfig {
        mode: NetworkPolicyMode::Custom,
        blocked_hosts: vec!["s1366560.github.io".into()],
        ..GlobalNetworkPolicyConfig::strict()
    };
    with_global_policy_async(policy, || async {
        let specs = ["agistack.llm-router".to_owned()];
        let expected = pm.resolve_install_plan(&specs).await.unwrap_err();
        assert!(expected.contains("MARKET_NETWORK_DENIED: s1366560.github.io"));
        assert_eq!(
            pm.enqueue_batch_install(&specs, false, false)
                .await
                .unwrap_err(),
            expected
        );
        assert!(pm.tasks.list().is_empty());
    })
    .await;
}
