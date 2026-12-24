use super::*;
use crate::market_parsers::parse_dsh_v1_index;
use serde_json::json;

#[test]
fn provider_assets_are_matched_only_to_release_tags() {
    let body = json!([
        {"tag_name":"acme.probe@2.0.1","assets":[{"browser_download_url":"https://release.example/releases/acme.probe-2.0.1.agipkg"}]},
        {"tag_name":"v1.2.3","assets":{"links":[{"direct_asset_url":"https://release.example/assets/old.agipkg"}]}},
        {"tag_name":"v1.2.4","assets":[{"browser_download_url":"https://release.example/build.agipkg"}]},
        {"tag_name":"main","assets":[{"browser_download_url":"https://release.example/unversioned.agipkg"}]},
        {"tag_name":"v1.2.5","draft":true,"assets":[{"browser_download_url":"https://release.example/draft.agipkg"}]},
        {"tag_name":"v1.2.6","assets":[{"browser_download_url":"https://release.example/source.zip"}]}
    ]);
    let assets = sources::releases(&body).unwrap();
    assert_eq!(assets.len(), 3);
    assert_eq!(assets[0].id.as_deref(), Some("acme.probe"));
    assert_eq!(assets[1].version.as_deref(), Some("1.2.3"));
    assert!(assets[2].url.ends_with("build.agipkg"));
}

#[tokio::test]
async fn oci_reference_rejects_path_confusion_and_unsafe_endpoints() {
    agistack_net_guard::with_global_policy_async(
        agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        || async {
            for input in [
                "oci://ghcr.io/acme/probe",
                "oci://ghcr.io/acme/../probe:1.0.0",
                "oci://ghcr.io/acme%2fother/probe:1.0.0",
                "oci://ghcr.io/acme\\other/probe:1.0.0",
                "oci://ghcr.io/acme/probe:1.0.0?token=bad",
                "oci://user@ghcr.io/acme/probe:1.0.0",
                "oci://127.0.0.1/acme/probe:1.0.0",
                "oci://169.254.169.254/foo:1.0.0",
            ] {
                assert!(oci::Reference::parse(input).is_err(), "{input}");
            }
        },
    )
    .await;
}

#[test]
fn market_parser_preserves_signed_versions_and_embedded_icons() {
    let digest = "a".repeat(64);
    let signer = "b".repeat(32);
    let icon = "data:image/svg+xml;base64,PHN2Zy8+";
    let data = json!({"version":1,"packages":[{
        "id":"acme.probe","name":"Acme Probe","icon":icon,"locales":{"zh-CN":{"title":"示例"}},
        "version":"1.0.0","versions":[{
            "version":"1.0.0","compatibility":{"host_api":"^2.0.0"},
            "download_url":"oci://ghcr.io/acme/probe:1.0.0","sha256":digest,"signer_key_id":signer
        }]
    }]});
    let parsed = parse_dsh_v1_index(&data, "acme", "https://example.com/index.json").unwrap();
    assert_eq!(parsed[0].icon_url.as_deref(), Some(icon));
    assert_eq!(parsed[0].locales["zh-CN"]["title"], "示例");
    let version = &parsed[0].versions[0];
    assert_eq!(version.signer_key_id.as_deref(), Some(signer.as_str()));
    assert_eq!(
        version.download_url.as_deref(),
        Some("oci://ghcr.io/acme/probe:1.0.0")
    );
    assert_eq!(version.engine_range.as_deref(), Some("^2.0.0"));
}

#[derive(Default)]
struct Fixture(BTreeMap<String, Vec<u8>>);

#[async_trait::async_trait]
impl transport::Fetch for Fixture {
    async fn get(
        &self,
        url: &str,
        accept: &str,
        auth: Option<&str>,
        limit: usize,
    ) -> Result<transport::Reply, String> {
        assert!(auth.is_none());
        if url.contains("/manifests/") {
            assert!(accept.contains("application/vnd.oci.image.manifest.v1+json"));
        }
        let bytes = self
            .0
            .get(url)
            .ok_or_else(|| format!("unexpected request {url}"))?;
        assert!(bytes.len() <= limit);
        Ok(transport::Reply {
            bytes: bytes.clone(),
            challenge: None,
        })
    }
}

