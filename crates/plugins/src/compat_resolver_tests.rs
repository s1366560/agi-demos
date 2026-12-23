//! TDD tests for 3-state market visibility resolution, 6-platform os-arch
//! matching, profile filtering, fail-closed unverified baselines, and
//! non-bypassable contract/client upgrade gates.

use std::collections::BTreeMap;

use agistack_runtime::{
    authorization_contract_fingerprint, HostCapabilitiesSnapshot, PluginManifestV2,
    PluginRouteSpec, PluginRuntimeKind, RouteAuthMode, RouteResponseMode, ServiceContractSpec,
};

use crate::compat_resolver::{
    resolve_market_item, HostReleaseBaseline, MarketResolutionStatus, MarketVersionContracts,
    VersionVisibilityState,
};
use crate::market::{MarketPluginSummary, MarketVersionEntry};

fn bot_manifest(version: &str, with_v2_1_usage: bool) -> PluginManifestV2 {
    let mut m = PluginManifestV2::new(
        "agistack.bot",
        "Bot",
        version,
        PluginRuntimeKind::WasmModule,
    );
    m.schema_version = "2.1".into();
    m.runtime.entry = Some("backend/plugin.wasm".into());
    m.runtime.parallel = true;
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
        description: String::new(),
        request_schema: None,
        response_schema: None,
    }];
    if with_v2_1_usage {
        m.permissions.required.push("route:register:/usage".into());
        m.routes.push(PluginRouteSpec {
            response_mode: RouteResponseMode::Unary,
            method: "GET".into(),
            path: "/usage".into(),
            auth: RouteAuthMode::Required,
            permission: Some("agistack.bot:use".into()),
            description: String::new(),
            request_schema: None,
            response_schema: None,
        });
    }
    m
}

fn empty_summary(
    id: &str,
    version: &str,
    versions: Vec<MarketVersionEntry>,
) -> MarketPluginSummary {
    MarketPluginSummary {
        locales: BTreeMap::new(),
        id: id.into(),
        name: id.into(),
        version: version.into(),
        description: String::new(),
        author: "AGI Stack".into(),
        category: "automation".into(),
        kind: PluginRuntimeKind::WasmModule,
        keywords: Vec::new(),
        index_id: "agistack-github".into(),
        engine_range: Some("^0.2.0".into()),
        platforms: vec!["*".into()],
        stars: 0,
        forks: 0,
        homepage: None,
        repository: None,
        icon_url: None,
        updated_at: None,
        versions,
        install_spec: id.into(),
        installed: false,
        installed_version: None,
        update_available: false,
        compatibility: None,
        resolution: None,
    }
}

fn version_entry(version: &str, contracts: MarketVersionContracts) -> MarketVersionEntry {
    MarketVersionEntry {
        install_spec: None,
        signer_key_id: Some("59bd41e38fbcfd96a988853575e5a3e8".into()),
        version: version.into(),
        prerelease: version.contains('-'),
        engine_range: contracts.host_api.clone(),
        published_at: Some("2026-12-23T10:00:00Z".into()),
        download_url: Some(format!("https://example.com/{version}.agipkg")),
        sha256: Some("a".repeat(64)),
        contracts: Some(contracts),
        visibility: None,
    }
}

