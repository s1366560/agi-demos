//! Configuration, DTOs, static validation, and command quoting helpers for [`crate::CubeSandboxProvider`].

use std::collections::BTreeMap;

use agistack_runtime::SandboxExecRequest;
use serde::{Deserialize, Serialize};

use crate::cubesandbox_http::validate_cube_endpoint_static;
use crate::provider::{SandboxProviderError, SandboxProviderResult};

/// Configuration for [`crate::CubeSandboxProvider`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CubeSandboxConfig {
    /// Control-plane base URL (e.g. `http://127.0.0.1:3000` for CubeSandbox or `https://api.e2b.app`).
    pub api_url: String,
    /// Optional API key sent as both `Authorization: Bearer` and `X-API-Key`.
    #[serde(default)]
    pub api_key: Option<String>,
    /// Sandbox virtual host domain (default: `cube.app` for CubeSandbox, `e2b.app` for E2B).
    #[serde(default = "default_domain")]
    pub domain: String,
    /// Optional CubeProxy node IP/host when wildcard DNS for `49983-{id}.{domain}` is unavailable.
    #[serde(default)]
    pub proxy_node_ip: Option<String>,
    /// Optional CubeProxy port (default: 80 for http, 443 for https).
    #[serde(default = "default_proxy_port")]
    pub proxy_port: u16,
    /// Optional explicit scheme for `envd` data plane (`http` or `https`).
    #[serde(default)]
    pub proxy_scheme: Option<String>,
    /// Default template ID (e.g. from `cubemastercli tpl create-from-image`).
    #[serde(default = "default_template_id")]
    pub default_template_id: String,
    /// Default sandbox timeout in seconds.
    #[serde(default = "default_timeout_secs")]
    pub default_timeout_secs: u64,
    /// Default working directory inside the sandbox.
    #[serde(default = "default_workdir")]
    pub default_workdir: String,
    /// Process user inside the sandbox (`root` or `user`).
    #[serde(default = "default_process_user")]
    pub process_user: String,
    /// Allow outbound internet access by default.
    #[serde(default)]
    pub allow_internet_access: bool,
}

fn default_domain() -> String {
    "cube.app".into()
}
fn default_proxy_port() -> u16 {
    80
}
fn default_template_id() -> String {
    "base".into()
}
fn default_timeout_secs() -> u64 {
    600
}
fn default_workdir() -> String {
    "/workspace".into()
}
fn default_process_user() -> String {
    "root".into()
}

impl Default for CubeSandboxConfig {
    fn default() -> Self {
        Self {
            api_url: "http://127.0.0.1:3000".into(),
            api_key: None,
            domain: default_domain(),
            proxy_node_ip: None,
            proxy_port: default_proxy_port(),
            proxy_scheme: None,
            default_template_id: default_template_id(),
            default_timeout_secs: default_timeout_secs(),
            default_workdir: default_workdir(),
            process_user: default_process_user(),
            allow_internet_access: false,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct CubeCreateResponse {
    #[serde(rename = "sandboxID")]
    pub sandbox_id: String,
    #[serde(rename = "templateID", default)]
    pub template_id: Option<String>,
    #[serde(rename = "envdAccessToken", default)]
    pub envd_access_token: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CubeSandboxInfo {
    #[serde(rename = "sandboxID")]
    pub sandbox_id: String,
    #[serde(rename = "templateID", default)]
    pub template_id: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

pub(crate) fn validate_cube_config(config: &CubeSandboxConfig) -> SandboxProviderResult<()> {
    if config.api_url.trim().is_empty() {
        return Err(SandboxProviderError::InvalidConfig(
            "cubesandbox api_url must not be empty".into(),
        ));
    }
    validate_cube_endpoint_static(config.api_url.trim())?;
    if let Some(proxy_ip) = config
        .proxy_node_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let scheme = config
            .proxy_scheme
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(if config.proxy_port == 443 {
                "https"
            } else {
                "http"
            });
        let host_part = if proxy_ip.contains(':') && !proxy_ip.starts_with('[') {
            format!("[{proxy_ip}]")
        } else {
            proxy_ip.to_string()
        };
        let proxy_url = format!("{scheme}://{host_part}:{}", config.proxy_port);
        validate_cube_endpoint_static(&proxy_url)?;
    }
    Ok(())
}

pub(crate) fn shell_quote(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_string();
    }
    format!("'{}'", arg.replace('\'', "'\"'\"'"))
}

pub(crate) fn build_shell_command(req: &SandboxExecRequest) -> String {
    if (req.command == "sh" || req.command == "bash" || req.command == "/bin/bash")
        && req.args.len() == 2
        && req.args[0] == "-c"
    {
        return req.args[1].clone();
    }
    let mut parts = Vec::with_capacity(req.args.len() + 1);
    parts.push(shell_quote(&req.command));
    for arg in &req.args {
        parts.push(shell_quote(arg));
    }
    parts.join(" ")
}
