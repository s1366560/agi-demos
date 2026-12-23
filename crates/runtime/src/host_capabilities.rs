//! Independent service contract versioning, canonical authorization contract
//! fingerprints, compatibility constraints, and Host capability snapshots
//! (`wasm32-clean`).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::manifest::{PluginManifestV2, PLUGIN_SCHEMA_VERSION_V2_2};

const PERM_UI_NOTIFY: &str = "ui:notify";

/// Optional host-side compatibility declarations carried under
/// `[compatibility]` in `agistack-plugin.toml` / `agistack-plugin.json`.
///
/// Stored separately from `agistack_plugin_abi::PluginCompatibilitySpec` so
/// compiled `wasm_module` guests retain byte-identical ABI layout while hosts,
/// CLI packagers, and market indexers enforce the full contract schema.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatibilityContracts {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub service_contracts: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_capabilities: Vec<String>,
}

impl CompatibilityContracts {
    pub fn is_empty(&self) -> bool {
        self.service_contracts.is_empty()
            && self.profiles.is_empty()
            && self.required_capabilities.is_empty()
    }

    /// Parse and validate optional contract fields from a raw manifest JSON value.
    pub fn from_manifest_value(value: &Value) -> Result<Self, String> {
        let Some(compat) = value.get("compatibility") else {
            return Ok(Self::default());
        };
        let Some(obj) = compat.as_object() else {
            return Err("compatibility must be an object".into());
        };
        let mut contracts = Self::default();
        if let Some(raw_services) = obj.get("service_contracts") {
            let map = raw_services
                .as_object()
                .ok_or("compatibility.service_contracts must be an object")?;
            for (service, req) in map {
                let range = req.as_str().ok_or_else(|| {
                    format!("compatibility.service_contracts['{service}'] must be a string")
                })?;
                contracts
                    .service_contracts
                    .insert(service.clone(), range.to_owned());
            }
        }
        if let Some(raw_profiles) = obj.get("profiles") {
            let arr = raw_profiles
                .as_array()
                .ok_or("compatibility.profiles must be an array")?;
            for item in arr {
                let profile = item
                    .as_str()
                    .ok_or("compatibility.profiles entries must be strings")?;
                contracts.profiles.push(profile.to_owned());
            }
        }
        if let Some(raw_caps) = obj.get("required_capabilities") {
            let arr = raw_caps
                .as_array()
                .ok_or("compatibility.required_capabilities must be an array")?;
            for item in arr {
                let cap = item
                    .as_str()
                    .ok_or("compatibility.required_capabilities entries must be strings")?;
                contracts.required_capabilities.push(cap.to_owned());
            }
        }
        contracts.validate()?;
        Ok(contracts)
    }

    /// Merge non-empty contract fields into `value["compatibility"]`.
    /// When empty, leaves `value` byte-for-byte untouched.
    pub fn merge_into_manifest_value(&self, value: &mut Value) {
        if self.is_empty() {
            return;
        }
        let Some(root) = value.as_object_mut() else {
            return;
        };
        let compat = root.entry("compatibility").or_insert_with(|| json!({}));
        let Some(obj) = compat.as_object_mut() else {
            return;
        };
        if !self.service_contracts.is_empty() {
            obj.insert(
                "service_contracts".into(),
                serde_json::to_value(&self.service_contracts).unwrap_or(Value::Null),
            );
        }
        if !self.profiles.is_empty() {
            obj.insert("profiles".into(), json!(self.profiles));
        }
        if !self.required_capabilities.is_empty() {
            obj.insert(
                "required_capabilities".into(),
                json!(self.required_capabilities),
            );
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        for (service, range) in &self.service_contracts {
            if !is_valid_service_name(service) {
                return Err(format!(
                    "invalid compatibility.service_contracts key '{service}'"
                ));
            }
            validate_semver_range(range).map_err(|reason| {
                format!(
                    "invalid compatibility.service_contracts['{service}'] range '{range}': {reason}"
                )
            })?;
        }
        let mut seen_profiles = BTreeSet::new();
        for profile in &self.profiles {
            if !matches!(
                profile.as_str(),
                "*" | "desktop" | "cloud" | "headless" | "acp"
            ) {
                return Err(format!(
                    "invalid compatibility.profiles entry '{profile}', expected '*', 'desktop', 'cloud', 'headless' or 'acp'"
                ));
            }
            if !seen_profiles.insert(profile.as_str()) {
                return Err(format!(
                    "duplicate compatibility.profiles entry '{profile}'"
                ));
            }
        }
        let mut seen_caps = BTreeSet::new();
        for cap in &self.required_capabilities {
            if !is_valid_capability_name(cap) {
                return Err(format!(
                    "invalid compatibility.required_capabilities entry '{cap}'"
                ));
            }
            if !seen_caps.insert(cap.as_str()) {
                return Err(format!(
                    "duplicate compatibility.required_capabilities entry '{cap}'"
                ));
            }
        }
        Ok(())
    }

    /// Returns `true` when `profile` is permitted by this declaration.
    pub fn allows_profile(&self, profile: &str) -> bool {
        if self.profiles.is_empty() {
            return true;
        }
        self.profiles
            .iter()
            .any(|allowed| allowed == "*" || allowed.eq_ignore_ascii_case(profile))
    }
}

/// Serializable summary of a single Host-supported service contract revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceContractSummary {
    pub service: String,
    pub contract_version: String,
    pub fingerprint: String,
    pub parallel: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_versions: Vec<String>,
}

