//! End-to-end packaging, signer policy and reactivation of verified disk packages.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use agistack_plugins::{
    agipkg::{keygen, pack, sign, verify},
    PluginInstallRequest, PluginManager, PluginTaskSnapshot, PluginTaskStatus,
};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{HostKernel, PluginManifestV2, PluginRuntimeKind};
use serde_json::json;

const ID: &str = "demo.signed";

fn fixture(root: &Path) -> PathBuf {
    let stage = root.join("stage");
    fs::create_dir_all(stage.join("ui/assets")).unwrap();
    let manifest = PluginManifestV2::new(ID, "Signed", "1.2.0", PluginRuntimeKind::Declarative);
    fs::write(
        stage.join("agistack-plugin.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    fs::write(stage.join("ui/client.mjs"), "export default 1;").unwrap();
    fs::write(
        stage.join("ui/client.mjs.map"),
        br#"{"version":3,"sources":["../../../build/home/user/index.tsx"]}"#,
    )
    .unwrap();
    fs::write(stage.join("ui/assets").join("x".repeat(130)), "data").unwrap();
    let pkg = root.join("demo-1.2.0.agipkg");
    pack(&stage, &pkg).unwrap();
    pkg
}

#[test]
fn reproducible_tar_pax_and_signing_never_trust_an_embedded_key() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let file = fixture(root);
    let first = fs::read(&file).unwrap();
    let other = tempfile::tempdir().unwrap();
    assert_eq!(first, fs::read(fixture(other.path())).unwrap());
    assert_eq!(&first[4..8], &[0; 4]);
    assert_eq!(first[9], 255);
    let info = verify(&first, None).unwrap();
    assert!(info.signer_key_id.is_none() && !info.trusted);
    let map: serde_json::Value = serde_json::from_slice(&info.files["ui/client.mjs.map"]).unwrap();
    assert_eq!(map["sourceRoot"], "agistack-plugin://demo.signed@1.2.0/");
    assert!(!map.to_string().contains("/home/user/"));
    let key = root.join("publisher.key");
    let id = keygen(&key).unwrap();
    assert_eq!(id.len(), 32);
    assert!(keygen(&key).is_err());
    assert_eq!(sign(&file, &key).unwrap(), id);
    let signed = fs::read(&file).unwrap();
    let selfsigned = verify(&signed, None).unwrap();
    assert!(!selfsigned.trusted);
    assert_eq!(selfsigned.signer_key_id.as_deref(), Some(id.as_str()));
    let trust = root.join("publishers.json");
    fs::write(
        &trust,
        json!({id: fs::read_to_string(key.with_extension("pub")).unwrap().trim()}).to_string(),
    )
    .unwrap();
    assert!(verify(&signed, Some(&trust)).unwrap().trusted);
    for cut in [1, 8, signed.len() / 2] {
        assert!(verify(&signed[..signed.len() - cut], None).is_err());
    }
    let mut trailing = signed;
    trailing.push(0);
    assert!(verify(&trailing, None).is_err());
}

fn manager(root: &Path, profile: &str) -> Arc<PluginManager> {
    PluginManager::new(
        profile,
        root,
        HostKernel::new(profile),
        Arc::new(WasmtimePtcRuntime::new()),
    )
}
async fn install(pm: &Arc<PluginManager>, file: &Path, risk: bool) -> PluginTaskSnapshot {
    let task = pm
        .enqueue_install(PluginInstallRequest {
            spec: file.display().to_string(),
            allow_incompatible: false,
            accept_risk: risk,
            risk_reason: Some("local development".to_string()),
        })
        .unwrap();
    pm.tasks().wait_for(&task.id, 10000).await.unwrap()
}

async fn trusted_installation(root: &Path) -> (Arc<PluginManager>, PluginManifestV2) {
    let pm = manager(root, "cloud");
    let key = root.join("publisher.key");
    keygen(&key).unwrap();
    fs::write(
        root.join("profiles/cloud/trusted_publishers.json"),
        json!([fs::read_to_string(key.with_extension("pub"))
            .unwrap()
            .trim()])
        .to_string(),
    )
    .unwrap();
    let mut manifest = PluginManifestV2::new(ID, "Signed", "1.0.0", PluginRuntimeKind::Declarative);
    manifest.permissions.required = vec!["event:publish:demo.*".into()];
    let archive = publish(root, &manifest);
    let done = install(&pm, &archive, false).await;
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    (pm, manifest)
}

fn publish(root: &Path, manifest: &PluginManifestV2) -> PathBuf {
    let stage = root.join("stage");
    fs::create_dir_all(&stage).unwrap();
    fs::write(
        stage.join("agistack-plugin.json"),
        serde_json::to_vec(manifest).unwrap(),
    )
    .unwrap();
    let archive = root.join("current.agipkg");
    pack(&stage, &archive).unwrap();
    sign(&archive, &root.join("publisher.key")).unwrap();
    archive
}

#[tokio::test]
async fn replacement_intersects_previous_grants_with_new_declarations_even_after_reboot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (pm, mut next) = trusted_installation(root).await;
    next.version = "2.0.0".into();
    next.permissions.required = vec![
        "event:publish:demo.changed".into(),
        "storage:journal:self".into(),
    ];
    publish(root, &next);
    let task = pm.enqueue_update(ID).unwrap();
    let result = pm.tasks().wait_for(&task.id, 10000).await.unwrap();
    assert_eq!(result.status, PluginTaskStatus::Done, "{result:?}");
    let expected = ["event:publish:demo.changed"];
    assert_eq!(pm.kernel().permissions().plugin_grants(ID), expected);
    pm.kernel().dispose().await;
    let restarted = manager(root, "cloud");
    restarted.bootstrap_all(&[]).await;
    assert!(restarted.runtime().plugin_registry().is_active(ID));
    assert_eq!(restarted.kernel().permissions().plugin_grants(ID), expected);
}

