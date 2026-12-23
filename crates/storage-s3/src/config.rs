//! Strict configuration, redacted diagnostics, and input sanitization for `agistack-storage-s3`.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use agistack_core::ports::{CoreError, CoreResult};
use aws_credential_types::Credentials;
use aws_sdk_s3::config::{BehaviorVersion, Region};
use aws_sdk_s3::Client;
use aws_smithy_types::retry::RetryConfig;
use aws_smithy_types::timeout::TimeoutConfig;
use url::{Host, Url};

pub const MAX_SPILL_ID_LEN: usize = 128;
pub const MAX_KEY_PREFIX_LEN: usize = 256;
pub const MAX_KEY_PREFIX_SEGMENTS: usize = 8;
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_OPERATION_TIMEOUT_MS: u64 = 30_000;
/// Opt-in per-attempt timeout (`15s`) applied by [`S3Config::with_plugin_artifact_resilience`]
/// and [`crate::S3PluginArtifactStore::connect_with_config`]. Never imposed on default `S3Config`.
pub const DEFAULT_PLUGIN_ARTIFACT_ATTEMPT_TIMEOUT_MS: u64 = 15_000;
/// Opt-in bounded retry ceiling (`3` attempts) applied by [`S3Config::with_plugin_artifact_resilience`]
/// and [`crate::S3PluginArtifactStore::connect_with_config`].
pub const DEFAULT_PLUGIN_ARTIFACT_MAX_RETRY_ATTEMPTS: u32 = 3;
pub const MAX_ALLOWED_RETRY_ATTEMPTS: u32 = 5;
const AWS_IPV6_IMDS: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

/// Operator-supplied configuration for connecting to an S3 / MinIO bucket.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Config {
    pub endpoint: Option<String>,
    pub region: String,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    pub session_token: Option<String>,
    pub key_prefix: Option<String>,
    pub force_path_style: bool,
    pub ensure_bucket: bool,
    pub connect_timeout_ms: u64,
    pub operation_timeout_ms: u64,
    pub operation_attempt_timeout_ms: Option<u64>,
    pub max_retry_attempts: Option<u32>,
}

impl fmt::Debug for S3Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("access_key", &"[REDACTED]")
            .field("secret_key", &"[REDACTED]")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("key_prefix", &self.key_prefix)
            .field("force_path_style", &self.force_path_style)
            .field("ensure_bucket", &self.ensure_bucket)
            .field("connect_timeout_ms", &self.connect_timeout_ms)
            .field("operation_timeout_ms", &self.operation_timeout_ms)
            .field(
                "operation_attempt_timeout_ms",
                &self.operation_attempt_timeout_ms,
            )
            .field("max_retry_attempts", &self.max_retry_attempts)
            .finish()
    }
}

impl S3Config {
    pub fn new(
        bucket: impl Into<String>,
        region: impl Into<String>,
        access_key: impl Into<String>,
        secret_key: impl Into<String>,
    ) -> Self {
        Self {
            endpoint: None,
            region: region.into(),
            bucket: bucket.into(),
            access_key: access_key.into(),
            secret_key: secret_key.into(),
            session_token: None,
            key_prefix: None,
            force_path_style: false,
            ensure_bucket: false,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            operation_timeout_ms: DEFAULT_OPERATION_TIMEOUT_MS,
            operation_attempt_timeout_ms: None,
            max_retry_attempts: None,
        }
    }

    /// Explicitly opt into bounded retries (`3` attempts) and a per-attempt timeout
    /// (`min(15_000ms, operation_timeout_ms)`) intended for immutable plugin artifact transfers.
    ///
    /// Leaving these fields as `None` (the [`S3Config::new`] default) preserves the full
    /// `operation_timeout_ms` budget for slow first responses on shared/backup S3 clients.
    pub fn with_plugin_artifact_resilience(mut self) -> Self {
        self.max_retry_attempts = Some(DEFAULT_PLUGIN_ARTIFACT_MAX_RETRY_ATTEMPTS);
        self.operation_attempt_timeout_ms =
            Some(DEFAULT_PLUGIN_ARTIFACT_ATTEMPT_TIMEOUT_MS.min(self.operation_timeout_ms));
        self
    }

