use super::*;
use crate::agipkg;
use agistack_runtime::{PluginManifestV2, PluginRuntimeKind};
use std::fs;

#[test]
fn remote_indexes_cannot_supply_local_install_specs() {
    let spec = format!(" {LOCAL_SPEC_PREFIX}acme.demo@1.0.0#{}", "a".repeat(64));
    let payload = serde_json::json!({"version":1, "packages":[{"name":spec}]});
    assert!(parse_dsh_v1_index(&payload, "remote", "https://example.org/index.json").is_err());
    assert!(parse_dsh_hub_catalog(&serde_json::json!([{"n":spec}]), "hub").is_err());
    let payload = serde_json::json!({"version":1, "packages":[{"id":spec, "name":"Demo"}]});
    assert!(parse_dsh_v1_index(&payload, "remote", "https://example.org/index.json").is_err());
}

struct Fixture {
    temp: tempfile::TempDir,
    dir: PathBuf,
    market: PluginMarketService,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("packages");
        fs::create_dir(&dir).unwrap();
        agipkg::keygen(&temp.path().join("dev.key")).unwrap();
        let market = PluginMarketService::open(temp.path());
        market.replace_indexes(vec![]).unwrap();
        market.enable_local_dir(&dir).unwrap();
        Self { temp, dir, market }
    }

    fn pack(&self, filename: &str, name: &str, version: &str, signed: bool) -> PathBuf {
        let manifest =
            PluginManifestV2::new("acme.demo", name, version, PluginRuntimeKind::Declarative);
        let stage = tempfile::tempdir().unwrap();
        fs::create_dir(stage.path().join("locale")).unwrap();
        fs::write(
            stage.path().join("locale/en.json"),
            r#"{"meta":{"title":"Demo"}}"#,
        )
        .unwrap();
        fs::write(stage.path().join("icon.svg"), "<svg/>").unwrap();
        fs::write(
            stage.path().join("agistack-plugin.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let path = self.dir.join(filename);
        agipkg::pack(stage.path(), &path).unwrap();
        if signed {
            agipkg::sign(&path, &self.temp.path().join("dev.key")).unwrap();
        }
        path
    }

    async fn search(&self, refresh: bool) -> MarketSearchResponse {
        self.market
            .search(
                &MarketSearchQuery {
                    index_id: Some(LOCAL_INDEX_ID.into()),
                    force_refresh: refresh,
                    ..Default::default()
                },
                &BTreeMap::new(),
                &CompatibilityStore::default(),
            )
            .await
    }
}

#[test]
fn local_catalog_is_host_owned_and_never_persisted() {
    let f = Fixture::new();
    assert!(f.market.local_dir_ready());
    assert!(f.market.enable_local_dir(&f.dir).is_err());
    let config = f.market.list_indexes();
    let local = config
        .iter()
        .find(|idx| idx.kind == MarketIndexKind::LocalDir)
        .unwrap();
    assert_eq!(local.id, LOCAL_INDEX_ID);
    assert_eq!(local.url, "local://agistack-local");
    assert_eq!(f.market.replace_indexes(config.clone()).unwrap(), config);
    assert_eq!(f.market.replace_indexes(vec![]).unwrap(), config);
    let path = f.temp.path().join("market-indexes.json");
    assert!(!fs::read_to_string(&path).unwrap().contains(LOCAL_INDEX_ID));
    let mut modified = local.clone();
    modified.enabled = false;
    assert!(f.market.replace_indexes(vec![modified]).is_err());
    let mut spoofed = default_github_index();
    spoofed.id = LOCAL_INDEX_ID.into();
    assert!(f.market.replace_indexes(vec![spoofed]).is_err());
    let mut spoofed = default_builtin_index();
    spoofed.url.clone_from(&local.url);
    assert!(f.market.replace_indexes(vec![spoofed]).is_err());
    fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
    let reopened = PluginMarketService::open(f.temp.path());
    assert!(!reopened.local_dir_ready());
    assert!(!reopened.list_indexes().contains(local));
    assert!(reopened.replace_indexes(config).is_err());
}

#[tokio::test]
async fn explicit_local_search_caches_versions_and_rejects_stale_specs() {
    let f = Fixture::new();
    let path = f.pack("arbitrary filename.agipkg", "First", "1.0.0", true);
    let all = f
        .market
        .search(
            &MarketSearchQuery::default(),
            &BTreeMap::new(),
            &CompatibilityStore::default(),
        )
        .await;
    assert!(all.items.iter().all(|i| i.index_id != LOCAL_INDEX_ID));
    let first = f.search(false).await;
    assert!(first.warnings.is_empty());
    assert_eq!(first.total, 1);
    let item = &first.items[0];
    let spec = &item.install_spec;
    assert_eq!(
        f.market
            .local_selection(spec, Some(&"a".repeat(64)))
            .unwrap(),
        ("acme.demo", "1.0.0")
    );
    assert_eq!(item.versions[0].install_spec.as_ref(), Some(spec));
    assert!(item.versions[0].download_url.is_none());
    assert!(item.versions[0].signer_key_id.is_some());
    assert_eq!(item.locales["en"]["title"], "Demo");
    assert!(item
        .icon_url
        .as_deref()
        .unwrap()
        .starts_with("data:image/svg+xml;base64,"));
    assert_eq!(
        f.market.read_local_package(spec).await.unwrap(),
        fs::read(path).unwrap()
    );
    assert!(!f.temp.path().join("market-cache").exists());

    f.pack("arbitrary filename.agipkg", "Replacement", "1.0.0", true);
    f.pack("beta.agipkg", "Beta", "2.0.0-beta.1", true);
    let online = f.market.refresh_indexes(None).await;
    assert!(online.iter().all(|index| index.id != LOCAL_INDEX_ID));
    assert_eq!(f.search(false).await, first);
    assert!(f
        .market
        .read_local_package(spec)
        .await
        .unwrap_err()
        .contains("changed"));
    let refresh = f.market.refresh_indexes(Some(LOCAL_INDEX_ID)).await;
    assert_eq!(refresh.len(), 1);
    assert!(refresh[0].ok);
    assert_eq!(refresh[0].item_count, 1);
    let second = f.search(false).await;
    let item = &second.items[0];
    assert_eq!(item.name, "Replacement");
    assert_ne!(&item.install_spec, spec);
    assert!(f.market.read_local_package(spec).await.is_err());
    assert_eq!(item.versions.len(), 2);
    assert!(item.versions[0].prerelease);
    assert_eq!(
        item.versions[1].install_spec.as_ref(),
        Some(&item.install_spec)
    );
    for version in &item.versions {
        let spec = version.install_spec.as_ref().unwrap();
        assert_eq!(
            f.market
                .local_selection(spec, Some(&"a".repeat(64)))
                .unwrap()
                .1,
            version.version
        );
        f.market.read_local_package(spec).await.unwrap();
    }
    fs::remove_dir_all(&f.dir).unwrap();
    assert!(!f.market.local_dir_ready());
    let failed = f.search(true).await;
    assert!(failed.items.is_empty());
    assert!(!failed.warnings.is_empty());
    assert!(f.search(false).await.items.is_empty());
}

#[tokio::test]
async fn invalid_files_and_ambiguous_versions_are_isolated() {
    let f = Fixture::new();
    let first = f.pack("a.agipkg", "One", "1.0.0", true);
    f.pack("b.agipkg", "Two", "1.0.0", true);
    fs::copy(first, f.dir.join("c.agipkg")).unwrap();
    let beta = f.pack("beta.agipkg", "Beta", "2.0.0-rc.1", true);
    fs::copy(beta, f.dir.join("duplicate.agipkg")).unwrap();
    f.pack("unsigned.agipkg", "Unsigned", "2.0.0", false);
    fs::write(f.dir.join("broken.agipkg"), "invalid").unwrap();
    fs::write(f.dir.join("ignore.zip"), "invalid").unwrap();
    let result = f.search(false).await;
    assert_eq!(result.total, 1);
    assert_eq!(result.items[0].version, "2.0.0-rc.1");
    assert_eq!(result.items[0].versions.len(), 1);
    let warnings = result.warnings.join(" ");
    assert!(warnings.contains("conflict") && warnings.contains("acme.demo@1.0.0"));
    assert!(warnings.contains("unsigned.agipkg"));
    assert!(warnings.contains("broken.agipkg"));
    assert!(!warnings.contains("ignore.zip"));
    assert!(!warnings.contains(f.dir.to_str().unwrap()));
}

#[tokio::test]
async fn local_specs_cannot_address_unindexed_files_or_escape_the_root() {
    let f = Fixture::new();
    let digest = "a".repeat(64);
    for name in [
        "../other",
        "other/path",
        "file:other",
        " demo",
        "other@2.0.0",
    ] {
        assert!(f
            .market
            .local_selection(
                &format!("{LOCAL_SPEC_PREFIX}{name}@1.0.0#{digest}"),
                Some(&digest)
            )
            .is_err());
    }
    for spec in [
        "local-market:demo@1.0.0",
        "local-market:demo@1.0.0#bad",
        "file:./demo.agipkg",
    ] {
        assert!(f.market.read_local_package(spec).await.is_err());
    }
    let spec = format!("{LOCAL_SPEC_PREFIX}demo@1.0.0#{digest}");
    assert!(f.market.read_local_package(&spec).await.is_err());
    let disabled = PluginMarketService::open(f.temp.path());
    assert!(disabled
        .read_local_package(&spec)
        .await
        .unwrap_err()
        .contains("disabled"));
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_archives_and_replaced_roots_are_rejected() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let path = f.pack("demo.agipkg", "Demo", "1.0.0", true);
    let spec = f.search(false).await.items.remove(0).install_spec;
    let outside = f.temp.path().join("outside.agipkg");
    fs::rename(&path, &outside).unwrap();
    symlink(&outside, &path).unwrap();
    assert!(f.market.read_local_package(&spec).await.is_err());
    assert!(f.search(true).await.items.is_empty());
    fs::remove_file(&path).unwrap();
    fs::rename(outside, path).unwrap();
    assert_eq!(f.search(true).await.total, 1);
    let backup = f.temp.path().join("backup");
    fs::rename(&f.dir, &backup).unwrap();
    symlink(&backup, &f.dir).unwrap();
    assert!(!f.market.local_dir_ready());
    assert!(f.market.read_local_package(&spec).await.is_err());
    assert!(f.search(true).await.items.is_empty());
    assert!(PluginMarketService::open(f.temp.path())
        .enable_local_dir(&f.dir.join(""))
        .is_err());
}