#[test]
fn desktop_020_resolves_verified_037_and_036_installable_blocks_040_and_never_falsifies_unverified()
{
    let m036 = bot_manifest("0.3.6", false);
    let m040 = bot_manifest("0.4.0", true);
    let fp_20 = authorization_contract_fingerprint(&m036);
    let fp_21 = authorization_contract_fingerprint(&m040);

    let host_020 = HostCapabilitiesSnapshot::new(
        "0.2.0",
        "0.2.0",
        "desktop",
        "macos-aarch64",
        vec!["execution:process".into()],
        BTreeMap::from([(
            "bot".into(),
            vec![ServiceContractSpec::from_manifest("bot", "2.0.0", m036.clone()).summary()],
        )]),
    );

    let host_releases = vec![
        HostReleaseBaseline {
            id: "desktop-0.2.0".into(),
            host_version: "0.2.0".into(),
            client_version: "0.2.0".into(),
            host_api: "0.2.0".into(),
            max_schema_version: "2.2".into(),
            channel: "stable".into(),
            capabilities: vec!["execution:process".into()],
            service_contracts: BTreeMap::from([("bot".into(), vec!["2.0.0".into()])]),
        },
        HostReleaseBaseline {
            id: "desktop-0.3.0".into(),
            host_version: "0.3.0".into(),
            client_version: "0.3.0".into(),
            host_api: "0.2.0".into(),
            max_schema_version: "2.2".into(),
            channel: "stable".into(),
            capabilities: vec!["execution:process".into()],
            service_contracts: BTreeMap::from([(
                "bot".into(),
                vec!["2.0.0".into(), "2.1.0".into()],
            )]),
        },
    ];

    let v040 = version_entry(
        "0.4.0",
        MarketVersionContracts {
            schema_version: Some("2.1".into()),
            host_api: Some("^0.2.0".into()),
            service_contracts: BTreeMap::from([("bot".into(), "^2.1.0".into())]),
            service_fingerprints: BTreeMap::from([("bot".into(), fp_21.clone())]),
            min_host_version: Some("0.3.0".into()),
            min_client_version: Some("0.3.0".into()),
            verified_baselines: vec!["desktop-0.3.0".into()],
            ..Default::default()
        },
    );
    // Unverified build (verified only on 0.3.0, never verified on 0.2.0) must NOT be falsely compatible on 0.2.0.
    let v038_unverified = version_entry(
        "0.3.8",
        MarketVersionContracts {
            schema_version: Some("2.1".into()),
            host_api: Some("^0.2.0".into()),
            service_contracts: BTreeMap::from([("bot".into(), "^2.0.0".into())]),
            service_fingerprints: BTreeMap::from([("bot".into(), fp_20.clone())]),
            verified_baselines: vec!["desktop-0.3.0".into()],
            ..Default::default()
        },
    );
    // Empirically verified on official Desktop 0.2.0 Host (real signed 0.3.7 PASS): preserves 0.3.6 -> 0.3.7 upgrade!
    let v037 = version_entry(
        "0.3.7",
        MarketVersionContracts {
            schema_version: Some("2.1".into()),
            host_api: Some("^0.2.0".into()),
            service_contracts: BTreeMap::from([("bot".into(), "^2.0.0".into())]),
            service_fingerprints: BTreeMap::from([("bot".into(), fp_20.clone())]),
            verified_baselines: vec!["desktop-0.2.0".into(), "desktop-0.3.0".into()],
            ..Default::default()
        },
    );
    let v036 = version_entry(
        "0.3.6",
        MarketVersionContracts {
            schema_version: Some("2.1".into()),
            host_api: Some("^0.2.0".into()),
            service_contracts: BTreeMap::from([("bot".into(), "^2.0.0".into())]),
            service_fingerprints: BTreeMap::from([("bot".into(), fp_20.clone())]),
            verified_baselines: vec!["desktop-0.2.0".into(), "desktop-0.3.0".into()],
            ..Default::default()
        },
    );

    let mut summary = empty_summary(
        "agistack.bot",
        "0.4.0",
        vec![v040, v038_unverified, v037, v036],
    );
    summary.installed = true;
    summary.installed_version = Some("0.3.6".into());

    let (res, per_version) = resolve_market_item(&summary, &host_020, &host_releases, "stable");
    assert_eq!(res.latest_installable_version.as_deref(), Some("0.3.7"));
    assert_eq!(
        res.latest_visible_requires_upgrade_version.as_deref(),
        Some("0.4.0")
    );
    assert_eq!(res.status, MarketResolutionStatus::Installable);
    assert_eq!(res.min_client_version.as_deref(), Some("0.3.0"));
    assert_eq!(res.min_host_version.as_deref(), Some("0.3.0"));
    assert!(res
        .missing_contracts
        .iter()
        .any(|c| c.contains("host.service.bot") && c.contains("^2.1.0")));

    // Per-version states: 0.4.0 -> RequiresUpgrade, 0.3.8 -> UnsupportedOrUnknown, 0.3.7 & 0.3.6 -> Installable.
    assert_eq!(
        per_version[0].state,
        VersionVisibilityState::RequiresUpgrade
    );
    assert!(per_version[0].hard_blocked);
    assert_eq!(
        per_version[1].state,
        VersionVisibilityState::UnsupportedOrUnknown
    );
    assert_eq!(per_version[2].state, VersionVisibilityState::Installable);
    assert_eq!(per_version[3].state, VersionVisibilityState::Installable);

    // Once user upgrades to 0.3.7 on Desktop 0.2.0, status becomes UpdateRequiresUpgrade (for 0.4.0).
    summary.installed_version = Some("0.3.7".into());
    let (res_at_037, _) = resolve_market_item(&summary, &host_020, &host_releases, "stable");
    assert_eq!(
        res_at_037.status,
        MarketResolutionStatus::UpdateRequiresUpgrade
    );
    assert_eq!(
        res_at_037.latest_installable_version.as_deref(),
        Some("0.3.7")
    );

    // On Desktop 0.3.0 (supports bot@2.0.0 & 2.1.0), 0.4.0 is Installable and 0.3.7/0.3.6 are also Installable for rollback.
    let host_030 = HostCapabilitiesSnapshot::new(
        "0.3.0",
        "0.2.0",
        "desktop",
        "macos-aarch64",
        vec!["execution:process".into()],
        BTreeMap::from([(
            "bot".into(),
            vec![
                ServiceContractSpec::from_manifest("bot", "2.1.0", m040).summary(),
                ServiceContractSpec::from_manifest("bot", "2.0.0", m036).summary(),
            ],
        )]),
    );
    let (res_new, per_new) = resolve_market_item(&summary, &host_030, &host_releases, "stable");
    assert_eq!(res_new.latest_installable_version.as_deref(), Some("0.4.0"));
    assert_eq!(res_new.latest_visible_requires_upgrade_version, None);
    assert_eq!(res_new.status, MarketResolutionStatus::Installable);
    assert_eq!(per_new[0].state, VersionVisibilityState::Installable);
    assert_eq!(per_new[1].state, VersionVisibilityState::Installable);
    assert_eq!(per_new[2].state, VersionVisibilityState::Installable);
}