    pub fn validate(&self) -> CoreResult<()> {
        validate_bucket_name(&self.bucket)?;
        if self.region.trim().is_empty()
            || self
                .region
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(CoreError::Storage("invalid S3 region".into()));
        }
        if self.access_key.trim().is_empty() || self.secret_key.trim().is_empty() {
            return Err(CoreError::Storage(
                "S3 access_key and secret_key must be non-empty".into(),
            ));
        }
        if let Some(ref ep) = self.endpoint {
            validate_endpoint_url(ep)?;
        }
        if let Some(ref prefix) = self.key_prefix {
            validate_key_prefix(prefix)?;
        }
        if self.connect_timeout_ms < 100 || self.operation_timeout_ms < 100 {
            return Err(CoreError::Storage(
                "S3 timeouts must be at least 100ms".into(),
            ));
        }
        if let Some(max_attempts) = self.max_retry_attempts {
            if max_attempts == 0 || max_attempts > MAX_ALLOWED_RETRY_ATTEMPTS {
                return Err(CoreError::Storage(format!(
                    "S3 max_retry_attempts must be in 1..={MAX_ALLOWED_RETRY_ATTEMPTS}"
                )));
            }
        }
        if let Some(attempt_ms) = self.operation_attempt_timeout_ms {
            if attempt_ms < 100 || attempt_ms > self.operation_timeout_ms {
                return Err(CoreError::Storage(
                    "S3 operation_attempt_timeout_ms must be between 100ms and operation_timeout_ms"
                        .into(),
                ));
            }
        }
        Ok(())
    }

    pub fn build_sdk_client(&self) -> CoreResult<Client> {
        self.validate()?;
        let creds = Credentials::new(
            self.access_key.clone(),
            self.secret_key.clone(),
            self.session_token.clone(),
            None,
            "agistack-config",
        );
        let mut timeout_builder = TimeoutConfig::builder()
            .connect_timeout(Duration::from_millis(self.connect_timeout_ms))
            .operation_timeout(Duration::from_millis(self.operation_timeout_ms));
        if let Some(attempt_ms) = self.operation_attempt_timeout_ms {
            timeout_builder =
                timeout_builder.operation_attempt_timeout(Duration::from_millis(attempt_ms));
        }
        let timeout_cfg = timeout_builder.build();
        let mut builder = aws_sdk_s3::config::Builder::new()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new(self.region.clone()))
            .credentials_provider(creds)
            .timeout_config(timeout_cfg)
            .force_path_style(self.force_path_style);
        if let Some(max_attempts) = self.max_retry_attempts {
            builder = builder.retry_config(RetryConfig::standard().with_max_attempts(max_attempts));
        }
        if let Some(ref ep) = self.endpoint {
            let normalized = validate_endpoint_url(ep)?;
            builder = builder.endpoint_url(normalized);
        }
        Ok(Client::from_conf(builder.build()))
    }
}

/// Validate a canonical spill scope segment (`tenant_id`, `project_id`, `account_id`,
/// `session_id`, `spill_id`): 1..=128 ASCII `[A-Za-z0-9_-]`.
pub fn validate_id(id: &str) -> CoreResult<()> {
    if id.is_empty()
        || id.len() > MAX_SPILL_ID_LEN
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(CoreError::Tool("invalid S3 spill identity".into()));
    }
    Ok(())
}

