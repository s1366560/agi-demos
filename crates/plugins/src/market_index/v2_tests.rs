//! TDD tests for dual signed market index generation (Legacy v1 capped for
//! shipped Desktop 0.2.0 + Contract-Aware v2 with host_releases, contracts,
//! fingerprints, and fail-closed cap validation).

use std::fs;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::*;

fn file_sha256_hex(path: &std::path::Path) -> String {
    format!("{:x}", Sha256::digest(fs::read(path).unwrap()))
}

#[tokio::test]
async fn dual_index_caps_legacy_v1_to_verified_036_while_v2_exposes_all_contracts_and_040() {
    let root = tempfile::tempdir().unwrap();
    let key = root.path().join("market.key");
    crate::agipkg::keygen(&key).unwrap();
    let pub_key = fs::read_to_string(key.with_extension("pub")).unwrap();
    let trusted_path = root.path().join("trusted-publishers.json");
    fs::write(&trusted_path, json!([pub_key.trim()]).to_string()).unwrap();

    let mut sources = Vec::new();
    let mut sha_036 = String::new();
    for (ver, desc) in [
        ("0.3.6", "Bot 0.3.6 compatible with 0.2.0"),
        ("0.3.7", "Bot 0.3.7 rebuilt for Schema 2.2"),
        ("0.4.0", "Bot 0.4.0 with 14 new routes"),
    ] {
        let stage = root.path().join(format!("stage-{ver}"));
        fs::create_dir_all(&stage).unwrap();
        let mut manifest = agistack_runtime::PluginManifestV2::new(
            "agistack.bot",
            "Bot",
            ver,
            agistack_runtime::PluginRuntimeKind::Declarative,
        );
        manifest.schema_version = "2.1".into();
        manifest.description = desc.into();
        manifest.compatibility.host_api = Some("^0.2.0".into());
        fs::write(
            stage.join("agistack-plugin.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let filename = format!("agistack.bot-{ver}.agipkg");
        let pkg = root.path().join(&filename);
        crate::agipkg::pack(&stage, &pkg).unwrap();
        crate::agipkg::sign(&pkg, &key).unwrap();
        if ver == "0.3.6" {
            sha_036 = file_sha256_hex(&pkg);
        }
        sources.push(json!({
            "kind": "package",
            "path": filename,
            "url": format!("https://example.com/{filename}")
        }));
    }

    let policy_path = root.path().join("host-compatibility.json");
    fs::write(
        &policy_path,
        json!({
            "schema_version": 1,
            "host_releases": [
                {
                    "id": "desktop-0.2.0",
                    "host_version": "0.2.0",
                    "client_version": "0.2.0",
                    "host_api": "0.2.0",
                    "max_schema_version": "2.2",
                    "channel": "stable",
                    "capabilities": ["execution:process"],
                    "service_contracts": { "bot": ["2.0.0"] }
                }
            ],
            "legacy_v1_caps": {
                "agistack.bot": "0.3.6"
            },
            "package_overrides": {
                "agistack.bot@0.3.6": {
                    "expected_sha256": sha_036,
                    "service_contracts": { "bot": "^2.0.0" },
                    "verified_baselines": ["desktop-0.2.0"]
                },
                "agistack.bot@0.4.0": {
                    "service_contracts": { "bot": "^2.1.0" },
                    "min_host_version": "0.3.0",
                    "min_client_version": "0.3.0"
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let input = root.path().join("sources.yaml");
    fs::write(
        &input,
        json!({
            "trusted_keys": "trusted-publishers.json",
            "sources": sources
        })
        .to_string(),
    )
    .unwrap();

    let v1_out = root.path().join("site/index.json");
    let v2_out = root.path().join("site/v2/index.json");
    let options = IndexGenOptions {
        title: "AGI Stack Market".into(),
        sign_key: Some(key.clone()),
        include_prerelease: false,
        compatibility_policy: Some(policy_path.clone()),
        v2_output: Some(v2_out.clone()),
    };

    assert_eq!(
        generate_market_index_with_options(&input, &v1_out, &options)
            .await
            .unwrap(),
        1
    );

    // 1. Legacy v1 index must keep version == 1 (parseable by shipped Desktop 0.2.0),
    // cap top-level agistack.bot to 0.3.6, and still retain immutable 0.4.0 & 0.3.7 in versions[].
    let v1_verified = verify_market_index(&v1_out, Some(&trusted_path)).unwrap();
    assert!(v1_verified.trusted);
    assert_eq!(v1_verified.package_count, 1);

    let v1_doc: Value = serde_json::from_slice(&fs::read(&v1_out).unwrap()).unwrap();
    assert_eq!(v1_doc["version"], 1);
    let v1_parsed =
        crate::parse_dsh_v1_index(&v1_doc, "official", "https://example.com/index.json").unwrap();
    assert_eq!(v1_parsed[0].version, "0.3.6");
    assert_eq!(v1_parsed[0].description, "Bot 0.3.6 compatible with 0.2.0");
    let v1_versions: Vec<&str> = v1_parsed[0]
        .versions
        .iter()
        .map(|v| v.version.as_str())
        .collect();
    assert_eq!(
        v1_versions,
        vec!["0.3.6"],
        "legacy v1 versions[] must exclude releases above cap (0.4.0, 0.3.7)"
    );

    // 2. Contract-Aware v2 index must be signed, carry schema_version == 2, host_releases,
    // uncapped top-level 0.4.0, and per-version contracts & min_client_version hints.
    let v2_verified = verify_market_index(&v2_out, Some(&trusted_path)).unwrap();
    assert!(v2_verified.trusted);
    assert_eq!(v2_verified.package_count, 1);

    let v2_doc: Value = serde_json::from_slice(&fs::read(&v2_out).unwrap()).unwrap();
    assert_eq!(v2_doc["schema_version"], 2);
    let (v2_items, host_releases) =
        v2::parse_market_index_v2(&v2_doc, "official", "https://example.com/v2/index.json")
            .unwrap();
    assert_eq!(host_releases.len(), 1);
    assert_eq!(host_releases[0].id, "desktop-0.2.0");
    assert_eq!(v2_items[0].version, "0.4.0");
    let v040 = v2_items[0]
        .versions
        .iter()
        .find(|v| v.version == "0.4.0")
        .unwrap();
    let v040_contracts = v040.contracts.as_ref().expect("v040 contracts");
    assert_eq!(
        v040_contracts
            .service_contracts
            .get("bot")
            .map(String::as_str),
        Some("^2.1.0")
    );
    assert_eq!(v040_contracts.min_client_version.as_deref(), Some("0.3.0"));

    // 3. Fail-closed: if legacy_v1_caps references a missing version, generation must abort.
    let bad_policy = root.path().join("bad-policy.json");
    fs::write(
        &bad_policy,
        json!({
            "schema_version": 1,
            "legacy_v1_caps": { "agistack.bot": "0.3.5" }
        })
        .to_string(),
    )
    .unwrap();
    let bad_opts = IndexGenOptions {
        compatibility_policy: Some(bad_policy),
        ..options
    };
    let err = generate_market_index_with_options(&input, &v1_out, &bad_opts)
        .await
        .unwrap_err();
    assert!(err.contains("0.3.5"), "{err}");
}

#[tokio::test]
async fn v2_index_extracts_manifest_contracts_without_policy_and_repo_policy_caps_bot_at_037() {
    // 1. Verify checked-in market/host-compatibility.json reflects empirical 0.3.7 compatibility on 0.2.0.
    let repo_policy_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../market/host-compatibility.json");
    let repo_policy = v2::HostCompatibilityPolicy::load(&repo_policy_path).unwrap();
    assert_eq!(
        repo_policy
            .legacy_v1_caps
            .get("agistack.bot")
            .map(String::as_str),
        Some("0.3.7")
    );
    assert!(repo_policy
        .package_overrides
        .contains_key("agistack.bot@0.3.7"));
    assert!(repo_policy
        .package_overrides
        .contains_key("agistack.bot@0.3.6"));
    assert!(repo_policy.legacy_v1_client_note.is_some());

    // 2. Generating v2 index WITHOUT compatibility_policy still extracts manifest-declared contracts.
    let root = tempfile::tempdir().unwrap();
    let key = root.path().join("market.key");
    crate::agipkg::keygen(&key).unwrap();
    let pub_key = fs::read_to_string(key.with_extension("pub")).unwrap();
    let trusted_path = root.path().join("trusted-publishers.json");
    fs::write(&trusted_path, json!([pub_key.trim()]).to_string()).unwrap();

    let stage = root.path().join("stage-desktop-only");
    fs::create_dir_all(&stage).unwrap();
    let manifest_json = json!({
        "schema_version": "2.1",
        "id": "acme.desktop-tool",
        "name": "Desktop Tool",
        "version": "1.0.0",
        "compatibility": {
            "host_api": "^0.2.0",
            "platforms": ["*"],
            "profiles": ["desktop"],
            "service_contracts": { "bot": "^2.1.0" },
            "required_capabilities": ["execution:process"]
        },
        "runtime": { "kind": "declarative" }
    });
    fs::write(
        stage.join("agistack-plugin.json"),
        serde_json::to_vec(&manifest_json).unwrap(),
    )
    .unwrap();
    let pkg = root.path().join("acme.desktop-tool-1.0.0.agipkg");
    crate::agipkg::pack(&stage, &pkg).unwrap();
    crate::agipkg::sign(&pkg, &key).unwrap();

    let input = root.path().join("sources.yaml");
    fs::write(
        &input,
        json!({
            "trusted_keys": "trusted-publishers.json",
            "sources": [{
                "kind": "package",
                "path": "acme.desktop-tool-1.0.0.agipkg",
                "url": "https://example.com/acme.desktop-tool-1.0.0.agipkg"
            }]
        })
        .to_string(),
    )
    .unwrap();

    let v1_out = root.path().join("site/index.json");
    let v2_out = root.path().join("site/v2/index.json");
    let options = IndexGenOptions {
        title: "AGI Stack Market".into(),
        sign_key: Some(key),
        include_prerelease: false,
        compatibility_policy: None,
        v2_output: Some(v2_out.clone()),
    };
    generate_market_index_with_options(&input, &v1_out, &options)
        .await
        .unwrap();

    let v2_doc: Value = serde_json::from_slice(&fs::read(&v2_out).unwrap()).unwrap();
    let (v2_items, _) =
        v2::parse_market_index_v2(&v2_doc, "official", "https://example.com/v2/index.json")
            .unwrap();
    let contracts = v2_items[0].versions[0]
        .contracts
        .as_ref()
        .expect("manifest contracts must be extracted without policy");
    assert_eq!(contracts.profiles, vec!["desktop"]);
    assert_eq!(
        contracts.service_contracts.get("bot").map(String::as_str),
        Some("^2.1.0")
    );
    assert_eq!(contracts.required_capabilities, vec!["execution:process"]);
}

#[test]
fn parse_market_index_v2_rejects_malformed_contract_metadata_instead_of_discarding_it() {
    let malformed_field = json!({
        "schema_version": 2,
        "version": 2,
        "packages": [{
            "id": "agistack.bot",
            "name": "Bot",
            "version": "0.4.0",
            "versions": [{
                "version": "0.4.0",
                "contracts": {
                    "service_contracts": { "bot": "^2.1.0" },
                    "profiles": ["desktop"],
                    "required_capabilities": null
                }
            }]
        }]
    });
    let err = v2::parse_market_index_v2(
        &malformed_field,
        "official",
        "https://example.com/v2/index.json",
    )
    .unwrap_err();
    assert!(err.contains("contracts"), "unexpected error: {err}");

    let null_contracts = json!({
        "schema_version": 2,
        "version": 2,
        "packages": [{
            "id": "agistack.bot",
            "name": "Bot",
            "version": "0.4.0",
            "versions": [{
                "version": "0.4.0",
                "contracts": null
            }]
        }]
    });
    let err = v2::parse_market_index_v2(
        &null_contracts,
        "official",
        "https://example.com/v2/index.json",
    )
    .unwrap_err();
    assert!(err.contains("contracts"), "unexpected error: {err}");

    let bad_range = json!({
        "schema_version": 2,
        "version": 2,
        "packages": [{
            "id": "agistack.bot",
            "name": "Bot",
            "version": "0.4.0",
            "versions": [{
                "version": "0.4.0",
                "contracts": {
                    "service_contracts": { "bot": "not-a-valid-range" }
                }
            }]
        }]
    });
    let err =
        v2::parse_market_index_v2(&bad_range, "official", "https://example.com/v2/index.json")
            .unwrap_err();
    assert!(err.contains("contracts"), "unexpected error: {err}");

    let bad_hints = json!({
        "schema_version": 2,
        "version": 2,
        "packages": [{
            "id": "agistack.bot",
            "name": "Bot",
            "version": "0.4.0",
            "versions": [{
                "version": "0.4.0",
                "contracts": { "service_contracts": { "bot": "^2.1.0" } },
                "compatibility_hints": { "verified_baselines": null }
            }]
        }]
    });
    let err =
        v2::parse_market_index_v2(&bad_hints, "official", "https://example.com/v2/index.json")
            .unwrap_err();
    assert!(
        err.contains("compatibility_hints"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn legacy_v1_exposes_only_allowlisted_compatible_versions_and_v1_only_upgrade_note_while_v2_keeps_full_history(
) {
    let root = tempfile::tempdir().unwrap();
    let key = root.path().join("market.key");
    crate::agipkg::keygen(&key).unwrap();
    let pub_key = fs::read_to_string(key.with_extension("pub")).unwrap();
    let trusted_path = root.path().join("trusted-publishers.json");
    fs::write(&trusted_path, json!([pub_key.trim()]).to_string()).unwrap();

    let mut sources = Vec::new();
    for (ver, desc) in [
        ("0.3.5", "Bot 0.3.5 unverified on 0.2.0"),
        ("0.3.6", "Bot 0.3.6 verified on 0.2.0"),
        ("0.3.7", "Bot 0.3.7 verified on 0.2.0"),
        ("0.4.0", "Bot 0.4.0 requires 0.3.0"),
    ] {
        let stage = root.path().join(format!("stage-{ver}"));
        fs::create_dir_all(stage.join("locale")).unwrap();
        let mut manifest = agistack_runtime::PluginManifestV2::new(
            "agistack.bot",
            "Bot",
            ver,
            agistack_runtime::PluginRuntimeKind::Declarative,
        );
        manifest.schema_version = "2.1".into();
        manifest.description = desc.into();
        manifest.compatibility.host_api = Some("^0.2.0".into());
        fs::write(
            stage.join("agistack-plugin.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(
            stage.join("locale/en.json"),
            json!({ "meta": { "title": "Bot", "description": desc } }).to_string(),
        )
        .unwrap();
        fs::write(
            stage.join("locale/zh-CN.json"),
            json!({ "meta": { "title": "Bot 助手", "description": format!("中文描述 {ver}") } })
                .to_string(),
        )
        .unwrap();
        let filename = format!("agistack.bot-{ver}.agipkg");
        let pkg = root.path().join(&filename);
        crate::agipkg::pack(&stage, &pkg).unwrap();
        crate::agipkg::sign(&pkg, &key).unwrap();
        sources.push(json!({
            "kind": "package",
            "path": filename,
            "url": format!("https://example.com/{filename}")
        }));
    }

    let input = root.path().join("sources.yaml");
    fs::write(
        &input,
        json!({
            "trusted_keys": "trusted-publishers.json",
            "sources": sources
        })
        .to_string(),
    )
    .unwrap();

    let repo_policy_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../market/host-compatibility.json");
    let v1_out = root.path().join("site/index.json");
    let v2_out = root.path().join("site/v2/index.json");

    // Checked-in policy pins real official immutable SHA-256 digests, so synthetic rebuilt 0.3.6/0.3.7 must fail closed.
    let mismatch_err = generate_market_index_with_options(
        &input,
        &v1_out,
        &IndexGenOptions {
            title: "AGI Stack Market".into(),
            sign_key: Some(key.clone()),
            include_prerelease: false,
            compatibility_policy: Some(repo_policy_path.clone()),
            v2_output: Some(v2_out.clone()),
        },
    )
    .await
    .unwrap_err();
    assert!(mismatch_err.contains("sha256 mismatch"), "{mismatch_err}");

    // Clone repo policy and bind expected_sha256 to this test's synthetic signed archives.
    let mut synth_policy: Value =
        serde_json::from_slice(&fs::read(&repo_policy_path).unwrap()).unwrap();
    synth_policy["package_overrides"]["agistack.bot@0.3.6"]["expected_sha256"] = Value::String(
        file_sha256_hex(&root.path().join("agistack.bot-0.3.6.agipkg")),
    );
    synth_policy["package_overrides"]["agistack.bot@0.3.7"]["expected_sha256"] = Value::String(
        file_sha256_hex(&root.path().join("agistack.bot-0.3.7.agipkg")),
    );
    let synth_policy_path = root.path().join("synth-host-compatibility.json");
    fs::write(
        &synth_policy_path,
        serde_json::to_vec_pretty(&synth_policy).unwrap(),
    )
    .unwrap();

    let options = IndexGenOptions {
        title: "AGI Stack Market".into(),
        sign_key: Some(key.clone()),
        include_prerelease: false,
        compatibility_policy: Some(synth_policy_path),
        v2_output: Some(v2_out.clone()),
    };

    assert_eq!(
        generate_market_index_with_options(&input, &v1_out, &options)
            .await
            .unwrap(),
        1
    );

    // 1. Both v1 and v2 signatures must verify cleanly against trusted keys.
    assert!(
        verify_market_index(&v1_out, Some(&trusted_path))
            .unwrap()
            .trusted
    );
    assert!(
        verify_market_index(&v2_out, Some(&trusted_path))
            .unwrap()
            .trusted
    );

    // 2. Legacy v1 exposes ONLY verified allowlisted [0.3.7, 0.3.6] (excludes 0.4.0 AND unverified 0.3.5)
    // and carries localized plain-text upgrade note in description + locales.
    let v1_doc: Value = serde_json::from_slice(&fs::read(&v1_out).unwrap()).unwrap();
    let v1_parsed =
        crate::parse_dsh_v1_index(&v1_doc, "agistack-github", "https://example.com/index.json")
            .unwrap();
    assert_eq!(v1_parsed[0].version, "0.3.7");
    let v1_vers: Vec<&str> = v1_parsed[0]
        .versions
        .iter()
        .map(|v| v.version.as_str())
        .collect();
    assert_eq!(v1_vers, vec!["0.3.7", "0.3.6"]);
    assert!(v1_parsed[0].description.contains("v0.4.0"));
    assert!(v1_parsed[0].description.contains("v2.1"));
    assert!(
        !v1_parsed[0].description.contains("0.3.0"),
        "v1 copy must not promise an unreleased client version"
    );
    assert!(v1_parsed[0].locales["en"]["description"]
        .as_str()
        .unwrap()
        .contains("v0.4.0"));
    assert!(v1_parsed[0].locales["zh-CN"]["description"]
        .as_str()
        .unwrap()
        .contains("v0.4.0"));

    // 3. Contract-Aware v2 retains full immutable history [0.4.0, 0.3.7, 0.3.6, 0.3.5]
    // with pure original description/locales (no v1 plain-text suffix) and 0.4.0 contracts.
    let v2_doc: Value = serde_json::from_slice(&fs::read(&v2_out).unwrap()).unwrap();
    let (v2_items, _) = v2::parse_market_index_v2(
        &v2_doc,
        "agistack-github",
        "https://example.com/v2/index.json",
    )
    .unwrap();
    assert_eq!(v2_items[0].version, "0.4.0");
    assert_eq!(v2_items[0].description, "Bot 0.4.0 requires 0.3.0");
    assert_eq!(
        v2_items[0].locales["zh-CN"]["description"].as_str(),
        Some("中文描述 0.4.0")
    );
    let v2_vers: Vec<&str> = v2_items[0]
        .versions
        .iter()
        .map(|v| v.version.as_str())
        .collect();
    assert_eq!(v2_vers, vec!["0.4.0", "0.3.7", "0.3.6", "0.3.5"]);

    // 4. Fail-closed: allowlist exceeding legacy_v1_caps or omitting cap must fail generation.
    let bad_exceeds = root.path().join("bad-exceeds.json");
    fs::write(
        &bad_exceeds,
        json!({
            "schema_version": 1,
            "legacy_v1_caps": { "agistack.bot": "0.3.7" },
            "legacy_v1_allowed_versions": { "agistack.bot": ["0.4.0", "0.3.7"] }
        })
        .to_string(),
    )
    .unwrap();
    let err = generate_market_index_with_options(
        &input,
        &v1_out,
        &IndexGenOptions {
            compatibility_policy: Some(bad_exceeds),
            ..options.clone()
        },
    )
    .await
    .unwrap_err();
    assert!(err.contains("exceeds legacy_v1_caps"), "{err}");

    let bad_missing_cap = root.path().join("bad-missing-cap.json");
    fs::write(
        &bad_missing_cap,
        json!({
            "schema_version": 1,
            "legacy_v1_caps": { "agistack.bot": "0.3.7" },
            "legacy_v1_allowed_versions": { "agistack.bot": ["0.3.6"] }
        })
        .to_string(),
    )
    .unwrap();
    let err = generate_market_index_with_options(
        &input,
        &v1_out,
        &IndexGenOptions {
            compatibility_policy: Some(bad_missing_cap),
            ..options
        },
    )
    .await
    .unwrap_err();
    assert!(err.contains("must include legacy_v1_caps"), "{err}");
}

#[test]
fn policy_overrides_enforce_exact_over_wildcard_receipt_pinning_and_manifest_conflicts() {
    use crate::compat_resolver::{HostReleaseBaseline, MarketVersionContracts};
    use std::collections::BTreeMap;

    let baseline_020 = HostReleaseBaseline {
        id: "desktop-0.2.0".into(),
        host_version: "0.2.0".into(),
        client_version: "0.2.0".into(),
        host_api: "0.2.0".into(),
        max_schema_version: "2.2".into(),
        channel: "stable".into(),
        capabilities: vec!["execution:process".into()],
        service_contracts: BTreeMap::from([("bot".into(), vec!["2.0.0".into()])]),
    };
    let digest_a = "a".repeat(64);
    let digest_b = "b".repeat(64);

    // F1: wildcard <id>@* must reject verified_baselines and expected_sha256.
    let wc_verified = v2::HostCompatibilityPolicy {
        schema_version: 1,
        host_releases: vec![baseline_020.clone()],
        package_overrides: BTreeMap::from([(
            "agistack.demo@*".into(),
            v2::PackageContractOverride {
                verified_baselines: vec!["desktop-0.2.0".into()],
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let mut c = MarketVersionContracts::default();
    let err = wc_verified
        .apply_to_contracts("agistack.demo", "1.0.1", &digest_a, &mut c)
        .unwrap_err();
    assert!(
        err.contains("wildcard") && err.contains("verified_baselines"),
        "{err}"
    );

    let wc_sha = v2::HostCompatibilityPolicy {
        schema_version: 1,
        host_releases: vec![baseline_020.clone()],
        package_overrides: BTreeMap::from([(
            "agistack.demo@*".into(),
            v2::PackageContractOverride {
                expected_sha256: Some(digest_a.clone()),
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let err = wc_sha
        .apply_to_contracts("agistack.demo", "1.0.1", &digest_a, &mut c)
        .unwrap_err();
    assert!(
        err.contains("wildcard") && err.contains("expected_sha256"),
        "{err}"
    );

    // F2: exact verified_baselines without expected_sha256 must fail closed, and digest mismatch must fail closed.
    let unpinned = v2::HostCompatibilityPolicy {
        schema_version: 1,
        host_releases: vec![baseline_020.clone()],
        package_overrides: BTreeMap::from([(
            "agistack.demo@1.0.1".into(),
            v2::PackageContractOverride {
                verified_baselines: vec!["desktop-0.2.0".into()],
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let err = unpinned
        .apply_to_contracts("agistack.demo", "1.0.1", &digest_a, &mut c)
        .unwrap_err();
    assert!(err.contains("expected_sha256"), "{err}");

    let pinned = v2::HostCompatibilityPolicy {
        schema_version: 1,
        host_releases: vec![baseline_020.clone()],
        package_overrides: BTreeMap::from([(
            "agistack.demo@1.0.1".into(),
            v2::PackageContractOverride {
                expected_sha256: Some(digest_a.clone()),
                verified_baselines: vec!["desktop-0.2.0".into()],
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let err = pinned
        .apply_to_contracts("agistack.demo", "1.0.1", &digest_b, &mut c)
        .unwrap_err();
    assert!(err.contains("sha256 mismatch"), "{err}");
    let mut c_ok = MarketVersionContracts::default();
    pinned
        .apply_to_contracts("agistack.demo", "1.0.1", &digest_a, &mut c_ok)
        .unwrap();
    assert_eq!(c_ok.verified_baselines, vec!["desktop-0.2.0"]);

    // F3: exact <id>@<ver> service_contracts and profiles must override wildcard <id>@*.
    let prec_policy = v2::HostCompatibilityPolicy {
        schema_version: 1,
        host_releases: vec![baseline_020.clone()],
        package_overrides: BTreeMap::from([
            (
                "agistack.prec@*".into(),
                v2::PackageContractOverride {
                    service_contracts: BTreeMap::from([("bot".into(), "^2.0.0".into())]),
                    profiles: vec!["desktop".into()],
                    min_host_version: Some("0.2.0".into()),
                    ..Default::default()
                },
            ),
            (
                "agistack.prec@1.1.0".into(),
                v2::PackageContractOverride {
                    service_contracts: BTreeMap::from([("bot".into(), "^2.1.0".into())]),
                    profiles: vec!["cloud".into()],
                    min_host_version: Some("0.3.0".into()),
                    ..Default::default()
                },
            ),
        ]),
        ..Default::default()
    };
    let mut c_prec = MarketVersionContracts::default();
    prec_policy
        .apply_to_contracts("agistack.prec", "1.1.0", &digest_a, &mut c_prec)
        .unwrap();
    assert_eq!(
        c_prec.service_contracts.get("bot").map(String::as_str),
        Some("^2.1.0")
    );
    assert_eq!(c_prec.profiles, vec!["cloud"]);
    assert_eq!(c_prec.min_host_version.as_deref(), Some("0.3.0"));

    // F5: manifest service_contracts conflicting with exact <id>@<ver> override must fail closed,
    // while manifest cleanly wins over wildcard <id>@* default when exact override is absent.
    let mut c_conflict = MarketVersionContracts {
        service_contracts: BTreeMap::from([("bot".into(), "^2.1.0".into())]),
        ..Default::default()
    };
    let conflict_policy = v2::HostCompatibilityPolicy {
        schema_version: 1,
        host_releases: vec![baseline_020],
        package_overrides: BTreeMap::from([(
            "agistack.conflict@1.0.0".into(),
            v2::PackageContractOverride {
                service_contracts: BTreeMap::from([("bot".into(), "^2.0.0".into())]),
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let err = conflict_policy
        .apply_to_contracts("agistack.conflict", "1.0.0", &digest_a, &mut c_conflict)
        .unwrap_err();
    assert!(
        err.contains("conflict") && err.contains("^2.1.0") && err.contains("^2.0.0"),
        "{err}"
    );

    let mut c_mf_over_wc = MarketVersionContracts {
        service_contracts: BTreeMap::from([("bot".into(), "^2.1.0".into())]),
        ..Default::default()
    };
    prec_policy
        .apply_to_contracts("agistack.prec", "1.2.0", &digest_a, &mut c_mf_over_wc)
        .unwrap();
    assert_eq!(
        c_mf_over_wc
            .service_contracts
            .get("bot")
            .map(String::as_str),
        Some("^2.1.0")
    );
}
