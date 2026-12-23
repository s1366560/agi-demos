//! TDD tests for independent service contract versioning, canonical
//! authorization fingerprints, HostCapabilitiesSnapshot, and HostKernel
//! contract-based guest service matching.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::json;

use crate::{
    authorization_contract_fingerprint, contract_version_satisfies, CompatibilityContracts,
    HostKernel, PluginFactory, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, RouteAuthMode,
    RouteResponseMode, RuntimeResult, ScopedHostApi, ServiceContractSpec, ZeroPrivilegePlugin,
};

struct DummyPlugin(PluginManifestV2);

#[async_trait::async_trait]
impl ZeroPrivilegePlugin for DummyPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        self.0.clone()
    }
    async fn activate(&self, _host: &ScopedHostApi) -> RuntimeResult<()> {
        Ok(())
    }
}

struct StaticAdapter(PluginManifestV2);

impl PluginFactory for StaticAdapter {
    fn manifest(&self) -> PluginManifestV2 {
        self.0.clone()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(DummyPlugin(self.0.clone()))
    }
}

fn bot_manifest_v2_0(version: &str) -> PluginManifestV2 {
    let mut m = PluginManifestV2::new(
        "agistack.bot",
        "Bot",
        version,
        PluginRuntimeKind::WasmModule,
    );
    m.schema_version = "2.1".into();
    m.runtime.entry = Some("backend/plugin.wasm".into());
    m.runtime.parallel = true;
    m.compatibility.host_api = Some("^0.2.0".into());
    m.permissions.required = vec![
        "event:request:host.service.bot".into(),
        "route:register:/status".into(),
    ];
    m.routes = vec![PluginRouteSpec {
        response_mode: RouteResponseMode::Unary,
        method: "GET".into(),
        path: "/status".into(),
        auth: RouteAuthMode::Required,
        permission: Some("agistack.bot:use".into()),
        description: "Get status".into(),
        request_schema: None,
        response_schema: None,
    }];
    m
}

fn bot_manifest_v2_1(version: &str) -> PluginManifestV2 {
    let mut m = bot_manifest_v2_0(version);
    m.permissions.required.push("route:register:/usage".into());
    m.routes.push(PluginRouteSpec {
        response_mode: RouteResponseMode::Unary,
        method: "GET".into(),
        path: "/usage".into(),
        auth: RouteAuthMode::Required,
        permission: Some("agistack.bot:use".into()),
        description: "Get usage".into(),
        request_schema: None,
        response_schema: None,
    });
    m
}

fn bot_manifest_v1_0_serial(version: &str) -> PluginManifestV2 {
    let mut m = bot_manifest_v2_0(version);
    m.runtime.parallel = false;
    m
}

#[test]
fn fingerprint_is_deterministic_and_ignores_non_contract_fields() {
    let v036 = bot_manifest_v2_0("0.3.6");
    let mut v037 = bot_manifest_v2_0("0.3.7");
    v037.name = "Bot (Renamed)".into();
    v037.description = "Updated description".into();
    v037.routes[0].description = "Updated route copy".into();
    v037.settings.defaults = json!({"theme": "dark"});
    v037.permissions.optional.push("ui:notify".into());

    let fp_036 = authorization_contract_fingerprint(&v036);
    let fp_037 = authorization_contract_fingerprint(&v037);
    assert!(fp_036.starts_with("sha256:"));
    assert_eq!(fp_036.len(), 7 + 64);
    assert_eq!(fp_036, fp_037);

    // Adding a route or permission changes the fingerprint.
    let v040 = bot_manifest_v2_1("0.4.0");
    let fp_040 = authorization_contract_fingerprint(&v040);
    assert_ne!(fp_036, fp_040);

    // Mutating a backend permission changes the fingerprint.
    let mut tampered = v037.clone();
    tampered.permissions.required.push("sandbox:exec".into());
    assert_ne!(fp_036, authorization_contract_fingerprint(&tampered));
}