#[tokio::test]
async fn repairing_an_unreadable_install_does_not_inherit_new_default_grants() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (pm, mut next) = trusted_installation(root).await;
    pm.kernel().dispose().await;
    let installed = root.join("profiles/cloud/installed").join(ID);
    fs::write(installed.join("agistack-plugin.json"), b"invalid").unwrap();
    let restarted = manager(root, "cloud");
    restarted.bootstrap_all(&[]).await;
    assert!(!restarted.runtime().plugin_registry().is_active(ID));
    next.version = "2.0.0".into();
    next.permissions.required = vec!["storage:journal:self".into()];
    let result = install(&restarted, &publish(root, &next), false).await;
    assert_eq!(result.status, PluginTaskStatus::Done, "{result:?}");
    assert!(restarted
        .kernel()
        .permissions()
        .plugin_grants(ID)
        .is_empty());
}

#[tokio::test]
async fn replacement_preserves_disabled_row_and_revocations_even_via_install() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (pm, mut next) = trusted_installation(root).await;
    pm.toggle_plugin(ID, false, false).await.unwrap();
    pm.update_plugin_permissions(ID, vec![]).await.unwrap();
    next.permissions
        .required
        .push("storage:journal:self".into());
    let file = publish(root, &next);
    let done = install(&pm, &file, false).await;
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    let row = pm.list_plugins().await.pop().unwrap();
    assert!(!row.enabled);
    assert_eq!(row.permissions_required, next.permissions.required);
    assert!(row.permissions_granted.is_empty());
    pm.toggle_plugin(ID, true, false).await.unwrap();
    assert!(pm.kernel().permissions().plugin_grants(ID).is_empty());
}

