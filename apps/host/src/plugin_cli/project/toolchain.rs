//! Build directly from source. Do not install packages or execute package.json scripts.
use std::path::{Path, PathBuf};
use std::process::Command;

use agistack_runtime::PluginManifestV2;
use serde_json::Value;

use super::{io, read};

fn sdk_root() -> Result<Option<PathBuf>, String> {
    let configured = std::env::var_os("AGISTACK_SDK_ROOT");
    let root = configured.as_deref().map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        PathBuf::from,
    );
    if root.join("crates/plugin-sdk/Cargo.toml").is_file() {
        root.canonicalize().map(Some).map_err(io)
    } else if configured.is_some() {
        Err("AGISTACK_SDK_ROOT must point to an AGI Stack SDK checkout".into())
    } else {
        Ok(None)
    }
}

fn compiler(program: &str, dir: &Path) -> Command {
    let mut command = Command::new(program);
    command.current_dir(dir);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("AGISTACK_") {
            command.env_remove(name);
        }
    }
    command
}

pub(super) fn rust(dir: &Path) -> Result<Vec<u8>, String> {
    let backend = dir.join("backend");
    let mut cargo = compiler("cargo", &backend);
    let sdk = sdk_root()?;
    // Share wasm dependencies only for sources inside this SDK workspace.
    let workspace = sdk
        .as_ref()
        .filter(|root| dir.parent() == Some(root.join("plugins").as_path()));
    let target = workspace.map_or_else(
        || backend.join("target"),
        |root| root.join("target/plugin-wasm"),
    );
    cargo
        .args([
            "build",
            "--lib",
            "--release",
            "--no-default-features",
            "--target",
            "wasm32-unknown-unknown",
            "--message-format=json-render-diagnostics",
            "--target-dir",
        ])
        .arg(target);
    let mut flags = Vec::new();
    if workspace.is_none() {
        flags.push(format!("--remap-path-prefix={}=/plugin", dir.display()));
    }
    if let Some(sdk) = sdk {
        // The generated crate is a separate Cargo workspace and needs no source edits
        // to switch between an installed SDK and the local, pre-publication version.
        let path = serde_json::to_string(&sdk.join("crates/plugin-sdk")).map_err(io)?;
        cargo.args([
            "--config",
            &format!("patch.crates-io.agistack-plugin-sdk.path={path}"),
        ]);
        flags.push(format!("--remap-path-prefix={}=/sdk", sdk.display()));
    }
    let output = cargo
        .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\x1f"))
        .output()
        .map_err(io)?;
    if !output.status.success() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        return Err("cargo failed to compile the wasm32 plugin".into());
    }
    for line in output.stdout.split(|byte| *byte == b'\n') {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if record["reason"] == "compiler-artifact"
            && record["target"]["crate_types"]
                .as_array()
                .is_some_and(|types| types.iter().any(|t| t == "cdylib"))
        {
            if let Some(path) = record["filenames"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .find(|p| p.ends_with(".wasm"))
            {
                return read(Path::new(path));
            }
        }
    }
    Err("backend must produce a cdylib for wasm32-unknown-unknown".into())
}

pub(super) fn node(
    dir: &Path,
    stage: &Path,
    manifest: &PluginManifestV2,
    part: &str,
) -> Result<(), String> {
    let status = compiler("node", dir)
        .args([
            "--experimental-import-meta-resolve",
            "--input-type=module",
            "--eval",
            include_str!("build.mjs"),
            "--",
        ])
        .arg(dir)
        .arg(stage)
        .arg(part)
        .arg(sdk_root()?.unwrap_or_default())
        .arg(&manifest.id)
        .arg(&manifest.version)
        .arg(serde_json::to_string(&manifest.ui.external_imports).map_err(io)?)
        .status()
        .map_err(|e| format!("could not start Node.js: {e}"))?;
    if !status.success() {
        return Err(format!("{part} compilation failed"));
    }
    Ok(())
}