/// Validate an S3 bucket name (`3..=63`, lowercase ASCII alphanumeric / `.` / `-`,
/// starting and ending with alphanumeric, disallowing `..`, `.-`, `-.`, and path separators).
pub fn validate_bucket_name(bucket: &str) -> CoreResult<()> {
    let bytes = bucket.as_bytes();
    if bytes.len() < 3 || bytes.len() > 63 {
        return Err(CoreError::Storage(format!(
            "invalid S3 bucket name '{bucket}': length must be 3..=63"
        )));
    }
    let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !is_alnum(bytes[0]) || !is_alnum(bytes[bytes.len() - 1]) {
        return Err(CoreError::Storage(format!(
            "invalid S3 bucket name '{bucket}': must start and end with [a-z0-9]"
        )));
    }
    if !bytes.iter().all(|&b| is_alnum(b) || b == b'-' || b == b'.') {
        return Err(CoreError::Storage(format!(
            "invalid S3 bucket name '{bucket}': only [a-z0-9.-] are permitted"
        )));
    }
    if bucket.contains("..") || bucket.contains(".-") || bucket.contains("-.") {
        return Err(CoreError::Storage(format!(
            "invalid S3 bucket name '{bucket}': adjacent dots/hyphens are disallowed"
        )));
    }
    let is_four_part_numeric = {
        let mut count = 0usize;
        let mut all_digits = true;
        for part in bucket.split('.') {
            count += 1;
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                all_digits = false;
                break;
            }
        }
        count == 4 && all_digits
    };
    if bucket.parse::<Ipv4Addr>().is_ok() || is_four_part_numeric {
        return Err(CoreError::Storage(format!(
            "invalid S3 bucket name '{bucket}': IPv4 literal bucket names are disallowed"
        )));
    }
    Ok(())
}

/// Validate an optional S3 object key prefix (max 256 bytes, no leading/trailing `/`,
/// at most 8 `/`-separated segments, each valid under [`validate_id`]).
pub fn validate_key_prefix(prefix: &str) -> CoreResult<String> {
    if prefix.is_empty()
        || prefix.len() > MAX_KEY_PREFIX_LEN
        || prefix.starts_with('/')
        || prefix.ends_with('/')
    {
        return Err(CoreError::Storage(
            "invalid S3 key prefix: must be non-empty, <= 256 bytes, without leading/trailing '/'"
                .into(),
        ));
    }
    let segments: Vec<&str> = prefix.split('/').collect();
    if segments.len() > MAX_KEY_PREFIX_SEGMENTS {
        return Err(CoreError::Storage(
            "invalid S3 key prefix: too many path segments".into(),
        ));
    }
    for seg in segments {
        validate_id(seg)
            .map_err(|_| CoreError::Storage(format!("invalid S3 key prefix segment '{seg}'")))?;
    }
    Ok(prefix.to_string())
}

fn is_blocked_ipv4(v4: Ipv4Addr) -> bool {
    if v4.is_loopback() || v4.is_private() {
        return false;
    }
    let [a, b, c, _d] = v4.octets();
    // Unspecified / current network 0.0.0.0/8.
    if a == 0 {
        return true;
    }
    // Link-local / Cloud IMDS 169.254.0.0/16.
    if v4.is_link_local() {
        return true;
    }
    // CGNAT 100.64.0.0/10 (includes Alibaba Cloud IMDS 100.100.100.200).
    if a == 100 && (64..=127).contains(&b) {
        return true;
    }
    // IETF protocol assignments 192.0.0.0/24.
    if a == 192 && b == 0 && c == 0 {
        return true;
    }
    // Documentation TEST-NET-1/2/3 (192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24).
    if v4.is_documentation() {
        return true;
    }
    // 6to4 Relay Anycast 192.88.99.0/24 (RFC 3068).
    if a == 192 && b == 88 && c == 99 {
        return true;
    }
    // Benchmarking 198.18.0.0/15 (RFC 2544).
    if a == 198 && (b == 18 || b == 19) {
        return true;
    }
    // Multicast 224.0.0.0/4 and reserved/broadcast 240.0.0.0/4.
    v4.is_multicast() || a >= 240
}

