//! Source projects are compiled only by the developer CLI. The installer sees artifacts.
mod check;
mod dev;
mod init;
mod toolchain;

#[cfg(test)]
mod tests;

use std::fs;
use std::io::Read;
use std::path::Path;

use agistack_ptc_wasm::{WasmModuleHost, WasmtimePtcRuntime};
use agistack_runtime::{PluginManifestV2, PluginRuntimeKind};

const MAX_FILE: usize = 16 * 1024 * 1024;
const MAX_TOTAL: usize = 64 * 1024 * 1024;
const MANIFEST: &str = "agistack-plugin.toml";

pub(super) fn init(dir: &Path, template: &str) -> Result<(), String> {
    init::scaffold(dir, template)
}

pub(super) async fn dev(
    dir: &Path,
    host: &str,
    once: bool,
    accept_risk: bool,
) -> Result<(), String> {
    dev::watch(dir, host, once, accept_risk).await
}

fn io(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn write(dir: &Path, name: &str, data: impl AsRef<[u8]>) -> Result<(), String> {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io)?;
    }
    fs::write(&path, data).map_err(|e| format!("write {}: {e}", path.display()))
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() || meta.len() > MAX_FILE as u64 {
        return Err(format!(
            "expected regular file up to 16 MiB: {}",
            path.display()
        ));
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .map_err(io)?
        .take((MAX_FILE + 1) as u64)
        .read_to_end(&mut data)
        .map_err(io)?;
    if data.len() > MAX_FILE {
        return Err(format!("oversize file: {}", path.display()));
    }
    Ok(data)
}

fn visit(
    root: &Path,
    dir: &Path,
    callback: &mut impl FnMut(&Path, &str) -> Result<(), String>,
) -> Result<(), String> {
    if !fs::symlink_metadata(dir).map_err(io)?.is_dir() {
        return Err(format!("expected directory: {}", dir.display()));
    }
    for entry in fs::read_dir(dir).map_err(io)? {
        let entry = entry.map_err(io)?;
        let name = entry.file_name();
        let name = name.to_str().ok_or("file name must be UTF-8")?;
        if name.starts_with('.') || matches!(name, "node_modules" | "target" | "dist") {
            continue;
        }
        let file = entry.path();
        let kind = entry.file_type().map_err(io)?;
        if kind.is_dir() {
            visit(root, &file, callback)?;
        } else if kind.is_file() {
            let relative = file
                .strip_prefix(root)
                .map_err(io)?
                .to_str()
                .ok_or("non-UTF8 file path")?;
            callback(&file, &relative.replace(std::path::MAIN_SEPARATOR, "/"))?;
        } else {
            return Err(format!(
                "symlinks and special files are not supported: {}",
                file.display()
            ));
        }
    }
    Ok(())
}

fn stage_assets(dir: &Path, stage: &Path) -> Result<(), String> {
    let mut total = 0;
    let mut copy = |path: &Path, key: &str| {
        if key.ends_with(".key") || key.ends_with(".pem") {
            return Err(format!("refusing to package credential file {key}"));
        }
        let data = read(path)?;
        total += data.len();
        if total > MAX_TOTAL || (key == "icon.svg" && data.len() > 256 * 1024) {
            return Err(format!("asset size limit exceeded at {key}"));
        }
        write(stage, key, data)
    };
    for key in ["locale", "docs", "skills", "workflows", "rules"] {
        let path = dir.join(key);
        if path.symlink_metadata().is_ok() {
            visit(dir, &path, &mut copy)?;
        }
    }
    for key in ["icon.svg", "README.md", "LICENSE"] {
        let path = dir.join(key);
        if path.symlink_metadata().is_ok() {
            copy(&path, key)?;
        }
    }
    Ok(())
}

/// A fresh stage shared by check, pack and dev. No package manager hooks run here.
pub(super) fn build(dir: &Path, stage: &Path, strict: bool) -> Result<PluginManifestV2, String> {
    build_checked(dir, stage, strict, false)
}

/// Same staging build as [`build`], optionally enforcing cross-layer version
/// parity across `agistack-plugin.toml`, `backend/Cargo.toml` and `ui/package.json`
/// for `plugin check --strict`.
pub(super) fn build_checked(
    dir: &Path,
    stage: &Path,
    strict: bool,
    enforce_version_parity: bool,
) -> Result<PluginManifestV2, String> {
    let dir = dir.canonicalize().map_err(io)?;
    let stage = stage.canonicalize().map_err(io)?;
    if fs::read_dir(&stage).map_err(io)?.next().is_some() {
        return Err("build stage is not empty".into());
    }
    let (mut manifest, contracts) =
        check::source_with_contracts(&dir, strict, enforce_version_parity)?;
    stage_assets(&dir, &stage)?;
    check::locales(&stage, strict)?;
    for subdir in ["backend", "ui"] {
        let path = dir.join(subdir);
        if path.symlink_metadata().is_ok() {
            visit(&dir, &path, &mut |_, _| Ok(()))?;
        }
    }
    match manifest.runtime.kind {
        PluginRuntimeKind::WasmModule => {
            let wasm = if dir.join("backend/Cargo.toml").is_file() {
                toolchain::rust(&dir)?
            } else {
                read(&dir.join("backend/plugin.wasm"))?
            };
            if manifest.runtime.is_process() {
                // This synchronous entry is also called from a Tokio command.
                // Give pipe I/O a separate runtime without blocking its caller's reactor.
                std::thread::scope(|scope| {
                    scope
                        .spawn(|| {
                            tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .map_err(io)?
                                .block_on(agistack_plugins::validate_process_module(
                                    &manifest, &wasm,
                                ))
                        })
                        .join()
                        .map_err(|_| "worker validation interrupted")?
                })?;
            } else {
                WasmModuleHost::compile(&wasm, manifest.clone()).map_err(io)?;
            }
            write(&stage, "backend/plugin.wasm", wasm)?;
        }
        PluginRuntimeKind::WasmJs => {
            if dir.join("backend/src/index.ts").is_file() {
                toolchain::node(&dir, &stage, &manifest, "backend")?;
            } else {
                write(
                    &stage,
                    "backend/entry.mjs",
                    read(&dir.join("backend/entry.mjs"))?,
                )?;
            }
            let source = String::from_utf8(read(&stage.join("backend/entry.mjs"))?).map_err(io)?;
            WasmtimePtcRuntime::new()
                .validate_js_syntax(&source)
                .map_err(io)?;
        }
        PluginRuntimeKind::Mcp if manifest.runtime.parallel => {
            for server in &mut manifest.runtime.mcp_servers {
                agistack_plugins::program::stage_program(&dir, &stage, server)?;
            }
        }
        PluginRuntimeKind::Declarative | PluginRuntimeKind::Mcp => {}
        PluginRuntimeKind::NativeModule => return Err("native_module is not a guest target".into()),
    }
    if manifest.assets.ui_dir.is_some() {
        toolchain::node(&dir, &stage, &manifest, "ui")?;
    }
    let manifest_bytes = if contracts.is_empty() {
        serde_json::to_vec(&manifest).map_err(io)?
    } else {
        let mut doc = serde_json::to_value(&manifest).map_err(io)?;
        contracts.merge_into_manifest_value(&mut doc);
        serde_json::to_vec(&doc).map_err(io)?
    };
    write(&stage, "agistack-plugin.json", manifest_bytes)?;
    agistack_plugins::verify_package_entries(&stage, &manifest)?;
    Ok(manifest)
}
