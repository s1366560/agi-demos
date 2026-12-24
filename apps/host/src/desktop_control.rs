//! Desktop-only attachment of [`DesktopControlPort`] and surface-bridge env stripping.
//!
//! `AGISTACK_DESKTOP_SURFACE_PORT` and `AGISTACK_DESKTOP_SURFACE_TOKEN` are read
//! once at boot and immediately removed from the process environment so child
//! processes, MCP sidecars, and sandboxes never inherit the Electron bridge token.
//! Non-Desktop profiles (`Cloud`, `Headless`, `Acp`) strictly leave
//! `HostKernel::desktop_port()` as `None`.

use std::path::PathBuf;
use std::sync::Arc;

use agistack_desktop_control::{
    default_native_driver, ConsentTokenRegistry, DesktopControlPort, DesktopHardwareArbiter,
    NoopUnavailableBridge, SurfaceBridgeClient, SurfaceBridgeTransport,
};
use agistack_runtime::{HostKernel, ScopedDesktopPort};

use crate::cli::HostProfile;

pub(crate) const ENV_DESKTOP_SURFACE_PORT: &str = "AGISTACK_DESKTOP_SURFACE_PORT";
pub(crate) const ENV_DESKTOP_SURFACE_TOKEN: &str = "AGISTACK_DESKTOP_SURFACE_TOKEN";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DesktopSurfaceBridgeConfig {
    pub port: u16,
    pub token: String,
}

/// Pure parser validating `(port, token)` pairs from environment variables.
pub(crate) fn resolve_desktop_surface_bridge_config(
    port_env: Option<&str>,
    token_env: Option<&str>,
) -> Option<DesktopSurfaceBridgeConfig> {
    let port = port_env
        .map(str::trim)
        .and_then(|raw| raw.parse::<u16>().ok())
        .filter(|&p| p > 0)?;
    let token = token_env
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.bytes().any(|b| b <= 0x20 || b == 0x7f))?
        .to_string();
    Some(DesktopSurfaceBridgeConfig { port, token })
}

/// Reads and immediately strips `AGISTACK_DESKTOP_SURFACE_PORT` and
/// `AGISTACK_DESKTOP_SURFACE_TOKEN` from the current process environment.
pub(crate) fn take_desktop_surface_bridge_env() -> Option<DesktopSurfaceBridgeConfig> {
    let port = std::env::var(ENV_DESKTOP_SURFACE_PORT).ok();
    let token = std::env::var(ENV_DESKTOP_SURFACE_TOKEN).ok();
    std::env::remove_var(ENV_DESKTOP_SURFACE_PORT);
    std::env::remove_var(ENV_DESKTOP_SURFACE_TOKEN);
    resolve_desktop_surface_bridge_config(port.as_deref(), token.as_deref())
}

