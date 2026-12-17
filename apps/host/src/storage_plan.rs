//! Pure, deterministic Cloud storage decision engine (Rules A / B / C),
//! redacted environment/plan diagnostics, `NEO4J_URI` credential validation,
//! and log URI sanitization.

use std::fmt;
use std::net::{Ipv6Addr, SocketAddr};

use agistack_harness::RuntimeProfileConfig;
use agistack_storage_s3::{validate_id, S3Config};

use crate::cli::HostCli;

#[derive(Clone, Default, PartialEq, Eq)]
pub struct CloudStorageEnvSnapshot {
    pub storage_backend_override: Option<String>,
    pub database_url: Option<String>,
    pub pg_project_id: Option<String>,
    pub s3_bucket: Option<String>,
    pub s3_endpoint: Option<String>,
    pub s3_region: Option<String>,
    pub s3_access_key: Option<String>,
    pub s3_secret_key: Option<String>,
    pub s3_session_token: Option<String>,
    pub s3_key_prefix: Option<String>,
    pub s3_force_path_style: Option<bool>,
    pub s3_ensure_bucket: bool,
    pub neo4j_uri: Option<String>,
    pub neo4j_user: Option<String>,
    pub neo4j_password: Option<String>,
}

fn redacted_opt(val: &Option<String>) -> Option<&'static str> {
    val.as_ref().map(|_| "[REDACTED]")
}

impl fmt::Debug for CloudStorageEnvSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudStorageEnvSnapshot")
            .field("storage_backend_override", &self.storage_backend_override)
            .field("database_url", &redacted_opt(&self.database_url))
            .field("pg_project_id", &self.pg_project_id)
            .field("s3_bucket", &self.s3_bucket)
            .field("s3_endpoint", &self.s3_endpoint)
            .field("s3_region", &self.s3_region)
            .field("s3_access_key", &redacted_opt(&self.s3_access_key))
            .field("s3_secret_key", &redacted_opt(&self.s3_secret_key))
            .field("s3_session_token", &redacted_opt(&self.s3_session_token))
            .field("s3_key_prefix", &self.s3_key_prefix)
            .field("s3_force_path_style", &self.s3_force_path_style)
            .field("s3_ensure_bucket", &self.s3_ensure_bucket)
            .field("neo4j_uri", &redacted_opt(&self.neo4j_uri))
            .field("neo4j_user", &self.neo4j_user)
            .field("neo4j_password", &redacted_opt(&self.neo4j_password))
            .finish()
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_bool_env(name: &str) -> Option<bool> {
    non_empty_env(name).and_then(|v| match v.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    })
}