#[test]
fn resolver_marks_desktop_only_on_cloud_and_missing_os_arch_mcp_as_unsupported() {
    let cloud_arm = HostCapabilitiesSnapshot::new(
        "0.3.0",
        "0.2.0",
        "cloud",
        "linux-aarch64",
        vec![],
        BTreeMap::new(),
    );

    let dev_ws = empty_summary(
        "agistack.dev-workspace",
        "0.3.6",
        vec![version_entry(
            "0.3.6",
            MarketVersionContracts {
                profiles: vec!["desktop".into()],
                ..Default::default()
            },
        )],
    );
    let (res_ws, vis_ws) = resolve_market_item(&dev_ws, &cloud_arm, &[], "stable");
    assert_eq!(res_ws.status, MarketResolutionStatus::UnsupportedOrUnknown);
    assert_eq!(res_ws.latest_installable_version, None);
    assert_eq!(res_ws.latest_visible_requires_upgrade_version, None);
    assert_eq!(
        vis_ws[0].state,
        VersionVisibilityState::UnsupportedOrUnknown
    );
    assert!(vis_ws[0].hard_blocked);

    // MCP bundle missing linux-aarch64 variant must be marked unsupported (never falsely compatible).
    let mcp_pkg = empty_summary(
        "agistack.browser",
        "0.3.10",
        vec![version_entry(
            "0.3.10",
            MarketVersionContracts {
                program_targets: vec!["linux-x86_64".into(), "macos-aarch64".into()],
                ..Default::default()
            },
        )],
    );
    let (res_mcp, vis_mcp) = resolve_market_item(&mcp_pkg, &cloud_arm, &[], "stable");
    assert_eq!(res_mcp.status, MarketResolutionStatus::UnsupportedOrUnknown);
    assert_eq!(
        vis_mcp[0].state,
        VersionVisibilityState::UnsupportedOrUnknown
    );
    assert!(vis_mcp[0]
        .reason
        .as_deref()
        .is_some_and(|r| r.contains("linux-aarch64")));

    // Parallel MCP with disjoint server target sets must fail closed as UnsupportedOrUnknown.
    let mut disjoint_mcp = PluginManifestV2::new(
        "acme.disjoint-mcp",
        "Disjoint MCP",
        "1.0.0",
        PluginRuntimeKind::Mcp,
    );
    disjoint_mcp.schema_version = "2.1".into();
    disjoint_mcp.runtime.parallel = true;
    disjoint_mcp.runtime.mcp_servers = vec![
        serde_json::json!({
            "name": "srv_a",
            "program_variants": { "linux-x86_64": { "path": "a" } }
        }),
        serde_json::json!({
            "name": "srv_b",
            "program_variants": { "macos-aarch64": { "path": "b" } }
        }),
    ];
    let disjoint_contracts = crate::compat_resolver::extract_version_contracts_from_manifest(
        &disjoint_mcp,
        &agistack_runtime::CompatibilityContracts::default(),
    );
    assert!(disjoint_contracts.no_common_program_target);
    let disjoint_item = empty_summary(
        "acme.disjoint-mcp",
        "1.0.0",
        vec![version_entry("1.0.0", disjoint_contracts)],
    );
    let (disjoint_res, disjoint_vers) =
        resolve_market_item(&disjoint_item, &cloud_arm, &[], "stable");
    assert_eq!(
        disjoint_res.status,
        MarketResolutionStatus::UnsupportedOrUnknown
    );
    assert!(disjoint_vers[0].hard_blocked);
}

