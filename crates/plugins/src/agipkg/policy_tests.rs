use super::*;
use crate::agipkg::{keygen, pack, sign, verify};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{HostKernel, PluginRuntimeKind, PLUGIN_SCHEMA_VERSION_V2_1};
use std::sync::Arc;

#[test]
fn retired_host_requirements_are_exact_and_independent_of_package_identity() {
    let mut manifest = PluginManifestV2::new(
        "example.independent",
        "Independent",
        "1.0.0",
        PluginRuntimeKind::Declarative,
    );
    for topic in [
        "agent.op",
        "llm.op",
        "dev_workspace.op",
        "mcp.op",
        "memory.op",
        "ptc.eval",
        "fs.catalog",
        "sandbox.tool_exec",
    ] {
        let grant = format!("event:request:host.{topic}");
        manifest.permissions.required = vec![grant.clone()];
        let error = check_host_requirements(&manifest).unwrap_err();
        assert!(error.contains(&grant));
        assert!(error.contains("example.independent@1.0.0"));
    }

    manifest.id = "agistack.agent-runtime".into();
    manifest.version = "0.2.0".into();
    manifest.permissions.required = vec![
        "event:request:host.service.agent-runtime".into(),
        "event:request:host.plugins.market".into(),
        "event:request:host.agent.op.extension".into(),
    ];
    manifest.permissions.optional = vec!["event:request:host.agent.op".into()];
    check_host_requirements(&manifest).unwrap();
}

#[tokio::test]
async fn retired_host_grant_blocks_inspection_install_and_boot_even_for_signed_packages() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let manager = PluginManager::new(
        "desktop",
        root,
        HostKernel::new("desktop"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let stage = root.join("stage");
    fs::create_dir_all(stage.join("backend")).unwrap();
    let mut manifest = PluginManifestV2::new(
        "agistack.llm-router",
        "LLM Router",
        "0.2.0",
        PluginRuntimeKind::WasmModule,
    );
    manifest.schema_version = PLUGIN_SCHEMA_VERSION_V2_1.into();
    manifest.runtime.entry = Some("backend/plugin.wasm".into());
    manifest.permissions.required = vec!["event:request:host.llm.op".into()];
    fs::write(stage.join("backend/plugin.wasm"), b"\0asm\x01\0\0\0").unwrap();
    fs::write(stage.join(MANIFEST), serde_json::to_vec(&manifest).unwrap()).unwrap();
    let archive = root.join("legacy.agipkg");
    pack(&stage, &archive).unwrap();
    let key = root.join("publisher.key");
    keygen(&key).unwrap();
    sign(&archive, &key).unwrap();
    let trusted = manager.profile_dir.join("trusted_publishers.json");
    fs::write(
        &trusted,
        json!([fs::read_to_string(key.with_extension("pub"))
            .unwrap()
            .trim()])
        .to_string(),
    )
    .unwrap();
    let verified = verify(&fs::read(&archive).unwrap(), Some(&trusted)).unwrap();
    assert!(verified.trusted);

    let expected = manager
        .inspect_spec(archive.to_str().unwrap())
        .await
        .expect_err("preview must flag the missing host capability");
    assert!(expected.contains("agistack.llm-router@0.2.0"));
    assert!(expected.contains("event:request:host.llm.op"));
    assert!(expected.contains("0.2.1"));
    let installed = manager.installed_dir.join(&manifest.id);
    codec::materialize(&verified.files, &installed).unwrap();
    for dir in [&stage, &installed] {
        assert_eq!(
            manager
                .authorize_install(dir, None, true, true, None)
                .unwrap_err(),
            expected
        );
        assert_eq!(manager.read_installed(dir).unwrap_err(), expected);
    }
    manager.kernel().dispose().await;
}