/// Attaches [`DesktopControlPort`] to `kernel` strictly on [`HostProfile::Desktop`].
///
/// `Cloud`, `Headless`, and `Acp` leave `HostKernel::desktop_port()` as `None`.
pub(crate) fn attach_desktop_port_for_profile(
    profile: HostProfile,
    kernel: &HostKernel,
    bridge_cfg: Option<DesktopSurfaceBridgeConfig>,
    data_dir: PathBuf,
) -> Option<Arc<DesktopControlPort>> {
    if profile != HostProfile::Desktop {
        return None;
    }

    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = default_native_driver(data_dir.clone());
    let bridge: Arc<dyn SurfaceBridgeTransport> = match bridge_cfg {
        Some(cfg) => {
            SurfaceBridgeClient::spawn_reconnecting(cfg.port, cfg.token, Arc::clone(&arbiter))
        }
        None => Arc::new(NoopUnavailableBridge::new()),
    };
    let port =
        Arc::new(DesktopControlPort::new(arbiter, consent, driver, bridge).with_data_dir(data_dir));
    port.attach_host_event_bridge(kernel.clone());
    kernel.attach_desktop_port(Arc::clone(&port) as Arc<dyn ScopedDesktopPort>);
    Some(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn desktop_port_attached_only_on_desktop_profile() {
        let data_dir = std::env::temp_dir().join("agistack-host-desktop-control-test");
        for non_desktop in [HostProfile::Cloud, HostProfile::Headless, HostProfile::Acp] {
            let kernel = HostKernel::new(non_desktop.as_str());
            let attached =
                attach_desktop_port_for_profile(non_desktop, &kernel, None, data_dir.clone());
            assert!(
                attached.is_none(),
                "non-desktop profile {} must not return a desktop port",
                non_desktop.as_str()
            );
            assert!(
                kernel.desktop_port().is_none(),
                "non-desktop profile {} must leave HostKernel::desktop_port() as None",
                non_desktop.as_str()
            );
        }

        let desktop_kernel = HostKernel::new(HostProfile::Desktop.as_str());
        let attached =
            attach_desktop_port_for_profile(HostProfile::Desktop, &desktop_kernel, None, data_dir);
        assert!(
            attached.is_some(),
            "Desktop profile must attach DesktopControlPort"
        );
        assert!(
            desktop_kernel.desktop_port().is_some(),
            "HostKernel::desktop_port() must be Some on Desktop profile"
        );
    }

    #[tokio::test]
    async fn desktop_port_and_cua_factory_share_exact_same_hardware_arbiter_arc() {
        use agistack_cua_plugin::CuaFactory;
        use agistack_ptc_wasm::WasmtimePtcRuntime;
        use agistack_runtime::PluginFactory;

        let tmp = tempfile::tempdir().unwrap();
        let kernel = HostKernel::new(HostProfile::Desktop.as_str());
        let desktop_port = attach_desktop_port_for_profile(
            HostProfile::Desktop,
            &kernel,
            None,
            tmp.path().to_path_buf(),
        )
        .expect("Desktop profile attaches DesktopControlPort");

        let shared_arbiter = Arc::clone(desktop_port.arbiter());
        let cua_factory = CuaFactory::new(
            tmp.path().join("cua_permissions.json"),
            Arc::new(WasmtimePtcRuntime::new()),
        )
        .with_hardware_arbiter(Some(shared_arbiter));

        let plugin = cua_factory.build();
        let grants = plugin.manifest().permissions.required.clone();
        kernel
            .mount_plugin(plugin, None, Some(grants))
            .await
            .expect("mount agistack.cua on Desktop profile");

        let client = cua_factory
            .active_cua_client()
            .await
            .expect("activated CuaFactory must initialize a CuaClient");
        let cua_arbiter = client
            .hardware_arbiter()
            .expect("CuaClient must receive shared DesktopHardwareArbiter");
        assert!(
            Arc::ptr_eq(desktop_port.arbiter(), cua_arbiter),
            "DesktopControlPort and agistack.cua CuaClient MUST share the exact same Arc<DesktopHardwareArbiter>"
        );
    }

    #[test]
    fn surface_bridge_env_config_validates_and_strips_process_env() {
        assert_eq!(resolve_desktop_surface_bridge_config(None, None), None);
        assert_eq!(
            resolve_desktop_surface_bridge_config(Some("0"), Some("tok")),
            None
        );
        assert_eq!(
            resolve_desktop_surface_bridge_config(Some("54321"), Some("  ")),
            None
        );
        assert_eq!(
            resolve_desktop_surface_bridge_config(Some("54321"), Some("bad\ntoken")),
            None
        );
        assert_eq!(
            resolve_desktop_surface_bridge_config(Some(" 54321 "), Some(" secret-tok ")),
            Some(DesktopSurfaceBridgeConfig {
                port: 54321,
                token: "secret-tok".into(),
            })
        );

        std::env::set_var(ENV_DESKTOP_SURFACE_PORT, "51234");
        std::env::set_var(ENV_DESKTOP_SURFACE_TOKEN, "ephemeral-token-abc");
        let parsed = take_desktop_surface_bridge_env();
        assert_eq!(
            parsed,
            Some(DesktopSurfaceBridgeConfig {
                port: 51234,
                token: "ephemeral-token-abc".into(),
            })
        );
        assert!(
            std::env::var(ENV_DESKTOP_SURFACE_PORT).is_err(),
            "AGISTACK_DESKTOP_SURFACE_PORT must be stripped after reading"
        );
        assert!(
            std::env::var(ENV_DESKTOP_SURFACE_TOKEN).is_err(),
            "AGISTACK_DESKTOP_SURFACE_TOKEN must be stripped after reading"
        );
    }
}