#[test]
fn prerelease_only_and_prerelease_installed_packages_resolve_numeric_updates_while_stable_stays_isolated(
) {
    let host = HostCapabilitiesSnapshot::new(
        "0.2.0",
        "0.2.0",
        "desktop",
        "macos-aarch64",
        vec!["execution:process".into()],
        BTreeMap::new(),
    );
    let v_rc2 = version_entry("0.1.0-rc.2", MarketVersionContracts::default());
    let v_rc10 = version_entry("0.1.0-rc.10", MarketVersionContracts::default());

    // Prerelease-only package (e.g. local market prerelease builds) resolves to 0.1.0-rc.10.
    let mut pre_only = empty_summary(
        "demo.local",
        "0.1.0-rc.10",
        vec![v_rc10.clone(), v_rc2.clone()],
    );
    pre_only.installed = true;
    pre_only.installed_version = Some("0.1.0-rc.2".into());
    let (res_pre, _) = resolve_market_item(&pre_only, &host, &[], "stable");
    assert_eq!(res_pre.status, MarketResolutionStatus::Installable);
    assert_eq!(
        res_pre.latest_installable_version.as_deref(),
        Some("0.1.0-rc.10")
    );

    // When a stable release exists and user is NOT on a prerelease, stable channel
    // must keep prereleases excluded.
    let v_stable = version_entry("0.1.0", MarketVersionContracts::default());
    let v_next_rc = version_entry("0.2.0-rc.1", MarketVersionContracts::default());
    let mixed = empty_summary(
        "demo.mixed",
        "0.1.0",
        vec![v_next_rc.clone(), v_stable.clone()],
    );
    let (res_stable, _) = resolve_market_item(&mixed, &host, &[], "stable");
    assert_eq!(
        res_stable.latest_installable_version.as_deref(),
        Some("0.1.0")
    );

    // If the user explicitly installed 0.2.0-rc.1, prerelease updates stay visible on that track.
    let mut mixed_pre_installed = empty_summary(
        "demo.mixed",
        "0.2.0-rc.2",
        vec![
            version_entry("0.2.0-rc.2", MarketVersionContracts::default()),
            v_next_rc,
            v_stable,
        ],
    );
    mixed_pre_installed.installed = true;
    mixed_pre_installed.installed_version = Some("0.2.0-rc.1".into());
    let (res_optin, _) = resolve_market_item(&mixed_pre_installed, &host, &[], "stable");
    assert_eq!(
        res_optin.latest_installable_version.as_deref(),
        Some("0.2.0-rc.2")
    );
}

