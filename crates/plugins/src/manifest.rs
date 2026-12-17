//! Plugin package manifest parsing & verification:
//! - Native Schema v2 (`agistack-plugin.json` with `schema_version: "2.0"`)
//! - Lossless auto-lift from legacy v1 `agistack-plugin.json` and DeepSeek Harness
//!   `package.json` (`dsh.manifestVersion: 1`) into [`PluginManifestV2`]
//! - Post-install declared-entry verification and safe static UI asset reading.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agistack_runtime::{
    is_valid_plugin_id, EventHandleSpec, EventInterceptSpec, PluginAssetsSpec,
    PluginCompatibilitySpec, PluginDependencySpec, PluginManifestV2, PluginPermissionsSpec,
    PluginRuntimeKind, PluginRuntimeLimits, PluginRuntimeSpec, PluginSettingsSpec, PluginToolSpec,
    PluginUiRenderer, PluginUiSlotSpec, PluginUiSpec, PLUGIN_SCHEMA_VERSION_V2,
};
use serde::Deserialize;
use serde_json::{json, Value};

pub use crate::compat::{
    current_host_platform, semver_matches_range, CompatibilityExemption, CompatibilityReport,
    CompatibilityState, CompatibilityStore, PluginPatchOverride, ProfilePatchFile, SemVer,
    AGISTACK_PLUGIN_API_VERSION,
};

const MAX_PLUGIN_ASSET_BYTES: u64 = 2 * 1024 * 1024;
const PLUGIN_MANIFEST_FILENAME: &str = "agistack-plugin.json";

/// Disk adapters must never silently omit a declared transport.
pub fn check_package_transport(m: &PluginManifestV2) -> Result<(), String> {
    if m.routes.iter().any(|r| r.method.eq_ignore_ascii_case("WS"))
        && (m.runtime.kind != PluginRuntimeKind::WasmModule
            || agistack_runtime::scoped_api::service::service_name(m)
                .map_err(|e| e.to_string())?
                .is_none())
    {
        return Err("WebSocket requires a scoped duplex service".into());
    }
    Ok(())
}

/// Parse a plugin package directory into canonical Schema v2 [`PluginManifestV2`].
pub fn load_package_manifest(package_dir: &Path) -> Result<PluginManifestV2, String> {
    let native_path = package_dir.join(PLUGIN_MANIFEST_FILENAME);
    if native_path.is_file() {
        let raw = std::fs::read_to_string(&native_path)
            .map_err(|e| format!("read {}: {e}", native_path.display()))?;
        let value: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("parse {}: {e}", native_path.display()))?;
        // Signed declarations are exact. Auto-discovering assets or permissions
        // would widen a package beyond the publisher's signed manifest.
        if crate::agipkg::has_metadata(&value) {
            return parse_manifest_value(value);
        }
        let mut manifest = parse_manifest_value(value)?;
        normalize_manifest_defaults(package_dir, &mut manifest)?;
        return Ok(manifest);
    }

    let pkg_json_path = package_dir.join("package.json");
    if pkg_json_path.is_file() {
        let raw = std::fs::read_to_string(&pkg_json_path)
            .map_err(|e| format!("read {}: {e}", pkg_json_path.display()))?;
        let mut manifest = parse_package_json(raw.as_bytes())
            .map_err(|e| format!("parse {}: {e}", pkg_json_path.display()))?;
        normalize_manifest_defaults(package_dir, &mut manifest)?;
        return Ok(manifest);
    }

    Err(format!(
        "no agistack-plugin.json or package.json found in '{}'",
        package_dir.display()
    ))
}

/// Parse either Schema v2 JSON directly or auto-lift legacy v1 JSON into [`PluginManifestV2`].
pub fn parse_manifest_value(value: Value) -> Result<PluginManifestV2, String> {
    if value
        .get("schema_version")
        .and_then(Value::as_str)
        .is_some_and(|v| v == PLUGIN_SCHEMA_VERSION_V2)
        || value.get("runtime").and_then(Value::as_object).is_some()
    {
        let manifest: PluginManifestV2 = serde_json::from_value(value)
            .map_err(|e| format!("invalid Schema v2 manifest: {e}"))?;
        manifest.validate()?;
        return Ok(manifest);
    }

    let legacy: LegacyManifestV1 =
        serde_json::from_value(value).map_err(|e| format!("invalid legacy v1 manifest: {e}"))?;
    lift_legacy_v1(legacy)
}

