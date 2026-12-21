#![cfg(feature = "in-host")]

use std::sync::Arc;

use agistack_cua_plugin::{manifest, CuaFactory, PLUGIN_ID};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    scoped_api::service::GuestServiceGate, HostKernel, PluginManifestV2, PrincipalContext,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;

fn before_runtime_skills(version: &str) -> PluginManifestV2 {
    let mut m = manifest();
    m.version = version.into();
    m.dependencies.clear();
    m.events
        .subscribes
        .retain(|s| s.topic == "agent.session.deleted");
    m.permissions.required.retain(|p| {
        !p.starts_with("event:request:skills.") && p != "event:subscribe:host.plugin.activated"
    });
    m
}

fn kernel(profile: &str, dir: &tempfile::TempDir) -> HostKernel {
    let kernel = HostKernel::new(profile);
    let path = dir.path().join("permissions.json");
    kernel
        .register_guest_adapter(manifest(), move || {
            Arc::new(CuaFactory::new(path, Arc::new(WasmtimePtcRuntime::new())))
        })
        .unwrap();
    kernel
}

#[test]
fn preflight_accepts_only_the_released_pre_skills_parallel_contracts() {
    let dir = tempfile::tempdir().unwrap();
    for profile in ["desktop", "cloud"] {
        let host = kernel(profile, &dir);
        host.preflight_guest_service(&manifest()).unwrap();
        for version in ["0.3.2", "0.3.3", "0.3.4"] {
            host.preflight_guest_service(&before_runtime_skills(version))
                .unwrap();
        }
        for version in ["0.3.1", "0.3.5", "0.3.6"] {
            assert!(host
                .preflight_guest_service(&before_runtime_skills(version))
                .is_err());
        }
        let mut partial = before_runtime_skills("0.3.2");
        partial
            .permissions
            .required
            .push("event:request:skills.register_runtime".into());
        assert!(host.preflight_guest_service(&partial).is_err());
        let mut changed = before_runtime_skills("0.3.2");
        changed.routes.pop();
        assert!(host.preflight_guest_service(&changed).is_err());
    }
}

// Exercise the real service activation and grant checks with only the guest
// selector substituted. No helper or application is invoked.
struct Guest;

#[async_trait]
impl GuestServiceGate for Guest {
    async fn select(&self, _: PrincipalContext, _: &str) -> RuntimeResult<String> {
        Ok("cua".into())
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for Guest {
    fn manifest(&self) -> PluginManifestV2 {
        before_runtime_skills("0.3.2")
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.activate_guest_service(Arc::new(Guest)).await
    }
}

#[tokio::test]
async fn legacy_activation_uses_the_original_grants_on_both_profiles() {
    let dir = tempfile::tempdir().unwrap();
    for profile in ["cloud", "desktop"] {
        let host = kernel(profile, &dir);
        host.mount_plugin(Arc::new(Guest), None, None)
            .await
            .unwrap();
        let mut expected = before_runtime_skills("0.3.2").permissions.required;
        expected.sort_unstable();
        assert_eq!(host.permissions().plugin_grants(PLUGIN_ID), expected);
        assert!(host
            .routes()
            .match_route(PLUGIN_ID, "GET", "/status")
            .is_some());
        if profile == "cloud" {
            assert!(!dir.path().join("permissions.json").exists());
        }
    }
}
