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
        "index-gen",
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
