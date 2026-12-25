//! Dedicated `agistack-host export-contracts` subcommand.
//!
//! Exports the authoritative Host capability and service-contract snapshot
//! compiled into this exact `agistack-host` executable together with real-byte
//! SHA-256 digests of the Host binary and its sibling `agistack-plugin-host`
//! worker. Runs purely in memory with zero disk, network, Docker, or secret
//! side effects.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agistack_core::agent::session::SessionPersistencePort;
use agistack_core::ports::session_document::SessionDocumentStore;
use agistack_core::ports::{GraphStore, MemoryRepository};
use agistack_core::SandboxMode;
use agistack_harness::{HarnessConfig, HarnessRuntime};
use agistack_llm::ModelsDevRegistry;
use agistack_plugins::{
    current_host_os_arch, plugin_host_executable, PluginManager, AGISTACK_PLUGIN_API_VERSION,
};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{HostKernel, ServiceContractSummary};
use agistack_sandbox_docker::DockerHardeningPolicy;
use agistack_storage_sqlite::SqliteStore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cli::HostProfile;
use crate::wiring::{SqliteScheduleAdapter, SqliteStateAdapter};

pub const HOST_CONTRACTS_EXPORT_SCHEMA_VERSION: &str = "1.0";
const CAP_EXECUTION_PROCESS: &str = "execution:process";

/// Single compile-time Host product version source stamped by `desktop-release.yml`
/// via `AGISTACK_RELEASE_VERSION` (tracked by `apps/host/build.rs`).
///
/// Consumed identically by `PluginManager::new_with_host_version` (`/health`,
/// `/api/v1/profile`, `PluginManager::host_capabilities_snapshot`) and
/// `agistack-host export-contracts`. `host_api` intentionally stays anchored to
/// `AGISTACK_PLUGIN_API_VERSION` (`0.2.0`) so existing `host_api = "^0.2.0"`
/// plugins remain compatible without mutating `Cargo.toml` or `Cargo.lock`.
pub(crate) const COMPILED_RELEASE_VERSION: Option<&str> = option_env!("AGISTACK_RELEASE_VERSION");

pub(crate) fn host_release_version() -> Result<String, String> {
    PluginManager::resolve_host_product_version(COMPILED_RELEASE_VERSION)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HostContractsExport {
    pub schema_version: String,
    pub host_version: String,
    pub cargo_pkg_version: String,
    pub host_api: String,
    pub max_schema_version: String,
    pub profile: String,
    pub os_arch: String,
    pub capabilities: Vec<String>,
    pub service_contracts: BTreeMap<String, Vec<ServiceContractSummary>>,
    pub host_binary_sha256: String,
    pub host_binary_size: u64,
    pub plugin_host_binary_sha256: Option<String>,
    pub plugin_host_binary_size: Option<u64>,
}

const EXPORT_CONTRACTS_HELP: &str = "\
Usage: agistack-host export-contracts [OPTIONS]

Export the compiled Host capability and service-contract snapshot with binary SHA-256 digests.

Options:
  --profile <PROFILE>           Target profile: desktop | cloud | headless | acp (default: desktop)
  --out <PATH>                  Write JSON output to file instead of stdout
  --expected-version <SEMVER>   Assert compiled host version matches expected SemVer
  --expected-os-arch <TARGET>   Assert current host os/arch matches expected value
  --require-plugin-host         Fail if sibling agistack-plugin-host binary is missing
  -h, --help                    Print help information and exit";

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExportContractsArgs {
    profile: HostProfile,
    out_path: Option<PathBuf>,
    expected_version: Option<String>,
    expected_os_arch: Option<String>,
    require_plugin_host: bool,
    show_help: bool,
}

impl ExportContractsArgs {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut parsed = Self {
            profile: HostProfile::Desktop,
            out_path: None,
            expected_version: None,
            expected_os_arch: None,
            require_plugin_host: false,
            show_help: false,
        };
        let mut idx = 0usize;
        while idx < args.len() {
            let arg = args[idx].as_str();
            let (flag, inline_val) = match arg.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (arg, None),
            };
            let take_value = |idx: &mut usize, name: &str| -> Result<String, String> {
                if let Some(v) = inline_val {
                    if v.is_empty() {
                        return Err(format!("flag '{name}' requires a non-empty value"));
                    }
                    return Ok(v.to_owned());
                }
                *idx += 1;
                let Some(next) = args.get(*idx) else {
                    return Err(format!("flag '{name}' requires a value"));
                };
                if next.is_empty() {
                    return Err(format!("flag '{name}' requires a non-empty value"));
                }
                Ok(next.clone())
            };
            match flag {
                "-h" | "--help" => {
                    if inline_val.is_some() {
                        return Err("flag '--help' does not take a value".into());
                    }
                    parsed.show_help = true;
                }
                "--profile" => {
                    let raw = take_value(&mut idx, "--profile")?;
                    parsed.profile = HostProfile::parse(&raw).ok_or_else(|| {
                        format!(
                            "invalid --profile '{raw}': expected desktop, cloud, headless, or acp"
                        )
                    })?;
                }
                "--out" => {
                    let raw = take_value(&mut idx, "--out")?;
                    parsed.out_path = Some(PathBuf::from(raw));
                }
                "--expected-version" => {
                    parsed.expected_version = Some(take_value(&mut idx, "--expected-version")?);
                }
                "--expected-os-arch" => {
                    parsed.expected_os_arch = Some(take_value(&mut idx, "--expected-os-arch")?);
                }
                "--require-plugin-host" => {
                    if inline_val.is_some() {
                        return Err("flag '--require-plugin-host' does not take a value".into());
                    }
                    parsed.require_plugin_host = true;
                }
                other => {
                    return Err(format!(
                        "unknown flag '{other}' for 'agistack-host export-contracts'"
                    ));
                }
            }
            idx += 1;
        }
        Ok(parsed)
    }
}

