//! Strict sandbox backend & Docker hardening resolution honoring `profiles/*.yaml`.

use std::collections::BTreeMap;

use agistack_core::SandboxMode;
use agistack_harness::profile::SandboxProfileSection;
use agistack_sandbox_docker::DockerHardeningPolicy;
use agistack_tools_builtin::{SandboxBackendMode, DEFAULT_DOCKER_SANDBOX_IMAGE};
use serde_json::Value;

use crate::cli::HostProfile;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSandboxConfig {
    pub backend: SandboxBackendMode,
    pub forbid_local_backend: bool,
    pub sandbox_mode: SandboxMode,
    pub allow_network: bool,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub docker_image: String,
    pub docker_hardening: DockerHardeningPolicy,
    pub require_docker_on_boot: bool,
}

fn parse_bool_flag(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
    })
}

/// Resolve effective sandbox configuration from declarative `profiles/*.yaml` + optional
/// legacy SQLite overrides, strictly enforcing Cloud Docker policy with zero local downgrade.
pub fn resolve_sandbox_config(
    profile: HostProfile,
    section: &SandboxProfileSection,
    legacy: &BTreeMap<String, Value>,
    env_sandbox_mode: Option<&str>,
    env_require_docker_on_boot: Option<&str>,
) -> Result<ResolvedSandboxConfig, String> {
    let profile_backend = SandboxBackendMode::parse(&section.mode).ok_or_else(|| {
        format!(
            "unsupported sandbox.mode '{}' in runtime profile '{}'",
            section.mode,
            profile.as_str()
        )
    })?;

    let docker_hardening = DockerHardeningPolicy {
        cap_drop: section.cap_drop.clone(),
        no_new_privileges: section.no_new_privileges,
        pids_limit: section.pids_limit,
        bind_loopback_only: section.bind_loopback_only,
    };
    docker_hardening
        .validate()
        .map_err(|err| format!("invalid docker sandbox hardening policy: {err}"))?;

    let is_cloud_docker =
        profile == HostProfile::Cloud && profile_backend == SandboxBackendMode::Docker;

    let legacy_sandbox = legacy.get("sandbox");
    let backend = if is_cloud_docker {
        // Cloud profile enforces Docker strictly; ignore any legacy SQLite "local" setting!
        SandboxBackendMode::Docker
    } else {
        legacy_sandbox
            .and_then(|v| v.get("backend"))
            .and_then(Value::as_str)
            .and_then(SandboxBackendMode::parse)
            .unwrap_or(profile_backend)
    };

    let profile_image = section
        .default_image
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let legacy_image = legacy_sandbox
        .and_then(|v| v.get("docker_image"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let docker_image = if is_cloud_docker {
        let fallback = profile_image
            .ok_or_else(|| "cloud docker profile requires sandbox.default_image".to_string())?;
        // Do not let a stale legacy "alpine:3.20" overwrite the Cloud hardened execd image
        // unless an operator explicitly configured a custom image.
        match legacy_image {
            Some(img) if img != DEFAULT_DOCKER_SANDBOX_IMAGE => img.to_string(),
            _ => fallback.to_string(),
        }
    } else {
        legacy_image
            .or(profile_image)
            .unwrap_or(DEFAULT_DOCKER_SANDBOX_IMAGE)
            .to_string()
    };

    let allow_network = legacy_sandbox
        .and_then(|v| v.get("allow_network"))
        .and_then(Value::as_bool)
        .unwrap_or(section.allow_network);
    let timeout_ms = legacy_sandbox
        .and_then(|v| v.get("timeout_ms"))
        .and_then(Value::as_u64)
        .unwrap_or(section.timeout_ms)
        .clamp(500, 300_000);
    let max_output_bytes = section.max_output_bytes.max(1024);

    let sandbox_mode = env_sandbox_mode
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            legacy_sandbox
                .and_then(|v| v.get("mode"))
                .and_then(Value::as_str)
        })
        .and_then(SandboxMode::parse)
        .unwrap_or(SandboxMode::WorkspaceWrite);

    Ok(ResolvedSandboxConfig {
        backend,
        forbid_local_backend: is_cloud_docker,
        sandbox_mode,
        allow_network,
        timeout_ms,
        max_output_bytes,
        docker_image,
        docker_hardening,
        require_docker_on_boot: parse_bool_flag(env_require_docker_on_boot),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::wiring::load_runtime_profile;

    #[test]
    fn cloud_profile_enforces_docker_hardening_and_ignores_legacy_local_downgrade() {
        let cloud_cfg = load_runtime_profile(HostProfile::Cloud).unwrap();
        let mut legacy = BTreeMap::new();
        legacy.insert(
            "sandbox".into(),
            json!({
                "backend": "local",
                "docker_image": "alpine:3.20"
            }),
        );

        let resolved =
            resolve_sandbox_config(HostProfile::Cloud, &cloud_cfg.sandbox, &legacy, None, None)
                .unwrap();
        assert_eq!(resolved.backend, SandboxBackendMode::Docker);
        assert!(resolved.forbid_local_backend);
        assert_eq!(resolved.docker_image, "agistack/execd:latest");
        assert_eq!(resolved.docker_hardening.cap_drop, vec!["ALL"]);
        assert!(resolved.docker_hardening.no_new_privileges);
        assert_eq!(resolved.docker_hardening.pids_limit, 512);
        assert!(resolved.docker_hardening.bind_loopback_only);
        assert_eq!(resolved.max_output_bytes, 262_144);
        assert!(!resolved.require_docker_on_boot);
    }

    #[test]
    fn desktop_profile_parses_os_local_and_allows_backend_override() {
        let desktop_cfg = load_runtime_profile(HostProfile::Desktop).unwrap();
        let empty = BTreeMap::new();
        let resolved = resolve_sandbox_config(
            HostProfile::Desktop,
            &desktop_cfg.sandbox,
            &empty,
            None,
            None,
        )
        .unwrap();
        assert_eq!(resolved.backend, SandboxBackendMode::Local);
        assert!(!resolved.forbid_local_backend);

        let mut legacy = BTreeMap::new();
        legacy.insert("sandbox".into(), json!({ "backend": "docker" }));
        let overridden = resolve_sandbox_config(
            HostProfile::Desktop,
            &desktop_cfg.sandbox,
            &legacy,
            Some("read_only"),
            Some("1"),
        )
        .unwrap();
        assert_eq!(overridden.backend, SandboxBackendMode::Docker);
        assert_eq!(overridden.sandbox_mode, SandboxMode::ReadOnly);
        assert!(overridden.require_docker_on_boot);
    }
}
