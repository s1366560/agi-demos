//! Synthetic dual-replica concurrency and normal UI lifecycle tests for shared
//! [`UiLeaseBackend`] atomic read-modify-write transactions.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::HostKernel;
use serde_json::{json, Value};

use super::*;
use crate::ui::{UiLeaseBackend, UiLeaseTxnFn};
use crate::{agipkg, PluginInstallRequest, PluginTaskStatus};

const PANEL_ID: &str = "demo.shared.panel";

#[derive(Default)]
struct CountingAtomicBackend {
    rows: Mutex<BTreeMap<String, Value>>,
    replace_all_calls: AtomicU64,
    transact_calls: AtomicU64,
    get_calls: AtomicU64,
}

impl UiLeaseBackend for CountingAtomicBackend {
    fn load_all(&self) -> Result<BTreeMap<String, Value>, String> {
        Ok(self.rows.lock().unwrap().clone())
    }

    fn get(&self, lease_id: &str) -> Result<Option<Value>, String> {
        self.get_calls.fetch_add(1, Ordering::Relaxed);
        Ok(self.rows.lock().unwrap().get(lease_id).cloned())
    }

    fn replace_all(&self, rows: &BTreeMap<String, Value>) -> Result<(), String> {
        self.replace_all_calls.fetch_add(1, Ordering::Relaxed);
        *self.rows.lock().unwrap() = rows.clone();
        Ok(())
    }