fn is_blocked_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return false;
            }
            if v6.is_unspecified() {
                return true;
            }
            // IPv4-mapped ::ffff:0:0/96 -> apply IPv4 classification rules.
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_ipv4(v4);
            }
            let seg = v6.segments();
            // Deprecated IPv4-compatible ::/96 (excluding :: and ::1 handled above).
            if seg[0..6] == [0, 0, 0, 0, 0, 0] {
                return true;
            }
            // IPv4-translated ::ffff:0:0:0/96 (RFC 2765).
            if seg[0..4] == [0, 0, 0, 0] && seg[4] == 0xffff && seg[5] == 0 {
                return true;
            }
            // NAT64 Well-Known 64:ff9b::/96 (RFC 6052) and Local-Use 64:ff9b:1::/48 (RFC 8215).
            if seg[0] == 0x0064
                && seg[1] == 0xff9b
                && (seg[2..6] == [0, 0, 0, 0] || seg[2] == 0x0001)
            {
                return true;
            }
            // 6to4 2002::/16 (RFC 3056).
            if seg[0] == 0x2002 {
                return true;
            }
            // Teredo 2001::/32 (RFC 4380).
            if seg[0] == 0x2001 && seg[1] == 0x0000 {
                return true;
            }
            // AWS IPv6 IMDS fd00:ec2::254.
            if v6 == AWS_IPV6_IMDS {
                return true;
            }
            // Link-local fe80::/10 and deprecated site-local fec0::/10 (RFC 3879).
            if (seg[0] & 0xffc0) == 0xfe80 || (seg[0] & 0xffc0) == 0xfec0 {
                return true;
            }
            // Discard-Only 100::/64 (RFC 6666).
            if seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 {
                return true;
            }
            // Documentation 2001:db8::/32 (RFC 3849).
            if seg[0] == 0x2001 && seg[1] == 0x0db8 {
                return true;
            }
            // Multicast ff00::/8.
            v6.is_multicast()
        }
    }
}

/// Validate an S3/MinIO endpoint URL:
/// - `http` or `https` scheme only, zero ASCII/Unicode control characters
/// - non-empty host, no userinfo, no query, no fragment, empty or `/` path only
/// - blocks cloud instance metadata hosts (`metadata.google.internal`, `*.metadata.google.internal`,
///   `metadata.goog`, `*.metadata.goog`, `instance-data`, `*.instance-data`) and SSRF/IMDS/tunneling
///   IP ranges (`0.0.0.0/8`, `169.254.0.0/16`, `100.64.0.0/10`, `::`, `::/96`, `::ffff:0:0:0/96`,
///   `64:ff9b::/96`, `64:ff9b:1::/48`, `2002::/16`, `2001::/32`, `fd00:ec2::254`, `fe80::/10`, etc.)
/// - permits internal/loopback MinIO endpoints (`127.0.0.1`, `::1`, `localhost`, RFC1918, service DNS).
pub fn validate_endpoint_url(raw: &str) -> CoreResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::Storage(
            "invalid S3 endpoint URL: control characters are disallowed".into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::Storage(
            "invalid S3 endpoint URL: control characters are disallowed".into(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|e| CoreError::Storage(format!("invalid S3 endpoint URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::Storage(
            "invalid S3 endpoint URL: scheme must be http or https".into(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::Storage(
            "invalid S3 endpoint URL: userinfo is disallowed".into(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(CoreError::Storage(
            "invalid S3 endpoint URL: query and fragment are disallowed".into(),
        ));
    }
    if !matches!(parsed.path(), "" | "/") {
        return Err(CoreError::Storage(
            "invalid S3 endpoint URL: path component is disallowed".into(),
        ));
    }
    let Some(host) = parsed.host() else {
        return Err(CoreError::Storage(
            "invalid S3 endpoint URL: missing host".into(),
        ));
    };
    match host {
        Host::Domain(domain) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower.is_empty()
                || lower == "metadata.google.internal"
                || lower.ends_with(".metadata.google.internal")
                || lower == "metadata.goog"
                || lower.ends_with(".metadata.goog")
                || lower == "instance-data"
                || lower.ends_with(".instance-data")
            {
                return Err(CoreError::Storage(format!(
                    "blocked S3 metadata endpoint host '{domain}'"
                )));
            }
            if let Ok(ip) = lower.parse::<IpAddr>() {
                if is_blocked_metadata_ip(ip) {
                    return Err(CoreError::Storage(format!(
                        "blocked S3 metadata endpoint IP '{ip}'"
                    )));
                }
            }
        }
        Host::Ipv4(v4) => {
            if is_blocked_metadata_ip(IpAddr::V4(v4)) {
                return Err(CoreError::Storage(format!(
                    "blocked S3 metadata endpoint IP '{v4}'"
                )));
            }
        }
        Host::Ipv6(v6) => {
            if is_blocked_metadata_ip(IpAddr::V6(v6)) {
                return Err(CoreError::Storage(format!(
                    "blocked S3 metadata endpoint IP '{v6}'"
                )));
            }
        }
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}
