//! Offline developer commands. Dispatch before loading a profile or opening storage.
mod project;

use agistack_plugins::agipkg;
use agistack_runtime::{PluginManifestV2, PluginRuntimeKind};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const HELP: &str = "Usage: agistack-host plugin <command>
  init <dir> --template rust-wasm|ts-fullstack|ui-only|mcp-bundle|declarative
  check <dir> [--strict]
  dev <dir> [--host http://127.0.0.1:8000] [--once] [--accept-risk]
  pack <dir> [--prebuilt] [--out-dir ./dist]
  keygen --out <publisher.key>
  sign <package.agipkg> --key <publisher.key>
  verify <package.agipkg> [--trusted-keys <keys.json>]
  index-gen --input <sources.yaml> --output <index.json> [--title <title>]";

struct Args {
    positional: Option<PathBuf>,
    opts: BTreeMap<String, String>,
    flags: BTreeSet<String>,
}

impl Args {
    fn parse(input: &[String], command: &str) -> Result<Self, String> {
        let (path, options, flags): (bool, &[&str], &[&str]) = match command {
            "init" => (true, &["--template"], &[]),
            "dev" => (true, &["--host"], &["--once", "--accept-risk"]),
            "check" => (true, &[], &["--strict"]),
            "pack" => (true, &["--out-dir"], &["--prebuilt"]),
            "keygen" => (false, &["--out"], &[]),
            "sign" => (true, &["--key"], &[]),
            "verify" => (true, &["--trusted-keys"], &[]),
            "index-gen" => (false, &["--input", "--output", "--title"], &[]),
            _ => return Err(HELP.into()),
        };
        let mut result = Self {
            positional: None,
            opts: BTreeMap::new(),
            flags: BTreeSet::new(),
        };
        let mut iter = input.iter();
        while let Some(arg) = iter.next() {
            if flags.contains(&arg.as_str()) {
                if !result.flags.insert(arg.clone()) {
                    return Err(format!("duplicate {arg}"));
                }
            } else if options.contains(&arg.as_str()) {
                let value = iter
                    .next()
                    .filter(|v| !v.trim().is_empty() && !v.starts_with("--"))
                    .ok_or_else(|| format!("missing value for {arg}"))?;
                if result.opts.insert(arg.clone(), value.clone()).is_some() {
                    return Err(format!("duplicate {arg}"));
                }
            } else if path
                && result.positional.is_none()
                && !arg.starts_with('-')
                && !arg.trim().is_empty()
            {
                result.positional = Some(PathBuf::from(arg));
            } else {
                return Err(format!("unexpected argument to plugin {command}\n{HELP}"));
            }
        }
        if path && result.positional.is_none() {
            return Err(format!("missing path for plugin {command}"));
        }
        Ok(result)
    }

    fn require(&self, name: &str) -> Result<&str, String> {
        self.opts
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| format!("missing {name}"))
    }
    fn path(&self) -> &Path {
        self.positional
            .as_deref()
            .expect("positional argument validated")
    }
}

pub(crate) async fn run(args: &[String]) -> Result<(), String> {
    let Some((command, tail)) = args.split_first() else {
        return Err(HELP.into());
    };
    if matches!(command.as_str(), "--help" | "help" | "-h") || tail == ["--help"] {
        println!("{HELP}");
        return Ok(());
    }
    let args = Args::parse(tail, command)?;
    match command.as_str() {
        "init" => {
            project::init(args.path(), args.require("--template")?)?;
            println!("Created {}", args.path().display());
        }
        "check" | "pack" => {
            let stage = tempfile::tempdir().map_err(|e| e.to_string())?;
            let packing = command == "pack";
            let manifest = if args.flags.contains("--prebuilt") {
                agipkg::stage_prebuilt(args.path(), stage.path())?
            } else {
                project::build(
                    args.path(),
                    stage.path(),
                    packing || args.flags.contains("--strict"),
                )?
            };
            prepare_bytecode(stage.path(), &manifest)?;
            if packing {
                let out = Path::new(
                    args.opts
                        .get("--out-dir")
                        .map(String::as_str)
                        .unwrap_or("./dist"),
                );
                pack(stage.path(), out, &manifest)?;
            } else {
                println!("Checked {}@{}", manifest.id, manifest.version);
            }
        }
        "dev" => {
            project::dev(
                args.path(),
                args.opts
                    .get("--host")
                    .map(String::as_str)
                    .unwrap_or("http://127.0.0.1:8000"),
                args.flags.contains("--once"),
                args.flags.contains("--accept-risk"),
            )
            .await?
        }
        "keygen" => {
            let id = agipkg::keygen(Path::new(args.require("--out")?))?;
            println!("Created publisher {id}");
        }
        "sign" => {
            let id = agipkg::sign(args.path(), Path::new(args.require("--key")?))?;
            println!("Signed {} with publisher {id}", args.path().display());
        }
        "verify" => {
            let trusted = args.opts.get("--trusted-keys").map(Path::new);
            let bytes = agipkg::read_archive(args.path())?;
            let verified = agipkg::verify(&bytes, trusted)?;
            let id = verified.signer_key_id.ok_or("package has no signature")?;
            if trusted.is_some() && !verified.trusted {
                return Err("publisher is not trusted".into());
            }
            let trust = if verified.trusted {
                "trusted"
            } else {
                "self-signed"
            };
            println!(
                "Verified {}@{} {trust} publisher={id} sha256={:x}",
                verified.manifest.id,
                verified.manifest.version,
                Sha256::digest(bytes)
            );
        }
        "index-gen" => {
            let input = Path::new(args.require("--input")?);
            let output = Path::new(args.require("--output")?);
            let title = args
                .opts
                .get("--title")
                .map(String::as_str)
                .unwrap_or("AGI Stack Market");
            let count = agistack_plugins::generate_market_index(input, output, title).await?;
            println!("Indexed {count} packages in {}", output.display());
        }
        _ => return Err(HELP.into()),
    }
    Ok(())
}