impl CloudStorageEnvSnapshot {
    /// Capture storage-related environment variables.
    ///
    /// Ambient `AWS_REGION` / `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` supply credentials
    /// strictly AFTER S3 mode is explicitly activated; ambient `AWS_*` alone never trigger S3
    /// mode on explicit local loopback `--data-dir` runs.
    pub fn from_process_env(profile: &RuntimeProfileConfig) -> Self {
        Self {
            storage_backend_override: non_empty_env("AGISTACK_STORAGE_BACKEND"),
            database_url: non_empty_env("DATABASE_URL"),
            pg_project_id: non_empty_env("AGISTACK_PG_PROJECT_ID"),
            s3_bucket: non_empty_env("AGISTACK_S3_BUCKET")
                .or_else(|| non_empty_env("S3_BUCKET"))
                .or_else(|| {
                    profile
                        .storage
                        .s3_bucket
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                }),
            s3_endpoint: non_empty_env("AGISTACK_S3_ENDPOINT")
                .or_else(|| non_empty_env("S3_ENDPOINT"))
                .or_else(|| {
                    profile
                        .storage
                        .s3_endpoint
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                }),
            s3_region: non_empty_env("AGISTACK_S3_REGION")
                .or_else(|| non_empty_env("S3_REGION"))
                .or_else(|| {
                    profile
                        .storage
                        .s3_region
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                })
                .or_else(|| non_empty_env("AWS_REGION"))
                .or_else(|| non_empty_env("AWS_DEFAULT_REGION")),
            s3_access_key: non_empty_env("AGISTACK_S3_ACCESS_KEY")
                .or_else(|| non_empty_env("S3_ACCESS_KEY"))
                .or_else(|| non_empty_env("AWS_ACCESS_KEY_ID")),
            s3_secret_key: non_empty_env("AGISTACK_S3_SECRET_KEY")
                .or_else(|| non_empty_env("S3_SECRET_KEY"))
                .or_else(|| non_empty_env("AWS_SECRET_ACCESS_KEY")),
            s3_session_token: non_empty_env("AGISTACK_S3_SESSION_TOKEN")
                .or_else(|| non_empty_env("S3_SESSION_TOKEN"))
                .or_else(|| non_empty_env("AWS_SESSION_TOKEN")),
            s3_key_prefix: non_empty_env("AGISTACK_S3_KEY_PREFIX")
                .or_else(|| non_empty_env("S3_KEY_PREFIX"))
                .or_else(|| {
                    profile
                        .storage
                        .s3_key_prefix
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                }),
            s3_force_path_style: parse_bool_env("AGISTACK_S3_FORCE_PATH_STYLE")
                .or_else(|| parse_bool_env("S3_FORCE_PATH_STYLE"))
                .or(profile.storage.s3_force_path_style),
            s3_ensure_bucket: parse_bool_env("AGISTACK_S3_ENSURE_BUCKET")
                .or_else(|| parse_bool_env("S3_ENSURE_BUCKET"))
                .unwrap_or(false),
            neo4j_uri: non_empty_env("NEO4J_URI"),
            neo4j_user: non_empty_env("NEO4J_USER"),
            neo4j_password: std::env::var("NEO4J_PASSWORD").ok(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum GraphStoragePlan {
    Sqlite,
    Neo4j {
        uri: String,
        user: String,
        password: String,
    },
}

impl fmt::Debug for GraphStoragePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite => f.write_str("GraphStoragePlan::Sqlite"),
            Self::Neo4j { user, .. } => f
                .debug_struct("GraphStoragePlan::Neo4j")
                .field("neo4j_uri", &"[REDACTED]")
                .field("user", user)
                .field("neo4j_password", &"[REDACTED]")
                .finish(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum CloudStoragePlan {
    PostgresAndS3 {
        database_url: String,
        pg_project_id: String,
        s3_config: Box<S3Config>,
        graph_plan: GraphStoragePlan,
    },
    ExplicitLocalLoopbackSqlite {
        graph_plan: GraphStoragePlan,
    },
}

impl fmt::Debug for CloudStoragePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PostgresAndS3 {
                pg_project_id,
                s3_config,
                graph_plan,
                ..
            } => f
                .debug_struct("CloudStoragePlan::PostgresAndS3")
                .field("database_url", &"[REDACTED]")
                .field("pg_project_id", pg_project_id)
                .field("s3_config", s3_config)
                .field("graph_plan", graph_plan)
                .finish(),
            Self::ExplicitLocalLoopbackSqlite { graph_plan } => f
                .debug_struct("CloudStoragePlan::ExplicitLocalLoopbackSqlite")
                .field("graph_plan", graph_plan)
                .finish(),
        }
    }
}

fn parse_safe_port(port_str: &str) -> Option<u16> {
    if port_str.is_empty()
        || port_str.starts_with('0')
        || !port_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    port_str.parse::<u16>().ok()
}

/// Strictly validate a URI host[:port] or [ipv6][:port] authority without userinfo.
///
/// Accepts ONLY:
/// - `[<valid Ipv6Addr>]` or `[<valid Ipv6Addr>]:<u16>` (port > 0, no zones/whitespace/control chars)
/// - `<ascii host>` (`[A-Za-z0-9.-]`, valid non-empty labels without leading/trailing `.` or `-`)
///   optionally followed by `:<u16>` (port > 0, strictly ASCII digits, rejecting `:secret` suffixes).
pub fn parse_safe_host_port(raw: &str) -> Option<&str> {
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    if let Some(rest) = raw.strip_prefix('[') {
        let (ipv6_str, tail) = rest.split_once(']')?;
        if ipv6_str.parse::<Ipv6Addr>().is_err() {
            return None;
        }
        if tail.is_empty() {
            return Some(raw);
        }
        let port_str = tail.strip_prefix(':')?;
        parse_safe_port(port_str)?;
        return Some(raw);
    }
    if raw.contains('[') || raw.contains(']') {
        return None;
    }
    let host = if let Some((host_part, port_str)) = raw.split_once(':') {
        parse_safe_port(port_str)?;
        host_part
    } else {
        raw
    };
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return None;
    }
    if !host
        .split('.')
        .all(|label| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-'))
    {
        return None;
    }
    Some(raw)
}

fn is_valid_rfc3986_scheme(scheme: &str) -> bool {
    !scheme.is_empty()
        && scheme.as_bytes()[0].is_ascii_alphabetic()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn is_allowed_neo4j_scheme(scheme: &str) -> bool {
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "bolt" | "bolt+s" | "bolt+ssc" | "neo4j" | "neo4j+s" | "neo4j+ssc"
    )
}

/// Validate `NEO4J_URI` purely before network I/O, rejecting embedded credentials (`user:pass@`),
/// whitespace/control chars, disallowed schemes, and malformed host/port authorities without ever
/// echoing the raw URI back in error messages.
pub fn validate_neo4j_uri(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("invalid NEO4J_URI: control characters are disallowed".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("invalid NEO4J_URI: URI cannot be empty".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(
            "invalid NEO4J_URI: whitespace and control characters are disallowed".to_string(),
        );
    }
    if trimmed.contains('@') {
        return Err(
            "invalid NEO4J_URI: embedded credentials in URI are disallowed; configure NEO4J_USER and NEO4J_PASSWORD instead"
                .to_string(),
        );
    }
    let (has_scheme, authority) = if let Some((scheme, after_scheme)) = trimmed.split_once("://") {
        if !is_valid_rfc3986_scheme(scheme) || !is_allowed_neo4j_scheme(scheme) {
            return Err("invalid NEO4J_URI: malformed or unsupported URI scheme".to_string());
        }
        (
            true,
            after_scheme.split(['/', '?', '#']).next().unwrap_or(""),
        )
    } else {
        (false, trimmed.split(['/', '?', '#']).next().unwrap_or(""))
    };
    if authority.is_empty() {
        return Err("invalid NEO4J_URI: missing host authority".to_string());
    }
    if (!has_scheme && !authority.contains(':')) || parse_safe_host_port(authority).is_none() {
        return Err("invalid NEO4J_URI: malformed host or port authority".to_string());
    }
    Ok(trimmed.to_string())
}

fn extract_sanitized_host_port(segment: &str) -> Option<&str> {
    if let Some(delim_idx) = segment.find(['/', '?', '#']) {
        if segment[delim_idx..].contains('@') {
            return None;
        }
    }
    let authority = segment.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    parse_safe_host_port(host_port)
}

/// Sanitize a URI for logs and error diagnostics by stripping any userinfo, path, query, and fragment
/// (emitting strictly `scheme://host[:port]`, schemeless `host:port`, or `<redacted-uri>`).
pub fn sanitize_uri_for_log(raw: &str) -> String {
    if raw.chars().any(char::is_control) {
        return "<redacted-uri>".to_string();
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return "<redacted-uri>".to_string();
    }
    if let Some((scheme, after_scheme)) = trimmed.split_once("://") {
        if !is_valid_rfc3986_scheme(scheme) {
            return "<redacted-uri>".to_string();
        }
        let Some(host_port) = extract_sanitized_host_port(after_scheme) else {
            return "<redacted-uri>".to_string();
        };
        return format!("{scheme}://{host_port}");
    }
    let Some(host_port) = extract_sanitized_host_port(trimmed) else {
        return "<redacted-uri>".to_string();
    };
    if !host_port.contains(':') {
        return "<redacted-uri>".to_string();
    }
    host_port.to_string()
}

fn resolve_graph_plan(
    profile_cfg: &RuntimeProfileConfig,
    env: &CloudStorageEnvSnapshot,
) -> Result<GraphStoragePlan, String> {
    let mode = profile_cfg.storage.graph.trim().to_ascii_lowercase();
    match mode.as_str() {
        "neo4j" => {
            let raw_uri = env.neo4j_uri.as_deref().ok_or_else(|| {
                "profile storage.graph='neo4j' requires NEO4J_URI to be set".to_string()
            })?;
            let uri = validate_neo4j_uri(raw_uri)?;
            Ok(GraphStoragePlan::Neo4j {
                uri,
                user: env
                    .neo4j_user
                    .clone()
                    .unwrap_or_else(|| "neo4j".to_string()),
                password: env.neo4j_password.clone().unwrap_or_default(),
            })
        }
        "neo4j_optional" => {
            if let Some(raw_uri) = env.neo4j_uri.as_deref() {
                let uri = validate_neo4j_uri(raw_uri)?;
                Ok(GraphStoragePlan::Neo4j {
                    uri,
                    user: env
                        .neo4j_user
                        .clone()
                        .unwrap_or_else(|| "neo4j".to_string()),
                    password: env.neo4j_password.clone().unwrap_or_default(),
                })
            } else {
                Ok(GraphStoragePlan::Sqlite)
            }
        }
        _ => Ok(GraphStoragePlan::Sqlite),
    }
}

fn build_validated_s3_config(env: &CloudStorageEnvSnapshot) -> Result<S3Config, String> {
    let bucket = env.s3_bucket.clone().ok_or_else(|| {
        "cloud postgres/s3 storage requires AGISTACK_S3_BUCKET (or S3_BUCKET) to be set".to_string()
    })?;
    let access_key = env.s3_access_key.clone().ok_or_else(|| {
        "cloud S3 spill storage requires AGISTACK_S3_ACCESS_KEY (or S3_ACCESS_KEY / AWS_ACCESS_KEY_ID)"
            .to_string()
    })?;
    let secret_key = env.s3_secret_key.clone().ok_or_else(|| {
        "cloud S3 spill storage requires AGISTACK_S3_SECRET_KEY (or S3_SECRET_KEY / AWS_SECRET_ACCESS_KEY)"
            .to_string()
    })?;
    let region = env
        .s3_region
        .clone()
        .unwrap_or_else(|| "us-east-1".to_string());
    let mut cfg = S3Config::new(bucket, region, access_key, secret_key);
    cfg.endpoint = env.s3_endpoint.clone();
    cfg.session_token = env.s3_session_token.clone();
    cfg.key_prefix = env.s3_key_prefix.clone();
    cfg.force_path_style = env
        .s3_force_path_style
        .unwrap_or_else(|| env.s3_endpoint.is_some());
    cfg.ensure_bucket = env.s3_ensure_bucket;
    cfg.validate()
        .map_err(|err| format!("invalid S3 spill storage configuration: {err}"))?;
    Ok(cfg)
}

/// Pure, deterministic Cloud storage decision engine (Rules A / B / C).
pub fn resolve_cloud_storage_plan(
    cli: &HostCli,
    profile_cfg: &RuntimeProfileConfig,
    bind_addr: SocketAddr,
    env: &CloudStorageEnvSnapshot,
) -> Result<CloudStoragePlan, String> {
    let override_norm = match env.storage_backend_override.as_deref() {
        Some(raw) => {
            let lower = raw.trim().to_ascii_lowercase();
            match lower.as_str() {
                "postgres" | "cloud" | "strict" | "sqlite" => Some(lower),
                _ => {
                    return Err(format!(
                        "invalid AGISTACK_STORAGE_BACKEND='{raw}' (expected one of: postgres, cloud, strict, sqlite)"
                    ));
                }
            }
        }
        None => None,
    };

    let graph_plan = resolve_graph_plan(profile_cfg, env)?;
    let is_loopback = bind_addr.ip().is_loopback();
    let explicit_pg_or_s3 =
        env.database_url.is_some() || env.s3_bucket.is_some() || env.s3_endpoint.is_some();
    let explicit_strict = matches!(
        override_norm.as_deref(),
        Some("postgres" | "cloud" | "strict")
    );
    let explicit_sqlite = matches!(override_norm.as_deref(), Some("sqlite"));

    if !is_loopback && explicit_sqlite {
        return Err(format!(
            "AGISTACK_STORAGE_BACKEND=sqlite is forbidden on non-loopback cloud bind address '{bind_addr}'"
        ));
    }
    if explicit_sqlite && explicit_pg_or_s3 {
        return Err(
            "AGISTACK_STORAGE_BACKEND=sqlite cannot be combined with DATABASE_URL or S3_BUCKET/S3_ENDPOINT"
                .into(),
        );
    }

    let rule_c = cli.bind.is_some()
        && is_loopback
        && (cli.data_dir_explicit || explicit_sqlite)
        && !explicit_pg_or_s3
        && !explicit_strict;
    if rule_c {
        return Ok(CloudStoragePlan::ExplicitLocalLoopbackSqlite { graph_plan });
    }
    if cli.local_market_dir.is_some() {
        return Err("local market requires explicit loopback SQLite development mode".into());
    }

    let database_url = env.database_url.clone().ok_or_else(|| {
        format!(
            "cloud profile requires DATABASE_URL (and S3 bucket/credentials) per profiles/cloud.yaml (bind='{bind_addr}'); for explicit single-node loopback dev/test pass --bind 127.0.0.1:<port> --data-dir <path>"
        )
    })?;
    let s3_config = build_validated_s3_config(env)?;
    let pg_project_id = env
        .pg_project_id
        .clone()
        .unwrap_or_else(|| "default".to_string());
    validate_id(&pg_project_id).map_err(|_| {
        format!(
            "invalid AGISTACK_PG_PROJECT_ID '{pg_project_id}': must be 1..=128 ASCII [A-Za-z0-9_-]"
        )
    })?;

    Ok(CloudStoragePlan::PostgresAndS3 {
        database_url,
        pg_project_id,
        s3_config: Box::new(s3_config),
        graph_plan,
    })
}
