//! Offline developer commands. Dispatch before loading a profile or opening storage.
mod project;

use agistack_plugins::agipkg;
use agistack_runtime::{PluginManifestV2, PluginRuntimeKind};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const HELP: &str = "Usage: agistack-host plugin <command>
  init <dir> --template rust-wasm|rust-process|ts-fullstack|ui-only|mcp-bundle|declarative
  check <dir> [--strict]
  preview <index.json|package.json> [--base-url <https://...>]
  dev <dir> [--host http://127.0.0.1:8000] [--once] [--accept-risk]
  pack <dir> [--prebuilt] [--out-dir ./dist]
  keygen --out <publisher.key>
  sign <package.agipkg> --key <publisher.key>
  verify <package.agipkg> [--trusted-keys <keys.json>] [--same-payload-as <file>]
  publish <dir-or-agipkg> --key <publisher.key> --target <oci://...|dir://...> [--base-url <https://...>] [--index-out <index.json>] [--title <title>] [--sign-index] [--include-prerelease] [--prebuilt] [--dry-run]
  index-gen --input <sources.yaml> --output <index.json> [--v2-output <v2/index.json>] [--compat-policy <host-compatibility.json>] [--title <title>] [--sign-key <publisher.key>] [--include-prerelease]
  index-verify <index.json> [--trusted-keys <keys.json>]";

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
            "preview" => (true, &["--base-url"], &[]),
            "check" => (true, &[], &["--strict"]),
            "pack" => (true, &["--out-dir"], &["--prebuilt"]),
            "keygen" => (false, &["--out"], &[]),
            "sign" => (true, &["--key"], &[]),
            "verify" => (true, &["--trusted-keys", "--same-payload-as"], &[]),
            "publish" => (
                true,
                &["--key", "--target", "--base-url", "--index-out", "--title"],
                &[
                    "--sign-index",
                    "--include-prerelease",
                    "--prebuilt",
                    "--dry-run",
                ],
            ),
            "index-gen" => (
                false,
                &[
                    "--input",
                    "--output",
                    "--v2-output",
                    "--compat-policy",
                    "--title",
                    "--sign-key",
                ],
                &["--include-prerelease"],
            ),
            "index-verify" => (true, &["--trusted-keys"], &[]),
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
    if matches!(command.as_str(), "--help" | "help" | "-h")
        || matches!(tail, [flag] if matches!(flag.as_str(), "--help" | "-h"))
    {
        println!("{HELP}");
        return Ok(());
    }
    if matches!(command.as_str(), "--version" | "-V") && tail.is_empty() {
        let version = crate::host_contracts_cli::host_release_version()?;
        println!(
            "{}",
            crate::cli::format_version_line(
                &version,
                agistack_plugins::AGISTACK_PLUGIN_API_VERSION
            )
        );
        return Ok(());
    }
    let args = Args::parse(tail, command)?;
    match command.as_str() {
        "init" => {
            project::init(args.path(), args.require("--template")?)?;
            println!("Created {}", args.path().display());
        }
        "preview" => {
            use std::io::Read;
            let mut bytes = Vec::new();
            fs::File::open(args.path())
                .map_err(|e| e.to_string())?
                .take(8 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            if bytes.len() > 8 * 1024 * 1024 {
                return Err("metadata exceeds 8 MiB".into());
            }
            let value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            let base = args.opts.get("--base-url").map_or("", String::as_str);
            println!("{}", agistack_plugins::dsh_preview::preview(&value, base)?);
        }
        "check" | "pack" => {
            let stage = tempfile::tempdir().map_err(|e| e.to_string())?;
            let packing = command == "pack";
            let strict_flag = args.flags.contains("--strict");
            let manifest = if args.flags.contains("--prebuilt") {
                agipkg::stage_prebuilt(args.path(), stage.path())?
            } else {
                project::build_checked(
                    args.path(),
                    stage.path(),
                    packing || strict_flag,
                    !packing && strict_flag,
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
            if let Some(previous) = args.opts.get("--same-payload-as") {
                let prior = agipkg::verify(&agipkg::read_archive(Path::new(previous))?, trusted)?;
                if prior.signer_key_id.as_ref() != Some(&id)
                    || (trusted.is_some() && !prior.trusted)
                    || prior.files["CHECKSUMS.sha256"] != verified.files["CHECKSUMS.sha256"]
                {
                    return Err(
                        "published payload or signer differs; increment the package version".into(),
                    );
                }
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
        "publish" => {
            publish_package(&args).await?;
        }
        "index-gen" => {
            let input = Path::new(args.require("--input")?);
            let output = Path::new(args.require("--output")?);
            let options = agistack_plugins::IndexGenOptions {
                title: args
                    .opts
                    .get("--title")
                    .cloned()
                    .unwrap_or_else(|| "AGI Stack Market".into()),
                sign_key: args.opts.get("--sign-key").map(PathBuf::from),
                include_prerelease: args.flags.contains("--include-prerelease"),
                compatibility_policy: args.opts.get("--compat-policy").map(PathBuf::from),
                v2_output: args.opts.get("--v2-output").map(PathBuf::from),
            };
            let count =
                agistack_plugins::generate_market_index_with_options(input, output, &options)
                    .await?;
            let signed_note = if options.sign_key.is_some() {
                " (signed)"
            } else {
                ""
            };
            println!(
                "Indexed {count} packages in {}{signed_note}",
                output.display()
            );
        }
        "index-verify" => {
            let trusted = args.opts.get("--trusted-keys").map(Path::new);
            let verified = agistack_plugins::verify_market_index(args.path(), trusted)?;
            if trusted.is_some() && !verified.trusted {
                return Err("index signature is missing or publisher is not trusted".into());
            }
            let sig_status = match (&verified.signer_key_id, verified.trusted) {
                (Some(id), true) => format!("trusted publisher={id}"),
                (Some(id), false) => format!("self-signed publisher={id}"),
                (None, _) => "unsigned".into(),
            };
            println!(
                "Verified index ({} packages) {sig_status}",
                verified.package_count
            );
        }
        _ => return Err(HELP.into()),
    }
    Ok(())
}

async fn publish_package(args: &Args) -> Result<(), String> {
    let source = args.path();
    let key = Path::new(args.require("--key")?);
    let target = args.require("--target")?;
    let dry_run = args.flags.contains("--dry-run");

    let work = tempfile::tempdir().map_err(|e| e.to_string())?;
    let artifact_path = if source.is_dir() {
        let stage = tempfile::tempdir().map_err(|e| e.to_string())?;
        let manifest = if args.flags.contains("--prebuilt") {
            agipkg::stage_prebuilt(source, stage.path())?
        } else {
            project::build(source, stage.path(), true)?
        };
        prepare_bytecode(stage.path(), &manifest)?;
        pack(stage.path(), work.path(), &manifest)?;
        work.path()
            .join(format!("{}-{}.agipkg", manifest.id, manifest.version))
    } else {
        let bytes = agipkg::read_archive(source)?;
        let verified = agipkg::verify(&bytes, None)?;
        let copy = work.path().join(format!(
            "{}-{}.agipkg",
            verified.manifest.id, verified.manifest.version
        ));
        fs::write(&copy, &bytes).map_err(|e| e.to_string())?;
        copy
    };

    let pre_bytes = agipkg::read_archive(&artifact_path)?;
    let pre_verified = agipkg::verify(&pre_bytes, None)?;
    let signer_id = if let Some(existing) = pre_verified.signer_key_id {
        existing
    } else {
        agipkg::sign(&artifact_path, key)?
    };
    let bytes = agipkg::read_archive(&artifact_path)?;
    let verified = agipkg::verify(&bytes, None)?;
    let filename = format!(
        "{}-{}.agipkg",
        verified.manifest.id, verified.manifest.version
    );
    let digest = format!("{:x}", Sha256::digest(&bytes));

    if dry_run {
        println!(
            "Dry-run publish {}@{} -> {target} publisher={signer_id} sha256={digest}",
            verified.manifest.id, verified.manifest.version
        );
        return Ok(());
    }

    if target.starts_with("oci://") {
        let pushed = agistack_plugins::push_oci_package(target, &bytes).await?;
        println!(
            "Published {}@{} to {pushed} publisher={signer_id} sha256={digest}",
            verified.manifest.id, verified.manifest.version
        );
        return Ok(());
    }

    let Some(dir_target) = target.strip_prefix("dir://") else {
        return Err("unsupported publish target (expected oci://... or dir://...)".into());
    };
    let dest_dir = Path::new(dir_target);
    fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let dest_file = dest_dir.join(&filename);
    let tmp = dest_dir.join(format!(".publish-{}.tmp", uuid::Uuid::new_v4()));
    fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &dest_file).map_err(|e| e.to_string())?;
    println!(
        "Published {}@{} to {} publisher={signer_id} sha256={digest}",
        verified.manifest.id,
        verified.manifest.version,
        dest_file.display()
    );

    if let Some(index_out) = args.opts.get("--index-out") {
        let base_url = args.require("--base-url")?;
        let sources_file = work.path().join("sources.yaml");
        let abs_dir = dest_dir.canonicalize().map_err(|e| e.to_string())?;
        let yaml = serde_json::json!({
            "sources": [{
                "kind": "directory",
                "path": abs_dir.to_string_lossy(),
                "base_url": base_url,
            }]
        });
        fs::write(&sources_file, yaml.to_string()).map_err(|e| e.to_string())?;
        let options = agistack_plugins::IndexGenOptions {
            title: args
                .opts
                .get("--title")
                .cloned()
                .unwrap_or_else(|| "AGI Stack Market".into()),
            sign_key: args
                .flags
                .contains("--sign-index")
                .then(|| key.to_path_buf()),
            include_prerelease: args.flags.contains("--include-prerelease"),
            ..Default::default()
        };
        let count = agistack_plugins::generate_market_index_with_options(
            &sources_file,
            Path::new(index_out),
            &options,
        )
        .await?;
        println!("Updated market index {index_out} ({count} packages)");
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
    if !manifest.supports_portable_runtime() {
        json["schema_version"] = agistack_runtime::PLUGIN_SCHEMA_VERSION_V2_1.into();
    }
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