/// Full runtime service contract revision bound to an authorization template.
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceContractSpec {
    pub service: String,
    pub contract_version: String,
    pub fingerprint: String,
    pub parallel: bool,
    pub manifest: PluginManifestV2,
    /// Optional exact pre-contract plugin base versions allowed when a legacy
    /// package omits `compatibility.service_contracts`. Empty permits any
    /// version whose canonical surface matches `manifest`.
    pub legacy_versions: Vec<String>,
}

impl ServiceContractSpec {
    /// Construct a contract revision from an authorization manifest template,
    /// computing its canonical SHA-256 fingerprint automatically.
    pub fn from_manifest(
        service: impl Into<String>,
        contract_version: impl Into<String>,
        manifest: PluginManifestV2,
    ) -> Self {
        let fingerprint = authorization_contract_fingerprint(&manifest);
        let parallel = manifest.runtime.parallel;
        Self {
            service: service.into(),
            contract_version: contract_version.into(),
            fingerprint,
            parallel,
            manifest,
            legacy_versions: Vec::new(),
        }
    }

    /// Restrict undeclared pre-contract fallback for this revision to exact
    /// historical release base versions while leaving explicit
    /// `compatibility.service_contracts` matching version-independent.
    pub fn with_legacy_versions(
        mut self,
        versions: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.legacy_versions = versions.into_iter().map(Into::into).collect();
        self
    }

    pub fn summary(&self) -> ServiceContractSummary {
        ServiceContractSummary {
            service: self.service.clone(),
            contract_version: self.contract_version.clone(),
            fingerprint: self.fingerprint.clone(),
            parallel: self.parallel,
            legacy_versions: self.legacy_versions.clone(),
        }
    }
}

/// Authoritative snapshot of what a running or released Host binary supports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCapabilitiesSnapshot {
    pub host_version: String,
    pub host_api: String,
    pub max_schema_version: String,
    pub profile: String,
    pub os_arch: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub service_contracts: BTreeMap<String, Vec<ServiceContractSummary>>,
}

impl HostCapabilitiesSnapshot {
    pub fn new(
        host_version: impl Into<String>,
        host_api: impl Into<String>,
        profile: impl Into<String>,
        os_arch: impl Into<String>,
        capabilities: Vec<String>,
        service_contracts: BTreeMap<String, Vec<ServiceContractSummary>>,
    ) -> Self {
        Self {
            host_version: host_version.into(),
            host_api: host_api.into(),
            max_schema_version: PLUGIN_SCHEMA_VERSION_V2_2.to_owned(),
            profile: profile.into(),
            os_arch: os_arch.into(),
            capabilities,
            service_contracts,
        }
    }
}

fn canonical_routes(manifest: &PluginManifestV2) -> Vec<Value> {
    manifest
        .routes
        .iter()
        .map(|r| {
            json!({
                "auth": r.auth,
                "method": r.method,
                "path": r.path,
                "permission": r.permission,
                "request_schema": r.request_schema,
                "response_mode": r.response_mode,
                "response_schema": r.response_schema,
            })
        })
        .collect()
}

