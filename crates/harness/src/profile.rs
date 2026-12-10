//! Declarative runtime profile loader parsing `profiles/{cloud,desktop,headless}.yaml`.

use agistack_core::agent::compaction_seam::CompactionPolicy;
use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeProfileConfig {
    pub profile: String,
    #[serde(default)]
    pub plugins: Vec<String>,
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
pub struct TelemetryProfileSection {
    #[serde(default)]
    pub otel_enabled: bool,
    #[serde(default = "default_true")]
    pub redact_secrets: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxProfileSection {
    #[serde(default = "default_sandbox_mode")]
    pub mode: String,
    #[serde(default)]
    pub allow_network: bool,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_max_output_bytes")]
    pub max_output_bytes: usize,
    #[serde(default = "default_true")]
    pub scrub_env: bool,
}

impl Default for SandboxProfileSection {
    fn default() -> Self {
        Self {
            mode: default_sandbox_mode(),
            allow_network: false,
            timeout_ms: default_timeout_ms(),
            max_output_bytes: default_max_output_bytes(),
            scrub_env: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthProfileSection {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub api_key_prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    pub compaction: CompactionProfileSection,
}

impl Default for HarnessProfileSection {
    fn default() -> Self {
        Self {
            default_preset: default_preset(),
            max_steps_per_turn: default_max_steps(),
            max_parallel_tool_calls: default_max_parallel(),
            ptc_enabled: true,
            compaction: CompactionProfileSection::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
        }
    }
}

impl RuntimeProfileConfig {
    pub fn from_yaml_str(raw: &str) -> CoreResult<Self> {
        serde_yaml::from_str(raw)
            .map_err(|e| CoreError::Plan(format!("invalid runtime profile yaml: {e}")))
    }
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
    32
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
    fn parses_all_three_declarative_runtime_profiles() {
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
        assert_eq!(desktop.profile, "desktop");
        assert_eq!(desktop.host.bind, "127.0.0.1:0");
        assert!(desktop.host.require_ipc_secret);
        assert_eq!(headless.profile, "headless");
        assert_eq!(headless.harness.max_steps_per_turn, 24);
    }
}