    fn transact(&self, mutate: UiLeaseTxnFn<'_>) -> Result<(), String> {
        self.transact_calls.fetch_add(1, Ordering::Relaxed);
        let mut guard = self.rows.lock().unwrap();
        if let Some(updated) = mutate(guard.clone())? {
            *guard = updated;
        }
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

async fn setup_dual_replica_panel_managers() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<PluginManager>,
    Arc<PluginManager>,
    String,
) {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let pm_a = PluginManager::new(
        "cloud",
        dir_a.path(),
        HostKernel::new("cloud"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let key = dir_a.path().join("publisher.key");
    agipkg::keygen(&key).unwrap();
    let pub_key = fs::read_to_string(key.with_extension("pub")).unwrap();
    pm_a.add_trusted_publisher(pub_key.trim(), Some("pub".into()))
        .unwrap();

    let stage = dir_a.path().join("stage");
    fs::create_dir_all(stage.join("ui")).unwrap();
    fs::write(
        stage.join("ui/main.mjs"),
        "export const panel = 'dual-replica-ok';\n",
    )
    .unwrap();
    let spec = json!({
        "schema_version": "2.1",
        "id": PANEL_ID,
        "name": "Dual Replica Panel",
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
                "match_key": "dual-replica"
            }]
        },
        "assets": { "ui_dir": "ui" }
    });
    fs::write(stage.join("agistack-plugin.json"), spec.to_string()).unwrap();
    let pkg = dir_a.path().join("panel.agipkg");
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
        &dir_a.path().join("profiles/cloud"),
        &dir_b.path().join("profiles/cloud"),
    );
    let pm_b = PluginManager::new(
        "cloud",
        dir_b.path(),
        HostKernel::new("cloud"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm_b.bootstrap_all(&[]).await;
    let rev = pm_a.client_modules(PANEL_ID).unwrap().revision;
    let entry = format!("/api/v1/plugins/{PANEL_ID}/assets/ui/main.mjs?rev={rev}");
    (dir_a, dir_b, pm_a, pm_b, entry)
}

#[tokio::test]
async fn concurrent_dual_replica_acquire_and_normal_ui_lifecycle_preserve_all_leases() {
    let (_dir_a, _dir_b, pm_a, pm_b, entry) = setup_dual_replica_panel_managers().await;
    let backend = Arc::new(CountingAtomicBackend::default());
    pm_a.attach_ui_lease_backend(backend.clone());
    pm_b.attach_ui_lease_backend(backend.clone());

    let alice = PrincipalContext {
        tenant_id: "acme".into(),
        user_id: "alice".into(),
        email: "alice@acme.io".into(),
        role: "member".into(),
        permissions: Default::default(),
        auth_method: "jwt".into(),
    };
    let bob = PrincipalContext {
        tenant_id: "acme".into(),
        user_id: "bob".into(),
        email: "bob@acme.io".into(),
        role: "member".into(),
        permissions: Default::default(),
        auth_method: "jwt".into(),
    };
    let owner_alice = UiLeaseOwner::new("proj", &alice, "sess-a");
    let owner_bob = UiLeaseOwner::new("proj", &bob, "sess-b");

    // 1. Concurrent acquisitions across Replica A (Alice) and Replica B (Bob) must preserve all 16 leases.
    let mut handles = Vec::new();
    for i in 0..8 {
        let pm = Arc::clone(&pm_a);
        let owner = owner_alice.clone();
        let principal = alice.clone();
        let entry_ref = entry.clone();
        handles.push(tokio::spawn(async move {
            pm.acquire_ui_lease(
                &owner,
                &principal,
                UiLeaseRequest {
                    plugin_id: PANEL_ID,
                    scope: &format!("alice-tab-{i}"),
                    entry: &entry_ref,
                    expected_lease_id: None,
                    session_id: None,
                },
            )
            .await
            .expect("replica A acquire")
        }));
    }
    for i in 0..8 {
        let pm = Arc::clone(&pm_b);
        let owner = owner_bob.clone();
        let principal = bob.clone();
        let entry_ref = entry.clone();
        handles.push(tokio::spawn(async move {
            pm.acquire_ui_lease(
                &owner,
                &principal,
                UiLeaseRequest {
                    plugin_id: PANEL_ID,
                    scope: &format!("bob-tab-{i}"),
                    entry: &entry_ref,
                    expected_lease_id: None,
                    session_id: None,
                },
            )
            .await
            .expect("replica B acquire")
        }));
    }
    for h in handles {
        let snap = h.await.unwrap();
        assert!(snap.generation.starts_with("cloud-"));
    }

    assert_eq!(
        backend.replace_all_calls.load(Ordering::Relaxed),
        0,
        "shared backend mutations must strictly use atomic transact(), never raw replace_all()"
    );
    assert!(backend.transact_calls.load(Ordering::Relaxed) >= 16);
    assert_eq!(pm_a.list_ui_leases(&owner_alice).await.unwrap().len(), 8);
    assert_eq!(pm_b.list_ui_leases(&owner_alice).await.unwrap().len(), 8);
    assert_eq!(pm_a.list_ui_leases(&owner_bob).await.unwrap().len(), 8);
    assert_eq!(pm_b.list_ui_leases(&owner_bob).await.unwrap().len(), 8);

    // 2. Concurrent acquire of the same (owner, plugin, scope) on both replicas coalesces to 1 lease.
    let (s1, s2) = tokio::join!(
        pm_a.acquire_ui_lease(
            &owner_alice,
            &alice,
            UiLeaseRequest {
                plugin_id: PANEL_ID,
                scope: "shared-same-scope",
                entry: &entry,
                expected_lease_id: None,
                session_id: None,
            },
        ),
        pm_b.acquire_ui_lease(
            &owner_alice,
            &alice,
            UiLeaseRequest {
                plugin_id: PANEL_ID,
                scope: "shared-same-scope",
                entry: &entry,
                expected_lease_id: None,
                session_id: None,
            },
        ),
    );
    let s1 = s1.unwrap();
    let s2 = s2.unwrap();
    assert_eq!(s1.lease_id, s2.lease_id);
    assert_eq!(s1.generation, s2.generation);

    // 3. Normal dual-replica UI lifecycle: asset load on peer, hot-path resolve on peer,
    //    renew on peer, release on origin, and verify peer renew fails without resurrection.
    let rev = pm_a.client_modules(PANEL_ID).unwrap().revision.to_string();
    let (mime, asset_bytes) = pm_b
        .ui_lease_asset(&owner_alice, &s1.lease_id, PANEL_ID, &rev, "ui/main.mjs")
        .await
        .expect("replica B must serve leased asset acquired on replica A");
    assert!(mime.contains("javascript"));
    assert!(String::from_utf8_lossy(&asset_bytes).contains("dual-replica-ok"));
    assert!(backend.get_calls.load(Ordering::Relaxed) >= 1);

    let resolved_on_b = pm_b
        .resolve_active_ui_lease(&owner_alice, &s1.lease_id, PANEL_ID, &s1.generation, None)
        .expect("replica B must resolve lease acquired on replica A");
    assert_eq!(resolved_on_b.lease_id, s1.lease_id);

    let renewed = pm_b
        .ui_lease(&owner_alice, &s1.lease_id, Some(&alice))
        .await
        .expect("replica B renew");
    assert_eq!(renewed.lease_id, s1.lease_id);
    assert!(renewed.expires_at_ms >= s1.expires_at_ms);

    pm_a.release_ui_leases(&owner_alice, Some(&s1.lease_id))
        .await
        .unwrap();
    assert!(
        matches!(
            pm_b.ui_lease(&owner_alice, &s1.lease_id, Some(&alice))
                .await,
            Err(UiLeaseError::Missing)
        ),
        "renewing a lease released by another replica must fail with Missing and never resurrect it"
    );
    assert!(pm_a
        .resolve_active_ui_lease(&owner_alice, &s1.lease_id, PANEL_ID, &s1.generation, None)
        .is_none());
    assert_eq!(
        pm_b.list_ui_leases(&owner_bob).await.unwrap().len(),
        8,
        "releasing Alice's lease must leave Bob's leases untouched"
    );

    // 4. Reclaim idle leases on Replica B atomically removes only idle entries without losing active ones.
    let report = pm_b
        .reclaim_ui_leases(Some(PANEL_ID), Some(u64::MAX))
        .await
        .unwrap();
    assert_eq!(report.reclaimed_expired, 0);
    assert_eq!(report.reclaimed_idle, 0);
    assert_eq!(report.remaining, 16);
    assert_eq!(backend.replace_all_calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn renew_after_concurrent_release_or_revocation_never_resurrects_lease() {
    struct InterleavedReleaseBackend {
        rows: Mutex<BTreeMap<String, Value>>,
        delete_on_get_once: Mutex<Option<String>>,
    }

    impl UiLeaseBackend for InterleavedReleaseBackend {
        fn load_all(&self) -> Result<BTreeMap<String, Value>, String> {
            Ok(self.rows.lock().unwrap().clone())
        }

        fn get(&self, lease_id: &str) -> Result<Option<Value>, String> {
            let mut guard = self.rows.lock().unwrap();
            let result = guard.get(lease_id).cloned();
            let mut hook = self.delete_on_get_once.lock().unwrap();
            if hook.as_deref() == Some(lease_id) {
                guard.remove(lease_id);
                *hook = None;
            }
            Ok(result)
        }

        fn replace_all(&self, rows: &BTreeMap<String, Value>) -> Result<(), String> {
            *self.rows.lock().unwrap() = rows.clone();
            Ok(())
        }

        fn transact(&self, mutate: UiLeaseTxnFn<'_>) -> Result<(), String> {
            let mut guard = self.rows.lock().unwrap();
            if let Some(updated) = mutate(guard.clone())? {
                *guard = updated;
            }
            Ok(())
        }
    }

    let (_dir_a, _dir_b, pm_a, pm_b, entry) = setup_dual_replica_panel_managers().await;
    let backend = Arc::new(InterleavedReleaseBackend {
        rows: Mutex::new(BTreeMap::new()),
        delete_on_get_once: Mutex::new(None),
    });
    pm_a.attach_ui_lease_backend(backend.clone());
    pm_b.attach_ui_lease_backend(backend.clone());

    let principal = PrincipalContext::local_desktop();
    let owner = UiLeaseOwner::new("proj", &principal, "sess-race");
    let lease = pm_a
        .acquire_ui_lease(
            &owner,
            &principal,
            UiLeaseRequest {
                plugin_id: PANEL_ID,
                scope: "tab-race",
                entry: &entry,
                expected_lease_id: None,
                session_id: None,
            },
        )
        .await
        .unwrap();

    // Case A: peer release lands between renew's pre-check get() and transact().
    *backend.delete_on_get_once.lock().unwrap() = Some(lease.lease_id.clone());
    assert!(
        matches!(
            pm_b.ui_lease(&owner, &lease.lease_id, Some(&principal))
                .await,
            Err(UiLeaseError::Missing)
        ),
        "interleaved release before transact must abort renew"
    );
    assert!(
        backend.rows.lock().unwrap().is_empty(),
        "released lease must never be resurrected by stale renew"
    );

    // Case B: stage_ui_revocation on Replica A followed by renew on Replica B fails cleanly.
    let lease2 = pm_a
        .acquire_ui_lease(
            &owner,
            &principal,
            UiLeaseRequest {
                plugin_id: PANEL_ID,
                scope: "tab-revoke",
                entry: &entry,
                expected_lease_id: None,
                session_id: None,
            },
        )
        .await
        .unwrap();
    let _undo = pm_a
        .stage_ui_revocation([PANEL_ID])
        .unwrap()
        .expect("revocation captures active lease");
    assert!(
        matches!(
            pm_b.ui_lease(&owner, &lease2.lease_id, Some(&principal))
                .await,
            Err(UiLeaseError::Missing)
        ),
        "revoked lease must not be renewed on peer replica"
    );
    assert!(backend.rows.lock().unwrap().is_empty());
}
