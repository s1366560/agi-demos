use super::*;
mod approved;
mod notifications;
mod policy_crash;
mod retention;
mod skipped;
use crate::{agipkg, PluginInstallRequest, PluginTaskStatus, PluginUpdateRequest};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    ExecutionBinding, HostKernel, PluginFactory, PluginRuntimeKind, PrincipalContext, ScopePath,
    ZeroPrivilegePlugin,
};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

const ID: &str = "demo.notes";
const SERVICE: &str = "event:request:host.service.notes";
const DOCUMENT: &str = "event:request:host.session.document";

struct Factory(PluginManifestV2);
impl PluginFactory for Factory {
    fn manifest(&self) -> PluginManifestV2 {
        self.0.clone()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        panic!("a disabled package must never activate");
    }
}

fn package(root: &Path, manifest: &PluginManifestV2, signer: &Path) -> PluginInstallRequest {
    let stage = tempfile::tempdir().unwrap();
    fs::create_dir(stage.path().join("backend")).unwrap();
    let contract = serde_json::to_string(manifest).unwrap();
    let module = wat::parse_str(format!(
        r#"(module (memory (export "memory") 1)
        (data (i32.const 32) "{{\"Ok\":null}}")
        (data (i32.const 64) "{{\"Ok\":\"notes\"}}")
        (data (i32.const 1024) {contract:?})
        (func (export "__agistack_abi_version") (result i32) i32.const 1)
        (func (export "__agistack_manifest") (result i64) i64.const {manifest_ptr})
        (func (export "__agistack_alloc") (param i32) (result i32) i32.const 8192)
        (func (export "__agistack_dealloc") (param i32 i32))
        (func (export "__agistack_activate") (param i32 i32) (result i64) i64.const {ok})
        (func (export "__agistack_invoke") (param i32 i32 i32) (result i64) i64.const {selected})
        (func (export "__agistack_dispose"))
        (func (export "__agistack_stream_v1_notes"))
        (func (export "__agistack_service_v1_notes")))"#,
        manifest_ptr = (1024_u64 << 32) | contract.len() as u64,
        ok = (32_u64 << 32) | 11,
        selected = (64_u64 << 32) | 14,
    ))
    .unwrap();
    fs::write(stage.path().join("backend/plugin.wasm"), module).unwrap();
    fs::write(
        stage.path().join("agistack-plugin.json"),
        serde_json::to_vec(manifest).unwrap(),
    )
    .unwrap();
    let path = root.join("notes.agipkg");
    agipkg::pack(stage.path(), &path).unwrap();
    agipkg::sign(&path, signer).unwrap();
    PluginInstallRequest {
        spec: path.display().to_string(),
        allow_incompatible: false,
        accept_risk: false,
        risk_reason: None,
    }
}

#[derive(Default)]
struct Run {
    execution: Option<ExecutionBinding>,
    waiting: bool,
}

impl Run {
    fn checkpoint(&mut self) {
        if self.execution.is_some() {
            self.waiting = true;
            self.execution = None;
        }
    }
}

#[derive(Clone)]
struct Durable(PluginManifestV2, Arc<Mutex<Run>>);

impl PluginFactory for Durable {
    fn manifest(&self) -> PluginManifestV2 {
        self.0.clone()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(self.clone())
    }

    fn legacy_guest_contract(&self, _: &str, version: &str) -> Option<PluginManifestV2> {
        (version == "0.9.0").then(|| {
            let mut prior = self.0.clone();
            prior.version = version.into();
            prior
                .permissions
                .required
                .retain(|p| p != "storage:journal:self");
            prior
        })
    }

    fn retains_policy(&self) -> bool {
        true
    }

    fn journal_retention(&self) -> Option<agistack_runtime::journal::JournalRetention> {
        Some(agistack_runtime::journal::JournalRetention {
            category: "demo.run",
            project: None,
            active: &["waiting"],
            terminal: &["done"],
        })
    }

    fn policy_in_use(&self, _: &str) -> agistack_runtime::RuntimeResult<bool> {
        let mut run = self.1.lock().unwrap();
        let snapshot = run.waiting;
        // Reproduce the last request committing its approval immediately
        // after the database snapshot and releasing its execution binding.
        run.checkpoint();
        Ok(snapshot)
    }
}

#[async_trait::async_trait]
impl ZeroPrivilegePlugin for Durable {
    fn manifest(&self) -> PluginManifestV2 {
        self.0.clone()
    }

    async fn activate(
        &self,
        host: &agistack_runtime::ScopedHostApi,
    ) -> agistack_runtime::RuntimeResult<()> {
        assert!(host.policy_artifact().is_some());
        Ok(())
    }
}