fn pack(stage: &Path, out: &Path, manifest: &PluginManifestV2) -> Result<(), String> {
    if !agistack_runtime::is_valid_plugin_id(&manifest.id)
        || manifest.version.is_empty()
        || !manifest
            .version
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"-.+".contains(&ch))
    {
        return Err("invalid artifact name".into());
    }
    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let dest = out.join(format!("{}-{}.agipkg", manifest.id, manifest.version));
    let work = tempfile::tempdir_in(out).map_err(|e| e.to_string())?;
    let tmp = work.path().join("build.agipkg");
    agipkg::pack(stage, &tmp)?;
    let bytes = agipkg::read_archive(&tmp)?;
    let package = agipkg::verify(&bytes, None)?;
    if package.manifest.id != manifest.id || package.manifest.version != manifest.version {
        return Err("packaged identity changed during build".into());
    }
    fs::rename(&tmp, &dest).map_err(|e| e.to_string())?;
    println!("{} sha256={:x}", dest.display(), Sha256::digest(&bytes));
    Ok(())
}

/// Compile the same driver that will run inside the sandbox. The stage is
/// disposable and private to this build, never the developer's source tree.
fn prepare_bytecode(stage: &Path, manifest: &PluginManifestV2) -> Result<(), String> {
    if manifest.runtime.kind != PluginRuntimeKind::WasmJs {
        return Ok(());
    }
    let entry = manifest
        .runtime
        .entry
        .as_deref()
        .ok_or("missing JavaScript entry")?;
    if !agistack_runtime::manifest::canonical_ui_path(entry) || entry == "backend/entry.qjsc" {
        return Err("invalid JavaScript entry".into());
    }
    let read = |name: &str| {
        let resolved = stage.join(name).canonicalize().map_err(|e| e.to_string())?;
        if !resolved.starts_with(stage.canonicalize().map_err(|e| e.to_string())?) {
            return Err("build input outside staging directory".to_owned());
        }
        fs::read_to_string(resolved).map_err(|e| e.to_string())
    };
    let source = read(entry)?;
    let script = agistack_plugins::wasm_host::plugin_driver(&source);
    let bytecode =
        agistack_ptc_wasm::WasmtimePtcRuntime::compile_plugin_bytecode(&source, &script)?;
    let name = "backend/entry.qjsc";
    let mut json: serde_json::Value =
        serde_json::from_str(&read("agistack-plugin.json")?).map_err(|e| e.to_string())?;
    json["runtime"]["bytecode_entry"] = name.into();
    json["schema_version"] = "2.1".into();
    let backend = stage.join("backend");
    fs::create_dir_all(&backend).map_err(|e| e.to_string())?;
    if backend.is_symlink() {
        return Err("symlink in staging directory".into());
    }
    let path = stage.join(name);
    if path.is_symlink() {
        return Err("symlink in staging directory".into());
    }
    fs::write(path, bytecode).map_err(|e| e.to_string())?;
    fs::write(stage.join("agistack-plugin.json"), json.to_string()).map_err(|e| e.to_string())
}