#[tokio::test]
async fn registry_binds_media_size_and_digest() {
    let mut mock = Fixture::default();
    let location = "oci://registry.example/acme/demo:1.0.0";
    let reference = oci::Reference::parse(location).unwrap();
    let manifest_url = "https://registry.example/v2/acme/demo/manifests/1.0.0";
    let bytes = b"example".to_vec();
    let digest = format!("sha256:{}", sha256_hex(&bytes));
    let blob = format!("https://registry.example/v2/acme/demo/blobs/{digest}");
    let mut declared = json!({"schemaVersion":2,"layers":[{"mediaType":"application/vnd.agistack.plugin.v2+tar+gzip","digest":digest,"size":bytes.len()}]});
    mock.0.insert(blob.clone(), bytes.clone());
    mock.0
        .insert(manifest_url.into(), declared.to_string().into_bytes());
    assert_eq!(reference.download(&mock).await.unwrap(), bytes);
    mock.0.insert(blob.clone(), b"changed".to_vec());
    assert!(reference
        .download(&mock)
        .await
        .unwrap_err()
        .contains("digest"));
    mock.0.insert(blob, bytes);
    declared["layers"][0]["size"] = 8.into();
    mock.0
        .insert(manifest_url.into(), declared.to_string().into_bytes());
    assert!(reference
        .download(&mock)
        .await
        .unwrap_err()
        .contains("size"));
    declared["layers"][0]["mediaType"] = "application/octet-stream".into();
    mock.0
        .insert(manifest_url.into(), declared.to_string().into_bytes());
    assert!(reference
        .download(&mock)
        .await
        .unwrap_err()
        .contains("media"));
}

#[test]
fn stale_icon_cleanup_does_not_remove_unmanaged_files() {
    let root = tempfile::tempdir().unwrap();
    let out = root.path().join("index.json");
    let mut file = BTreeMap::new();
    file.insert(
        "icon.svg".to_string(),
        format!("<svg>{}</svg>", " ".repeat(17000)).into_bytes(),
    );
    let icon = output::icon("demo", &file).unwrap().unwrap();
    let old = json!({"packages":[{"id":"demo","icon":icon.url}]});
    let target = root.path().join(&icon.url);
    output::publish(&out, &old, vec![icon]).unwrap();
    assert!(target.exists());
    let mine = root.path().join("icons/mine.svg");
    std::fs::write(&mine, "mine").unwrap();
    output::publish(&out, &json!({"packages":[]}), vec![]).unwrap();
    assert!(mine.exists());
    assert!(!target.exists());
}

#[tokio::test]
async fn offline_index_verifies_signed_packages_and_uses_latest_stable_metadata() {
    let root = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    fs::create_dir_all(stage.join("locale")).unwrap();
    let key = root.path().join("test.key");
    crate::agipkg::keygen(&key).unwrap();
    let input = root.path().join("sources.yaml");
    let output = root.path().join("site/index.json");
    let mut sources = vec![];
    let mut expected = String::new();
    for version in ["1.1.0", "1.0.0", "2.0.0-beta.1"] {
        let mut manifest = agistack_runtime::PluginManifestV2::new(
            "acme.test",
            "Demo",
            version,
            agistack_runtime::PluginRuntimeKind::Declarative,
        );
        manifest.schema_version = "2.1".into();
        fs::write(
            stage.join("agistack-plugin.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(
            stage.join("locale/en.json"),
            json!({"meta":{"title":version},"ui":{"skip":true}}).to_string(),
        )
        .unwrap();
        fs::write(stage.join("icon.svg"), "<svg/>").unwrap();
        let filename = format!("acme.test-{version}.agipkg");
        let path = root.path().join(&filename);
        crate::agipkg::pack(&stage, &path).unwrap();
        expected = crate::agipkg::sign(&path, &key).unwrap();
        sources.push(json!({"kind":"package","path":filename,"url":format!("https://example.com/{filename}")}));
    }
    fs::write(&input, json!({"sources":sources}).to_string()).unwrap();
    assert_eq!(
        generate_market_index(&input, &output, "demo")
            .await
            .unwrap(),
        1
    );
    let first = fs::read(&output).unwrap();
    let parsed: Value = serde_json::from_slice(&first).unwrap();
    let pkg = &parsed["packages"][0];
    assert_eq!(pkg["version"], "1.1.0");
    assert_eq!(pkg["locales"]["en"], json!({"title":"1.1.0"}));
    assert_eq!(pkg["versions"].as_array().unwrap().len(), 3);
    assert_eq!(pkg["versions"][0]["signer_key_id"], expected);
    assert!(pkg["icon"]
        .as_str()
        .unwrap()
        .starts_with("data:image/svg+xml;base64,"));
    // Rebuild with the same publication instant even across a wall-clock tick.
    let published = parsed["generated_at"].as_str().unwrap().parse().unwrap();
    let options = IndexGenOptions {
        title: "demo".into(),
        ..Default::default()
    };
    generate_at(
        &input,
        &output,
        &options,
        &transport::Client(remote_download_net_guard_policy()),
        published,
    )
    .await
    .unwrap();
    assert_eq!(first, fs::read(&output).unwrap());
    let invalid = root.path().join("acme.test-1.1.0.agipkg");
    fs::remove_file(&invalid).unwrap();
    crate::agipkg::pack(&stage, &invalid).unwrap();
    assert!(generate_market_index(&input, &output, "demo")
        .await
        .unwrap_err()
        .contains("unsigned"));
    assert_eq!(first, fs::read(&output).unwrap());
}

fn npm_tar(name: &str, metadata: &Value) -> Vec<u8> {
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::fast(),
    ));
    let bytes = serde_json::to_vec(metadata).unwrap();
    let mut header = tar::Header::new_ustar();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, name, bytes.as_slice())
        .unwrap();
    tar.into_inner().unwrap().finish().unwrap()
}

