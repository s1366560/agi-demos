use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::HostKernel;
use serde_json::{json, Value};

use super::*;
use crate::ui::UiLeaseBackend;
use crate::{agipkg, PluginInstallRequest, PluginTaskStatus};

const PANEL_ID: &str = "demo.shared.panel";

#[derive(Default)]
struct MockUiLeaseBackend {
    rows: Mutex<BTreeMap<String, Value>>,
    fail_reads: Mutex<bool>,
}

impl UiLeaseBackend for MockUiLeaseBackend {
    fn load_all(&self) -> Result<BTreeMap<String, Value>, String> {
        if *self.fail_reads.lock().unwrap() {
            return Err("simulated backend read error".into());
        }
        Ok(self.rows.lock().unwrap().clone())
    }

    fn replace_all(&self, rows: &BTreeMap<String, Value>) -> Result<(), String> {
        *self.rows.lock().unwrap() = rows.clone();
        Ok(())
    }
}

fn copy_dir_without_leases(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "ui-leases.json" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(name);
        if entry.file_type().unwrap().is_dir() {
            copy_dir_without_leases(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

fn sample_lease(owner: &UiLeaseOwner) -> Lease {
    let now = now_ms().unwrap();
    let mut pins = BTreeMap::new();
    pins.insert(
        PANEL_ID.into(),
        Pin {
            artifact: "sha256-v1".into(),
            installation: "inst-1".into(),
            revision: 1,
            parallel: true,
        },
    );
    Lease {
        session: None,
        owner: owner.clone(),
        plugin_id: PANEL_ID.into(),
        scope: "tab-shared".into(),
        entry: "ui/main.mjs".into(),
        generation: "gen-uuid-1".into(),
        expires_at_ms: now + TTL_MS,
        last_active_at_ms: now,
        pins,
        configs: BTreeMap::new(),
    }
}

#[tokio::test]
async fn ui_leases_with_shared_backend_share_state_and_generation_across_instances() {
    let backend = Arc::new(MockUiLeaseBackend::default());
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let dir_local = tempfile::tempdir().unwrap();

    let leases_a = UiLeases::load(dir_a.path());
    let leases_b = UiLeases::load(dir_b.path());
    let leases_local = UiLeases::load(dir_local.path());
    leases_a.attach_backend(backend.clone());
    leases_b.attach_backend(backend.clone());

    let owner = UiLeaseOwner::new("proj", &PrincipalContext::local_desktop(), "sess-multi");
    let lease = sample_lease(&owner);

    // Local instance without a backend keeps random boot-prefixed generation.
    let local_gen = leases_local.generation(&lease);
    assert!(!local_gen.starts_with("cloud-"));
    assert!(local_gen.ends_with(&format!("-{}", lease.generation)));

    // Backend-attached instances emit deterministic `cloud-{generation}` across pods.
    let expected_gen = format!("cloud-{}", lease.generation);
    let mut rows = BTreeMap::new();
    rows.insert("lease-1".into(), lease.clone());
    leases_a.save(&rows).unwrap();
    assert_eq!(leases_a.generation(&lease), expected_gen);

    // Instance B observes the lease and identical generation with no shared directory.
    let observed = leases_b
        .get_cached("lease-1")
        .unwrap()
        .expect("instance B must observe lease acquired on instance A");
    assert_eq!(observed.owner, owner);
    assert_eq!(observed.scope, "tab-shared");
    assert_eq!(leases_b.generation(&observed), expected_gen);
    assert!(leases_b.has_pin_synced(PANEL_ID, "sha256-v1"));
    assert!(!dir_a.path().join("ui-leases.json").exists());
    assert!(!dir_b.path().join("ui-leases.json").exists());

    // Revoking on instance B is immediately visible on instance A.
    leases_b.save(&BTreeMap::new()).unwrap();
    assert!(leases_a.get_cached("lease-1").unwrap().is_none());
    assert!(!leases_a.has_pin_synced(PANEL_ID, "sha256-v1"));

    // Fail-closed on backend read error: get_cached returns Err and has_pin_synced returns true.
    *backend.fail_reads.lock().unwrap() = true;
    assert!(leases_b.get_cached("lease-1").is_err());
    assert!(leases_b.has_pin_synced(PANEL_ID, "sha256-v1"));
    *backend.fail_reads.lock().unwrap() = false;

    // End-to-end verification through two PluginManagers wired via attach_ui_lease_backend.
    let pm_dir_a = tempfile::tempdir().unwrap();
    let pm_dir_b = tempfile::tempdir().unwrap();
    let pm_a = PluginManager::new(
        "cloud",
        pm_dir_a.path(),
        HostKernel::new("cloud"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let key = pm_dir_a.path().join("publisher.key");
    agipkg::keygen(&key).unwrap();
    let pub_key = fs::read_to_string(key.with_extension("pub")).unwrap();
    pm_a.add_trusted_publisher(pub_key.trim(), Some("pub".into()))
        .unwrap();

    let stage = pm_dir_a.path().join("stage");
    fs::create_dir_all(stage.join("ui")).unwrap();
    fs::write(stage.join("ui/main.mjs"), "export const ok = true;\n").unwrap();
    let spec = json!({
        "schema_version": "2.1",
        "id": PANEL_ID,
        "name": "Shared Panel",
        "version": "1.0.0",
        "runtime": { "kind": "declarative", "parallel": true },
        "permissions": { "required": ["ui:client_module", "ui:slot:header.actions"] },
        "ui": {
            "slots": [{
                "slot": "header.actions",
                "id": "panel",
                "title": "Panel",
                "renderer": "client_module",
                "scope": "session_maybe",
                "entry": "ui/main.mjs",
                "export_name": "Panel",
                "match_key": "shared-test"
            }]
        },
        "assets": { "ui_dir": "ui" }
    });
    fs::write(stage.join("agistack-plugin.json"), spec.to_string()).unwrap();
    let pkg = pm_dir_a.path().join("panel.agipkg");
    agipkg::pack(&stage, &pkg).unwrap();
    agipkg::sign(&pkg, &key).unwrap();
    let job = pm_a
        .enqueue_install(PluginInstallRequest {
            spec: pkg.display().to_string(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    assert_eq!(
        pm_a.tasks().wait_for(&job.id, 15_000).await.unwrap().status,
        PluginTaskStatus::Done
    );

    copy_dir_without_leases(
        &pm_dir_a.path().join("profiles/cloud"),
        &pm_dir_b.path().join("profiles/cloud"),
    );
    let pm_b = PluginManager::new(
        "cloud",
        pm_dir_b.path(),
        HostKernel::new("cloud"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm_b.bootstrap_all(&[]).await;

    let shared_pm_backend = Arc::new(MockUiLeaseBackend::default());
    pm_a.attach_ui_lease_backend(shared_pm_backend.clone());
    pm_b.attach_ui_lease_backend(shared_pm_backend);

    let rev = pm_a.client_modules(PANEL_ID).unwrap().revision;
    let entry = format!("/api/v1/plugins/{PANEL_ID}/assets/ui/main.mjs?rev={rev}");
    let acquired = pm_a
        .acquire_ui_lease(
            &owner,
            &PrincipalContext::local_desktop(),
            UiLeaseRequest {
                plugin_id: PANEL_ID,
                scope: "tab-replica",
                entry: &entry,
                expected_lease_id: None,
                session_id: None,
            },
        )
        .await
        .unwrap();
    assert!(acquired.generation.starts_with("cloud-"));
    assert!(!pm_a.ui_leases.path.exists());
    assert!(!pm_b.ui_leases.path.exists());

    let fetched_on_b = pm_b
        .ui_lease(&owner, &acquired.lease_id, None)
        .await
        .expect("pm_b must load lease via shared backend");
    assert_eq!(fetched_on_b.generation, acquired.generation);
    let resolved_on_b = pm_b
        .resolve_active_ui_lease(
            &owner,
            &acquired.lease_id,
            PANEL_ID,
            &acquired.generation,
            None,
        )
        .expect("pm_b must validate generation from pm_a");
    assert_eq!(resolved_on_b.lease_id, acquired.lease_id);

    pm_b.release_ui_leases(&owner, Some(&acquired.lease_id))
        .await
        .unwrap();
    assert!(pm_a
        .resolve_active_ui_lease(
            &owner,
            &acquired.lease_id,
            PANEL_ID,
            &acquired.generation,
            None,
        )
        .is_none());
}