#[tokio::test]
async fn queued_update_keeps_a_later_disable_revocation_and_config_edit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (pm, mut next) = trusted_installation(root).await;
    next.version = "2.0.0".into();
    publish(root, &next);

    // Block the FIFO ahead of this update without depending on download speed.
    let (release, ready) = tokio::sync::oneshot::channel();
    pm.tasks()
        .enqueue(
            agistack_plugins::PluginTaskKind::Install,
            "demo.other",
            "test",
            move |_| async {
                ready.await.unwrap();
                Ok(agistack_plugins::TaskCompletion::default())
            },
        )
        .unwrap();
    let queued = pm.enqueue_update(ID).unwrap();
    pm.toggle_plugin(ID, false, false).await.unwrap();
    pm.update_plugin_permissions(ID, vec![]).await.unwrap();
    let edited = json!({"limit": 7});
    pm.update_plugin_config(ID, edited.clone()).await.unwrap();
    release.send(()).unwrap();
    let done = pm.tasks().wait_for(&queued.id, 10000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    assert!(!done.needs_reload && !done.needs_restart);
    assert!(!pm.runtime().plugin_registry().is_active(ID));
    pm.kernel().dispose().await;
    let rebooted = manager(root, "cloud");
    rebooted.bootstrap_all(&[]).await;
    let row = rebooted.list_plugins().await.pop().unwrap();
    assert_eq!(row.version, "2.0.0");
    assert!(!row.enabled);
    assert!(row.permissions_granted.is_empty());
    assert_eq!(rebooted.get_plugin_config(ID).await.unwrap(), edited);
}

#[tokio::test]
async fn replacement_rejects_new_unsatisfied_dependencies_without_mounting_disabled_code() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (pm, mut next) = trusted_installation(root).await;
    pm.toggle_plugin(ID, false, false).await.unwrap();
    next.version = "2.0.0".into();
    next.dependencies
        .push(agistack_runtime::PluginDependencySpec {
            target: "demo.unavailable".into(),
            optional: false,
            version_range: None,
        });
    let file = publish(root, &next);
    assert_eq!(
        install(&pm, &file, false).await.status,
        PluginTaskStatus::Failed
    );
    let row = pm.list_plugins().await.pop().unwrap();
    assert!(!row.enabled);
    assert_eq!(row.version, "1.0.0");
}

#[tokio::test]
async fn replacement_rejects_incompatible_settings_before_switching_any_row() {
    for enabled in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (pm, mut next) = trusted_installation(root).await;
        let settings = json!({"limit": 654321});
        pm.update_plugin_config(ID, settings.clone()).await.unwrap();
        if !enabled {
            pm.toggle_plugin(ID, false, false).await.unwrap();
        }
        next.version = "2.0.0".into();
        next.settings.defaults = json!({"limit": 1});
        next.settings.schema = Some(json!({
            "type": "object",
            "properties": {"limit": {"type": "integer", "maximum": 10}}
        }));
        let file = publish(root, &next);
        let result = install(&pm, &file, false).await;
        assert_eq!(result.status, PluginTaskStatus::Failed);
        assert_eq!(
            result.error.as_deref(),
            Some("saved settings incompatible with replacement package")
        );
        let row = pm.list_plugins().await.pop().unwrap();
        assert_eq!(row.version, "1.0.0");
        assert_eq!(row.enabled, enabled);
        assert_eq!(pm.runtime().plugin_registry().is_active(ID), enabled);
        assert_eq!(pm.get_plugin_config(ID).await.unwrap(), settings);
    }
}

