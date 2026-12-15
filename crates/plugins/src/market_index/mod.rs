//! Read-only release discovery and repeatable static index generation.
use agistack_runtime::PluginManifestV2;
use semver::Version;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io::Read, path::Path};

use crate::market_download::{
    remote_download_net_guard_policy, sha256_hex, MAX_REMOTE_ARCHIVE_BYTES,
};
use transport::Fetch;

pub(crate) mod npm;
pub(crate) mod oci;
mod output;
mod sources;
#[cfg(test)]
mod tests;
pub(crate) mod transport;

pub(crate) const MAX_PACKAGE: usize = 64 * 1024 * 1024;
const MAX_INDEX: usize = 8 * 1024 * 1024;

struct Package {
    manifest: PluginManifestV2,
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
    async fn inspect(
        &self,
        fetch: &impl Fetch,
        keys: Option<&Path>,
    ) -> Result<(Package, String), String> {
        let legacy = self.url.ends_with(".tgz") || self.url.ends_with(".tar.gz");
        let bytes = if let Some(path) = &self.path {
            read_file(path, MAX_PACKAGE)?
        } else if self.url.starts_with("oci://") {
            oci::Reference::parse(&self.url)?.download(fetch).await?
        } else {
            transport::public_url(&self.url)?;
            let limit = if legacy {
                MAX_REMOTE_ARCHIVE_BYTES
            } else {
                MAX_PACKAGE
            };
            fetch
                .get(&self.url, "application/octet-stream", None, limit)
                .await?
                .body()?
        };
        if let Some(digest) = &self.integrity {
            npm::integrity(digest, &bytes)?;
        }
        let package =
            if legacy && self.path.is_none() && (self.npm_name.is_some() || self.id.is_some()) {
                if keys.is_some() {
                    return Err("unsigned DSH bridge excluded by publisher policy".into());
                }
                npm::inspect(&bytes, self.npm_name.as_deref())?
            } else {
                let verified = crate::agipkg::verify(&bytes, keys)?;
                if verified.signer_key_id.is_none() {
                    return Err("unsigned agipkg".into());
                }
                if keys.is_some() && !verified.trusted {
                    return Err("untrusted package publisher".into());
                }
                Package {
                    manifest: verified.manifest,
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
        Ok((package, sha256_hex(&bytes)))
    }
}

#[derive(Default)]
struct Record {
    versions: BTreeMap<Version, Value>,
    descriptors_size: usize,
    summary_size: usize,
    latest: Option<(Version, Value, Option<output::Icon>)>,
}

impl Record {
    fn size(&self) -> usize {
        self.descriptors_size + self.summary_size
    }
    fn add(&mut self, pkg: Package, url: String, digest: String) -> Result<(), String> {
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
        let descriptor = json!({
            "version":manifest.version,"compatibility":manifest.compatibility,
            "download_url":url,"sha256":digest,"signer_key_id":pkg.signer_key_id,
        });
        self.descriptors_size += descriptor.to_string().len();
        self.versions.insert(version.clone(), descriptor);
        if version.pre.is_empty() && self.latest.as_ref().is_none_or(|(v, _, _)| &version > v) {
            let icon = output::icon(&manifest.id, &pkg.files)?;
            let value = json!({
                "id":manifest.id,"name":manifest.name,"install_spec":manifest.id,
                "version":manifest.version,"description":manifest.description,
                "author":manifest.author,"category":manifest.category,"keywords":manifest.keywords,
                "kind":manifest.runtime.kind,"platforms":manifest.compatibility.platforms,
                "engine_range":manifest.compatibility.host_api,"homepage":manifest.homepage,
                "repository":manifest.repository,"locales":locales(&pkg.files)?,
                "icon":icon.as_ref().map(|asset|&asset.url),
            });
            self.summary_size =
                value.to_string().len() + icon.as_ref().map_or(0, |i| i.bytes.len());
            self.latest = Some((version, value, icon));
        }
        Ok(())
    }
}

/// Generate a static DSH v1-compatible index. The count is published plugins,
/// not individual versions. No package code is activated or executed.
pub async fn generate_market_index(
    input: &Path,
    output: &Path,
    title: &str,
) -> Result<usize, String> {
    generate(
        input,
        output,
        title,
        &transport::Client(remote_download_net_guard_policy()),
    )
    .await
}

async fn generate(
    input: &Path,
    output: &Path,
    title: &str,
    fetch: &impl Fetch,
) -> Result<usize, String> {
    let config: sources::Config = serde_yaml::from_slice(&read_file(input, 1024 * 1024)?)
        .map_err(|e| format!("invalid market sources: {e}"))?;
    let root = input.parent().unwrap_or(Path::new("."));
    let keys = config.trusted_keys.map(|p| root.join(p));
    let mut records = BTreeMap::<String, Record>::new();
    let mut total = 0;
    for (index, source) in config.sources.into_iter().enumerate() {
        let candidates = source.resolve(root, fetch).await?;
        if candidates.is_empty() {
            return Err(format!("source {} has no supported releases", index + 1));
        }
        for candidate in candidates {
            let (package, digest) = candidate
                .inspect(fetch, keys.as_deref())
                .await
                .map_err(|e| format!("source {}: {e}", index + 1))?;
            let record = records.entry(package.manifest.id.clone()).or_default();
            total -= record.size();
            record.add(package, candidate.url, digest)?;
            total += record.size();
            if total > MAX_PACKAGE {
                return Err("market metadata and icons exceed 64 MiB".into());
            }
        }
    }
    let mut entries = Vec::new();
    let mut icons = Vec::new();
    for (id, record) in records {
        let (_, mut value, icon) = record
            .latest
            .ok_or_else(|| format!("{id} has no stable release"))?;
        value["versions"] = Value::Array(record.versions.into_values().rev().collect());
        entries.push(value);
        if let Some(icon) = icon {
            icons.push(icon);
        }
    }
    if entries.is_empty() {
        return Err("empty plugin market".into());
    }
    output::publish(
        output,
        &json!({"version":1,"title":title,"packages":entries}),
        icons,
    )?;
    Ok(entries.len())
}