fn paired_manifest(capability: &str) -> PluginManifestV2 {
    let mut v1 = PluginManifestV2::new(ID, "Notes", "1.0.0", PluginRuntimeKind::WasmModule);
    v1.schema_version = "2.1".into();
    v1.runtime.entry = Some("backend/plugin.wasm".into());
    v1.runtime.parallel = true;
    v1.permissions.required = vec![capability.into()];
    v1
}

fn paired_manager(root: &Path, service: &Durable) -> Arc<PluginManager> {
    let host = HostKernel::new("cloud");
    if agistack_runtime::scoped_api::service::stream_service(&service.0) {
        let adapter = service.clone();
        host.register_guest_adapter(adapter.guest_contract(), move || Arc::new(adapter))
            .unwrap();
    }
    PluginManager::new("cloud", root, host, Arc::new(WasmtimePtcRuntime::new()))
}

fn publisher(root: &Path, pm: &PluginManager) -> std::path::PathBuf {
    let key = root.join("publisher.key");
    agipkg::keygen(&key).unwrap();
    fs::write(
        pm.profile_dir.join("trusted_publishers.json"),
        serde_json::json!([fs::read_to_string(key.with_extension("pub"))
            .unwrap()
            .trim()])
        .to_string(),
    )
    .unwrap();
    key
}

#[tokio::test]
async fn the_last_execution_can_checkpoint_without_losing_its_slot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let service = Durable(paired_manifest(SERVICE), Default::default());
    let pm = paired_manager(root, &service);
    let key = publisher(root, &pm);
    let install = |version: &str| {
        let mut m = service.0.clone();
        m.version = version.into();
        pm.enqueue_install(package(root, &m, &key)).unwrap()
    };
    let first = pm
        .tasks()
        .wait_for(&install("1.0.0").id, 10000)
        .await
        .unwrap();
    assert_eq!(first.status, PluginTaskStatus::Done, "{first:?}");
    let execution = pm
        .kernel()
        .events()
        .bind_execution(&ScopePath::Global, &PrincipalContext::local_desktop())
        .unwrap();
    service.1.lock().unwrap().execution = Some(execution);
    let second = pm
        .tasks()
        .wait_for(&install("2.0.0").id, 10000)
        .await
        .unwrap();
    assert_eq!(second.status, PluginTaskStatus::Done, "{second:?}");
    let before = pm.parallel_entry(ID).unwrap();
    assert!(pm.kernel().has_retired_executions(ID));
    for _ in 0..2 {
        let busy = pm
            .tasks()
            .wait_for(&install("3.0.0").id, 10000)
            .await
            .unwrap();
        assert_eq!(busy.status, PluginTaskStatus::Failed, "{busy:?}");
        assert!(busy.error.unwrap().contains("parallel_slots_busy"));
        assert_eq!(pm.parallel_entry(ID).unwrap(), before);
        service.1.lock().unwrap().checkpoint();
        assert!(!pm.kernel().has_retired_executions(ID));
    }
    service.1.lock().unwrap().waiting = false;
    let done = pm
        .tasks()
        .wait_for(&install("3.0.0").id, 10000)
        .await
        .unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
}

async fn check_disabled_pair(capability: &str) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let v1 = paired_manifest(capability);
    let service = Durable(v1.clone(), Default::default());
    let pm = paired_manager(root, &service);
    let key = publisher(root, &pm);
    let install =
        |manifest: &PluginManifestV2| pm.enqueue_install(package(root, manifest, &key)).unwrap();
    let first = pm.tasks().wait_for(&install(&v1).id, 10000).await.unwrap();
    assert_eq!(first.status, PluginTaskStatus::Done, "{first:?}");
    pm.toggle_plugin(ID, false, false).await.unwrap();
    let before = pm.parallel_entry(ID).unwrap();
    let mut v2 = v1.clone();
    v2.version = "2.0.0".into();
    v2.runtime.limits.max_wall_ms = Some(4000);
    let failed = pm.tasks().wait_for(&install(&v2).id, 10000).await.unwrap();
    assert_eq!(failed.status, PluginTaskStatus::Failed, "{failed:?}");
    assert!(failed
        .error
        .unwrap()
        .contains("one interface and authority"));
    assert_eq!(pm.parallel_entry(ID).unwrap(), before);
    assert!(!pm.runtime().plugin_registry().is_active(ID));

    v2.runtime.limits = v1.runtime.limits.clone();
    let done = pm.tasks().wait_for(&install(&v2).id, 10000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    let revision = pm.parallel_entry(ID).unwrap().1;
    let rollback = pm.enqueue_rollback(ID, revision).unwrap();
    let restored = pm.tasks().wait_for(&rollback.id, 10000).await.unwrap();
    assert_eq!(restored.status, PluginTaskStatus::Done, "{restored:?}");
    drop(pm);
    let pm = paired_manager(root, &service);
    pm.bootstrap_all(&[]).await;
    assert_eq!(pm.parallel_entry(ID).unwrap().0, before.0);
    assert!(!pm.runtime().plugin_registry().is_active(ID));
    pm.toggle_plugin(ID, true, false).await.unwrap();
    assert!(pm.runtime().plugin_registry().is_active(ID));
}