fn canonical_events(manifest: &PluginManifestV2) -> Value {
    let publishes: Vec<Value> = manifest
        .events
        .publishes
        .iter()
        .map(|e| {
            json!({
                "client_visible": e.client_visible,
                "mode": e.mode,
                "payload_schema": e.payload_schema,
                "topic": e.topic,
            })
        })
        .collect();
    let subscribes: Vec<Value> = manifest
        .events
        .subscribes
        .iter()
        .map(|e| json!({ "topic": e.topic }))
        .collect();
    let handles: Vec<Value> = manifest
        .events
        .handles
        .iter()
        .map(|e| {
            json!({
                "input_schema": e.input_schema,
                "output_schema": e.output_schema,
                "topic": e.topic,
            })
        })
        .collect();
    let intercepts: Vec<Value> = manifest
        .events
        .intercepts
        .iter()
        .map(|e| {
            json!({
                "priority": e.priority,
                "short_circuit": e.short_circuit,
                "topic": e.topic,
            })
        })
        .collect();
    json!({
        "handles": handles,
        "intercepts": intercepts,
        "metadata_only_topics": manifest.events.metadata_only_topics,
        "publishes": publishes,
        "subscribes": subscribes,
    })
}

fn canonical_tools(manifest: &PluginManifestV2) -> Vec<Value> {
    manifest
        .runtime
        .tools
        .iter()
        .map(|t| {
            json!({
                "elevated": t.elevated,
                "input_schema": t.input_schema,
                "mutating": t.mutating,
                "name": t.name,
                "read_only": t.read_only,
            })
        })
        .collect()
}

/// Compare two manifests on their canonical non-descriptive authorization
/// surface (routes, events, tools, host tools, MCP servers, dependencies,
/// provides, multi_instance, and settings schema/secrets/scope).
pub(crate) fn canonical_non_permission_surface_eq(
    manifest: &PluginManifestV2,
    expected: &PluginManifestV2,
) -> bool {
    canonical_routes(manifest) == canonical_routes(expected)
        && canonical_events(manifest) == canonical_events(expected)
        && canonical_tools(manifest) == canonical_tools(expected)
        && manifest.runtime.allowed_host_tools == expected.runtime.allowed_host_tools
        && manifest.runtime.mcp_servers == expected.runtime.mcp_servers
        && manifest.dependencies == expected.dependencies
        && manifest.provides == expected.provides
        && manifest.multi_instance == expected.multi_instance
        && manifest.settings.schema == expected.settings.schema
        && manifest.settings.patch_fields == expected.settings.patch_fields
        && manifest.settings.effective_secret_fields()
            == expected.settings.effective_secret_fields()
        && manifest.settings.scope == expected.settings.scope
}

/// Compute the deterministic `sha256:<64-hex>` canonical authorization contract
/// fingerprint for a plugin manifest.
///
/// Covers all security- and protocol-bearing fields (`id`, `runtime`, `routes`,
/// backend `permissions`, `events`, `tools`, `allowed_host_tools`,
/// `mcp_servers`, `dependencies`, `provides`, `multi_instance`, `settings`
/// schema/secrets/scope/patch_fields) while excluding purely cosmetic metadata
/// (`version`, `name`, `description`, `ui`, `assets`, `settings.defaults`,
/// human descriptions, and optional `ui:notify`).
pub fn authorization_contract_fingerprint(manifest: &PluginManifestV2) -> String {
    let optional_backend: Vec<&str> = manifest
        .permissions
        .optional
        .iter()
        .map(String::as_str)
        .filter(|perm| *perm != PERM_UI_NOTIFY)
        .collect();

    let declares: Vec<Value> = manifest
        .permissions
        .declares
        .iter()
        .map(|d| {
            json!({
                "default_roles": d.default_roles,
                "id": d.id,
            })
        })
        .collect();

    let envelope = json!({
        "allowed_host_tools": manifest.runtime.allowed_host_tools,
        "dependencies": manifest.dependencies,
        "events": canonical_events(manifest),
        "fingerprint_version": 1,
        "id": manifest.id,
        "mcp_servers": manifest.runtime.mcp_servers,
        "multi_instance": manifest.multi_instance,
        "permissions": {
            "declares": declares,
            "optional_backend": optional_backend,
            "required": manifest.permissions.required,
        },
        "provides": manifest.provides,
        "routes": canonical_routes(manifest),
        "runtime": {
            "activation": manifest.runtime.activation,
            "execution": manifest.runtime.execution,
            "kind": manifest.runtime.kind,
            "parallel": manifest.runtime.parallel,
        },
        "settings": {
            "patch_fields": manifest.settings.patch_fields,
            "schema": manifest.settings.schema,
            "scope": manifest.settings.scope,
            "secret_fields": manifest.settings.effective_secret_fields(),
        },
        "tools": canonical_tools(manifest),
    });

    let canonical = canonical_json(&envelope);
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Deterministic compact JSON serializer with recursively sorted object keys.
fn canonical_json(value: &Value) -> String {
    let mut buf = String::new();
    write_canonical_json(value, &mut buf);
    buf
}

fn write_canonical_json(value: &Value, buf: &mut String) {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            buf.push_str(&serde_json::to_string(value).unwrap_or_else(|_| "null".into()));
        }
        Value::Array(items) => {
            buf.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    buf.push(',');
                }
                write_canonical_json(item, buf);
            }
            buf.push(']');
        }
        Value::Object(map) => {
            buf.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (idx, key) in keys.iter().enumerate() {
                if idx > 0 {
                    buf.push(',');
                }
                buf.push_str(&serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into()));
                buf.push(':');
                write_canonical_json(&map[*key], buf);
            }
            buf.push('}');
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemVer {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<String>,
}