fn hash_regular_file_sha256(path: &Path, label: &str) -> Result<(String, u64), String> {
    let meta = fs::metadata(path)
        .map_err(|err| format!("failed to stat {label} '{}': {err}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "{label} '{}' is not a regular file",
            path.display()
        ));
    }
    let mut file = File::open(path)
        .map_err(|err| format!("failed to open {label} '{}': {err}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    let mut total_bytes = 0u64;
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|err| format!("failed to read {label} '{}': {err}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        total_bytes += read as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok((hex, total_bytes))
}

fn build_in_memory_kernel(profile: HostProfile) -> Result<HostKernel, String> {
    let sqlite = SqliteStore::open_in_memory()
        .map_err(|err| format!("failed to initialize in-memory sqlite store: {err}"))?;
    let state_store = sqlite.state();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(sqlite.sessions());
    let model_port: Arc<dyn agistack_core::agent::loop_driver::SurfaceModelPort> =
        Arc::new(agistack_llm::echo::LocalEchoModel);
    let harness = HarnessRuntime::new(HarnessConfig::default(), sessions, model_port).into_arc();
    let models_registry = Arc::new(ModelsDevRegistry::new(None, None));
    let ptc_runtime = Arc::new(WasmtimePtcRuntime::new());
    let memories: Arc<dyn MemoryRepository> = Arc::new(sqlite.memories());
    let graph: Arc<dyn GraphStore> = Arc::new(sqlite.graph());
    let plugin_documents: Arc<dyn SessionDocumentStore> = Arc::new(sqlite.plugin_documents());
    let journal: Arc<dyn agistack_runtime::ScopedJournalPort> = Arc::new(sqlite.journal());

    let kernel = HostKernel::new(profile.as_str());
    agistack_guest_adapters::Resources {
        runtime_profile: profile.as_str().to_owned(),
        workspace_root: PathBuf::from("."),
        data_dir: PathBuf::from("."),
        harness,
        models_registry,
        ptc_runtime,
        memories,
        memory_resolver: None,
        graph,
        vectors: None,
        embedder: None,
        image_resolver: None,
        legacy_plans: crate::session_document::legacy_document(
            Arc::clone(&plugin_documents),
            "plans",
        ),
        legacy_todos: crate::session_document::legacy_document(plugin_documents, "todos"),
        session_documents: None,
        state_persistence: Arc::new(SqliteStateAdapter(state_store)),
        schedule_ledger: Arc::new(crate::wiring::schedule::ScheduleJournal::new(
            journal,
            "default".to_owned(),
        )),
        schedule_persistence: Arc::new(SqliteScheduleAdapter(sqlite.schedules())),
        tunnel_relay: None,
        default_provider: "local".to_owned(),
        default_model: "echo".to_owned(),
        default_base_url: String::new(),
        default_permission_preset: "full_access".to_owned(),
        default_sandbox_backend: "local".to_owned(),
        default_sandbox_mode: SandboxMode::default(),
        default_allow_network: false,
        default_timeout_ms: 30_000,
        default_docker_image: String::new(),
        enforce_docker_sandbox: false,
        docker_hardening: DockerHardeningPolicy::default(),
    }
    .bind(&kernel)
    .map_err(|err| format!("failed to bind compiled guest adapters: {err}"))?;
    Ok(kernel)
}

struct ExportPayloadRequest<'a> {
    profile: HostProfile,
    host_version: &'a str,
    os_arch: &'a str,
    host_binary_path: &'a Path,
    plugin_host_path: Option<&'a Path>,
    require_plugin_host: bool,
    expected_version: Option<&'a str>,
    expected_os_arch: Option<&'a str>,
}

fn build_export_payload(req: ExportPayloadRequest<'_>) -> Result<HostContractsExport, String> {
    if !PluginManager::is_valid_strict_semver(req.host_version) {
        return Err(format!(
            "compiled host_version '{}' is not valid strict SemVer",
            req.host_version
        ));
    }
    if let Some(expected) = req.expected_version {
        if !PluginManager::is_valid_strict_semver(expected) {
            return Err(format!(
                "invalid --expected-version '{expected}': expected strict SemVer"
            ));
        }
        if req.host_version != expected {
            return Err(format!(
                "host version mismatch: compiled host_version='{}' (cargo_pkg_version='{}') != expected '{expected}'",
                req.host_version,
                env!("CARGO_PKG_VERSION")
            ));
        }
    }
    if let Some(expected) = req.expected_os_arch {
        if req.os_arch != expected {
            return Err(format!(
                "host os_arch mismatch: binary reports '{}' != expected '{expected}'",
                req.os_arch
            ));
        }
    }

    let (host_binary_sha256, host_binary_size) =
        hash_regular_file_sha256(req.host_binary_path, "agistack-host binary")?;

    let (plugin_host_binary_sha256, plugin_host_binary_size) = match req.plugin_host_path {
        Some(path) if fs::metadata(path).is_ok_and(|meta| meta.is_file()) => {
            let (sha, size) = hash_regular_file_sha256(path, "agistack-plugin-host binary")?;
            (Some(sha), Some(size))
        }
        Some(path) if req.require_plugin_host => {
            return Err(format!(
                "required sibling agistack-plugin-host binary not found at '{}'",
                path.display()
            ));
        }
        None if req.require_plugin_host => {
            return Err(
                "required sibling agistack-plugin-host binary could not be resolved".into(),
            );
        }
        _ => (None, None),
    };

    let mut capabilities = Vec::new();
    if plugin_host_binary_sha256.is_some() {
        capabilities.push(CAP_EXECUTION_PROCESS.to_owned());
    }

    let kernel = build_in_memory_kernel(req.profile)?;
    if plugin_host_binary_sha256.is_none() {
        let filtered: Vec<String> = kernel
            .host_capabilities()
            .into_iter()
            .filter(|cap| cap != CAP_EXECUTION_PROCESS)
            .collect();
        kernel.set_host_capabilities(filtered);
    }
    let snapshot = kernel.capabilities_snapshot(
        req.host_version,
        AGISTACK_PLUGIN_API_VERSION,
        req.os_arch,
        capabilities,
    );

    Ok(HostContractsExport {
        schema_version: HOST_CONTRACTS_EXPORT_SCHEMA_VERSION.to_owned(),
        host_version: snapshot.host_version,
        cargo_pkg_version: env!("CARGO_PKG_VERSION").to_owned(),
        host_api: snapshot.host_api,
        max_schema_version: snapshot.max_schema_version,
        profile: snapshot.profile,
        os_arch: snapshot.os_arch,
        capabilities: snapshot.capabilities,
        service_contracts: snapshot.service_contracts,
        host_binary_sha256,
        host_binary_size,
        plugin_host_binary_sha256,
        plugin_host_binary_size,
    })
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let parsed = ExportContractsArgs::parse(args)?;
    if parsed.show_help {
        println!("{EXPORT_CONTRACTS_HELP}");
        return Ok(());
    }
    let host_exe = std::env::current_exe()
        .map_err(|err| format!("failed to resolve current agistack-host executable: {err}"))?;
    let plugin_host_candidate = plugin_host_executable().ok();
    let host_version = host_release_version()?;
    let os_arch = current_host_os_arch();
    let payload = build_export_payload(ExportPayloadRequest {
        profile: parsed.profile,
        host_version: &host_version,
        os_arch: &os_arch,
        host_binary_path: &host_exe,
        plugin_host_path: plugin_host_candidate.as_deref(),
        require_plugin_host: parsed.require_plugin_host,
        expected_version: parsed.expected_version.as_deref(),
        expected_os_arch: parsed.expected_os_arch.as_deref(),
    })?;

    let mut encoded = serde_json::to_string_pretty(&payload)
        .map_err(|err| format!("failed to serialize host contracts JSON: {err}"))?;
    encoded.push('\n');

    if let Some(out_path) = parsed.out_path {
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "failed to create parent directory '{}': {err}",
                    parent.display()
                )
            })?;
        }
        fs::write(&out_path, encoded.as_bytes()).map_err(|err| {
            format!(
                "failed to write host contracts to '{}': {err}",
                out_path.display()
            )
        })?;
    } else {
        use io::Write as _;
        io::stdout()
            .write_all(encoded.as_bytes())
            .map_err(|err| format!("failed to write host contracts to stdout: {err}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_release_version_is_valid_strict_semver_and_matches_plugin_manager_snapshot() {
        let compiled = host_release_version().expect("compiled host release version");
        assert!(PluginManager::is_valid_strict_semver(&compiled));

        let dir = tempfile::tempdir().expect("tempdir");
        let host_bin = dir.path().join("agistack-host");
        let plugin_bin = dir.path().join("agistack-plugin-host");
        fs::write(&host_bin, b"host-bytes").expect("write host");
        fs::write(&plugin_bin, b"plugin-host-bytes").expect("write plugin host");

        let kernel = HostKernel::new("desktop");
        let pm = PluginManager::new_with_host_version(
            "desktop",
            dir.path(),
            kernel,
            Arc::new(WasmtimePtcRuntime::new()),
            COMPILED_RELEASE_VERSION,
        )
        .expect("construct PluginManager with compiled release version");
        let runtime_snapshot = pm.host_capabilities_snapshot();
        let exported = build_export_payload(ExportPayloadRequest {
            profile: HostProfile::Desktop,
            host_version: &compiled,
            os_arch: &current_host_os_arch(),
            host_binary_path: &host_bin,
            plugin_host_path: Some(&plugin_bin),
            require_plugin_host: true,
            expected_version: Some(&compiled),
            expected_os_arch: None,
        })
        .expect("export payload");

        assert_eq!(pm.host_version(), compiled);
        assert_eq!(runtime_snapshot.host_version, exported.host_version);
        assert_eq!(runtime_snapshot.host_api, exported.host_api);
        assert_eq!(runtime_snapshot.host_api, "0.2.0");
        assert_eq!(
            runtime_snapshot.max_schema_version,
            exported.max_schema_version
        );
    }

    #[test]
    fn export_payload_binds_real_contracts_and_file_digests() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host_bin = dir.path().join("agistack-host");
        let plugin_bin = dir.path().join("agistack-plugin-host");
        fs::write(&host_bin, b"host-binary-bytes-v030-beta1").expect("write host");
        fs::write(&plugin_bin, b"plugin-host-binary-bytes").expect("write plugin host");

        let exported = build_export_payload(ExportPayloadRequest {
            profile: HostProfile::Desktop,
            host_version: "0.3.0-beta.1",
            os_arch: "macos-aarch64",
            host_binary_path: &host_bin,
            plugin_host_path: Some(&plugin_bin),
            require_plugin_host: true,
            expected_version: Some("0.3.0-beta.1"),
            expected_os_arch: Some("macos-aarch64"),
        })
        .expect("export payload");

        assert_eq!(exported.schema_version, "1.0");
        assert_eq!(exported.host_version, "0.3.0-beta.1");
        assert_eq!(exported.cargo_pkg_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(exported.host_api, "0.2.0");
        assert_eq!(exported.max_schema_version, "2.2");
        assert_eq!(exported.profile, "desktop");
        assert_eq!(exported.os_arch, "macos-aarch64");
        assert!(exported
            .capabilities
            .contains(&CAP_EXECUTION_PROCESS.to_owned()));
        assert_eq!(exported.host_binary_sha256.len(), 64);
        assert_eq!(exported.host_binary_size, 28);
        assert_eq!(
            exported.plugin_host_binary_sha256.as_deref().map(str::len),
            Some(64)
        );
        assert_eq!(exported.plugin_host_binary_size, Some(24));

        #[cfg(feature = "native-ports")]
        {
            let bot = exported
                .service_contracts
                .get("bot")
                .expect("compiled bot service contracts");
            let versions: Vec<&str> = bot.iter().map(|s| s.contract_version.as_str()).collect();
            assert_eq!(versions, vec!["2.1.0", "2.0.0", "1.1.0", "1.0.0"]);
            for summary in bot {
                assert!(summary.fingerprint.starts_with("sha256:"));
                assert_eq!(summary.fingerprint.len(), 7 + 64);
            }
        }
    }

    #[test]
    fn export_payload_fails_closed_on_mismatches_or_missing_plugin_host() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host_bin = dir.path().join("agistack-host");
        fs::write(&host_bin, b"host-bytes").expect("write host");
        let missing_plugin = dir.path().join("agistack-plugin-host");

        let ver_err = build_export_payload(ExportPayloadRequest {
            profile: HostProfile::Desktop,
            host_version: "0.2.0",
            os_arch: "linux-x86_64",
            host_binary_path: &host_bin,
            plugin_host_path: None,
            require_plugin_host: false,
            expected_version: Some("0.3.0-beta.1"),
            expected_os_arch: None,
        })
        .expect_err("version mismatch must fail");
        assert!(ver_err.contains("host version mismatch"));

        let arch_err = build_export_payload(ExportPayloadRequest {
            profile: HostProfile::Desktop,
            host_version: "0.3.0-beta.1",
            os_arch: "linux-x86_64",
            host_binary_path: &host_bin,
            plugin_host_path: None,
            require_plugin_host: false,
            expected_version: None,
            expected_os_arch: Some("macos-aarch64"),
        })
        .expect_err("os_arch mismatch must fail");
        assert!(arch_err.contains("host os_arch mismatch"));

        let plugin_err = build_export_payload(ExportPayloadRequest {
            profile: HostProfile::Desktop,
            host_version: "0.3.0-beta.1",
            os_arch: "linux-x86_64",
            host_binary_path: &host_bin,
            plugin_host_path: Some(&missing_plugin),
            require_plugin_host: true,
            expected_version: None,
            expected_os_arch: None,
        })
        .expect_err("missing required plugin host must fail");
        assert!(plugin_err.contains("agistack-plugin-host"));

        let optional_ok = build_export_payload(ExportPayloadRequest {
            profile: HostProfile::Desktop,
            host_version: "0.3.0-beta.1",
            os_arch: "linux-x86_64",
            host_binary_path: &host_bin,
            plugin_host_path: Some(&missing_plugin),
            require_plugin_host: false,
            expected_version: None,
            expected_os_arch: None,
        })
        .expect("optional plugin host omitted cleanly");
        assert!(!optional_ok
            .capabilities
            .contains(&CAP_EXECUTION_PROCESS.to_owned()));
        assert_eq!(optional_ok.plugin_host_binary_sha256, None);
    }

    #[test]
    fn cli_arg_parser_handles_flags_and_rejects_unknown_inputs() {
        let ok = ExportContractsArgs::parse(&[
            "--profile".into(),
            "desktop".into(),
            "--expected-version=0.3.0-beta.1".into(),
            "--expected-os-arch".into(),
            "macos-aarch64".into(),
            "--out".into(),
            "/tmp/out.json".into(),
            "--require-plugin-host".into(),
        ])
        .expect("parse args");
        assert_eq!(ok.profile, HostProfile::Desktop);
        assert_eq!(ok.expected_version.as_deref(), Some("0.3.0-beta.1"));
        assert_eq!(ok.expected_os_arch.as_deref(), Some("macos-aarch64"));
        assert_eq!(ok.out_path, Some(PathBuf::from("/tmp/out.json")));
        assert!(ok.require_plugin_host);

        assert!(ExportContractsArgs::parse(&["--bogus".into()]).is_err());
        assert!(ExportContractsArgs::parse(&["--profile".into(), "invalid".into()]).is_err());
        assert!(ExportContractsArgs::parse(&["--expected-version".into()]).is_err());
    }
}
