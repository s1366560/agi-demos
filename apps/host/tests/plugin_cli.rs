//! End-to-end CLI acceptance in a project outside the workspace.
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn invoke(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agistack-host"))
        .current_dir(root)
        .env("AGISTACK_MODELS_DEV_OFFLINE", "1")
        .env("AGISTACK_DATA_DIR", root.join("unused"))
        .arg("plugin")
        .args(args)
        .output()
        .unwrap()
}

fn run(root: &Path, args: &[&str]) -> String {
    let output = invoke(root, args);
    assert!(
        output.status.success(),
        "{:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn cli_uses_a_disjoint_command_parser_and_rejects_unknown_flags() {
    let dir = tempfile::tempdir().unwrap();
    let commands = run(dir.path(), &["--help"]);
    for command in [
        "init",
        "check",
        "dev",
        "pack",
        "keygen",
        "sign",
        "verify",
        "publish",
        "index-gen",
        "index-verify",
    ] {
        assert!(commands.contains(command));
    }
    for args in [
        &["check", ".", "--stirct"][..],
        &["keygen", "--out", "a", "--out", "b"],
        &["verify"],
        &["other"],
    ] {
        assert!(!invoke(dir.path(), args).status.success());
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn source_pack_enforces_strict_locale_and_permission_checks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let assert_strict_rejection = |id: &str, expected: &str| {
        // The fixture must pass ordinary validation to exercise a strict-only rule.
        run(root, &["check", id]);
        for args in [
            &["check", id, "--strict"][..],
            &["pack", id, "--out-dir", "dist"],
        ] {
            let output = invoke(root, args);
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{args:?} unexpectedly succeeded");
            assert!(error.contains(expected), "{args:?} failed with {error}");
        }
        assert!(!root.join("dist").exists());
    };

    run(root, &["init", "acme.locale", "--template", "declarative"]);
    fs::remove_file(root.join("acme.locale/locale/zh-CN.json")).unwrap();
    assert_strict_rejection("acme.locale", "strict locale validation");

    run(root, &["init", "acme.grant", "--template", "declarative"]);
    let path = root.join("acme.grant/agistack-plugin.toml");
    let source = fs::read_to_string(&path).unwrap();
    let unused = source.replace(
        "[permissions]",
        "[permissions]\noptional = [\"event:publish:unused\"]",
    );
    fs::write(path, unused).unwrap();
    assert_strict_rejection("acme.grant", "unused permission: event:publish:unused");
}

#[test]
fn independent_project_reproducible_pack_and_public_key_verification() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(root, &["init", "acme.demo", "--template", "declarative"]);
    run(root, &["check", "acme.demo", "--strict"]);
    let args = ["pack", "acme.demo", "--out-dir", "dist"];
    run(root, &args);
    let path = fs::read_dir(root.join("dist"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(path.extension().unwrap(), "agipkg");
    let file = path.to_str().unwrap();
    let original = fs::read(file).unwrap();
    let second = run(root, &["pack", "acme.demo", "--out-dir", "repeated"]);
    let again = fs::read(root.join("repeated").join(path.file_name().unwrap())).unwrap();
    assert_eq!(original.len(), again.len());
    assert!(original == again, "archive bytes changed");
    assert!(second.contains("sha256"));
    assert!(!invoke(root, &["verify", file]).status.success());
    run(root, &["keygen", "--out", "publisher.key"]);
    assert!(!invoke(root, &["keygen", "--out", "publisher.key"])
        .status
        .success());
    run(root, &["sign", file, "--key", "publisher.key"]);
    let result = run(root, &["verify", file]);
    assert!(result.contains("self-signed"));
    let public = fs::read_to_string(root.join("publisher.pub")).unwrap();
    let trusted = root.join("trusted-keys.json");
    fs::write(&trusted, serde_json::json!([public.trim()]).to_string()).unwrap();
    let verify = ["verify", file, "--trusted-keys", "trusted-keys.json"];
    assert!(run(root, &verify).contains("trusted"));
    let sources = serde_json::json!({
        "trusted_keys": "trusted-keys.json",
        "sources": [{"kind":"package","path":file,"url":"https://example.test/demo.agipkg"}]
    });
    fs::write(root.join("sources.yaml"), sources.to_string()).unwrap();
    let index_cmd = [
        "index-gen",
        "--input",
        "sources.yaml",
        "--output",
        "site/index.json",
        "--title",
        "Demo",
    ];
    run(root, &index_cmd);
    let published = root.join("site/index.json");
    let original_index = fs::read(&published).unwrap();
    let index: serde_json::Value = serde_json::from_slice(&original_index).unwrap();
    assert_eq!(index["title"], "Demo");
    let plugin = &index["packages"][0];
    assert_eq!(plugin["id"], "acme.demo");
    let release = &plugin["versions"][0];
    for field in ["signer_key_id", "sha256"] {
        assert!(result.contains(release[field].as_str().unwrap()));
    }
    fs::write(&trusted, "[]").unwrap();
    assert!(!invoke(root, &index_cmd).status.success());
    assert_eq!(fs::read(&published).unwrap(), original_index);
    assert!(!invoke(root, &verify).status.success());
    let mut bytes = fs::read(file).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 1;
    fs::write(file, bytes).unwrap();
    assert!(!invoke(root, &["verify", file]).status.success());
    assert!(!root.join("unused").exists());
}

#[test]
fn publish_to_directory_and_verify_signed_index() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(root, &["init", "acme.pub", "--template", "declarative"]);
    run(root, &["keygen", "--out", "pub.key"]);
    let public = fs::read_to_string(root.join("pub.pub")).unwrap();
    fs::write(
        root.join("trusted.json"),
        serde_json::json!([public.trim()]).to_string(),
    )
    .unwrap();

    // Dry-run does not write target directory or index.
    let dry = run(
        root,
        &[
            "publish",
            "acme.pub",
            "--key",
            "pub.key",
            "--target",
            "dir://repo",
            "--dry-run",
        ],
    );
    assert!(dry.contains("Dry-run publish acme.pub@"));
    assert!(!root.join("repo").exists());

    // Real publish to dir:// with signed index generation.
    let out = run(
        root,
        &[
            "publish",
            "acme.pub",
            "--key",
            "pub.key",
            "--target",
            "dir://repo",
            "--base-url",
            "https://market.example.test/packages",
            "--index-out",
            "repo/index.json",
            "--title",
            "Acme Market",
            "--sign-index",
        ],
    );
    assert!(out.contains("Published acme.pub@"));
    assert!(out.contains("Updated market index repo/index.json (1 packages)"));
    assert!(root.join("repo/index.json").exists());
    assert!(root.join("repo/index.json.sig").exists());

    // Verify signed index against trusted keys.
    let verified = run(
        root,
        &[
            "index-verify",
            "repo/index.json",
            "--trusted-keys",
            "trusted.json",
        ],
    );
    assert!(verified.contains("Verified index (1 packages) trusted"));

    // Untrusted keys fail index-verify.
    fs::write(root.join("empty.json"), "[]").unwrap();
    assert!(!invoke(
        root,
        &[
            "index-verify",
            "repo/index.json",
            "--trusted-keys",
            "empty.json",
        ]
    )
    .status
    .success());
}

fn invoke_host(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agistack-host"))
        .current_dir(root)
        .env_remove("DATABASE_URL")
        .env_remove("AGISTACK_IPC_SECRET")
        .env_remove("SECRET_KEY")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn host_standard_help_and_version_exit_cleanly_with_zero_disk_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    for args in [
        &["--help"][..],
        &["-h"],
        &["help"],
        &["--profile", "cloud", "--help"],
    ] {
        let out = invoke_host(root, args);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(stdout.contains("Usage:"));
        assert!(stdout.contains("--profile"));
        assert!(stdout.contains("--version"));
        assert!(stdout.contains("migrate"));
        assert!(stdout.contains("export-contracts"));
        assert!(
            out.stderr.is_empty(),
            "{args:?} unexpectedly wrote stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let exported = invoke_host(root, &["export-contracts"]);
    assert!(
        exported.status.success(),
        "export-contracts failed: {}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let contracts: serde_json::Value = serde_json::from_slice(&exported.stdout).unwrap();
    let expected_version = contracts["host_version"].as_str().unwrap();
    let expected_api = contracts["host_api"].as_str().unwrap();
    let expected_line = format!("agistack-host {expected_version} (host_api {expected_api})");

    for args in [
        &["--version"][..],
        &["-V"],
        &["--profile", "desktop", "-V"],
        &["plugin", "--version"],
        &["plugin", "-V"],
    ] {
        let out = invoke_host(root, args);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(stdout.trim(), expected_line, "mismatch for {args:?}");
        assert!(out.stderr.is_empty());
    }

    for (args, expected) in [
        (&["migrate", "--help"][..], "DATABASE_URL"),
        (&["migrate", "-h"], "agistack-host migrate"),
        (
            &["export-contracts", "--help"],
            "agistack-host export-contracts",
        ),
        (&["export-contracts", "-h"], "--expected-version"),
        (&["plugin", "check", "-h"], "Usage: agistack-host plugin"),
    ] {
        let out = invoke_host(root, args);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(
            stdout.contains(expected),
            "{args:?} missing '{expected}' in stdout: {stdout}"
        );
        assert!(out.stderr.is_empty());
    }

    assert_eq!(
        fs::read_dir(root).unwrap().count(),
        0,
        "help/version commands must not create data directories or files"
    );
}