#[tokio::test]
async fn replacement_in_safe_mode_cannot_bypass_the_boot_policy() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (original, mut next) = trusted_installation(root).await;
    original.kernel().dispose().await;
    let pm = manager(root, "cloud");
    pm.bootstrap_with_options(
        &[],
        agistack_plugins::PluginBootstrapOptions {
            disable_external_plugins: true,
        },
    )
    .await;
    next.version = "2.0.0".into();
    let file = publish(root, &next);
    assert!(pm
        .enqueue_install(PluginInstallRequest {
            spec: file.display().to_string(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .is_err());
    assert!(pm.enqueue_update(ID).is_err());
    assert!(!pm.runtime().plugin_registry().is_active(ID));
    let restarted = manager(root, "cloud");
    restarted.bootstrap_all(&[]).await;
    let row = restarted.list_plugins().await.pop().unwrap();
    assert!(row.enabled);
    assert_eq!(row.version, "1.0.0");
}

#[tokio::test]
async fn cloud_refuses_implicit_trust_and_keeps_verified_install_on_downgrade() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let file = fixture(root);
    let pm = manager(root, "cloud");
    let dir = root.join("profiles/cloud");
    assert_eq!(
        install(&pm, &file, true).await.status,
        PluginTaskStatus::Failed
    );
    let key = root.join("test.key");
    keygen(&key).unwrap();
    sign(&file, &key).unwrap();
    assert_eq!(
        install(&pm, &file, true).await.status,
        PluginTaskStatus::Failed
    );
    fs::write(
        dir.join("trusted_publishers.json"),
        json!([fs::read_to_string(root.join("test.pub")).unwrap().trim()]).to_string(),
    )
    .unwrap();
    let done = install(&pm, &file, false).await;
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    assert!(pm.runtime().plugin_registry().is_active(ID));
    let live = dir.join("installed").join(ID);
    let original = fs::read(live.join("SIGNATURE.ed25519")).unwrap();
    let raw = root.join("stage");
    assert_eq!(
        install(&pm, &raw, true).await.status,
        PluginTaskStatus::Failed
    );
    assert_eq!(fs::read(live.join("SIGNATURE.ed25519")).unwrap(), original);
    assert!(pm.runtime().plugin_registry().is_active(ID));
    pm.kernel().dispose().await;
    let pm = manager(root, "cloud");
    pm.bootstrap_all(&[]).await;
    assert!(pm.runtime().plugin_registry().is_active(ID));
    pm.kernel().dispose().await;
    fs::write(live.join("ui/client.mjs"), "modified").unwrap();
    let pm = manager(root, "cloud");
    pm.bootstrap_all(&[]).await;
    assert!(!pm.runtime().plugin_registry().is_active(ID));
}

#[tokio::test]
async fn development_requires_explicit_acceptance_and_rejects_bad_signature_even_after_rename() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let file = fixture(root);
    let pm = manager(root, "desktop");
    assert_eq!(
        install(&pm, &file, false).await.status,
        PluginTaskStatus::Failed
    );
    assert_eq!(
        install(&pm, &file, true).await.status,
        PluginTaskStatus::Done
    );
    let key = root.join("test.key");
    keygen(&key).unwrap();
    sign(&file, &key).unwrap();
    let extracted = root.join("extracted");
    agistack_plugins::extract_archive_safe(&fs::read(&file).unwrap(), &extracted).unwrap();
    fs::write(extracted.join("SIGNATURE.ed25519"), "broken").unwrap();
    assert_eq!(
        install(&pm, &extracted, true).await.status,
        PluginTaskStatus::Failed
    );
    assert!(pm.runtime().plugin_registry().is_active(ID));
}

#[tokio::test]
async fn first_archive_install_and_preview_are_bound_to_the_same_content_and_trust() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let file = fixture(root);
    let key = root.join("publisher.key");
    let publisher = keygen(&key).unwrap();
    sign(&file, &key).unwrap();
    let pm = manager(root, "desktop");
    pm.enforce_package_trust();
    let profile = root.join("profiles/desktop");
    let allowlist = profile.join("trusted_publishers.json");
    fs::write(
        &allowlist,
        json!([fs::read_to_string(key.with_extension("pub")).unwrap()]).to_string(),
    )
    .unwrap();
    assert!(!profile.join("staging").exists());
    let done = install(&pm, &file, false).await;
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    let preview = pm.inspect_spec(file.to_str().unwrap()).await.unwrap();
    assert!(preview.trusted && preview.requires_publisher_trust);
    assert_eq!(preview.signer_key_id, Some(publisher));
    let digest = preview.package_sha256.unwrap();
    let request = || PluginInstallRequest {
        spec: file.display().to_string(),
        allow_incompatible: true,
        accept_risk: true,
        risk_reason: None,
    };
    let attempt = || async {
        let task = pm
            .enqueue_install_at_digest(request(), Some(digest.clone()))
            .unwrap();
        pm.tasks().wait_for(&task.id, 10000).await.unwrap()
    };
    assert_eq!(attempt().await.status, PluginTaskStatus::Done);
    fs::write(root.join("stage/ui/client.mjs"), "export default 2").unwrap();
    pack(&root.join("stage"), &file).unwrap();
    sign(&file, &key).unwrap();
    assert_eq!(attempt().await.status, PluginTaskStatus::Failed);
    assert!(pm.runtime().plugin_registry().is_active(ID));
    pm.toggle_plugin(ID, false, false).await.unwrap();
    fs::remove_file(&allowlist).unwrap();
    let preview = pm.inspect_spec(file.to_str().unwrap()).await.unwrap();
    assert!(preview.requires_publisher_trust && !preview.trusted);
    assert!(pm.toggle_plugin(ID, true, false).await.is_err());
    assert!(!pm.runtime().plugin_registry().is_active(ID));
}

