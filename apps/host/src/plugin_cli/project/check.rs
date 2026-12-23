//! Static checks do not infer grants or amend the source declarations.
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

use agistack_runtime::{permission_matches, PluginManifestV2, PluginRuntimeKind, PluginUiRenderer};
use serde_json::Value;

use super::{io, read, visit, MANIFEST};

const SCHEMA: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../schemas/agistack-plugin.schema.json"
));

#[cfg(test)]
pub(super) fn source(
    dir: &Path,
    strict: bool,
    enforce_version_parity: bool,
) -> Result<PluginManifestV2, String> {
    source_with_contracts(dir, strict, enforce_version_parity).map(|(manifest, _)| manifest)
}

pub(super) fn source_with_contracts(
    dir: &Path,
    strict: bool,
    enforce_version_parity: bool,
) -> Result<(PluginManifestV2, agistack_runtime::CompatibilityContracts), String> {
    static VALIDATOR: LazyLock<Result<jsonschema::Validator, String>> = LazyLock::new(|| {
        let schema: Value = serde_json::from_str(SCHEMA).map_err(io)?;
        jsonschema::draft202012::new(&schema).map_err(io)
    });
    let text = String::from_utf8(read(&dir.join(MANIFEST))?).map_err(io)?;
    let data: Value =
        toml::from_str(&text).map_err(|e| format!("invalid {MANIFEST}: {}", e.message()))?;
    if data.get("artifact_hashes").is_some() || data.get("sdk_api_version").is_some() {
        return Err("the packager owns artifact_hashes and sdk_api_version".into());
    }
    VALIDATOR
        .as_ref()
        .map_err(Clone::clone)?
        .validate(&data)
        .map_err(|e| {
            format!(
                "manifest schema mismatch at {} ({})",
                e.instance_path, e.schema_path
            )
        })?;
    let contracts = agistack_runtime::CompatibilityContracts::from_manifest_value(&data)?;
    let manifest = agistack_plugins::parse_manifest_value(data)?.into_wasm_module();
    if !manifest.supports_portable_runtime() {
        return Err("standalone builds require a Schema 2.1+ source manifest".into());
    }
    let entry = match manifest.runtime.kind {
        PluginRuntimeKind::WasmJs => Some("backend/entry.mjs"),
        PluginRuntimeKind::WasmModule => Some("backend/plugin.wasm"),
        _ => None,
    };
    if entry != manifest.runtime.entry.as_deref() {
        return Err(format!("unexpected runtime.entry, expected {entry:?}"));
    }
    if manifest
        .assets
        .ui_dir
        .as_deref()
        .is_some_and(|path| path != "ui")
    {
        return Err("standalone UI builds require assets.ui_dir = ui".into());
    }
    agistack_plugins::manifest::check_package_transport(&manifest)?;
    permissions(&manifest, strict)?;
    if enforce_version_parity {
        check_version_parity(dir, &manifest.version)?;
    }
    Ok((manifest, contracts))
}

fn check_version_parity(dir: &Path, manifest_version: &str) -> Result<(), String> {
    let ui_pkg = dir.join("ui/package.json");
    if ui_pkg.is_file() {
        let val: Value = serde_json::from_slice(&read(&ui_pkg)?).map_err(io)?;
        if let Some(ui_ver) = val.get("version").and_then(Value::as_str) {
            if ui_ver.trim() != manifest_version.trim() {
                return Err(format!(
                    "cross-layer version skew: ui/package.json version '{}' mismatches manifest version '{}'",
                    ui_ver, manifest_version
                ));
            }
        }
    }
    let backend_cargo = dir.join("backend/Cargo.toml");
    if backend_cargo.is_file() {
        let raw = String::from_utf8(read(&backend_cargo)?).map_err(io)?;
        if let Ok(parsed) = toml::from_str::<Value>(&raw) {
            if let Some(cargo_ver) = parsed
                .get("package")
                .and_then(|p| p.get("version"))
                .and_then(Value::as_str)
            {
                if cargo_ver.trim() != manifest_version.trim() {
                    return Err(format!(
                        "cross-layer version skew: backend/Cargo.toml version '{}' mismatches manifest version '{}'",
                        cargo_ver, manifest_version
                    ));
                }
            }
        }
    }
    Ok(())
}