#[tokio::test]
async fn npm_bridge_reads_only_metadata_checks_integrity_and_never_runs_scripts() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use sha2::Digest;
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("sources.yaml");
    let out = dir.path().join("index.json");
    let marker = dir.path().join("executed");
    let name = "@demo/dsh-pack";
    let body = json!({"name":name,"version":"1.2.3","engines":{"dsh":"^0.2.0"},
        "scripts":{"postinstall":format!("touch {}",marker.display())},"dsh":{"manifestVersion":1}});
    let bytes = npm_tar("package/package.json", &body);
    let registry = "https://registry.example/@demo%2fdsh-pack";
    let tarball = "https://registry.example/@demo/dsh-pack/-/dsh-pack-1.2.3.tgz";
    fs::write(
        &input,
        format!("sources:\n  - kind: npm\n    url: {registry}\n"),
    )
    .unwrap();
    let integrity = format!("sha512-{}", STANDARD.encode(sha2::Sha512::digest(&bytes)));
    let packument = json!({"name":name,"versions":{"1.2.3":{"dist":{"integrity":integrity,"tarball":tarball}}}});
    let mut mock = Fixture::default();
    mock.0
        .insert(registry.into(), packument.to_string().into_bytes());
    mock.0.insert(tarball.into(), bytes.clone());
    let opts = IndexGenOptions {
        title: "demo".into(),
        ..Default::default()
    };
    generate(&input, &out, &opts, &mock).await.unwrap();
    let index: Value = serde_json::from_slice(&fs::read(&out).unwrap()).unwrap();
    let pkg = &index["packages"][0];
    assert_eq!(pkg["id"], "demo-dsh-pack");
    assert_eq!(pkg["versions"][0]["sha256"], sha256_hex(&bytes));
    assert!(pkg["versions"][0]["signer_key_id"].is_null());
    assert_eq!(pkg["versions"][0]["compatibility"]["host_api"], "^0.2.0");
    mock.0.insert(tarball.into(), b"corrupt".to_vec());
    assert!(generate(&input, &out, &opts, &mock)
        .await
        .unwrap_err()
        .contains("integrity"));
    assert!(!marker.exists());
    assert!(npm::inspect(&npm_tar("other/package.json", &body), Some(name)).is_err());
    let code = json!({"name":name,"version":"1.0.0","agistack":{"kind":"wasm_js","wasm_js":{"entry":"index.js"}}});
    assert!(npm::inspect(&npm_tar("package/package.json", &code), Some(name)).is_err());
}

mod downloads;

