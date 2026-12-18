use agistack_runtime::{PluginManifestV2, PluginRuntimeKind};

/// Disk adapters must never silently omit a declared transport.
pub fn check_package_transport(m: &PluginManifestV2) -> Result<(), String> {
    // The registered adapter must opt in as well. Preflight checks its
    // authority contract and the compiler checks the guest policy export.
    agistack_runtime::scoped_api::service::service_name(m).map_err(|e| e.to_string())?;
    crate::program::check_transport(m)?;
    if m.runtime.parallel
        && (!matches!(
            m.runtime.kind,
            PluginRuntimeKind::WasmModule | PluginRuntimeKind::Declarative | PluginRuntimeKind::Mcp
        ) || (m.runtime.kind != PluginRuntimeKind::Mcp && !m.runtime.mcp_servers.is_empty())
            || m.assets.patch_file.is_some()
            || m.assets.workflows_dir.is_some()
            || (m.runtime.kind != PluginRuntimeKind::Declarative
                && (m.assets.skills_dir.is_some() || m.assets.rules_dir.is_some())))
    {
        return Err("unsupported parallel runtime or startup effects".into());
    }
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