#[test]
fn verified_baseline_restrictions_apply_only_to_matching_profile_or_profile_independent_baselines()
{
    let desktop_020_baseline = HostReleaseBaseline {
        id: "desktop-0.2.0".into(),
        host_version: "0.2.0".into(),
        client_version: "0.2.0".into(),
        host_api: "0.2.0".into(),
        max_schema_version: "2.1".into(),
        channel: "stable".into(),
        capabilities: vec!["execution:process".into()],
        service_contracts: BTreeMap::from([("bot".into(), vec!["2.0.0".into()])]),
    };
    let bot_037 = version_entry(
        "0.3.7",
        MarketVersionContracts {
            schema_version: Some("2.1".into()),
            host_api: Some("^0.2.0".into()),
            service_contracts: BTreeMap::from([("bot".into(), "^2.0.0".into())]),
            verified_baselines: vec!["desktop-0.2.0".into()],
            ..Default::default()
        },
    );
    let item = empty_summary("agistack.bot", "0.3.7", vec![bot_037]);

    // A cloud host at 0.2.0 supporting bot@2.0.0 must NOT be blocked by a
    // desktop-only baseline (`desktop-0.2.0`).
    let cloud_020 = HostCapabilitiesSnapshot::new(
        "0.2.0",
        "0.2.0",
        "cloud",
        "linux-x86_64",
        vec!["execution:process".into()],
        BTreeMap::from([(
            "bot".into(),
            vec![
                ServiceContractSpec::from_manifest("bot", "2.0.0", bot_manifest("0.3.7", false))
                    .summary(),
            ],
        )]),
    );
    let (res_cloud, _) = resolve_market_item(
        &item,
        &cloud_020,
        std::slice::from_ref(&desktop_020_baseline),
        "stable",
    );
    assert_eq!(res_cloud.status, MarketResolutionStatus::Installable);

    // An explicitly profile-independent baseline (`host-0.2.0`) still applies
    // fail-closed across profiles when omitted from `verified_baselines`.
    let generic_020_baseline = HostReleaseBaseline {
        id: "host-0.2.0".into(),
        ..desktop_020_baseline
    };
    let (res_generic_unverified, _) =
        resolve_market_item(&item, &cloud_020, &[generic_020_baseline], "stable");
    assert_eq!(
        res_generic_unverified.status,
        MarketResolutionStatus::UnsupportedOrUnknown
    );
}

