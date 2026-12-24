//! Read-only release discovery and repeatable static index generation.
use agistack_runtime::PluginManifestV2;
use futures::{stream, StreamExt};
use semver::Version;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io::Read, path::Path};

use crate::market_download::{
    remote_download_net_guard_policy, sha256_hex, MAX_REMOTE_ARCHIVE_BYTES,
};
use transport::Fetch;

pub(crate) mod local;
pub(crate) mod npm;
pub(crate) mod oci;
pub(crate) mod output;
mod sources;
#[cfg(test)]
mod tests;
pub(crate) mod transport;
pub(crate) mod v2;
#[cfg(test)]
mod v2_tests;

pub(crate) const MAX_PACKAGE: usize = 64 * 1024 * 1024;
const GIT_DOWNLOADS: usize = 4;
const MAX_INDEX: usize = 8 * 1024 * 1024;

struct Package {
    manifest: PluginManifestV2,
    contracts: agistack_runtime::CompatibilityContracts,
    signer_key_id: Option<String>,
    files: BTreeMap<String, Vec<u8>>,
}

fn read_file(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    if !path
        .symlink_metadata()
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("expected a regular file".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(limit as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() > limit {
        return Err(format!("file exceeds {limit} bytes"));
    }
    Ok(bytes)
}

fn locales(files: &BTreeMap<String, Vec<u8>>) -> Result<BTreeMap<String, Value>, String> {
    let mut result = BTreeMap::new();
    for (name, bytes) in files {
        let Some(lang) = name
            .strip_prefix("locale/")
            .and_then(|v| v.strip_suffix(".json"))
        else {
            continue;
        };
        if lang.is_empty()
            || !lang
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return Err("invalid locale filename".into());
        }
        let doc: Value = serde_json::from_slice(bytes).map_err(|_| format!("invalid {name}"))?;
        if let Some(meta) = doc.get("meta") {
            if !meta.is_object() {
                return Err(format!("invalid {name} metadata"));
            }
            result.insert(lang.to_owned(), meta.clone());
        }
    }
    Ok(result)
}

impl sources::Candidate {
    fn is_legacy_archive(&self) -> bool {
        self.url.ends_with(".tgz") || self.url.ends_with(".tar.gz")
    }

    async fn download(&self, fetch: &impl Fetch) -> Result<Vec<u8>, String> {
        if let Some(path) = &self.path {
            return read_file(path, MAX_PACKAGE);
        }
        if self.url.starts_with("oci://") {
            return oci::Reference::parse(&self.url)?.download(fetch).await;
        }
        transport::public_url(&self.url)?;
        let limit = if self.is_legacy_archive() {
            MAX_REMOTE_ARCHIVE_BYTES
        } else {
            MAX_PACKAGE
        };
        fetch
            .get(&self.url, "application/octet-stream", None, limit)
            .await?
            .body()
    }

    fn inspect(&self, bytes: &[u8], keys: Option<&Path>) -> Result<(Package, String), String> {
        if let Some(digest) = &self.integrity {
            npm::integrity(digest, bytes)?;
        }
        let package = if self.is_legacy_archive()
            && self.path.is_none()
            && (self.npm_name.is_some() || self.id.is_some())
        {
            if keys.is_some() {
                return Err("unsigned DSH bridge excluded by publisher policy".into());
            }
            npm::inspect(bytes, self.npm_name.as_deref())?
        } else {
            let verified = crate::agipkg::verify_index_release(bytes, keys)?;
            Package {
                manifest: verified.manifest,
                contracts: verified.contracts,
                files: verified.files,
                signer_key_id: verified.signer_key_id,
            }
        };
        if self
            .version
            .as_ref()
            .is_some_and(|v| v != &package.manifest.version)
            || self
                .id
                .as_ref()
                .is_some_and(|id| id != &package.manifest.id)
        {
            return Err("release identity differs from package manifest".into());
        }
        Ok((package, sha256_hex(bytes)))
    }
}

#[derive(Default)]
struct Record {
    versions: BTreeMap<Version, Value>,
    summaries: BTreeMap<Version, (Value, Option<output::Icon>)>,
    descriptors_size: usize,
    summary_size: usize,
    latest: Option<(Version, Value, Option<output::Icon>)>,
    latest_prerelease: Option<(Version, Value, Option<output::Icon>)>,
    latest_updated_at: Option<String>,
    stars: u64,
    forks: u64,
    fallback_repository: Option<String>,
    fallback_homepage: Option<String>,
}

impl Record {
    fn size(&self) -> usize {
        self.descriptors_size + self.summary_size
    }

    fn build_summary(
        manifest: &PluginManifestV2,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> Result<(Value, Option<output::Icon>), String> {
        let icon = output::icon(&manifest.id, files)?;
        let value = json!({
            "id":manifest.id,"name":manifest.name,"install_spec":manifest.id,
            "version":manifest.version,"description":manifest.description,
            "author":manifest.author,"category":manifest.category,"keywords":manifest.keywords,
            "kind":manifest.runtime.kind,"platforms":manifest.compatibility.platforms,
            "engine_range":manifest.compatibility.host_api,"homepage":manifest.homepage,
            "repository":manifest.repository,"locales":locales(files)?,
            "icon":icon.as_ref().map(|asset|&asset.url),
        });
        Ok((value, icon))
    }

    fn add(
        &mut self,
        pkg: Package,
        url: String,
        digest: String,
        candidate_published_at: Option<String>,
        policy: Option<&v2::HostCompatibilityPolicy>,
        emit_contracts: bool,
    ) -> Result<(), String> {
        let manifest = pkg.manifest;
        let version = Version::parse(&manifest.version).map_err(|_| "invalid package version")?;
        if let Some(existing) = self.versions.get(&version) {
            if existing["sha256"] != digest {
                return Err(format!(
                    "conflicting releases for {}@{version}",
                    manifest.id
                ));
            }
            return Ok(());
        }
        let published_at =
            candidate_published_at.or_else(|| crate::agipkg::read_signature_timestamp(&pkg.files));
        if let Some(ts) = &published_at {
            if self.latest_updated_at.as_ref().is_none_or(|prev| ts > prev) {
                self.latest_updated_at = Some(ts.clone());
            }
        }
        let is_prerelease = !version.pre.is_empty();
        let mut descriptor = json!({
            "version":manifest.version,"compatibility":manifest.compatibility,
            "download_url":url,"sha256":digest,"signer_key_id":pkg.signer_key_id,
            "prerelease":is_prerelease,
        });
        if let Some(ts) = published_at {
            descriptor["published_at"] = Value::String(ts);
        }
        if emit_contracts || policy.is_some() || !pkg.contracts.is_empty() {
            let mut contracts = crate::compat_resolver::extract_version_contracts_from_manifest(
                &manifest,
                &pkg.contracts,
            );
            if let Some(compat_policy) = policy {
                compat_policy.apply_to_contracts(
                    &manifest.id,
                    &manifest.version,
                    &digest,
                    &mut contracts,
                )?;
                if compat_policy
                    .legacy_v1_caps
                    .get(&manifest.id)
                    .is_some_and(|capped| capped == &manifest.version)
                {
                    let (summary_val, summary_icon) = Self::build_summary(&manifest, &pkg.files)?;
                    self.summaries
                        .insert(version.clone(), (summary_val, summary_icon));
                }
            }
            let mut hints = serde_json::Map::new();
            if let Some(min_h) = &contracts.min_host_version {
                hints.insert("min_host_version".into(), Value::String(min_h.clone()));
            }
            if let Some(min_c) = &contracts.min_client_version {
                hints.insert("min_client_version".into(), Value::String(min_c.clone()));
            }
            if !contracts.verified_baselines.is_empty() {
                hints.insert(
                    "verified_baselines".into(),
                    json!(contracts.verified_baselines),
                );
            }
            descriptor["contracts"] =
                serde_json::to_value(&contracts).map_err(|e| e.to_string())?;
            if !hints.is_empty() {
                descriptor["compatibility_hints"] = Value::Object(hints);
            }
        }
        self.descriptors_size += descriptor.to_string().len();
        self.versions.insert(version.clone(), descriptor);
        if !is_prerelease && self.latest.as_ref().is_none_or(|(v, _, _)| &version > v) {
            let (value, icon) = Self::build_summary(&manifest, &pkg.files)?;
            self.summary_size =
                value.to_string().len() + icon.as_ref().map_or(0, |i| i.bytes.len());
            self.latest = Some((version, value, icon));
        } else if is_prerelease
            && self
                .latest_prerelease
                .as_ref()
                .is_none_or(|(v, _, _)| &version > v)
        {
            let (value, icon) = Self::build_summary(&manifest, &pkg.files)?;
            if self.latest.is_none() {
                self.summary_size =
                    value.to_string().len() + icon.as_ref().map_or(0, |i| i.bytes.len());
            }
            self.latest_prerelease = Some((version, value, icon));
        }
        Ok(())
    }
}

/// Options controlling static market index generation.
#[derive(Debug, Clone)]
pub struct IndexGenOptions {
    pub title: String,
    pub sign_key: Option<std::path::PathBuf>,
    pub include_prerelease: bool,
    pub compatibility_policy: Option<std::path::PathBuf>,
    pub v2_output: Option<std::path::PathBuf>,
}

impl Default for IndexGenOptions {
    fn default() -> Self {
        Self {
            title: "AGI Stack Market".into(),
            sign_key: None,
            include_prerelease: false,
            compatibility_policy: None,
            v2_output: None,
        }
    }
}

/// Result of offline `index-verify` validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedMarketIndex {
    pub title: Option<String>,
    pub package_count: usize,
    pub signer_key_id: Option<String>,
    pub trusted: bool,
}

/// Generate a static DSH v1-compatible index. The count is published plugins,
/// not individual versions. No package code is activated or executed.
pub async fn generate_market_index(
    input: &Path,
    output: &Path,
    title: &str,
) -> Result<usize, String> {
    generate_market_index_with_options(
        input,
        output,
        &IndexGenOptions {
            title: title.to_owned(),
            ..IndexGenOptions::default()
        },
    )
    .await
}

/// Generate a static DSH v1-compatible index with full options (signing & prerelease support).
pub async fn generate_market_index_with_options(
    input: &Path,
    output: &Path,
    options: &IndexGenOptions,
) -> Result<usize, String> {
    generate(
        input,
        output,
        options,
        &transport::Client(remote_download_net_guard_policy()),
    )
    .await
}

/// Verify a generated `index.json` (and optional sibling `index.json.sig`) offline.
pub fn verify_market_index(
    index_path: &Path,
    trusted_keys: Option<&Path>,
) -> Result<VerifiedMarketIndex, String> {
    let bytes = read_file(index_path, MAX_INDEX)?;
    let payload: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid index JSON: {e}"))?;
    let (parsed, _) =
        v2::parse_market_index_any(&payload, "verify", "https://index.local/index.json")?;
    let title = payload["title"].as_str().map(str::to_owned);
    let sig_file = output::sig_path(index_path);
    let (signer_key_id, trusted) = if sig_file.try_exists().map_err(|e| e.to_string())? {
        let sig_bytes = read_file(&sig_file, 4096)?;
        let (key_id, is_trusted) =
            output::verify_index_bytes(&bytes, &sig_bytes, trusted_keys, None)?;
        (Some(key_id), is_trusted)
    } else {
        (None, false)
    };
    Ok(VerifiedMarketIndex {
        title,
        package_count: parsed.len(),
        signer_key_id,
        trusted,
    })
}

/// Push a signed `.agipkg` archive to an OCI Distribution v2 registry target
/// (`oci://registry/repo` or `oci://registry/repo:version`).
pub async fn push_oci_package(target: &str, package_bytes: &[u8]) -> Result<String, String> {
    let verified = crate::agipkg::verify(package_bytes, None)?;
    let reference = oci::Reference::parse_or_tag(target, &verified.manifest.version)?;
    reference.push(package_bytes).await
}

async fn generate(
    input: &Path,
    output: &Path,
    options: &IndexGenOptions,
    fetch: &impl Fetch,
) -> Result<usize, String> {
    generate_at(input, output, options, fetch, chrono::Utc::now()).await
}

async fn generate_at(
    input: &Path,
    output: &Path,
    options: &IndexGenOptions,
    fetch: &impl Fetch,
    timestamp: chrono::DateTime<chrono::Utc>,
) -> Result<usize, String> {
    let config: sources::Config = serde_yaml::from_slice(&read_file(input, 1024 * 1024)?)
        .map_err(|e| format!("invalid market sources: {e}"))?;
    let root = input.parent().unwrap_or(Path::new("."));
    let keys = config.trusted_keys.map(|p| root.join(p));
    let policy = options
        .compatibility_policy
        .as_deref()
        .map(v2::HostCompatibilityPolicy::load)
        .transpose()?;
    let mut records = BTreeMap::<String, Record>::new();
    let mut total = 0;
    for (index, source) in config.sources.into_iter().enumerate() {
        let concurrency = match source {
            sources::Source::Git { .. } => GIT_DOWNLOADS,
            _ => 1,
        };
        let candidates = source.resolve(root, fetch).await?;
        if candidates.is_empty() {
            return Err(format!("source {} has no supported releases", index + 1));
        }
        // Bound both pending and completed downloads. Unpack and verify one at a
        // time in source order so duplicate precedence and errors stay stable.
        let mut downloads = stream::iter(candidates)
            .map(|candidate| async move {
                let bytes = candidate.download(fetch).await;
                (candidate, bytes)
            })
            .buffered(concurrency);
        while let Some((candidate, bytes)) = downloads.next().await {
            let (package, digest) = bytes
                .and_then(|bytes| candidate.inspect(&bytes, keys.as_deref()))
                .map_err(|e| format!("source {}: {e}", index + 1))?;
            let record = records.entry(package.manifest.id.clone()).or_default();
            total -= record.size();
            if let Some(s) = candidate.stars {
                record.stars = record.stars.max(s);
            }
            if let Some(f) = candidate.forks {
                record.forks = record.forks.max(f);
            }
            if record.fallback_repository.is_none() {
                record.fallback_repository = candidate.repo_url;
            }
            if record.fallback_homepage.is_none() {
                record.fallback_homepage = candidate.homepage;
            }
            record.add(
                package,
                candidate.url,
                digest,
                candidate.published_at,
                policy.as_ref(),
                options.v2_output.is_some(),
            )?;
            total += record.size();
            if total > MAX_PACKAGE {
                return Err("market metadata and icons exceed 64 MiB".into());
            }
        }
    }
    let mut v1_entries = Vec::new();
    let mut v1_icons = Vec::new();
    let mut v2_entries = Vec::new();
    let mut v2_icons = Vec::new();
    for (id, mut record) in records {
        let chosen = record.latest.or_else(|| {
            options
                .include_prerelease
                .then_some(record.latest_prerelease)
                .flatten()
        });
        let (_, mut v2_value, v2_icon) =
            chosen.ok_or_else(|| format!("{id} has no stable release"))?;
        let versions_array: Vec<Value> = record.versions.values().rev().cloned().collect();

        let apply_common = |value: &mut Value, versions: Vec<Value>, updated_at: Option<&str>| {
            if let Some(ts) = updated_at {
                value["updated_at"] = Value::String(ts.to_owned());
            }
            if record.stars > 0 {
                value["stars"] = Value::from(record.stars);
            }
            if record.forks > 0 {
                value["forks"] = Value::from(record.forks);
            }
            if value["repository"].is_null() {
                if let Some(repo) = &record.fallback_repository {
                    value["repository"] = Value::String(repo.clone());
                }
            }
            if value["homepage"].is_null() {
                if let Some(home) = &record.fallback_homepage {
                    value["homepage"] = Value::String(home.clone());
                }
            }
            value["versions"] = Value::Array(versions);
        };

        apply_common(
            &mut v2_value,
            versions_array,
            record.latest_updated_at.as_deref(),
        );

        // Apply optional legacy v1 cap (e.g. Desktop 0.2.0 baseline): Legacy v1
        // exposes ONLY verified compatible versions (<= cap / explicit allowlist)
        // so frozen 0.2.0 Details and Installed-tab updates never offer 0.4.0,
        // while Contract-Aware v2 retains the complete immutable version history.
        let (mut v1_value, v1_icon) = if let Some((compat_policy, cap_ver_str)) = policy
            .as_ref()
            .and_then(|p| p.legacy_v1_caps.get(&id).map(|v| (p, v)))
        {
            let cap_ver = Version::parse(cap_ver_str)
                .map_err(|_| format!("invalid legacy_v1_caps version '{cap_ver_str}' for {id}"))?;
            let (mut capped_val, capped_icon) = record.summaries.remove(&cap_ver).ok_or_else(|| {
                format!(
                    "legacy_v1_caps requires {id}@{cap_ver_str}, which is missing from verified releases"
                )
            })?;
            let v1_versions =
                compat_policy.filter_legacy_v1_versions(&id, &cap_ver, &record.versions)?;
            let v1_updated_at = v1_versions
                .iter()
                .filter_map(|v| v.get("published_at").and_then(Value::as_str))
                .max()
                .map(str::to_owned);
            apply_common(&mut capped_val, v1_versions, v1_updated_at.as_deref());
            compat_policy.apply_legacy_v1_upgrade_note(
                &id,
                &cap_ver,
                &record.versions,
                &mut capped_val,
            );
            (capped_val, capped_icon)
        } else {
            (
                v2_value.clone(),
                v2_icon.as_ref().map(|icon| output::Icon {
                    url: icon.url.clone(),
                    bytes: icon.bytes.clone(),
                }),
            )
        };

        // Ensure top-level v1 entry has canonical fields.
        let _ = &mut v1_value;
        v1_entries.push(v1_value);
        if let Some(icon) = v1_icon {
            v1_icons.push(icon);
        }
        v2_entries.push(v2_value);
        if let Some(icon) = v2_icon {
            v2_icons.push(icon);
        }
    }
    if v1_entries.is_empty() {
        return Err("empty plugin market".into());
    }
    let generated_at = timestamp.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    output::publish(
        output,
        &json!({
            "version": 1,
            "title": options.title,
            "generated_at": generated_at,
            "packages": v1_entries,
        }),
        v1_icons,
    )?;
    if let Some(key) = &options.sign_key {
        output::sign_index(output, key)?;
    }
    if let Some(v2_path) = &options.v2_output {
        let host_releases = policy
            .as_ref()
            .map(|p| p.host_releases.as_slice())
            .unwrap_or(&[]);
        let v2_doc =
            v2::build_v2_index_document(&options.title, &generated_at, host_releases, v2_entries);
        output::publish(v2_path, &v2_doc, v2_icons)?;
        if let Some(key) = &options.sign_key {
            output::sign_index(v2_path, key)?;
        }
    }
    Ok(v1_entries.len())
}