#[test]
fn stage_prebuilt_refuses_stale_metadata_private_keys_and_symbolic_links() {
    use agistack_plugins::agipkg::stage_prebuilt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let file = fixture(root);
    let source = root.join("stage");
    let dest = root.join("private");
    assert_eq!(stage_prebuilt(&source, &dest).unwrap().id, ID);
    assert!(stage_prebuilt(&source, &dest).is_err());
    let signed = root.join("old");
    agistack_plugins::extract_archive_safe(&fs::read(&file).unwrap(), &signed).unwrap();
    let new = root.join("new");
    assert!(stage_prebuilt(&signed, &new).is_err());
    for name in [
        "publisher.key",
        "private.PEM",
        ".env",
        ".env.local",
        ".git",
        "node_modules",
        "target",
    ] {
        let child = source.join("ui").join(name);
        if matches!(name, ".git" | "node_modules" | "target") {
            fs::create_dir(&child).unwrap();
            assert!(stage_prebuilt(&source, &new).is_err(), "{name}");
            fs::remove_dir(&child).unwrap();
        } else {
            fs::write(&child, "private").unwrap();
            assert!(stage_prebuilt(&source, &new).is_err(), "{name}");
            fs::remove_file(&child).unwrap();
        }
        assert!(!new.exists());
    }
    fs::write(source.join("publisher.key"), "not a real key").unwrap();
    assert!(stage_prebuilt(&source, &new).is_err());
    #[cfg(unix)]
    {
        fs::remove_file(source.join("publisher.key")).unwrap();
        std::os::unix::fs::symlink(source.join("ui/client.mjs"), source.join("ui/copied")).unwrap();
        assert!(stage_prebuilt(&source, &new).is_err());
    }
}

#[tokio::test]
async fn new_raw_production_install_is_refused_but_existing_legacy_bytes_can_migrate() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root);
    let source = root.join("stage");
    let pm = manager(root, "cloud");
    assert_eq!(
        install(&pm, &source, false).await.status,
        PluginTaskStatus::Done
    );
    pm.kernel().dispose().await;
    let ledger = root.join("profiles/cloud/installed-versions.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&ledger).unwrap()).unwrap();
    record["packages"][ID]
        .as_object_mut()
        .unwrap()
        .remove("package_trust");
    fs::write(&ledger, record.to_string()).unwrap();
    let pm = manager(root, "cloud");
    pm.enforce_package_trust();
    pm.bootstrap_all(&[]).await;
    assert!(pm.runtime().plugin_registry().is_active(ID));
    assert_eq!(
        install(&pm, &source, true).await.status,
        PluginTaskStatus::Failed
    );
    assert!(pm.runtime().plugin_registry().is_active(ID));
    pm.kernel().dispose().await;
    fs::write(
        root.join("profiles/cloud/installed")
            .join(ID)
            .join("ui/client.mjs"),
        "changed",
    )
    .unwrap();
    let pm = manager(root, "cloud");
    pm.enforce_package_trust();
    pm.bootstrap_all(&[]).await;
    assert!(!pm.runtime().plugin_registry().is_active(ID));
}

#[path = "agipkg/parallel.rs"]
mod parallel;
