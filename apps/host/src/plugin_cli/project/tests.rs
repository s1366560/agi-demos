use super::{build, dev, init};
use agistack_runtime::PluginManifestV2;
use std::fs;
use tempfile::tempdir;

#[test]
fn schema_22_process_source_and_package_keep_the_signed_execution_policy() {
    let root = tempdir().unwrap();
    let source = r#"schema_version = "2.2"
id = "example.reports"
name = "Reports"
version = "1.0.0"
[runtime]
kind = "wasm_module"
parallel = true
execution = "process"
activation = "on_request"
entry = "backend/plugin.wasm"
[[routes]]
method = "GET"
path = "/stats"
[permissions]
required = ["route:register:/stats", "event:request:stats.read"]
"#;
    let path = root.path().join("agistack-plugin.toml");
    for invalid in [
        source.replace("2.2", "2.1"),
        source.replace("activation = \"on_request\"", ""),
        source.replace("GET", "POST"),
        source.replace("stats.read", "host.service.test"),
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(super::check::source(root.path(), true, true).is_err());
    }
    fs::write(path, source).unwrap();
    let manifest = super::check::source(root.path(), true, true).unwrap();
    assert!(manifest.runtime.is_process());

    let stage = tempdir().unwrap();
    fs::create_dir(stage.path().join("backend")).unwrap();
    fs::write(stage.path().join("backend/plugin.wasm"), b"\0asm\x01\0\0\0").unwrap();
    fs::write(
        stage.path().join("agistack-plugin.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let package = root.path().join("example.agipkg");
    agistack_plugins::agipkg::pack(stage.path(), &package).unwrap();
    let key = root.path().join("publisher.key");
    let signer = agistack_plugins::agipkg::keygen(&key).unwrap();
    agistack_plugins::agipkg::sign(&package, &key).unwrap();
    let checked = agistack_plugins::agipkg::verify(&fs::read(package).unwrap(), None).unwrap();
    assert_eq!(checked.signer_key_id, Some(signer));
    assert_eq!(checked.manifest, manifest);
}

#[test]
fn templates_have_valid_source_manifests_and_refuse_overwrites() {
    let workspace = tempdir().unwrap();
    for (template, kind) in [
        ("rust-wasm", "wasm_module"),
        ("rust-process", "wasm_module"),
        ("ts-fullstack", "wasm_js"),
        ("ui-only", "declarative"),
        ("mcp-bundle", "mcp"),
        ("declarative", "declarative"),
    ] {
        let root = workspace.path().join(format!("acme.{template}"));
        init(&root, template).unwrap();
        let manifest = root.join("agistack-plugin.toml");
        let text = fs::read_to_string(&manifest).unwrap();
        let source: PluginManifestV2 = toml::from_str(&text).unwrap();
        source.validate().unwrap();
        assert_eq!(source.runtime.kind.as_str(), kind);
        assert_eq!(source.id, format!("acme.{template}"));
        if template == "rust-process" {
            assert_eq!(source.schema_version, "2.2");
            assert!(source.runtime.is_process());
            assert_eq!(super::check::source(&root, true, true).unwrap(), source);
            assert_eq!(source.routes[0].path, "/hello");
            let cargo: serde_json::Value =
                toml::from_str(&fs::read_to_string(root.join("backend/Cargo.toml")).unwrap())
                    .unwrap();
            assert_eq!(
                cargo["dependencies"]["agistack-plugin-sdk"]["default-features"],
                false
            );
        } else {
            assert_eq!(source.schema_version, "2.1");
            assert!(!source.runtime.is_process());
        }
        assert_eq!(
            source.ui.sandboxed(),
            matches!(
                template,
                "rust-wasm" | "rust-process" | "ts-fullstack" | "ui-only"
            )
        );
        assert!(source.ui.notifications.is_none());
        assert!(init(&root, "declarative").is_err());
        assert_eq!(fs::read_to_string(manifest).unwrap(), text);
    }
    let absent = workspace.path().join("invalid");
    assert!(init(&absent, "unknown").is_err());
    assert!(!absent.exists());
}

#[test]
fn declarative_and_mcp_stage_only_publishable_files() {
    for template in ["declarative", "mcp-bundle"] {
        let workspace = tempdir().unwrap();
        let root = workspace.path().join("acme.example");
        init(&root, template).unwrap();
        fs::write(root.join(".env"), "IGNORED=yes").unwrap();
        let stage = tempdir().unwrap();
        let manifest = build(&root, stage.path(), true).unwrap();
        assert!(stage.path().join("locale/en.json").is_file());
        assert!(!stage.path().join(".env").exists());
        assert!(!stage.path().join("agistack-plugin.toml").exists());
        let package = workspace.path().join("build.agipkg");
        agistack_plugins::agipkg::pack(stage.path(), &package).unwrap();
        let checked = agistack_plugins::agipkg::verify(&fs::read(package).unwrap(), None).unwrap();
        assert_eq!(checked.manifest, manifest);
        agistack_plugins::verify_package_entries(stage.path(), &manifest).unwrap();
    }
}

#[test]
fn rejects_unknown_fields_broad_permissions_and_incomplete_locales() {
    let workspace = tempdir().unwrap();
    let root = workspace.path().join("acme.demo");
    init(&root, "declarative").unwrap();
    let manifest = root.join("agistack-plugin.toml");
    let source = fs::read_to_string(&manifest).unwrap();
    for bad in [
        format!("unknown_field = true\n{source}"),
        source.replace("required = [", "required = [\"*\", "),
    ] {
        fs::write(&manifest, bad).unwrap();
        assert!(build(&root, tempdir().unwrap().path(), true).is_err());
    }
    fs::write(manifest, source).unwrap();
    fs::write(root.join("locale/zh-CN.json"), "{}").unwrap();
    assert!(build(&root, tempdir().unwrap().path(), true).is_err());
}

#[test]
fn version_parity_is_enforced_for_strict_check_but_not_synthetic_pack() {
    let workspace = tempdir().unwrap();
    let root = workspace.path().join("acme.demo");
    init(&root, "declarative").unwrap();
    fs::create_dir_all(root.join("backend")).unwrap();
    fs::write(
        root.join("backend/Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let manifest = root.join("agistack-plugin.toml");
    let bumped = fs::read_to_string(&manifest)
        .unwrap()
        .replace("version = \"0.1.0\"", "version = \"0.1.1\"");
    fs::write(&manifest, bumped).unwrap();
    let err = super::build_checked(&root, tempdir().unwrap().path(), true, true).unwrap_err();
    assert!(err.contains("cross-layer version skew"), "{err}");
    assert!(build(&root, tempdir().unwrap().path(), true).is_ok());
}

#[cfg(unix)]
#[test]
fn refuses_symlinked_assets_and_manifests() {
    use std::os::unix::fs::symlink;
    let workspace = tempdir().unwrap();
    let root = workspace.path().join("acme.demo");
    init(&root, "declarative").unwrap();
    let linked = root.join("docs/linked.md");
    symlink(root.join("agistack-plugin.toml"), &linked).unwrap();
    assert!(build(&root, tempdir().unwrap().path(), true).is_err());
    fs::remove_file(linked).unwrap();
    let original = workspace.path().join("original.toml");
    fs::rename(root.join("agistack-plugin.toml"), &original).unwrap();
    symlink(original, root.join("agistack-plugin.toml")).unwrap();
    assert!(build(&root, tempdir().unwrap().path(), true).is_err());
}

#[tokio::test]
async fn dev_is_loopback_only_before_any_build_or_network() {
    let root = tempdir().unwrap();
    for host in [
        "https://example.org",
        "http://user@localhost",
        "http://127.0.0.1/private",
    ] {
        let error = dev(root.path(), host, true, true).await.unwrap_err();
        assert!(error.contains("loopback"), "{error}");
    }
}

#[test]
#[ignore = "requires Node, the installed TS SDK, wasm32-unknown-unknown and agistack-plugin-host"]
fn independent_sdk_examples_build_real_repeatable_artifacts() {
    for (template, path) in [
        ("ui-only", "ui/client.mjs"),
        ("ts-fullstack", "backend/entry.mjs"),
        ("rust-wasm", "backend/plugin.wasm"),
        ("rust-process", "backend/plugin.wasm"),
    ] {
        let workspace = tempdir().unwrap();
        let root = workspace.path().join("acme.demo");
        init(&root, template).unwrap();
        let a = tempdir().unwrap();
        let b = tempdir().unwrap();
        build(&root, a.path(), true).unwrap();
        build(&root, b.path(), true).unwrap();
        let artifact = fs::read(a.path().join(path)).unwrap();
        assert_eq!(artifact, fs::read(b.path().join(path)).unwrap());
        if matches!(template, "rust-wasm" | "rust-process") {
            assert!(artifact.starts_with(b"\0asm"));
        } else {
            let entry = fs::read_to_string(a.path().join("ui/client.mjs")).unwrap();
            assert!(entry.contains("@agistack/plugin-ui-sdk"));
            let map = fs::read_to_string(a.path().join("ui/client.mjs.map")).unwrap();
            assert!(map.contains("agistack-plugin://acme.demo@0.1.0/"));
            assert!(!map.contains(root.to_str().unwrap()));
            assert_eq!(
                map,
                fs::read_to_string(b.path().join("ui/client.mjs.map")).unwrap()
            );
        }
    }
}

#[tokio::test]
async fn dev_deploys_verified_package_and_waits_for_completion() {
    use agistack_api::contracts_plugins::{PluginInstallRequestDto, PluginTaskDto};
    use axum::{
        routing::{get, post},
        Json, Router,
    };
    use tokio::net::TcpListener;

    fn view(status: &str) -> Json<PluginTaskDto> {
        Json(PluginTaskDto {
            id: "task-42".into(),
            kind: "install".into(),
            plugin_id: "acme.example".into(),
            spec: String::new(),
            status: status.to_owned(),
            progress: 0,
            stage: String::new(),
            lines: vec![],
            error: None,
            needs_restart: false,
            needs_reload: false,
            created_at_ms: 0,
            started_at_ms: None,
            finished_at_ms: None,
        })
    }

    let send = std::sync::Arc::new(std::sync::OnceLock::new());
    let recv = send.clone();
    let app = Router::new()
        .route("/api/v1/plugins/inspect", post(|Json(req): Json<agistack_api::contracts_plugins::PluginInspectRequest>| async move {
            let artifact = fs::read(req.spec).unwrap();
            let verified = agistack_plugins::agipkg::verify(&artifact, None).unwrap();
            Json(serde_json::json!({
                "id": verified.manifest.id, "version": verified.manifest.version,
                "name": "Example", "description": "", "category": "extensions",
                "package_sha256": "a".repeat(64), "trusted": false, "requires_publisher_trust": true,
                "kind": "declarative", "platforms": [], "provides": [], "dependencies": [],
                "permissions_required": [], "declared_permissions": [], "declared_tools": [],
                "declared_routes": [], "declared_ui_views": [], "declared_ui_slots": [],
                "has_skills": false, "has_workflows": false, "has_rules": false, "has_ui_assets": false,
                "entries_valid": true, "installed": false,
                "compatibility": {"state":"compatible","host_api_version":"0.2.0","current_platform":"linux"}
            }))
        }))
        .route(
            "/api/v1/plugins/install",
            post(move |Json(req): Json<PluginInstallRequestDto>| async move {
                assert!(req.accept_risk && req.risk_reason.is_some());
                assert!(!req.allow_incompatible);
                send.set((req.spec, req.expected_sha256.unwrap())).unwrap();
                view("pending")
            }),
        )
        .route(
            "/api/v1/plugins/tasks/task-42",
            get(move || async move {
                let (path, digest) = recv.get().unwrap();
                let artifact = fs::read(path).unwrap();
                assert_eq!(digest, &"a".repeat(64));
                let verified = agistack_plugins::agipkg::verify(&artifact, None).unwrap();
                assert_eq!(verified.manifest.id, "acme.example");
                view("done")
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let workspace = tempdir().unwrap();
    let root = workspace.path().join("acme.example");
    init(&root, "declarative").unwrap();
    dev(&root, &origin, true, true).await.unwrap();
    server.abort();
}

#[test]
fn notification_capability_is_optional_and_cannot_set_global_placement() {
    let workspace = tempdir().unwrap();
    let root = workspace.path().join("acme.notifications");
    init(&root, "ui-only").unwrap();
    let manifest = root.join("agistack-plugin.toml");
    let mut source = fs::read_to_string(&manifest).unwrap();
    source.push_str(
        r#"
optional = ["ui:notify"]

[ui.notifications]
types = ["notice"]
actions = ["open_record"]
"#,
    );
    fs::write(&manifest, &source).unwrap();
    let checked = super::check::source(&root, true, true).unwrap();
    assert!(checked.ui.sandboxed());
    assert_eq!(checked.permissions.optional, ["ui:notify"]);
    for invalid in [
        source.replace("optional = [\"ui:notify\"]", "optional = []"),
        source
            .replace("optional = [\"ui:notify\"]", "")
            .replace("required = [", "required = [\"ui:notify\","),
        source.replace("isolation = \"sandbox\"", ""),
        source.replace("open_record", "execute"),
        format!("{source}placement = \"top\"\n"),
    ] {
        fs::write(&manifest, invalid).unwrap();
        let error = super::check::source(&root, true, true).unwrap_err();
        assert!(error.contains("schema mismatch"), "{error}");
    }
}

#[test]
fn compatibility_contracts_roundtrip_through_pack_sign_and_verify() {
    let workspace = tempdir().unwrap();
    let root = workspace.path().join("acme.contracted");
    init(&root, "declarative").unwrap();
    let manifest_path = root.join("agistack-plugin.toml");
    let mut source = fs::read_to_string(&manifest_path).unwrap();
    source.push_str(
        r#"
[compatibility]
host_api = "^0.2.0"
platforms = ["*"]
profiles = ["desktop", "cloud"]
required_capabilities = ["execution:process"]

[compatibility.service_contracts]
bot = "^2.1.0"
"#,
    );
    fs::write(&manifest_path, &source).unwrap();

    // Invalid semver range in service_contracts must fail source check.
    let bad_range = source.replace("bot = \"^2.1.0\"", "bot = \"not-semver\"");
    fs::write(&manifest_path, bad_range).unwrap();
    assert!(super::check::source(&root, true, true).is_err());

    // Valid source packs, signs, and round-trips CompatibilityContracts intact.
    fs::write(&manifest_path, &source).unwrap();
    let stage = tempdir().unwrap();
    build(&root, stage.path(), true).unwrap();
    let package = workspace.path().join("contracted.agipkg");
    agistack_plugins::agipkg::pack(stage.path(), &package).unwrap();
    let key = workspace.path().join("publisher.key");
    agistack_plugins::agipkg::keygen(&key).unwrap();
    agistack_plugins::agipkg::sign(&package, &key).unwrap();

    let verified = agistack_plugins::agipkg::verify(&fs::read(&package).unwrap(), None).unwrap();
    assert_eq!(
        verified
            .contracts
            .service_contracts
            .get("bot")
            .map(String::as_str),
        Some("^2.1.0")
    );
    assert_eq!(verified.contracts.profiles, vec!["desktop", "cloud"]);
    assert_eq!(
        verified.contracts.required_capabilities,
        vec!["execution:process"]
    );
}
