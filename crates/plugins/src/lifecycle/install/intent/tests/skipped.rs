use super::*;
use agistack_runtime::{RuntimeResult, ScopedHostApi};

const ADDED: &str = "storage:kv:self";

#[derive(Clone)]
struct Notes {
    contract: PluginManifestV2,
    activations: Arc<Mutex<Vec<String>>>,
}

impl Notes {
    fn manager(&self, root: &Path) -> Arc<PluginManager> {
        let host = HostKernel::new("cloud");
        let adapter = self.clone();
        host.register_guest_adapter(self.contract.clone(), move || Arc::new(adapter))
            .unwrap();
        PluginManager::new("cloud", root, host, Arc::new(WasmtimePtcRuntime::new()))
    }

    fn assert_inactive(&self, pm: &PluginManager) {
        assert!(self.activations.lock().unwrap().is_empty());
        assert!(!pm.runtime().plugin_registry().is_active(ID));
        assert!(pm.kernel().permissions().plugin_grants(ID).is_empty());
    }
}

impl PluginFactory for Notes {
    fn manifest(&self) -> PluginManifestV2 {
        self.contract.clone()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(self.clone())
    }
}

#[async_trait::async_trait]
impl ZeroPrivilegePlugin for Notes {
    fn manifest(&self) -> PluginManifestV2 {
        self.contract.clone()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.activations
            .lock()
            .unwrap()
            .push(host.manifest().version.clone());
        Ok(())
    }
}

async fn recover_skipped_service(parallel: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut old = paired_manifest(SERVICE);
    old.runtime.parallel = parallel;
    let original = Notes {
        contract: old.clone(),
        activations: Default::default(),
    };
    let pm = original.manager(root);
    let key = publisher(root, &pm);
    let install = pm.enqueue_install(package(root, &old, &key)).unwrap();
    let done = pm.tasks().wait_for(&install.id, 10000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    assert_eq!(*original.activations.lock().unwrap(), ["1.0.0"]);
    let wasm = pm
        .disk_package_for(ID)
        .unwrap()
        .dir
        .join("backend/plugin.wasm");
    pm.kernel().dispose().await;
    drop(pm);

    // This host can only run the new contract. Its new capability requires
    // consent even though both releases are signed by the same publisher.
    let mut new = paired_manifest(SERVICE);
    new.version = "1.1.0".into();
    new.permissions.required.push(ADDED.into());
    let current = Notes {
        contract: new.clone(),
        activations: Default::default(),
    };
    let pm = current.manager(root);
    assert!(pm.kernel().preflight_guest_service(&old).is_err());
    pm.bootstrap_installed_plugins().await;
    let boot = pm
        .provision_default_plugins(&[ID.into()], None, false)
        .await;
    assert!(boot.failed_plugins.contains_key(ID));
    assert_eq!(boot.requested_plugins, [ID]);
    current.assert_inactive(&pm);
    assert!(pm.activate_known_plugin(ID).await.is_err());
    current.assert_inactive(&pm);

    let candidate = package(root, &new, &key);
    let preview = pm.inspect_spec(&candidate.spec).await.unwrap();
    assert!(preview.trusted && preview.entries_valid && preview.installed);
    assert_eq!(preview.installed_version.as_deref(), Some("1.0.0"));
    let review = preview.update_review.unwrap();
    assert_eq!(review.current_version, old.version);
    assert_eq!(review.target_version, new.version);
    assert_eq!(review.previous_signer_key_id, review.signer_key_id);
    assert_eq!(review.missing_permissions, [ADDED]);
    let request = PluginUpdateRequest {
        expected_sha256: preview.package_sha256.clone(),
        ..Default::default()
    };
    let ordinary = pm
        .enqueue_install_at_digest(candidate.clone(), preview.package_sha256)
        .unwrap();
    let denied = pm.tasks().wait_for(&ordinary.id, 10000).await.unwrap();
    assert_eq!(denied.status, PluginTaskStatus::Failed, "{denied:?}");
    current.assert_inactive(&pm);

    // The upgrade basis must be verified again even after a successful preview.
    let saved = fs::read(&wasm).unwrap();
    fs::write(&wasm, b"tampered").unwrap();
    assert!(pm
        .enqueue_confirmed_update(ID, request.clone(), review)
        .is_err());
    assert!(pm
        .inspect_spec(&candidate.spec)
        .await
        .unwrap()
        .update_review
        .is_none());
    current.assert_inactive(&pm);
    fs::write(&wasm, saved).unwrap();

    let fresh = pm.inspect_spec(&candidate.spec).await.unwrap();
    let confirmed = pm
        .enqueue_confirmed_update(ID, request, fresh.update_review.unwrap())
        .unwrap();
    let done = pm.tasks().wait_for(&confirmed.id, 10000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    assert!(pm.bootstrap_state().completed);
    assert!(pm.bootstrap_state().failed_plugins.is_empty());
    assert_eq!(pm.kernel().active_manifest(ID).unwrap(), new);
    assert_eq!(
        pm.kernel().permissions().plugin_grants(ID),
        [SERVICE, ADDED]
    );
    assert_eq!(*current.activations.lock().unwrap(), ["1.1.0"]);
    pm.kernel().dispose().await;
    drop(pm);

    let restarted = current.manager(root);
    restarted.bootstrap_installed_plugins().await;
    assert_eq!(restarted.kernel().active_manifest(ID).unwrap(), new);
    assert_eq!(*current.activations.lock().unwrap(), ["1.1.0", "1.1.0"]);
}

#[tokio::test]
async fn skipped_serial_service_requires_a_verified_and_reviewed_upgrade() {
    recover_skipped_service(false).await;
}

#[tokio::test]
async fn skipped_parallel_service_requires_a_verified_and_reviewed_upgrade() {
    recover_skipped_service(true).await;
}