#[test]
fn undeclared_legacy_service_contracts_enforce_host_legacy_version_allowlist() {
    let m036 = bot_manifest("0.3.6", false);
    let m037 = bot_manifest("0.3.7", false);
    let m038 = bot_manifest("0.3.8", false);
    let m040 = bot_manifest("0.4.0", true);
    let empty_compat = agistack_runtime::CompatibilityContracts::default();

    let host = HostCapabilitiesSnapshot::new(
        "0.3.0",
        "0.2.0",
        "desktop",
        "macos-aarch64",
        vec!["execution:process".into()],
        BTreeMap::from([(
            "bot".into(),
            vec![
                ServiceContractSpec::from_manifest("bot", "2.1.0", m040).summary(),
                ServiceContractSpec::from_manifest("bot", "2.0.0", m037.clone())
                    .with_legacy_versions(["0.3.6", "0.3.7"])
                    .summary(),
            ],
        )]),
    );

    // Local / policy-free index entries extracted from undeclared manifests.
    let v038_undeclared = version_entry(
        "0.3.8",
        crate::compat_resolver::extract_version_contracts_from_manifest(&m038, &empty_compat),
    );
    let v037_undeclared = version_entry(
        "0.3.7",
        crate::compat_resolver::extract_version_contracts_from_manifest(&m037, &empty_compat),
    );
    let v036_undeclared = version_entry(
        "0.3.6",
        crate::compat_resolver::extract_version_contracts_from_manifest(&m036, &empty_compat),
    );

    let item = empty_summary(
        "agistack.bot",
        "0.3.8",
        vec![v038_undeclared, v037_undeclared, v036_undeclared],
    );
    let (res, per_version) = resolve_market_item(&item, &host, &[], "stable");
    assert_eq!(
        per_version[0].state,
        VersionVisibilityState::UnsupportedOrUnknown,
        "undeclared 0.3.8 must not pass legacy allowlist [0.3.6, 0.3.7]"
    );
    assert!(per_version[0].hard_blocked);
    assert_eq!(per_version[1].state, VersionVisibilityState::Installable);
    assert_eq!(per_version[2].state, VersionVisibilityState::Installable);
    assert_eq!(res.status, MarketResolutionStatus::Installable);
    assert_eq!(
        res.latest_installable_version.as_deref(),
        Some("0.3.7"),
        "undeclared 0.3.8 must not displace verified legacy 0.3.7"
    );

    // Explicit `compatibility.service_contracts` bypasses legacy version allowlists.
    let explicit_compat = agistack_runtime::CompatibilityContracts {
        service_contracts: BTreeMap::from([("bot".into(), "^2.0.0".into())]),
        ..Default::default()
    };
    let v038_explicit = version_entry(
        "0.3.8",
        crate::compat_resolver::extract_version_contracts_from_manifest(&m038, &explicit_compat),
    );
    let explicit_item = empty_summary("agistack.bot", "0.3.8", vec![v038_explicit]);
    let (res_explicit, vis_explicit) = resolve_market_item(&explicit_item, &host, &[], "stable");
    assert_eq!(res_explicit.status, MarketResolutionStatus::Installable);
    assert_eq!(vis_explicit[0].state, VersionVisibilityState::Installable);
}

#[test]
fn explicit_version_contracts_with_empty_platforms_stay_unrestricted_despite_latest_platform_filter(
) {
    let linux_host = HostCapabilitiesSnapshot::new(
        "0.3.0",
        "0.2.0",
        "cloud",
        "linux-x86_64",
        vec!["execution:process".into()],
        BTreeMap::new(),
    );
    let v2_win_only = version_entry(
        "2.0.0",
        MarketVersionContracts {
            platforms: vec!["windows".into()],
            ..Default::default()
        },
    );
    let v1_unrestricted = version_entry("1.0.0", MarketVersionContracts::default());
    let mut v09_legacy_without_contracts =
        version_entry("0.9.0", MarketVersionContracts::default());
    v09_legacy_without_contracts.contracts = None;

    let mut item = empty_summary(
        "acme.multi-platform",
        "2.0.0",
        vec![v2_win_only, v1_unrestricted, v09_legacy_without_contracts],
    );
    item.platforms = vec!["windows".into()];

    let (res, per_version) = resolve_market_item(&item, &linux_host, &[], "stable");
    assert_eq!(
        per_version[0].state,
        VersionVisibilityState::UnsupportedOrUnknown
    );
    assert_eq!(
        per_version[1].state,
        VersionVisibilityState::Installable,
        "explicit empty platforms must remain unrestricted even when latest summary is windows-only"
    );
    assert_eq!(
        per_version[2].state,
        VersionVisibilityState::UnsupportedOrUnknown,
        "legacy entry without explicit contracts still inherits item.platforms"
    );
    assert_eq!(res.status, MarketResolutionStatus::Installable);
    assert_eq!(res.latest_installable_version.as_deref(), Some("1.0.0"));
}