impl ParsedSemVer {
    fn parse(raw: &str) -> Result<Self, String> {
        Self::parse_partial(raw).map(|(v, _)| v)
    }

    fn parse_partial(raw: &str) -> Result<(Self, u8), String> {
        let trimmed = raw.trim().trim_start_matches('v');
        if trimmed.is_empty() {
            return Err("empty version".into());
        }
        let no_build = trimmed.split('+').next().unwrap_or(trimmed);
        let (core, pre) = match no_build.split_once('-') {
            Some((c, p)) => {
                if p.is_empty()
                    || p.split('.').any(|ident| {
                        ident.is_empty()
                            || !ident
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    })
                {
                    return Err(format!("invalid prerelease in '{raw}'"));
                }
                (c, Some(p.to_owned()))
            }
            None => (no_build, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        if parts.is_empty()
            || parts.len() > 3
            || (parts.len() < 3 && pre.is_some())
            || parts
                .iter()
                .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(format!("invalid semver '{raw}'"));
        }
        let major = parts[0]
            .parse::<u64>()
            .map_err(|_| format!("invalid semver major in '{raw}'"))?;
        let minor = if parts.len() >= 2 {
            parts[1]
                .parse::<u64>()
                .map_err(|_| format!("invalid semver minor in '{raw}'"))?
        } else {
            0
        };
        let patch = if parts.len() == 3 {
            parts[2]
                .parse::<u64>()
                .map_err(|_| format!("invalid semver patch in '{raw}'"))?
        } else {
            0
        };
        Ok((
            Self {
                major,
                minor,
                patch,
                pre,
            },
            parts.len() as u8,
        ))
    }
}

fn cmp_prerelease(a: &str, b: &str) -> Ordering {
    let mut ai = a.split('.');
    let mut bi = b.split('.');
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(pa), Some(pb)) => {
                let ord = match (pa.parse::<u64>(), pb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => pa.cmp(pb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

impl Ord for ParsedSemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => cmp_prerelease(a, b),
            })
    }
}

impl PartialOrd for ParsedSemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Evaluate npm/Cargo-style SemVer ranges (`^`, `~`, `>=`, `<=`, `>`, `<`, `=`,
/// `*`, space/comma AND clauses, `||` OR clauses) for independent contract
/// versions (pure Rust, `wasm32-clean`).
pub fn contract_version_satisfies(version: &str, range: &str) -> Result<bool, String> {
    let ver = ParsedSemVer::parse(version)?;
    let trimmed = range.trim();
    if trimmed.is_empty() {
        return Err("contract range must not be empty".into());
    }
    if trimmed == "*" {
        return Ok(ver.pre.is_none());
    }
    let mut has_clause = false;
    let mut matched_any = false;
    for or_clause in trimmed.split("||") {
        let clause = or_clause.trim();
        if clause.is_empty() {
            return Err(format!("empty OR clause in range '{range}'"));
        }
        has_clause = true;
        let mut all_ok = true;
        let mut has_token = false;
        let mut prerelease_opted_in = ver.pre.is_none();
        for token in clause
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|t| !t.is_empty())
        {
            has_token = true;
            let (matched, opt_in) = matches_comparator(&ver, token)?;
            if opt_in {
                prerelease_opted_in = true;
            }
            if !matched {
                all_ok = false;
            }
        }
        if !has_token {
            return Err(format!("empty comparator in range '{range}'"));
        }
        if all_ok && prerelease_opted_in {
            matched_any = true;
        }
    }
    if !has_clause {
        return Err(format!("empty range '{range}'"));
    }
    Ok(matched_any)
}