fn signed_demo(root: &Path) -> (Vec<u8>, Value) {
    let stage = root.join("plugin");
    fs::create_dir_all(&stage).unwrap();
    let manifest = agistack_runtime::PluginManifestV2::new(
        "acme.demo",
        "Demo",
        "1.0.0",
        agistack_runtime::PluginRuntimeKind::Declarative,
    );
    fs::write(
        stage.join("agistack-plugin.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let key = root.join("publisher.key");
    let id = crate::agipkg::keygen(&key).unwrap();
    let pkg = root.join("demo.agipkg");
    crate::agipkg::pack(&stage, &pkg).unwrap();
    crate::agipkg::sign(&pkg, &key).unwrap();
    let trust = json!({id:fs::read_to_string(key.with_extension("pub")).unwrap().trim()});
    (fs::read(pkg).unwrap(), trust)
}

#[tokio::test]
async fn github_source_is_bound_to_release_identity_and_publisher() {
    let root = tempfile::tempdir().unwrap();
    let (bytes, keys) = signed_demo(root.path());
    let endpoint = "https://api.github.com/repos/org/demo/releases";
    let url = "https://github.com/org/demo/releases/download/v1.0.0/acme.demo-1.0.0.agipkg";
    let mut mock = Fixture::default();
    let release = |tag: &str| {
        json!([{"tag_name":tag,"published_at":"2026-04-01T12:00:00Z","assets":[{"browser_download_url":url}]}])
            .to_string()
            .into_bytes()
    };
    mock.0.insert(url.into(), bytes);
    mock.0.insert(endpoint.into(), release("v1.0.0"));
    let trust = root.path().join("trusted.json");
    let input = root.path().join("sources.yaml");
    let out = root.path().join("index.json");
    fs::write(
        &input,
        format!("trusted_keys: trusted.json\nsources:\n  - kind: git\n    url: {endpoint}\n"),
    )
    .unwrap();
    let opts = IndexGenOptions {
        title: "demo".into(),
        ..Default::default()
    };
    fs::write(&trust, "{}").unwrap();
    assert!(generate(&input, &out, &opts, &mock).await.is_err());
    assert!(!out.exists());
    fs::write(&trust, keys.to_string()).unwrap();
    generate(&input, &out, &opts, &mock).await.unwrap();
    let before = fs::read(&out).unwrap();
    let idx: Value = serde_json::from_slice(&before).unwrap();
    assert!(idx["generated_at"].as_str().is_some());
    assert_eq!(idx["packages"][0]["updated_at"], "2026-04-01T12:00:00Z");
    assert_eq!(
        idx["packages"][0]["versions"][0]["published_at"],
        "2026-04-01T12:00:00Z"
    );
    for tag in ["other@1.0.0", "acme.demo@1.0.1"] {
        mock.0.insert(endpoint.into(), release(tag));
        assert!(generate(&input, &out, &opts, &mock)
            .await
            .unwrap_err()
            .contains("identity"));
        assert_eq!(fs::read(&out).unwrap(), before);
    }
}

#[test]
fn only_passive_icons_can_be_published_under_the_market_origin() {
    for text in [
        r#"<svg onload = "bad()"/>"#,
        r#"<svg><script/></svg>"#,
        r#"<svg><use href="https://outside.example"/></svg>"#,
        "<svg><g></svg>",
        "bad",
    ] {
        let files = BTreeMap::from([("icon.svg".into(), text.as_bytes().to_vec())]);
        assert!(output::icon("demo", &files).is_err(), "{text}");
    }
}

#[tokio::test]
async fn market_selection_pins_latest_stable_version_instead_of_first_prerelease() {
    let dir = tempfile::tempdir().unwrap();
    let market = crate::PluginMarketService::open(dir.path());
    market
        .replace_indexes(vec![crate::MarketIndexConfig {
            id: "demo".into(),
            name: "Demo".into(),
            url: "https://example.org/site/index.json".into(),
            kind: crate::MarketIndexKind::DshV1,
            enabled: true,
            priority: 1,
            public_key: None,
        }])
        .unwrap();
    let versions=["1.0.0","2.0.0-beta.1"].map(|v|json!({"version":v,"sha256":"a".repeat(64),"signer_key_id":"b".repeat(32),"download_url":format!("https://example.org/{v}.agipkg")}));
    let body = json!({"version":1,"packages":[{"id":"demo.sample","name":"Demo","version":"1.0.0","versions":versions}]});
    let parsed = parse_dsh_v1_index(&body, "demo", "https://example.org/site/index.json").unwrap();
    let cache = dir.path().join("market-cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(
        market.cache_path(
            &market
                .list_indexes()
                .into_iter()
                .find(|i| i.id == "demo")
                .unwrap(),
        ),
        json!({"fetched_at_secs":chrono::Utc::now().timestamp(),"items":parsed}).to_string(),
    )
    .unwrap();
    let package = market
        .resolve_remote_download("demo.sample")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(package.expected_plugin_id.as_deref(), Some("demo.sample"));
    assert_eq!(package.expected_version.as_deref(), Some("1.0.0"));
    assert_eq!(package.expected_signer_key_id.unwrap(), "b".repeat(32));
    let explicit = market
        .resolve_remote_download("demo.sample@2.0.0-beta.1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(explicit.expected_version.unwrap(), "2.0.0-beta.1");
}

#[test]
fn only_artifact_requests_can_redirect_to_specific_provider_cdn() {
    let allowed = |src: &str, dst: &str| {
        transport::approved_cdn(
            &agistack_net_guard::url::Url::parse(src).unwrap(),
            &agistack_net_guard::url::Url::parse(dst).unwrap(),
        )
    };
    let github = "https://github.com/example/demo/releases/download/v1.0.0/demo.agipkg";
    let github_cdn = "https://release-assets.githubusercontent.com/example";
    assert!(allowed(github, github_cdn));
    let ghcr = "https://ghcr.io/v2/example/demo/blobs/sha256:123";
    let ghcr_cdn = "https://pkg-containers.githubusercontent.com/example";
    assert!(allowed(ghcr, ghcr_cdn));
    let ecr = "https://123456789012.dkr.ecr.us-east-1.amazonaws.com/v2/demo/blobs/sha256:123";
    let ecr_cdn = "https://example.s3.us-east-1.amazonaws.com/objects/blob";
    assert!(allowed(ecr, ecr_cdn));
    for (src, dst) in [
        (ghcr, github_cdn),
        (ecr, ghcr_cdn),
        (github, ecr_cdn),
        ("https://ghcr.io/token", ghcr_cdn),
        ("https://ghcr.io/v2/org/demo/manifests/1.0.0", ghcr_cdn),
        (
            ghcr,
            "https://pkg-containers.githubusercontent.com.attacker.example/a",
        ),
        (ghcr, "http://pkg-containers.githubusercontent.com/a"),
        (ghcr, "https://pkg-containers.githubusercontent.com:4000/a"),
        (
            ecr,
            "https://example.s3.us-east-1.amazonaws.com.attacker.example/path",
        ),
        (ecr, "https://example.s3.us-east-2.amazonaws.com/path"),
    ] {
        assert!(!allowed(src, dst), "{src} -> {dst}");
    }
}

#[tokio::test]
async fn directory_source_prerelease_and_signed_index_verification() {
    let root = tempfile::tempdir().unwrap();
    let repo_dir = root.path().join("packages");
    fs::create_dir_all(&repo_dir).unwrap();
    let key = root.path().join("publisher.key");
    let key_id = crate::agipkg::keygen(&key).unwrap();

    let stage = root.path().join("stage-pre");
    fs::create_dir_all(&stage).unwrap();
    let manifest = agistack_runtime::PluginManifestV2::new(
        "acme.beta",
        "Beta Plugin",
        "1.0.0-rc.1",
        agistack_runtime::PluginRuntimeKind::Declarative,
    );
    fs::write(
        stage.join("agistack-plugin.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let pkg_path = repo_dir.join("acme.beta-1.0.0-rc.1.agipkg");
    crate::agipkg::pack(&stage, &pkg_path).unwrap();
    crate::agipkg::sign(&pkg_path, &key).unwrap();

    let input = root.path().join("sources.yaml");
    fs::write(
        &input,
        "sources:\n  - kind: directory\n    path: packages\n    base_url: https://cdn.example.test/plugins\n",
    )
    .unwrap();
    let out = root.path().join("site/index.json");
    let mock = Fixture::default();

    // Without include_prerelease, a prerelease-only plugin fails.
    let err = generate(&input, &out, &IndexGenOptions::default(), &mock)
        .await
        .unwrap_err();
    assert!(err.contains("no stable release"));

    // With include_prerelease and sign_key, index + .sig are written and verified.
    let opts = IndexGenOptions {
        title: "Beta Market".into(),
        sign_key: Some(key.clone()),
        include_prerelease: true,
        ..Default::default()
    };
    let count = generate(&input, &out, &opts, &mock).await.unwrap();
    assert_eq!(count, 1);

    let index_json: Value = serde_json::from_slice(&fs::read(&out).unwrap()).unwrap();
    assert_eq!(index_json["packages"][0]["version"], "1.0.0-rc.1");
    assert_eq!(index_json["packages"][0]["versions"][0]["prerelease"], true);
    assert!(index_json["packages"][0]["updated_at"].as_str().is_some());

    let trust = root.path().join("trusted.json");
    let pub_b64 = fs::read_to_string(key.with_extension("pub")).unwrap();
    fs::write(&trust, json!([pub_b64.trim()]).to_string()).unwrap();

    let verified = verify_market_index(&out, Some(&trust)).unwrap();
    assert_eq!(verified.package_count, 1);
    assert_eq!(verified.signer_key_id.as_deref(), Some(key_id.as_str()));
    assert!(verified.trusted);

    // Tampering with index.json invalidates the signature.
    let mut tampered = fs::read(&out).unwrap();
    tampered.push(b' ');
    fs::write(&out, tampered).unwrap();
    assert!(verify_market_index(&out, Some(&trust)).is_err());
}

#[test]
fn github_token_is_strictly_scoped_to_api_github_com() {
    use agistack_net_guard::url::Url;

    let ok = Url::parse("https://api.github.com/repos/org/demo/releases?per_page=100").unwrap();
    assert_eq!(
        sources::github_api_auth_for_url(&ok, Some("ghp_secret")).as_deref(),
        Some("Bearer ghp_secret")
    );
    assert_eq!(sources::github_api_auth_for_url(&ok, Some("   ")), None);
    assert_eq!(sources::github_api_auth_for_url(&ok, None), None);

    for bad in [
        "http://api.github.com/repos/org/demo/releases",
        "https://api.github.com:8443/repos/org/demo/releases",
        "https://api.github.com.evil.example/repos/org/demo/releases",
        "https://github.com/org/demo/releases/download/v1.0.0/demo.agipkg",
        "https://gitlab.example.com/api/v4/projects/1/releases",
    ] {
        let u = Url::parse(bad).unwrap();
        assert_eq!(
            sources::github_api_auth_for_url(&u, Some("ghp_secret")),
            None,
            "must never attach GITHUB_TOKEN to {bad}"
        );
    }

    assert_eq!(
        sources::github_repo_metadata_url(
            "https://api.github.com/repos/acme/plugin/releases?per_page=100"
        )
        .as_deref(),
        Some("https://api.github.com/repos/acme/plugin")
    );
    assert_eq!(
        sources::github_repo_metadata_url("https://gitlab.example.com/api/v4/projects/1/releases"),
        None
    );
}

const RELEASES: &str = "https://api.github.com/repos/acme/starred/releases?per_page=100";

fn full_release_page() -> Vec<u8> {
    // Page boundaries count GitHub releases, including drafts and unrelated tags.
    serde_json::to_vec(&vec![json!({"tag_name":"nightly","draft":true}); 100]).unwrap()
}

async fn git_candidates(url: &str, mock: &Fixture) -> Result<Vec<sources::Candidate>, String> {
    sources::Source::Git { url: url.into() }
        .resolve(Path::new("."), mock)
        .await
}

#[tokio::test]
async fn github_pagination_does_not_expand_other_metadata_sources() {
    for url in [
        "https://api.github.com.example/repos/acme/starred/releases?per_page=100",
        "https://api.github.com/repos/acme/starred/releases/latest?per_page=100",
        "https://api.github.com/repos/acme/starred/releases?per_page=50",
        "https://api.github.com/repos/acme/starred/releases?per_page=100&page=2",
        "https://api.github.com/repos/acme/starred/releases",
    ] {
        let mut mock = Fixture::default();
        mock.0.insert(url.into(), full_release_page());
        assert!(
            git_candidates(url, &mock).await.unwrap().is_empty(),
            "{url}"
        );
    }
}

#[tokio::test]
async fn github_pagination_keeps_both_current_and_previous_releases() {
    let release = |version: &str| {
        json!({
            "tag_name": format!("acme.starred@{version}"),
            "assets": [{"browser_download_url": format!("https://github.com/acme/starred/releases/download/acme.starred@{version}/acme.starred-{version}.agipkg")}]
        })
    };
    let mut first: Vec<Value> = serde_json::from_slice(&full_release_page()).unwrap();
    first[0] = release("2.0.0");
    let mut mock = Fixture::default();
    mock.0
        .insert(RELEASES.into(), serde_json::to_vec(&first).unwrap());
    mock.0.insert(
        format!("{RELEASES}&page=2"),
        serde_json::to_vec(&[release("1.0.0")]).unwrap(),
    );
    let entries = git_candidates(RELEASES, &mock).await.unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].version.as_deref(), Some("2.0.0"));
    assert_eq!(entries[1].version.as_deref(), Some("1.0.0"));
}

#[tokio::test]
async fn github_pagination_fails_closed_on_missing_or_invalid_next_page() {
    let mut mock = Fixture::default();
    mock.0.insert(RELEASES.into(), full_release_page());
    let next = format!("{RELEASES}&page=2");
    let err = git_candidates(RELEASES, &mock).await.err().unwrap();
    assert!(err.contains(&next));
    for invalid in [
        b"{}".to_vec(),
        b"[null]".to_vec(),
        b"[".to_vec(),
        br#"[{"tag_name":"v1.0.0","assets":{}}]"#.to_vec(),
        serde_json::to_vec(&vec![json!({"tag_name":"nightly","assets":[]}); 101]).unwrap(),
    ] {
        mock.0.insert(next.clone(), invalid);
        assert!(git_candidates(RELEASES, &mock).await.is_err());
    }
    mock.0.insert(next, b"[]".to_vec());
    assert!(git_candidates(RELEASES, &mock).await.unwrap().is_empty());
}

#[tokio::test]
async fn github_pagination_rejects_an_unbounded_list() {
    let mut mock = Fixture::default();
    mock.0.insert(RELEASES.into(), full_release_page());
    for page in 2..=10 {
        mock.0
            .insert(format!("{RELEASES}&page={page}"), full_release_page());
    }
    let err = git_candidates(RELEASES, &mock).await.err().unwrap();
    assert!(err.contains("page limit"));
}

#[tokio::test]
async fn github_source_enriches_signed_assets_from_later_pages() {
    let root = tempfile::tempdir().unwrap();
    let stage = root.path().join("plugin");
    fs::create_dir_all(&stage).unwrap();
    let manifest = agistack_runtime::PluginManifestV2::new(
        "acme.starred",
        "Starred Demo",
        "1.0.0",
        agistack_runtime::PluginRuntimeKind::Declarative,
    );
    fs::write(
        stage.join("agistack-plugin.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let key = root.path().join("pub.key");
    crate::agipkg::keygen(&key).unwrap();
    let pkg = root.path().join("acme.starred-1.0.0.agipkg");
    crate::agipkg::pack(&stage, &pkg).unwrap();
    crate::agipkg::sign(&pkg, &key).unwrap();

    let releases_url = RELEASES;
    let repo_url = "https://api.github.com/repos/acme/starred";
    let asset_url =
        "https://github.com/acme/starred/releases/download/v1.0.0/acme.starred-1.0.0.agipkg";

    let mut mock = Fixture::default();
    mock.0.insert(asset_url.into(), fs::read(&pkg).unwrap());
    mock.0.insert(releases_url.into(), full_release_page());
    mock.0.insert(
        format!("{releases_url}&page=2"),
        json!([{
            "tag_name": "v1.0.0",
            "published_at": "2026-06-01T00:00:00Z",
            "assets": [{ "browser_download_url": asset_url }]
        }])
        .to_string()
        .into_bytes(),
    );
    mock.0.insert(
        repo_url.into(),
        json!({
            "stargazers_count": 420,
            "forks_count": 37,
            "html_url": "https://github.com/acme/starred",
            "homepage": "https://acme.example.test/starred"
        })
        .to_string()
        .into_bytes(),
    );

    let input = root.path().join("sources.yaml");
    let out = root.path().join("index.json");
    fs::write(
        &input,
        format!("sources:\n  - kind: git\n    url: {releases_url}\n"),
    )
    .unwrap();

    generate(&input, &out, &IndexGenOptions::default(), &mock)
        .await
        .unwrap();
    let idx: Value = serde_json::from_slice(&fs::read(&out).unwrap()).unwrap();
    let pkg_entry = &idx["packages"][0];
    assert_eq!(pkg_entry["stars"], 420);
    assert_eq!(pkg_entry["forks"], 37);
    assert_eq!(pkg_entry["repository"], "https://github.com/acme/starred");
    assert_eq!(pkg_entry["homepage"], "https://acme.example.test/starred");
}