fn permissions(m: &PluginManifestV2, strict: bool) -> Result<(), String> {
    let mut needed = BTreeSet::new();
    let mut routes = BTreeSet::new();
    for route in &m.routes {
        if !routes.insert((&route.method, &route.path)) {
            return Err(format!("duplicate route {} {}", route.method, route.path));
        }
        needed.insert(format!("route:register:{}", route.path));
    }
    for view in m.ui.views.iter().chain(&m.ui.settings_view) {
        needed.insert("ui:view".to_owned());
        if view.renderer == PluginUiRenderer::ClientModule {
            if view.entry.is_none() {
                return Err("standalone client_module views require an entry".into());
            }
            needed.insert("ui:client_module".to_owned());
        }
    }
    for slot in &m.ui.slots {
        needed.insert(format!("ui:slot:{}", slot.slot));
        if slot.renderer == PluginUiRenderer::ClientModule {
            needed.insert("ui:client_module".to_owned());
        }
    }
    for e in &m.events.publishes {
        needed.insert(format!("event:publish:{}", e.topic));
    }
    for e in &m.events.subscribes {
        needed.insert(format!("event:subscribe:{}", e.topic));
    }
    for e in &m.events.handles {
        needed.insert(format!("event:handle:{}", e.topic));
    }
    for e in &m.events.intercepts {
        needed.insert(format!("event:intercept:{}", e.topic));
    }
    for tool in &m.runtime.tools {
        needed.insert("event:intercept:tools.catalog".into());
        needed.insert(format!("event:handle:tools.invoke.{}", tool.name));
    }
    // The program executor calls a fresh, single-invocation topic supplied by
    // the tool pipeline. It never needs a wildcard over tools.invoke.
    if needed.contains("event:handle:tools.invoke.run_code")
        && m.permissions
            .required
            .iter()
            .any(|g| g == "event:request:host.service.ptc-wasm")
    {
        needed.insert("event:request:ptc.callback.*".into());
    }
    if !m.runtime.mcp_servers.is_empty() {
        needed.insert("event:request:mcp.server.connect".into());
        needed.insert("event:request:mcp.server.disconnect".into());
    }
    for (name, dir) in [
        ("skills", &m.assets.skills_dir),
        ("rules", &m.assets.rules_dir),
        ("workflows", &m.assets.workflows_dir),
    ] {
        if dir.is_some() {
            needed.insert(format!("event:request:{name}.*"));
        }
    }
    let mut grants = BTreeSet::new();
    for grant in m.permissions.required.iter().chain(&m.permissions.optional) {
        if grant.trim().is_empty() || !grants.insert(grant) {
            return Err("duplicate or empty permission".into());
        }
        if strict {
            let broad = grant.contains('*') && !needed.contains(grant);
            let nominal = grant.starts_with("route:register:")
                || grant.starts_with("ui:slot:")
                || [
                    "event:publish:",
                    "event:subscribe:",
                    "event:intercept:",
                    "event:handle:",
                ]
                .iter()
                .any(|prefix| grant.starts_with(prefix));
            if broad || (nominal && !needed.contains(grant)) {
                return Err(format!("overbroad or unused permission: {grant}"));
            }
        }
    }
    for permission in needed {
        if !grants
            .iter()
            .any(|grant| permission_matches(grant, &permission))
        {
            return Err(format!("missing permission: {permission}"));
        }
    }
    Ok(())
}

pub(super) fn locales(stage: &Path, strict: bool) -> Result<(), String> {
    let dir = stage.join("locale");
    if !dir.exists() && !strict {
        return Ok(());
    }
    if strict && (!dir.join("en.json").is_file() || !dir.join("zh-CN.json").is_file()) {
        return Err("strict locale validation requires en.json and zh-CN.json".into());
    }
    let mut reference = None;
    visit(&dir, &dir, &mut |path, key| {
        if !key.ends_with(".json") || key.contains('/') {
            return Err(format!("invalid locale path {key}"));
        }
        let value: Value = serde_json::from_slice(&read(path)?).map_err(io)?;
        for name in ["title", "description"] {
            if value["meta"][name]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
            {
                return Err(format!("missing locale {key} meta.{name}"));
            }
        }
        if let Some(target) = value["meta"].get("detail") {
            let file = target.as_str().unwrap_or_default();
            if !file.starts_with("docs/")
                || file.contains("..")
                || file.contains('\\')
                || !stage.join(file).is_file()
            {
                return Err(format!("invalid locale detail path in {key}"));
            }
        }
        let mut keys = BTreeSet::new();
        collect(&value["ui"], "", &mut keys)?;
        if strict && reference.get_or_insert_with(|| keys.clone()) != &keys {
            return Err(format!("inconsistent ui translations in {key}"));
        }
        Ok(())
    })
}

fn collect(value: &Value, prefix: &str, keys: &mut BTreeSet<String>) -> Result<(), String> {
    for (key, v) in value.as_object().ok_or("expected locale ui object")? {
        let name = format!("{prefix}.{key}");
        if v.is_object() {
            collect(v, &name, keys)?;
        } else if v.as_str().is_none_or(|s| s.trim().is_empty()) || !keys.insert(name) {
            return Err("empty, invalid or duplicate translation".into());
        }
    }
    Ok(())
}