#[tokio::test]
async fn disabled_durable_policy_checks_the_pair_before_publication() {
    check_disabled_pair(SERVICE).await;
}

#[tokio::test]
async fn disabled_session_module_checks_the_pair_before_publication() {
    check_disabled_pair(DOCUMENT).await;
}

#[tokio::test]
async fn session_writes_and_release_changes_cannot_cross() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pm = PluginManager::new(
        "cloud",
        root,
        HostKernel::new("cloud"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let key = root.join("publisher.key");
    agipkg::keygen(&key).unwrap();
    fs::write(
        pm.profile_dir.join("trusted_publishers.json"),
        serde_json::json!([fs::read_to_string(key.with_extension("pub"))
            .unwrap()
            .trim()])
        .to_string(),
    )
    .unwrap();
    let mut manifest = PluginManifestV2::new(ID, "Notes", "1.0.0", PluginRuntimeKind::WasmModule);
    manifest.schema_version = "2.1".into();
    manifest.runtime.entry = Some("backend/plugin.wasm".into());
    manifest.runtime.parallel = true;
    manifest.permissions.required = vec![DOCUMENT.into()];
    let initial = pm.enqueue_install(package(root, &manifest, &key)).unwrap();
    let finished = pm.tasks().wait_for(&initial.id, 10000).await.unwrap();
    assert_eq!(finished.status, PluginTaskStatus::Done, "{finished:?}");
    let (digest, _) = pm.parallel_entry(ID).unwrap();
    let install = pm.lock_profile().await.unwrap();
    assert!(pm.try_session_write(ID, &digest).is_err());
    let paused = pm.session_write_guard(ID, &digest);
    tokio::pin!(paused);
    assert!(futures::poll!(&mut paused).is_pending());
    drop(install);
    drop(paused.await.unwrap());
    assert!(pm.try_session_write(ID, "unselected").is_err());
    let first = pm.try_session_write(ID, &digest).unwrap();
    let peer = pm.try_session_write(ID, &digest).unwrap();
    // A GET can read the same stable release during both document commits.
    assert_eq!(pm.parallel_release(ID).await.unwrap().artifact, digest);
    let owner = crate::ui::UiLeaseOwner::new(
        "default",
        &agistack_runtime::PrincipalContext::local_desktop(),
        "login",
    );
    assert!(pm.list_ui_leases(&owner).await.unwrap().is_empty());
    pm.release_ui_leases(&owner, None).await.unwrap();
    assert!(pm.lock_profile().await.is_err());
    drop(first);
    let task = pm.enqueue_uninstall(ID).unwrap();
    let finished = pm.tasks().wait_for(&task.id, 10000).await.unwrap();
    assert_eq!(finished.status, PluginTaskStatus::Failed);
    assert!(finished.error.unwrap().contains("revision_conflict"));
    drop(peer);
    pm.toggle_plugin(ID, false, false).await.unwrap();
    assert!(pm.try_session_write(ID, &digest).is_err());
    pm.toggle_plugin(ID, true, false).await.unwrap();
    let policy = pm.patch_path.with_extension("policy-change");
    fs::write(&policy, b"invalid policy recovery").unwrap();
    assert!(pm.parallel_release(ID).await.is_err());
    assert_eq!(fs::read(&policy).unwrap(), b"invalid policy recovery");
    fs::remove_file(policy).unwrap();
    let marker = pm.patch_path.with_extension("cleanup");
    fs::write(&marker, b"invalid recovery").unwrap();
    assert!(pm.try_session_write(ID, &digest).is_err());
    assert!(pm.list_ui_leases(&owner).await.is_err());
    assert!(pm.parallel_release(ID).await.is_err());
    assert_eq!(fs::read(marker).unwrap(), b"invalid recovery");
}

#[tokio::test]
async fn migration_requires_explicit_approval_of_the_exact_trusted_session_release() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pm = PluginManager::new(
        "cloud",
        root,
        HostKernel::new("cloud"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let key = root.join("publisher.key");
    let other = root.join("other.key");
    agipkg::keygen(&key).unwrap();
    agipkg::keygen(&other).unwrap();
    fs::write(
        pm.profile_dir.join("trusted_publishers.json"),
        serde_json::json!([
            fs::read_to_string(key.with_extension("pub"))
                .unwrap()
                .trim(),
            fs::read_to_string(other.with_extension("pub"))
                .unwrap()
                .trim()
        ])
        .to_string(),
    )
    .unwrap();
    let mut patch = ProfilePatchFile::default();
    patch.set_enabled(ID, false, true);
    patch.save(&pm.patch_path).unwrap();
    let pm = PluginManager::new(
        "cloud",
        root,
        HostKernel::new("cloud"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let mut old = PluginManifestV2::new(ID, "Notes", "1.0.0", PluginRuntimeKind::WasmModule);
    old.schema_version = "2.1".into();
    old.runtime.entry = Some("backend/plugin.wasm".into());
    old.permissions.required = vec!["storage:kv:self".into(), SERVICE.into()];
    let adapter = Factory(old.clone());
    pm.kernel()
        .register_guest_adapter(old.clone(), move || Arc::new(adapter))
        .unwrap();
    let initial = pm.enqueue_install(package(root, &old, &key)).unwrap();
    let finished = pm.tasks().wait_for(&initial.id, 10000).await.unwrap();
    assert_eq!(finished.status, PluginTaskStatus::Done, "{finished:?}");
    let mut new = old.clone();
    new.version = "2.0.0".into();
    new.runtime.parallel = true;
    new.permissions.required[1] = DOCUMENT.into();
    let foreign = package(root, &new, &other);
    let report = pm.inspect_spec(&foreign.spec).await.unwrap();
    assert!(report.trusted && report.session_document_migration.is_none());
    let mut extra = new.clone();
    extra
        .permissions
        .required
        .push("event:publish:extra".into());
    let extra = package(root, &extra, &key);
    assert!(pm
        .inspect_spec(&extra.spec)
        .await
        .unwrap()
        .session_document_migration
        .is_none());
    let candidate = package(root, &new, &key);
    let report = pm.inspect_spec(&candidate.spec).await.unwrap();
    let ordinary = pm
        .enqueue_install_at_digest(candidate.clone(), report.package_sha256.clone())
        .unwrap();
    let failed = pm.tasks().wait_for(&ordinary.id, 10000).await.unwrap();
    assert_eq!(failed.status, PluginTaskStatus::Failed, "{failed:?}");
    assert_eq!(pm.manifest_for(ID).unwrap(), old);
    let approval = report.session_document_migration.unwrap();
    assert!(pm
        .enqueue_reviewed_install(candidate.clone(), None, Some(approval.clone()))
        .is_err());
    let altered = pm
        .enqueue_reviewed_install(
            candidate.clone(),
            report.package_sha256.clone(),
            Some("0".repeat(64)),
        )
        .unwrap();
    assert_eq!(
        pm.tasks()
            .wait_for(&altered.id, 10000)
            .await
            .unwrap()
            .status,
        PluginTaskStatus::Failed
    );
    let path = pm.installed_dir.join(ID).join("backend/plugin.wasm");
    let saved = fs::read(&path).unwrap();
    fs::write(&path, b"tampered").unwrap();
    assert!(pm
        .inspect_spec(&candidate.spec)
        .await
        .unwrap()
        .session_document_migration
        .is_none());
    let reject = pm
        .enqueue_reviewed_install(
            candidate.clone(),
            report.package_sha256.clone(),
            Some(approval.clone()),
        )
        .unwrap();
    assert_eq!(
        pm.tasks().wait_for(&reject.id, 10000).await.unwrap().status,
        PluginTaskStatus::Failed
    );
    fs::write(&path, saved).unwrap();
    pm.update_plugin_permissions(ID, vec![SERVICE.into()])
        .await
        .unwrap();
    assert!(pm
        .inspect_spec(&candidate.spec)
        .await
        .unwrap()
        .session_document_migration
        .is_none());
    pm.update_plugin_permissions(ID, old.permissions.required.clone())
        .await
        .unwrap();
    let stale = pm
        .enqueue_reviewed_install(
            candidate.clone(),
            report.package_sha256.clone(),
            Some(approval),
        )
        .unwrap();
    assert_eq!(
        pm.tasks().wait_for(&stale.id, 10000).await.unwrap().status,
        PluginTaskStatus::Failed
    );
    assert_eq!(pm.manifest_for(ID).unwrap(), old);
    let fresh = pm.inspect_spec(&candidate.spec).await.unwrap();
    let request = PluginUpdateRequest {
        expected_sha256: fresh.package_sha256,
        ..Default::default()
    };
    let job = pm
        .enqueue_reviewed_update(ID, request, fresh.session_document_migration)
        .unwrap();
    let saved = pm.tasks().wait_for(&job.id, 10000).await.unwrap();
    assert_eq!(saved.status, PluginTaskStatus::Done, "{saved:?}");
    assert_eq!(pm.manifest_for(ID).unwrap(), new);
    assert!(!pm.runtime().plugin_registry().is_active(ID));
    let patch = pm.patch.read().unwrap();
    assert!(!patch.is_enabled(ID, true));
    assert_eq!(
        patch.granted_permissions_for(ID, &new.permissions.required),
        new.permissions.required
    );
}
