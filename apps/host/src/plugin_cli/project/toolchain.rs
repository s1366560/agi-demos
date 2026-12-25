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

fn shared_wasm_target_dir() -> Result<Option<PathBuf>, String> {
    let Some(configured) = std::env::var_os("AGISTACK_PLUGIN_WASM_TARGET_DIR") else {
        return Ok(None);
    };
    if configured.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(configured);
    if path.is_absolute() {
        Ok(Some(path))
    } else {
        std::env::current_dir()
            .map(|cwd| Some(cwd.join(path)))
            .map_err(io)
    }
}

struct RustBuildSpec {
    subcommand: &'static str,
    target_dir: PathBuf,
    encoded_rustflags: String,
    rustc_args: Vec<String>,
}

fn rust_build_spec(
    dir: &Path,
    backend: &Path,
    sdk: Option<&Path>,
    shared_target: Option<PathBuf>,
) -> RustBuildSpec {
    // Share wasm dependencies for sources inside this SDK workspace, or when
    // explicitly opted in via AGISTACK_PLUGIN_WASM_TARGET_DIR (e.g. CI staged upgrades).
    let workspace = sdk.filter(|root| dir.parent() == Some(root.join("plugins").as_path()));
    let use_shared_staged = workspace.is_none() && shared_target.is_some();
    let target_dir = workspace.map_or_else(
        || shared_target.unwrap_or_else(|| backend.join("target")),
        |root| root.join("target/plugin-wasm"),
    );
    let mut flags = Vec::new();
    let mut rustc_args = Vec::new();
    if workspace.is_none() {
        let remap = format!("--remap-path-prefix={}=/plugin", dir.display());
        if use_shared_staged {
            // Apply per-staging-dir remapping only to the final plugin cdylib so
            // dependency crates keep identical CARGO_ENCODED_RUSTFLAGS across builds.
            rustc_args.push(remap);
        } else {
            flags.push(remap);
        }
    }
    if let Some(sdk) = sdk {
        flags.push(format!("--remap-path-prefix={}=/sdk", sdk.display()));
    }
    RustBuildSpec {
        subcommand: if use_shared_staged { "rustc" } else { "build" },
        target_dir,
        encoded_rustflags: flags.join("\x1f"),
        rustc_args,
    }
}

pub(super) fn rust(dir: &Path) -> Result<Vec<u8>, String> {
    let backend = dir.join("backend");
    // Read opt-in shared target dir before compiler() strips AGISTACK_* env vars.
    let shared_target = shared_wasm_target_dir()?;
    let mut cargo = compiler("cargo", &backend);
    let sdk = sdk_root()?;
    let spec = rust_build_spec(dir, &backend, sdk.as_deref(), shared_target);
    cargo
        .args([
            spec.subcommand,
            "--lib",
            "--release",
            "--no-default-features",
            "--target",
            "wasm32-unknown-unknown",
            "--message-format=json-render-diagnostics",
            "--target-dir",
        ])
        .arg(&spec.target_dir);
    if let Some(sdk) = sdk {
        // The generated crate is a separate Cargo workspace and needs no source edits
        // to switch between an installed SDK and the local, pre-publication version.
        let path = serde_json::to_string(&sdk.join("crates/plugin-sdk")).map_err(io)?;
        cargo.args([
            "--config",
            &format!("patch.crates-io.agistack-plugin-sdk.path={path}"),
        ]);
    }
    if !spec.rustc_args.is_empty() {
        cargo.arg("--").args(&spec.rustc_args);
    }
    let output = cargo
        .env("CARGO_ENCODED_RUSTFLAGS", &spec.encoded_rustflags)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_plugin_ignores_staged_override_and_uses_build() {
        let sdk = Path::new("/repo");
        let dir = sdk.join("plugins/agistack.plan-todo");
        let backend = dir.join("backend");
        let spec = rust_build_spec(
            &dir,
            &backend,
            Some(sdk),
            Some(PathBuf::from("/repo/target/plugin-wasm-staged")),
        );
        assert_eq!(spec.subcommand, "build");
        assert_eq!(spec.target_dir, PathBuf::from("/repo/target/plugin-wasm"));
        assert_eq!(spec.encoded_rustflags, "--remap-path-prefix=/repo=/sdk");
        assert!(spec.rustc_args.is_empty());
    }

    #[test]
    fn external_plugin_without_override_preserves_local_target_and_build() {
        let sdk = Path::new("/repo");
        let dir = Path::new("/tmp/custom-plugin");
        let backend = dir.join("backend");
        let spec = rust_build_spec(dir, &backend, Some(sdk), None);
        assert_eq!(spec.subcommand, "build");
        assert_eq!(
            spec.target_dir,
            PathBuf::from("/tmp/custom-plugin/backend/target")
        );
        assert_eq!(
            spec.encoded_rustflags,
            "--remap-path-prefix=/tmp/custom-plugin=/plugin\x1f--remap-path-prefix=/repo=/sdk"
        );
        assert!(spec.rustc_args.is_empty());
    }

    #[test]
    fn staged_plugins_with_shared_override_keep_identical_dep_rustflags_and_remap_root() {
        let sdk = Path::new("/repo");
        let shared = PathBuf::from("/repo/target/plugin-wasm-staged");
        let dir_a = Path::new("/tmp/agistack-package-aaa/release");
        let dir_b = Path::new("/tmp/agistack-package-bbb/release");
        let spec_a = rust_build_spec(
            dir_a,
            &dir_a.join("backend"),
            Some(sdk),
            Some(shared.clone()),
        );
        let spec_b = rust_build_spec(
            dir_b,
            &dir_b.join("backend"),
            Some(sdk),
            Some(shared.clone()),
        );
        assert_eq!(spec_a.subcommand, "rustc");
        assert_eq!(spec_b.subcommand, "rustc");
        assert_eq!(spec_a.target_dir, shared);
        assert_eq!(spec_b.target_dir, shared);
        assert_eq!(spec_a.encoded_rustflags, "--remap-path-prefix=/repo=/sdk");
        assert_eq!(spec_a.encoded_rustflags, spec_b.encoded_rustflags);
        assert_eq!(
            spec_a.rustc_args,
            vec!["--remap-path-prefix=/tmp/agistack-package-aaa/release=/plugin"]
        );
        assert_eq!(
            spec_b.rustc_args,
            vec!["--remap-path-prefix=/tmp/agistack-package-bbb/release=/plugin"]
        );
    }
}
