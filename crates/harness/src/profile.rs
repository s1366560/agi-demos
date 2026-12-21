//! Declarative runtime profile loader parsing `profiles/{cloud,desktop,headless}.yaml`
//! with strict schema validation (`deny_unknown_fields`) so profile drift fails fast.

use agistack_core::agent::compaction_seam::CompactionPolicy;
use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeProfileConfig {
    pub profile: String,
    #[serde(default)]
    pub plugins: Vec<String>,
    #[serde(default)]
    pub default_plugins: Vec<String>,
    #[serde(default)]
    pub host: HostProfileSection,
    #[serde(default)]
    pub storage: StorageProfileSection,
    #[serde(default)]
    pub sandbox: SandboxProfileSection,
    #[serde(default)]
    pub auth: AuthProfileSection,
    #[serde(default)]
    pub harness: HarnessProfileSection,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostProfileSection {
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default)]
    pub require_ipc_secret: bool,
    #[serde(default)]
    pub cors_origins: Vec<String>,
    #[serde(default)]
    pub telemetry: TelemetryProfileSection,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryProfileSection {
    #[serde(default)]
    pub otel_enabled: bool,
    #[serde(default = "default_true")]
    pub redact_secrets: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageProfileSection {
    #[serde(default)]
    pub sessions: String,
    #[serde(default)]
    pub memories: String,
    #[serde(default)]
    pub vectors: String,
    #[serde(default)]
    pub spills: String,
    #[serde(default)]
    pub graph: String,
    #[serde(default)]
    pub vault: Option<String>,
    #[serde(default)]
    pub s3_endpoint: Option<String>,
    #[serde(default)]
    pub s3_bucket: Option<String>,
    #[serde(default)]
    pub s3_region: Option<String>,
    #[serde(default)]
    pub s3_key_prefix: Option<String>,
    #[serde(default)]
    pub s3_force_path_style: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxProfileSection {
    #[serde(default = "default_sandbox_mode")]
    pub mode: String,
    #[serde(default)]
    pub default_image: Option<String>,
    #[serde(default = "default_cap_drop")]
    pub cap_drop: Vec<String>,
    #[serde(default = "default_true")]
    pub no_new_privileges: bool,
    #[serde(default = "default_pids_limit")]
    pub pids_limit: i64,
    #[serde(default = "default_true")]
    pub bind_loopback_only: bool,
    #[serde(default)]
    pub allow_network: bool,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_max_output_bytes")]
    pub max_output_bytes: usize,
    #[serde(default = "default_true")]
    pub scrub_env: bool,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub api_url: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub proxy_node_ip: Option<String>,
    #[serde(default)]
    pub proxy_port: Option<u16>,
    #[serde(default)]
    pub template_id: Option<String>,
    #[serde(default)]
    pub lifecycle: Option<String>,
    #[serde(default)]
    pub idle_timeout_secs: Option<u64>,
}

impl Default for SandboxProfileSection {
    fn default() -> Self {
        Self {
            mode: default_sandbox_mode(),
            default_image: None,
            cap_drop: default_cap_drop(),
            no_new_privileges: true,
            pids_limit: default_pids_limit(),
            bind_loopback_only: true,
            allow_network: false,
            timeout_ms: default_timeout_ms(),
            max_output_bytes: default_max_output_bytes(),
            scrub_env: true,
            provider: None,
            api_url: None,
            domain: None,
            proxy_node_ip: None,
            proxy_port: None,
            template_id: None,
            lifecycle: None,
            idle_timeout_secs: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthProfileSection {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub api_key_prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessProfileSection {
    #[serde(default = "default_preset")]
    pub default_preset: String,
    #[serde(default = "default_max_steps")]
    pub max_steps_per_turn: u32,
    #[serde(default = "default_max_parallel")]
    pub max_parallel_tool_calls: usize,
    #[serde(default = "default_true")]
    pub ptc_enabled: bool,
    #[serde(default)]
    pub cua_browser_optional: bool,
    #[serde(default)]
    pub compaction: CompactionProfileSection,
}

impl Default for HarnessProfileSection {
    fn default() -> Self {
        Self {
            default_preset: default_preset(),
            max_steps_per_turn: default_max_steps(),
            max_parallel_tool_calls: default_max_parallel(),
            ptc_enabled: true,
            cua_browser_optional: false,
            compaction: CompactionProfileSection::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompactionProfileSection {
    #[serde(default = "default_max_context_tokens")]
    pub max_context_tokens: u64,
    #[serde(default = "default_pressure_tokens")]
    pub pressure_threshold_tokens: u64,
    #[serde(default = "default_target_tokens")]
    pub target_tokens: u64,
    #[serde(default = "default_protect_recent")]
    pub protect_recent_nodes: usize,
    #[serde(default = "default_stage1_bytes")]
    pub stage1_inline_bytes: usize,
}

impl Default for CompactionProfileSection {
    fn default() -> Self {
        Self {
            max_context_tokens: default_max_context_tokens(),
            pressure_threshold_tokens: default_pressure_tokens(),
            target_tokens: default_target_tokens(),
            protect_recent_nodes: default_protect_recent(),
            stage1_inline_bytes: default_stage1_bytes(),
        }
    }
}

impl CompactionProfileSection {
    pub fn to_policy(&self) -> CompactionPolicy {
        CompactionPolicy {
            max_context_tokens: self.max_context_tokens,
            pressure_threshold_tokens: self.pressure_threshold_tokens,
            target_tokens: self.target_tokens,
            protect_recent_nodes: self.protect_recent_nodes,
            stage1_inline_bytes: self.stage1_inline_bytes,
            ..CompactionPolicy::default()
        }
        .with_tool_inline_limit("skill", 16_384)
    }
}

impl RuntimeProfileConfig {
    /// Parse and strictly validate a declarative runtime profile YAML document.
    pub fn from_yaml_str(raw: &str) -> CoreResult<Self> {
        let cfg: Self = serde_yaml::from_str(raw)
            .map_err(|e| CoreError::Plan(format!("invalid runtime profile yaml: {e}")))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Enforce strict structural and security invariants on parsed profile configuration.
    pub fn validate(&self) -> CoreResult<()> {
        let profile = self.profile.trim();
        if profile.is_empty() {
            return Err(CoreError::Plan(
                "runtime profile name cannot be empty".into(),
            ));
        }

        validate_enum(
            "storage.sessions",
            &self.storage.sessions,
            &["postgres", "sqlite", "sqlite_or_memory"],
        )?;
        validate_enum(
            "storage.memories",
            &self.storage.memories,
            &["postgres", "sqlite", "sqlite_or_memory"],
        )?;
        validate_enum(
            "storage.vectors",
            &self.storage.vectors,
            &["postgres", "sqlite", "sqlite_or_memory"],
        )?;
        validate_enum(
            "storage.spills",
            &self.storage.spills,
            &["s3", "sqlite", "sqlite_or_memory"],
        )?;
        validate_enum(
            "storage.graph",
            &self.storage.graph,
            &["neo4j", "neo4j_optional", "sqlite_petgraph", "sqlite"],
        )?;
        if let Some(ref vault) = self.storage.vault {
            validate_enum("storage.vault", vault, &["application_credential_vault"])?;
        }

        validate_enum(
            "sandbox.mode",
            &self.sandbox.mode,
            &["docker", "os_local", "local"],
        )?;
        if !(16..=65_536).contains(&self.sandbox.pids_limit) {
            return Err(CoreError::Plan(format!(
                "sandbox.pids_limit {} out of bounds (expected 16..=65536)",
                self.sandbox.pids_limit
            )));
        }
        if self.sandbox.max_output_bytes < 1024 {
            return Err(CoreError::Plan(format!(
                "sandbox.max_output_bytes {} too small (minimum 1024)",
                self.sandbox.max_output_bytes
            )));
        }
        let sandbox_mode = self.sandbox.mode.trim();
        if profile.eq_ignore_ascii_case("cloud") {
            if !sandbox_mode.eq_ignore_ascii_case("docker") {
                return Err(CoreError::Plan(format!(
                    "cloud profile requires sandbox.mode = 'docker' (got '{}')",
                    self.sandbox.mode
                )));
            }
            if !self.sandbox.no_new_privileges {
                return Err(CoreError::Plan(
                    "cloud docker profile requires sandbox.no_new_privileges = true".into(),
                ));
            }
            if !self.sandbox.bind_loopback_only {
                return Err(CoreError::Plan(
                    "cloud docker profile requires sandbox.bind_loopback_only = true".into(),
                ));
            }
            if !self
                .sandbox
                .cap_drop
                .iter()
                .any(|c| c.trim().eq_ignore_ascii_case("ALL"))
            {
                return Err(CoreError::Plan(
                    "cloud docker profile requires sandbox.cap_drop to include 'ALL'".into(),
                ));
            }
        }
        if sandbox_mode.eq_ignore_ascii_case("docker") {
            let has_image = self
                .sandbox
                .default_image
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            if !has_image {
                return Err(CoreError::Plan(
                    "sandbox.default_image is required when sandbox.mode is 'docker'".into(),
                ));
            }
        }
        Ok(())
    }
}

fn validate_enum(field: &str, value: &str, allowed: &[&str]) -> CoreResult<()> {
    let trimmed = value.trim();
    if allowed
        .iter()
        .any(|cand| cand.eq_ignore_ascii_case(trimmed))
    {
        return Ok(());
    }
    Err(CoreError::Plan(format!(
        "invalid {field}='{value}' (expected one of: {})",
        allowed.join(", ")
    )))
}

fn default_bind() -> String {
    "127.0.0.1:8000".into()
}
fn default_true() -> bool {
    true
}
fn default_sandbox_mode() -> String {
    "os_local".into()
}
fn default_cap_drop() -> Vec<String> {
    vec!["ALL".into()]
}
fn default_pids_limit() -> i64 {
    512
}
fn default_timeout_ms() -> u64 {
    30_000
}
fn default_max_output_bytes() -> usize {
    262_144
}
fn default_preset() -> String {
    "builtin:all-access".into()
}
fn default_max_steps() -> u32 {
    99_999
}
fn default_max_parallel() -> usize {
    8
}
fn default_max_context_tokens() -> u64 {
    128_000
}
fn default_pressure_tokens() -> u64 {
    96_000
}
fn default_target_tokens() -> u64 {
    64_000
}
fn default_protect_recent() -> usize {
    6
}
fn default_stage1_bytes() -> usize {
    2_048
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_validates_all_three_declarative_runtime_profiles() {
        let cloud =
            RuntimeProfileConfig::from_yaml_str(include_str!("../../../profiles/cloud.yaml"))
                .expect("cloud profile");
        let desktop =
            RuntimeProfileConfig::from_yaml_str(include_str!("../../../profiles/desktop.yaml"))
                .expect("desktop profile");
        let headless =
            RuntimeProfileConfig::from_yaml_str(include_str!("../../../profiles/headless.yaml"))
                .expect("headless profile");

        assert_eq!(cloud.profile, "cloud");
        assert_eq!(cloud.host.bind, "0.0.0.0:8000");
        assert!(cloud.host.telemetry.otel_enabled);
        assert_eq!(cloud.storage.sessions, "postgres");
        assert_eq!(cloud.storage.memories, "postgres");
        assert_eq!(cloud.storage.vectors, "postgres");
        assert_eq!(cloud.storage.spills, "s3");
        assert_eq!(cloud.storage.graph, "neo4j_optional");
        assert_eq!(cloud.sandbox.mode, "docker");
        assert_eq!(
            cloud.sandbox.default_image.as_deref(),
            Some("agistack/execd:latest")
        );
        assert_eq!(cloud.sandbox.cap_drop, vec!["ALL"]);
        assert!(cloud.sandbox.no_new_privileges);
        assert_eq!(cloud.sandbox.pids_limit, 512);
        assert!(cloud.sandbox.bind_loopback_only);

        assert_eq!(desktop.profile, "desktop");
        assert_eq!(desktop.host.bind, "127.0.0.1:0");
        assert!(desktop.host.require_ipc_secret);
        assert!(desktop.harness.cua_browser_optional);
        assert_eq!(desktop.sandbox.mode, "os_local");

        assert_eq!(headless.profile, "headless");
        assert_eq!(headless.harness.max_steps_per_turn, 99_999);
        let presets = crate::preset::PresetCatalog::from_yaml_str(include_str!(
            "../../../profiles/presets/builtins.yaml"
        ))
        .unwrap();
        assert_eq!(
            presets.get("builtin:all-access").unwrap().max_iterations,
            99_999
        );
        assert_eq!(
            crate::preset::AgentPreset::fallback_default().max_iterations,
            99_999
        );
        assert!(cloud.plugins.is_empty());
        assert!(desktop.plugins.is_empty());
        assert!(headless.plugins.is_empty());
        assert_eq!(
            desktop.default_plugins,
            vec![
                "agistack.llm-router",
                "agistack.agent-runtime",
                "agistack.tools-workspace",
                "agistack.cloud-edge",
                "agistack.rightbar",
                "agistack.dev-workspace",
                "agistack.skills-rules",
            ]
        );
        assert_eq!(
            cloud.default_plugins,
            vec![
                "agistack.llm-router",
                "agistack.agent-runtime",
                "agistack.tools-workspace",
                "agistack.cloud-sandbox",
                "agistack.cloud-edge",
                "agistack.rightbar",
                "agistack.skills-rules",
            ]
        );
        assert_eq!(
            headless.default_plugins,
            [
                "agistack.llm-router",
                "agistack.agent-runtime",
                "agistack.tools-workspace",
                "agistack.skills-rules",
            ]
        );
        assert_eq!(headless.sandbox.mode, "os_local");
    }

    #[test]
    fn rejects_unknown_yaml_fields_and_invalid_storage_or_cloud_sandbox_hardening() {
        let base_cloud = include_str!("../../../profiles/cloud.yaml");

        // Unknown field rejected via deny_unknown_fields.
        let with_typo = format!("{base_cloud}\nextra_unknown_field: true\n");
        assert!(RuntimeProfileConfig::from_yaml_str(&with_typo).is_err());

        // Invalid storage backend rejected.
        let bad_storage = base_cloud.replace("spills: s3", "spills: ftp_bucket");
        assert!(RuntimeProfileConfig::from_yaml_str(&bad_storage).is_err());

        // Invalid sandbox mode rejected.
        let bad_mode = base_cloud.replace("mode: docker", "mode: privileged_host");
        assert!(RuntimeProfileConfig::from_yaml_str(&bad_mode).is_err());

        // Out-of-range pids_limit rejected.
        let bad_pids = base_cloud.replace("pids_limit: 512", "pids_limit: 4");
        assert!(RuntimeProfileConfig::from_yaml_str(&bad_pids).is_err());

        // Missing default_image when mode == docker rejected.
        let no_image = base_cloud.replace("default_image: \"agistack/execd:latest\"", "");
        assert!(RuntimeProfileConfig::from_yaml_str(&no_image).is_err());

        // Cloud hardening downgrades rejected.
        let no_priv = base_cloud.replace("no_new_privileges: true", "no_new_privileges: false");
        assert!(RuntimeProfileConfig::from_yaml_str(&no_priv).is_err());

        let no_loopback =
            base_cloud.replace("bind_loopback_only: true", "bind_loopback_only: false");
        assert!(RuntimeProfileConfig::from_yaml_str(&no_loopback).is_err());

        let no_cap_drop = base_cloud.replace("cap_drop: [\"ALL\"]", "cap_drop: [\"NET_RAW\"]");
        assert!(RuntimeProfileConfig::from_yaml_str(&no_cap_drop).is_err());

        // G1-POLISH-2: Cloud profile must reject non-docker sandbox modes (os_local / local).
        let cloud_os_local = base_cloud.replace("mode: docker", "mode: os_local");
        assert!(RuntimeProfileConfig::from_yaml_str(&cloud_os_local).is_err());

        let cloud_local = base_cloud.replace("mode: docker", "mode: local");
        assert!(RuntimeProfileConfig::from_yaml_str(&cloud_local).is_err());

        // G2-POLISH-1: Whitespace-padded sandbox.mode is trimmed symmetrically.
        let padded_docker_ok = base_cloud.replace("mode: docker", "mode: \" docker \"");
        assert!(RuntimeProfileConfig::from_yaml_str(&padded_docker_ok).is_ok());

        let padded_docker_no_image =
            padded_docker_ok.replace("default_image: \"agistack/execd:latest\"", "");
        assert!(RuntimeProfileConfig::from_yaml_str(&padded_docker_no_image).is_err());
    }
}