#[test]
fn contract_semver_matching_handles_ranges_and_prereleases() {
    assert!(contract_version_satisfies("2.1.0", "^2.0.0").unwrap());
    assert!(contract_version_satisfies("2.1.0", "^2.1.0").unwrap());
    assert!(!contract_version_satisfies("2.0.0", "^2.1.0").unwrap());
    assert!(!contract_version_satisfies("3.0.0", "^2.0.0").unwrap());
    assert!(contract_version_satisfies("2.1.3", "~2.1.0").unwrap());
    assert!(!contract_version_satisfies("2.2.0", "~2.1.0").unwrap());
    assert!(contract_version_satisfies("2.1.0", "~2").unwrap());
    assert!(!contract_version_satisfies("3.0.0", "~2").unwrap());
    assert!(contract_version_satisfies("0.0.5", "^0.0").unwrap());
    assert!(!contract_version_satisfies("0.1.0", "^0.0").unwrap());
    assert!(contract_version_satisfies("0.5.0", "^0").unwrap());
    assert!(!contract_version_satisfies("1.0.0", "^0").unwrap());
    assert!(contract_version_satisfies("2.4.1", "=2").unwrap());
    assert!(contract_version_satisfies("2.1.9", "<=2.1").unwrap());
    assert!(!contract_version_satisfies("2.2.0", "<=2.1").unwrap());
    assert!(contract_version_satisfies("2.1.0", ">=2.0.0 <3.0.0").unwrap());
    assert!(contract_version_satisfies("1.5.0", "^1.2.0 || ^2.0.0").unwrap());
    assert!(contract_version_satisfies("2.1.0", "*").unwrap());
    assert!(!contract_version_satisfies("2.1.0-rc.1", "*").unwrap());
    assert!(!contract_version_satisfies("2.1.0-rc.1", "^2.0.0").unwrap());
    assert!(!contract_version_satisfies("3.0.0-rc.1", ">=2.0.0 <3.0.0").unwrap());
    assert!(!contract_version_satisfies("2.1.0-rc.1", ">=2.1.0").unwrap());
    assert!(contract_version_satisfies("2.1.0-rc.10", ">2.1.0-rc.2").unwrap());
    assert!(contract_version_satisfies("2.1.0-beta.2", ">=2.1.0-beta.1 <2.2.0").unwrap());
    assert!(!contract_version_satisfies("2.2.0-beta.1", ">=2.1.0-beta.1 <2.2.0").unwrap());
    assert!(!contract_version_satisfies("2.0.0-alpha", "^1.0.0 >=2.0.0-alpha").unwrap());
    assert!(!contract_version_satisfies("2.2.0-alpha", "<=2.1 >=2.2.0-alpha").unwrap());
    assert!(!contract_version_satisfies("2.2.0-alpha", "~2.1 >=2.2.0-alpha").unwrap());
    assert!(!contract_version_satisfies("2.0.0-alpha", "<2 >=2.0.0-alpha").unwrap());
    assert!(!contract_version_satisfies("2.0.0-alpha", "<2.0 >=2.0.0-alpha").unwrap());
    assert!(!contract_version_satisfies("2.1.0-alpha", "<2.1 >=2.1.0-alpha").unwrap());
    assert!(contract_version_satisfies("1.9.9-alpha", "<2 >=1.9.9-alpha").unwrap());
    assert!(contract_version_satisfies("2.0.0-alpha", "<2.0.0 >=2.0.0-alpha").unwrap());
    assert!(!contract_version_satisfies("0.0.0-alpha", "<0 >=0.0.0-alpha").unwrap());
    assert!(!contract_version_satisfies("0.0.0-alpha", "<0.0 >=0.0.0-alpha").unwrap());
    assert!(contract_version_satisfies("0.0.0-alpha", "<0.0.0 >=0.0.0-alpha").unwrap());
    assert!(contract_version_satisfies("2.0.0-alpha", "<2-alpha").is_err());
    assert!(contract_version_satisfies("0.0.0", "^18446744073709551615.0.0").is_err());
    assert!(contract_version_satisfies("1.0.0", "~1.18446744073709551615.0").is_err());
    assert!(contract_version_satisfies("0.0.0", "^0.0.18446744073709551615").is_err());
    assert!(contract_version_satisfies("0.0.0", "<=18446744073709551615").is_err());
    assert!(contract_version_satisfies("0.0.0", ">18446744073709551615").is_err());
    assert!(contract_version_satisfies("0.0.0", "=18446744073709551615").is_err());
    assert!(contract_version_satisfies("2.0.0", "^2.0.0 || invalid-range").is_err());
    assert!(contract_version_satisfies("bad", "^2.0.0").is_err());
    assert!(contract_version_satisfies("2.0.0", "invalid-range").is_err());
}