#[derive(Debug, Deserialize)]
struct LegacyWasmJs {
    entry: String,
    #[serde(default)]
    tools: Vec<PluginToolSpec>,
    #[serde(default)]
    allowed_host_tools: Vec<String>,
    #[serde(default)]
    max_fuel: Option<u64>,
    #[serde(default)]
    max_wall_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct LegacyUiSlot {
    slot: String,
    id: String,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_order")]
    order: i32,
    #[serde(default)]
    badge: Option<String>,
    #[serde(default)]
    action_tab: Option<String>,
}

fn default_order() -> i32 {
    100
}

#[derive(Debug, Deserialize)]
struct LegacyManifestV1 {
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    repository: Option<String>,
    #[serde(default)]
    license: Option<String>,
    #[serde(default = "default_category")]
    category: String,
    #[serde(default)]
    keywords: Vec<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    engine_range: Option<String>,
    #[serde(default)]
    platforms: Vec<String>,
    #[serde(default = "default_true")]
    listed_by_default: bool,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    inject: Vec<String>,
    #[serde(default)]
    config_schema: Option<Value>,
    #[serde(default = "default_empty_obj")]
    default_config: Value,
    #[serde(default)]
    secret_fields: Vec<String>,
    #[serde(default)]
    wasm_js: Option<LegacyWasmJs>,
    #[serde(default)]
    mcp_servers: Vec<Value>,
    #[serde(default)]
    skills_dir: Option<String>,
    #[serde(default)]
    workflows_dir: Option<String>,
    #[serde(default)]
    rules_dir: Option<String>,
    #[serde(default)]
    patch_file: Option<String>,
    #[serde(default)]
    ui_slots: Vec<LegacyUiSlot>,
}

fn default_category() -> String {
    "extensions".to_string()
}

fn default_true() -> bool {
    true
}

fn default_empty_obj() -> Value {
    json!({})
}

fn lift_legacy_v1(v1: LegacyManifestV1) -> Result<PluginManifestV2, String> {
    let id = sanitize_plugin_id(&v1.id);
    let kind = match v1.kind.as_deref() {
        Some("wasm_js") => PluginRuntimeKind::WasmJs,
        Some("mcp") => PluginRuntimeKind::Mcp,
        Some("native_module") => PluginRuntimeKind::NativeModule,
        _ if v1.wasm_js.is_some() => PluginRuntimeKind::WasmJs,
        _ if !v1.mcp_servers.is_empty() => PluginRuntimeKind::Mcp,
        _ => PluginRuntimeKind::Declarative,
    };

    let mut required_perms = Vec::new();
    let mut handles = Vec::new();
    let mut intercepts = Vec::new();
    let mut runtime = PluginRuntimeSpec {
        bytecode_entry: None,
        kind,
        entry: None,
        tools: Vec::new(),
        allowed_host_tools: Vec::new(),
        mcp_servers: v1.mcp_servers,
        limits: PluginRuntimeLimits::default(),
    };

    if let Some(wasm) = v1.wasm_js {
        runtime.entry = Some(wasm.entry);
        runtime.allowed_host_tools = wasm.allowed_host_tools;
        runtime.limits = PluginRuntimeLimits {
            max_fuel: wasm.max_fuel,
            max_wall_ms: wasm.max_wall_ms,
            max_memory_bytes: None,
        };
        if !wasm.tools.is_empty() {
            required_perms.push("event:intercept:tools.catalog".into());
            intercepts.push(EventInterceptSpec {
                short_circuit: false,
                topic: "tools.catalog".into(),
                priority: 50,
                description: "Advertise plugin WASM tools".into(),
            });
        }
        for tool in wasm.tools {
            let topic = format!("tools.invoke.{}", tool.name);
            required_perms.push(format!("event:handle:{topic}"));
            handles.push(EventHandleSpec {
                topic,
                description: tool.description.clone(),
                input_schema: Some(tool.input_schema.clone()),
                output_schema: None,
            });
            runtime.tools.push(tool);
        }
    }

    if !runtime.mcp_servers.is_empty() {
        required_perms.push("event:request:mcp.server.*".into());
    }
    if v1.skills_dir.is_some() {
        required_perms.push("event:request:skills.*".into());
    }
    if v1.workflows_dir.is_some() {
        required_perms.push("event:request:workflows.*".into());
    }
    if v1.rules_dir.is_some() {
        required_perms.push("event:request:rules.*".into());
    }

    let mut ui_slots = Vec::new();
    for slot in v1.ui_slots {
        required_perms.push(format!("ui:slot:{}", slot.slot));
        ui_slots.push(PluginUiSlotSpec {
            slot: slot.slot,
            id: slot.id,
            title: slot.title,
            description: slot.description,
            order: slot.order,
            badge: slot.badge,
            renderer: PluginUiRenderer::Declarative,
            action_view: slot.action_tab,
            action_event: None,
            scope: Default::default(),
            entry: None,
            export_name: None,
            match_key: None,
            tab: None,
        });
    }

    let dependencies = v1
        .inject
        .into_iter()
        .filter(|dep| !dep.starts_with("seam."))
        .map(|target| PluginDependencySpec {
            target,
            version_range: None,
            optional: false,
        })
        .collect();

    let manifest = PluginManifestV2 {
        schema_version: PLUGIN_SCHEMA_VERSION_V2.to_string(),
        multi_instance: false,
        id,
        name: v1.name,
        version: v1.version,
        description: v1.description,
        author: v1.author,
        homepage: v1.homepage,
        repository: v1.repository,
        license: v1.license,
        category: v1.category,
        keywords: v1.keywords,
        listed_by_default: v1.listed_by_default,
        compatibility: PluginCompatibilitySpec {
            host_api: v1.engine_range,
            platforms: if v1.platforms.is_empty() {
                vec!["*".into()]
            } else {
                v1.platforms
            },
        },
        runtime,
        dependencies,
        provides: v1.provides,
        permissions: PluginPermissionsSpec {
            required: dedup_strings(required_perms),
            optional: Vec::new(),
            declares: Vec::new(),
        },
        events: agistack_runtime::PluginEventsSpec {
            metadata_only_topics: Vec::new(),
            publishes: Vec::new(),
            subscribes: Vec::new(),
            handles,
            intercepts,
        },
        routes: Vec::new(),
        projections: Vec::new(),
        settings: PluginSettingsSpec {
            schema: v1.config_schema,
            defaults: v1.default_config,
            secret_fields: v1.secret_fields,
            ..Default::default()
        },
        ui: PluginUiSpec {
            views: Vec::new(),
            slots: ui_slots,
            external_imports: Vec::new(),
            settings_view: None,
            commands: Vec::new(),
        },
        assets: PluginAssetsSpec {
            ui_dir: None,
            skills_dir: v1.skills_dir,
            workflows_dir: v1.workflows_dir,
            rules_dir: v1.rules_dir,
            patch_file: v1.patch_file,
        },
    };
    manifest.validate()?;
    Ok(manifest)
}

#[derive(Debug, Deserialize)]
struct DshPackageJson {
    name: String,
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    author: Option<Value>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    repository: Option<Value>,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    keywords: Vec<String>,
    #[serde(default)]
    engines: BTreeMap<String, String>,
    #[serde(default)]
    dsh: Option<DshManifestBlock>,
    #[serde(default)]
    agistack: Option<Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DshManifestBlock {
    #[serde(default)]
    manifest_version: Option<u32>,
    #[serde(default)]
    bundle: Option<DshBundleBlock>,
    #[serde(default)]
    client: Option<DshClientBlock>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DshBundleBlock {
    #[serde(default)]
    patch: Value,
    #[serde(default)]
    platforms: Vec<String>,
    #[serde(default)]
    listed_by_default: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DshClientBlock {
    #[serde(default)]
    platform: Vec<String>,
    #[serde(default)]
    inject: Vec<String>,
}

pub(crate) fn parse_package_json(raw: &[u8]) -> Result<PluginManifestV2, String> {
    let pkg: DshPackageJson = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    if let Some(dsh) = &pkg.dsh {
        if let Some(mv) = dsh.manifest_version {
            if mv != 1 {
                return Err(format!("unsupported dsh.manifestVersion {mv}; expected 1"));
            }
        }
    }
    let dsh = pkg.dsh.unwrap_or_default();
    let bundle = dsh.bundle.unwrap_or_default();
    let client = dsh.client.unwrap_or_default();
    let patches = crate::dsh_preview::patch_files(&bundle.patch)?;
    if patches.len() > 1 {
        return Err(
            "multiple DSH patches are preview-only; use plugin preview package.json".into(),
        );
    }

    let mut platforms = bundle.platforms;
    for p in client.platform {
        if !platforms.contains(&p) {
            platforms.push(p);
        }
    }
    if platforms.is_empty() {
        platforms.push("*".into());
    }

    let author = pkg.author.and_then(|v| match v {
        Value::String(s) => Some(s),
        Value::Object(map) => map.get("name").and_then(Value::as_str).map(str::to_string),
        _ => None,
    });
    let repository = pkg.repository.and_then(|v| match v {
        Value::String(s) => Some(s),
        Value::Object(map) => map.get("url").and_then(Value::as_str).map(str::to_string),
        _ => None,
    });
    let engine_range = pkg
        .engines
        .get("agistack")
        .or_else(|| pkg.engines.get("dsh"))
        .cloned();

    let id = sanitize_plugin_id(&pkg.name);
    let mut base = json!({
        "id": id,
        "name": pkg.name,
        "version": pkg.version,
        "description": pkg.description,
        "author": author,
        "homepage": pkg.homepage,
        "repository": repository,
        "license": pkg.license,
        "keywords": pkg.keywords,
        "engine_range": engine_range,
        "platforms": platforms,
        "listed_by_default": bundle.listed_by_default.unwrap_or(true),
        "inject": client.inject,
        "patch_file": patches.first(),
    });

    if let Some(Value::Object(ext)) = pkg.agistack {
        if let Some(map) = base.as_object_mut() {
            for (k, v) in ext {
                map.insert(k, v);
            }
        }
    }

    parse_manifest_value(base)
}

fn normalize_manifest_defaults(
    package_dir: &Path,
    manifest: &mut PluginManifestV2,
) -> Result<(), String> {
    if !is_valid_plugin_id(&manifest.id) {
        return Err(format!("invalid plugin id '{}'", manifest.id));
    }
    SemVer::parse(&manifest.version)?;
    manifest.validate()?;

    // Compiled guests must match the declared manifest exactly. Do not
    // implicitly publish extra asset directories from an external package.
    if manifest.runtime.kind == PluginRuntimeKind::WasmModule {
        return Ok(());
    }
    if manifest.assets.ui_dir.is_none() && package_dir.join("ui").is_dir() {
        manifest.assets.ui_dir = Some("ui".to_string());
    }
    if manifest.assets.skills_dir.is_none() && package_dir.join("skills").is_dir() {
        manifest.assets.skills_dir = Some("skills".to_string());
    }
    if manifest.assets.workflows_dir.is_none() && package_dir.join("workflows").is_dir() {
        manifest.assets.workflows_dir = Some("workflows".to_string());
    }
    if manifest.assets.rules_dir.is_none() && package_dir.join("rules").is_dir() {
        manifest.assets.rules_dir = Some("rules".to_string());
    }
    if manifest.assets.patch_file.is_none() {
        for candidate in [
            "cordis.patch.yml",
            "profile.patch.yaml",
            "plugin.patch.yaml",
        ] {
            if package_dir.join(candidate).is_file() {
                manifest.assets.patch_file = Some(candidate.to_string());
                break;
            }
        }
    }

    // Ensure auto-detected declarative asset directories have required event permissions.
    if manifest.assets.skills_dir.is_some()
        && !manifest
            .permissions
            .required
            .iter()
            .any(|p| p == "event:request:skills.*")
    {
        manifest
            .permissions
            .required
            .push("event:request:skills.*".into());
    }
    if manifest.assets.workflows_dir.is_some()
        && !manifest
            .permissions
            .required
            .iter()
            .any(|p| p == "event:request:workflows.*")
    {
        manifest
            .permissions
            .required
            .push("event:request:workflows.*".into());
    }
    if manifest.assets.rules_dir.is_some()
        && !manifest
            .permissions
            .required
            .iter()
            .any(|p| p == "event:request:rules.*")
    {
        manifest
            .permissions
            .required
            .push("event:request:rules.*".into());
    }
    if !manifest.runtime.mcp_servers.is_empty()
        && !manifest
            .permissions
            .required
            .iter()
            .any(|p| p == "event:request:mcp.server.*")
    {
        manifest
            .permissions
            .required
            .push("event:request:mcp.server.*".into());
    }

    Ok(())
}

pub fn sanitize_plugin_id(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .trim_start_matches('@')
        .replace('/', "-")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    cleaned.trim_matches('-').to_string()
}

/// Post-install declared-entry verification guarding against path traversal and missing assets.
pub fn verify_package_entries(
    package_dir: &Path,
    manifest: &PluginManifestV2,
) -> Result<(), String> {
    manifest.validate()?;
    let canonical_root = std::fs::canonicalize(package_dir)
        .map_err(|e| format!("canonicalize package dir '{}': {e}", package_dir.display()))?;

    let check_file = |rel: &str, label: &str| -> Result<PathBuf, String> {
        let resolved = safe_join(&canonical_root, rel, label)?;
        if !resolved.is_file() {
            return Err(format!(
                "declared {label} '{rel}' does not exist or is not a file"
            ));
        }
        Ok(resolved)
    };

    let check_dir = |rel: &str, label: &str| -> Result<PathBuf, String> {
        let resolved = safe_join(&canonical_root, rel, label)?;
        if !resolved.is_dir() {
            return Err(format!(
                "declared {label} '{rel}' does not exist or is not a directory"
            ));
        }
        Ok(resolved)
    };

    if matches!(
        manifest.runtime.kind,
        PluginRuntimeKind::WasmJs | PluginRuntimeKind::WasmModule
    ) {
        let entry = manifest
            .runtime
            .entry
            .as_deref()
            .ok_or_else(|| "wasm_js plugin must declare runtime.entry".to_string())?;
        check_file(entry, "runtime.entry")?;
    }
    if let Some(dir) = &manifest.assets.ui_dir {
        check_dir(dir, "assets.ui_dir")?;
    }
    if let Some(dir) = &manifest.assets.skills_dir {
        check_dir(dir, "assets.skills_dir")?;
    }
    if let Some(dir) = &manifest.assets.workflows_dir {
        check_dir(dir, "assets.workflows_dir")?;
    }
    if let Some(dir) = &manifest.assets.rules_dir {
        check_dir(dir, "assets.rules_dir")?;
    }
    if let Some(file) = &manifest.assets.patch_file {
        check_file(file, "assets.patch_file")?;
    }
    for view in &manifest.ui.views {
        if view.renderer == PluginUiRenderer::SandboxIframe {
            let entry = view
                .entry
                .as_deref()
                .ok_or_else(|| format!("sandbox_iframe view '{}' requires entry path", view.id))?;
            check_file(entry, "ui.views[].entry")?;
        } else if view.renderer == PluginUiRenderer::ClientModule {
            if let Some(entry) = view.entry.as_deref() {
                check_file(entry, "ui.views[].entry")?;
            }
        }
    }
    for slot in &manifest.ui.slots {
        if let Some(entry) = &slot.entry {
            check_file(entry, "ui.slots[].entry")?;
        }
    }
    if let Some(sv) = &manifest.ui.settings_view {
        if sv.renderer == PluginUiRenderer::SandboxIframe {
            let entry = sv
                .entry
                .as_deref()
                .ok_or_else(|| "sandbox_iframe settings_view requires entry path".to_string())?;
            check_file(entry, "ui.settings_view.entry")?;
        } else if sv.renderer == PluginUiRenderer::ClientModule {
            if let Some(entry) = sv.entry.as_deref() {
                check_file(entry, "ui.settings_view.entry")?;
            }
        }
    }
    Ok(())
}

/// Read a static UI asset file from a plugin package with strict containment & MIME detection.
///
/// Always blocks serving `agistack-plugin.json` and the plugin's backend server
/// entrypoint (`runtime.entry`) unless explicitly declared as a UI view entry.
pub fn read_package_asset(package_dir: &Path, rel_path: &str) -> Result<(String, Vec<u8>), String> {
    let canonical_root =
        std::fs::canonicalize(package_dir).map_err(|e| format!("canonicalize package dir: {e}"))?;
    let trimmed = rel_path.trim_start_matches('/');
    let resolved = safe_join(&canonical_root, trimmed, "plugin asset")?;
    if resolved == canonical_root.join(PLUGIN_MANIFEST_FILENAME) {
        return Err(format!(
            "asset '{trimmed}' is a protected plugin manifest file"
        ));
    }
    if let Ok(manifest) = load_package_manifest(&canonical_root) {
        if let Some(server_entry) = manifest.runtime.entry.as_deref() {
            let server_rel = server_entry.trim_start_matches('/');
            if let Ok(canonical_server) =
                safe_join(&canonical_root, server_rel, "plugin runtime entry")
            {
                if resolved == canonical_server
                    && !is_declared_ui_entry(&canonical_root, &manifest, &resolved)
                {
                    return Err(format!(
                        "asset '{trimmed}' is a protected plugin runtime entry"
                    ));
                }
            }
        }
    }
    let meta = std::fs::metadata(&resolved).map_err(|e| format!("stat asset '{trimmed}': {e}"))?;
    if !meta.is_file() {
        return Err(format!("asset '{trimmed}' is not a file"));
    }
    if meta.len() > MAX_PLUGIN_ASSET_BYTES {
        return Err(format!("asset '{trimmed}' exceeds 2 MiB limit"));
    }
    let bytes = std::fs::read(&resolved).map_err(|e| format!("read asset '{trimmed}': {e}"))?;
    let mime = guess_mime(&resolved);
    Ok((mime.to_string(), bytes))
}

fn is_declared_ui_entry(canonical_root: &Path, manifest: &PluginManifestV2, target: &Path) -> bool {
    let view_matches = |entry: Option<&str>| {
        entry
            .map(|e| e.trim_start_matches('/'))
            .and_then(|rel| safe_join(canonical_root, rel, "ui entry").ok())
            .is_some_and(|p| p == target)
    };
    manifest
        .ui
        .views
        .iter()
        .any(|v| view_matches(v.entry.as_deref()))
        || manifest
            .ui
            .settings_view
            .as_ref()
            .is_some_and(|sv| view_matches(sv.entry.as_deref()))
}

fn guess_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("webp") => "image/webp",
        Some("map") => "application/json; charset=utf-8",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

pub(crate) fn safe_join(canonical_root: &Path, rel: &str, label: &str) -> Result<PathBuf, String> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
        return Err(format!(
            "declared {label} '{rel}' must be a relative path inside the package"
        ));
    }
    let candidate = canonical_root.join(rel);
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|_| format!("declared {label} '{rel}' not found inside package"))?;
    if !canonical.starts_with(canonical_root) {
        return Err(format!(
            "declared {label} '{rel}' escapes the plugin package root"
        ));
    }
    Ok(canonical)
}

fn dedup_strings(items: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