fn validate_semver_range(range: &str) -> Result<(), String> {
    contract_version_satisfies("0.0.0", range).map(|_| ())
}

fn same_core_prerelease(ver: &ParsedSemVer, base: &ParsedSemVer) -> bool {
    base.pre.is_some()
        && ver.major == base.major
        && ver.minor == base.minor
        && ver.patch == base.patch
}

fn next_bound(base: &ParsedSemVer, precision: u8) -> Result<ParsedSemVer, String> {
    let (major, minor, patch) = match precision {
        1 => (
            base.major.checked_add(1).ok_or("semver major overflow")?,
            0,
            0,
        ),
        2 => (
            base.major,
            base.minor.checked_add(1).ok_or("semver minor overflow")?,
            0,
        ),
        _ => (
            base.major,
            base.minor,
            base.patch.checked_add(1).ok_or("semver patch overflow")?,
        ),
    };
    Ok(ParsedSemVer {
        major,
        minor,
        patch,
        pre: None,
    })
}

fn below_core(ver: &ParsedSemVer, bound: &ParsedSemVer) -> bool {
    (ver.major, ver.minor, ver.patch) < (bound.major, bound.minor, bound.patch)
}

fn matches_comparator(ver: &ParsedSemVer, comp: &str) -> Result<(bool, bool), String> {
    if matches!(comp, "*" | "x" | "X") {
        return Ok((true, false));
    }
    if let Some(rest) = comp.strip_prefix(">=") {
        let (base, _) = ParsedSemVer::parse_partial(rest)?;
        return Ok((ver >= &base, same_core_prerelease(ver, &base)));
    }
    if let Some(rest) = comp.strip_prefix("<=") {
        let (base, prec) = ParsedSemVer::parse_partial(rest)?;
        let ok = if prec < 3 {
            below_core(ver, &next_bound(&base, prec)?)
        } else {
            ver <= &base
        };
        return Ok((ok, same_core_prerelease(ver, &base)));
    }
    if let Some(rest) = comp.strip_prefix('>') {
        let (base, prec) = ParsedSemVer::parse_partial(rest)?;
        let ok = if prec < 3 {
            ver >= &next_bound(&base, prec)?
        } else {
            ver > &base
        };
        return Ok((ok, same_core_prerelease(ver, &base)));
    }
    if let Some(rest) = comp.strip_prefix('<') {
        let (base, prec) = ParsedSemVer::parse_partial(rest)?;
        let ok = if prec < 3 {
            below_core(ver, &base)
        } else {
            ver < &base
        };
        return Ok((ok, same_core_prerelease(ver, &base)));
    }
    if let Some(rest) = comp.strip_prefix('^') {
        let (base, prec) = ParsedSemVer::parse_partial(rest)?;
        let upper_prec = if base.major > 0 || prec == 1 {
            1
        } else if base.minor > 0 || prec == 2 {
            2
        } else {
            3
        };
        let upper = next_bound(&base, upper_prec)?;
        return Ok((
            ver >= &base && below_core(ver, &upper),
            same_core_prerelease(ver, &base),
        ));
    }
    if let Some(rest) = comp.strip_prefix('~') {
        let (base, prec) = ParsedSemVer::parse_partial(rest)?;
        let upper_prec = if prec == 1 { 1 } else { 2 };
        let upper = next_bound(&base, upper_prec)?;
        return Ok((
            ver >= &base && below_core(ver, &upper),
            same_core_prerelease(ver, &base),
        ));
    }
    let rest = comp.strip_prefix('=').unwrap_or(comp);
    let (base, prec) = ParsedSemVer::parse_partial(rest)?;
    let ok = if prec < 3 {
        let upper = next_bound(&base, prec)?;
        ver >= &base && below_core(ver, &upper)
    } else {
        ver == &base
    };
    Ok((ok, same_core_prerelease(ver, &base)))
}

fn is_valid_token(name: &str, max_len: usize, allow_colon: bool) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= max_len
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(*b, b'.' | b'_' | b'-')
                || (allow_colon && *b == b':')
        })
}

fn is_valid_service_name(name: &str) -> bool {
    is_valid_token(name, 64, false)
}

fn is_valid_capability_name(name: &str) -> bool {
    is_valid_token(name, 128, true)
}