#[test]
fn compatibility_contracts_parse_validate_and_merge_cleanly() {
    let raw = json!({
        "compatibility": {
            "host_api": "^0.2.0",
            "platforms": ["*"],
            "service_contracts": { "bot": "^2.1.0" },
            "profiles": ["desktop", "cloud"],
            "required_capabilities": ["execution:process"]
        }
    });
    let parsed = CompatibilityContracts::from_manifest_value(&raw).unwrap();
    assert!(!parsed.is_empty());
    assert_eq!(
        parsed.service_contracts.get("bot").map(String::as_str),
        Some("^2.1.0")
    );
    assert_eq!(parsed.profiles, vec!["desktop", "cloud"]);
    assert_eq!(parsed.required_capabilities, vec!["execution:process"]);

    let mut target = json!({ "compatibility": { "host_api": "^0.2.0", "platforms": ["*"] } });
    parsed.merge_into_manifest_value(&mut target);
    assert_eq!(
        target["compatibility"]["service_contracts"]["bot"],
        "^2.1.0"
    );
    assert_eq!(
        target["compatibility"]["profiles"],
        json!(["desktop", "cloud"])
    );

    // Empty contracts leave compatibility JSON untouched.
    let empty = CompatibilityContracts::default();
    let mut untouched = json!({ "compatibility": { "host_api": "^0.2.0", "platforms": ["*"] } });
    empty.merge_into_manifest_value(&mut untouched);
    assert!(untouched["compatibility"]
        .get("service_contracts")
        .is_none());
    assert!(untouched["compatibility"].get("profiles").is_none());
    assert!(untouched["compatibility"]
        .get("required_capabilities")
        .is_none());

    // Invalid service names, semver ranges, profiles, or capabilities fail closed.
    for invalid in [
        json!({ "compatibility": { "service_contracts": { "bot*": "^2.0.0" } } }),
        json!({ "compatibility": { "service_contracts": { "bot": "nope" } } }),
        json!({ "compatibility": { "service_contracts": { "bot": "^18446744073709551615.0.0" } } }),
        json!({ "compatibility": { "profiles": ["unknown"] } }),
        json!({ "compatibility": { "profiles": ["desktop", "desktop"] } }),
        json!({ "compatibility": { "required_capabilities": ["exec:*"] } }),
    ] {
        assert!(
            CompatibilityContracts::from_manifest_value(&invalid).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn host_kernel_matches_historical_036_and_037_by_contract_and_blocks_missing_210() {
    // New host supports bot@2.1.0, bot@2.0.0 (parallel), and bot@1.0.0 (serial).
    let new_host = HostKernel::new("desktop");
    let v040 = bot_manifest_v2_1("0.4.0");
    let v036 = bot_manifest_v2_0("0.3.6");
    let v037 = bot_manifest_v2_0("0.3.7");
    let v024_serial = bot_manifest_v1_0_serial("0.2.4");

    let current = v040.clone();
    let new_loads = Arc::new(AtomicUsize::new(0));
    let new_loads_cb = new_loads.clone();
    new_host
        .register_guest_adapter_with_contracts(
            v040.clone(),
            vec![
                ServiceContractSpec::from_manifest("bot", "2.1.0", v040.clone()),
                ServiceContractSpec::from_manifest("bot", "2.0.0", v036.clone()),
                ServiceContractSpec::from_manifest("bot", "1.0.0", v024_serial.clone()),
            ],
            move || {
                new_loads_cb.fetch_add(1, Ordering::SeqCst);
                Arc::new(StaticAdapter(current))
            },
        )
        .unwrap();

    // Historical signed 0.3.6 and 0.3.7 (no explicit service_contracts) both pass
    // via bot@2.0.0 contract match without hardcoded plugin version allowlists
    // and without forcing the lazy native adapter loader.
    new_host.preflight_guest_service(&v036).unwrap();
    new_host.preflight_guest_service(&v037).unwrap();
    new_host.preflight_guest_service(&v024_serial).unwrap();
    new_host.preflight_guest_service(&v040).unwrap();

    // Explicit bot ^2.1.0 passes on new host.
    let mut req_21 = CompatibilityContracts::default();
    req_21
        .service_contracts
        .insert("bot".into(), "^2.1.0".into());
    new_host
        .preflight_guest_service_with_contracts(&v040, &req_21)
        .unwrap();
    assert_eq!(new_loads.load(Ordering::SeqCst), 0);

    // Tampered 0.3.7 with extra grant is strictly rejected.
    let mut tampered = v037.clone();
    tampered.permissions.required.push("sandbox:exec".into());
    assert!(new_host.preflight_guest_service(&tampered).is_err());

    // Desktop-only profile restriction is enforced fail-closed on cloud host.
    let cloud_host = HostKernel::new("cloud");
    let desktop_only = CompatibilityContracts {
        profiles: vec!["desktop".into()],
        ..Default::default()
    };
    assert!(cloud_host
        .preflight_guest_service_with_contracts(&v036, &desktop_only)
        .is_err());

    // Old host (desktop 0.2.0 equivalent) only supports bot@2.0.0.
    let old_host = HostKernel::new("desktop");
    let old_loads = Arc::new(AtomicUsize::new(0));
    let old_loads_cb = old_loads.clone();
    let old_contract = v036.clone();
    old_host
        .register_guest_adapter_with_contracts(
            v036.clone(),
            vec![ServiceContractSpec::from_manifest(
                "bot",
                "2.0.0",
                v036.clone(),
            )],
            move || {
                old_loads_cb.fetch_add(1, Ordering::SeqCst);
                Arc::new(StaticAdapter(old_contract))
            },
        )
        .unwrap();

    // Old host accepts 0.3.6 and 0.3.7 (bot@2.0.0), rejects 0.4.0 (bot@2.1.0),
    // all without invoking the lazy native adapter loader.
    old_host.preflight_guest_service(&v036).unwrap();
    assert!(old_host
        .preflight_guest_service_with_contracts(&v040, &req_21)
        .is_err());
    // Even if a manifest has v2.0 routes, explicitly declaring bot ^2.1.0 must fail on old host.
    assert!(old_host
        .preflight_guest_service_with_contracts(&v036, &req_21)
        .is_err());
    assert_eq!(old_loads.load(Ordering::SeqCst), 0);

    // Capabilities snapshot reports all supported contract versions and fingerprints
    // lazily without loading native adapters.
    let snap = new_host.capabilities_snapshot(
        "0.2.1",
        "0.2.0",
        "macos-aarch64",
        vec!["execution:process".into()],
    );
    assert_eq!(new_loads.load(Ordering::SeqCst), 0);
    assert!(old_host.preflight_guest_service(&v040).is_err());
    assert_eq!(snap.host_version, "0.2.1");
    assert_eq!(snap.profile, "desktop");
    assert_eq!(snap.os_arch, "macos-aarch64");
    let bot_contracts = snap.service_contracts.get("bot").expect("bot contracts");
    assert_eq!(bot_contracts.len(), 3);
    assert_eq!(bot_contracts[0].contract_version, "2.1.0");
    assert_eq!(
        bot_contracts[0].fingerprint,
        authorization_contract_fingerprint(&v040)
    );
    assert_eq!(bot_contracts[1].contract_version, "2.0.0");
    assert_eq!(
        bot_contracts[1].fingerprint,
        authorization_contract_fingerprint(&v036)
    );
}

#[test]
fn preflight_enforces_required_capabilities_advertised_fallback_and_cosmetic_updates() {
    let host = HostKernel::new("desktop");

    // 1) Required capabilities are enforced fail-closed even for declarative plugins.
    let decl = PluginManifestV2::new(
        "acme.decl",
        "Declarative",
        "1.0.0",
        PluginRuntimeKind::Declarative,
    );
    let missing_cap = CompatibilityContracts {
        required_capabilities: vec!["desktop:gpu-accel".into()],
        ..Default::default()
    };
    assert!(host
        .preflight_guest_service_with_contracts(&decl, &missing_cap)
        .is_err());
    host.register_host_capability("desktop:gpu-accel");
    host.preflight_guest_service_with_contracts(&decl, &missing_cap)
        .unwrap();

    // 2) Adapter registered with default register_guest_adapter() still matches
    //    explicit service_contracts lazily without forcing the native loader.
    let default_loads = Arc::new(AtomicUsize::new(0));
    let default_loads_cb = default_loads.clone();
    let v036 = bot_manifest_v2_0("0.3.6");
    let adapter_manifest = v036.clone();
    host.register_guest_adapter(v036.clone(), move || {
        default_loads_cb.fetch_add(1, Ordering::SeqCst);
        Arc::new(StaticAdapter(adapter_manifest))
    })
    .unwrap();

    let advertised = host.service_contract_summaries();
    assert_eq!(advertised["bot"][0].contract_version, "0.3.6");
    assert_eq!(default_loads.load(Ordering::SeqCst), 0);

    let mut req_advertised = CompatibilityContracts::default();
    req_advertised
        .service_contracts
        .insert("bot".into(), "^0.3.6".into());
    host.preflight_guest_service_with_contracts(&v036, &req_advertised)
        .unwrap();
    let mut req_too_new = CompatibilityContracts::default();
    req_too_new
        .service_contracts
        .insert("bot".into(), "^9.0.0".into());
    assert!(host
        .preflight_guest_service_with_contracts(&v036, &req_too_new)
        .is_err());
    assert_eq!(default_loads.load(Ordering::SeqCst), 0);

    // 3) Cosmetic route description update keeps the same canonical fingerprint
    //    and MUST pass both explicit and default contract matching.
    let mut cosmetic_v037 = bot_manifest_v2_0("0.3.7");
    cosmetic_v037.routes[0].description = "Localized status route description".into();
    assert_eq!(
        authorization_contract_fingerprint(&v036),
        authorization_contract_fingerprint(&cosmetic_v037)
    );
    host.preflight_guest_service(&cosmetic_v037).unwrap();
    host.preflight_guest_service_with_contracts(&cosmetic_v037, &req_advertised)
        .unwrap();

    // Mutating a real route security attribute (auth mode) still fails closed.
    let mut insecure_v037 = cosmetic_v037.clone();
    insecure_v037.routes[0].auth = RouteAuthMode::Public;
    assert!(host
        .preflight_guest_service_with_contracts(&insecure_v037, &req_advertised)
        .is_err());
}
