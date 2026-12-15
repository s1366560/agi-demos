//! The input identifies metadata endpoints, not executable package managers.
use std::path::{Path, PathBuf};

use semver::Version;
use serde::Deserialize;
use serde_json::Value;

use super::{
    oci,
    transport::{self, Fetch},
    MAX_INDEX,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    pub trusted_keys: Option<PathBuf>,
    pub sources: Vec<Source>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Source {
    Package { path: PathBuf, url: String },
    Git { url: String },
    Oci { url: String },
    Npm { url: String },
    DshV1 { url: String },
}

#[derive(Default)]
pub(super) struct Candidate {
    pub url: String,
    pub path: Option<PathBuf>,
    pub id: Option<String>,
    pub version: Option<String>,
    pub npm_name: Option<String>,
    pub integrity: Option<String>,
}

async fn metadata(fetch: &impl Fetch, url: &str) -> Result<Value, String> {
    let public = transport::web_url(url, &agistack_net_guard::NetGuardPolicy::strict())?;
    if public.scheme() != "https" {
        return Err("metadata requires HTTPS".into());
    }
    let bytes = fetch
        .get(url, "application/json", None, MAX_INDEX)
        .await?
        .body()?;
    serde_json::from_slice(&bytes).map_err(|e| format!("invalid release metadata: {e}"))
}

impl Source {
    pub async fn resolve(self, root: &Path, fetch: &impl Fetch) -> Result<Vec<Candidate>, String> {
        match self {
            Self::Package { path, url } => {
                transport::public_url(&url)?;
                Ok(vec![Candidate {
                    path: Some(root.join(path)),
                    url,
                    ..Candidate::default()
                }])
            }
            Self::Git { url } => releases(&metadata(fetch, &url).await?),
            Self::Oci { url } => {
                let reference = oci::Reference::parse(&url)?;
                Ok(vec![Candidate {
                    version: Some(reference.tag),
                    url,
                    ..Candidate::default()
                }])
            }
            Self::Npm { url } => npm(&metadata(fetch, &url).await?),
            Self::DshV1 { url } => {
                let entries =
                    crate::parse_dsh_v1_index(&metadata(fetch, &url).await?, "bridge", &url)?;
                let mut list = Vec::new();
                for item in entries {
                    for entry in item.versions {
                        let Some(url) = entry.download_url else {
                            continue;
                        };
                        list.push(Candidate {
                            url,
                            id: Some(item.id.clone()),
                            version: Some(entry.version),
                            integrity: entry.sha256,
                            ..Candidate::default()
                        });
                    }
                }
                Ok(list)
            }
        }
    }
}

pub(super) fn releases(data: &Value) -> Result<Vec<Candidate>, String> {
    let releases = match data {
        Value::Array(list) => list.as_slice(),
        Value::Object(_) => std::slice::from_ref(data),
        _ => return Err("expected a release or list of releases".into()),
    };
    let mut out = Vec::new();
    for release in releases {
        if release["draft"] == true {
            continue;
        }
        let Some(tag) = release["tag_name"].as_str() else {
            continue;
        };
        let (id, version) =
            if let Some(version) = tag.strip_prefix('v').filter(|s| Version::parse(s).is_ok()) {
                (None, version)
            } else if let Some((id, version)) = tag.split_once('@').filter(|(id, v)| {
                agistack_runtime::is_valid_plugin_id(id) && Version::parse(v).is_ok()
            }) {
                (Some(id.to_string()), version)
            } else {
                continue;
            };
        let assets = &release["assets"];
        let Some(assets) = assets.as_array().or_else(|| assets["links"].as_array()) else {
            continue;
        };
        for asset in assets {
            let Some(url) = ["browser_download_url", "direct_asset_url", "url"]
                .into_iter()
                .find_map(|key| asset[key].as_str().filter(|url| url.ends_with(".agipkg")))
            else {
                continue;
            };
            transport::public_url(url)?;
            out.push(Candidate {
                id: id.clone(),
                version: Some(version.to_owned()),
                url: url.into(),
                ..Candidate::default()
            });
        }
    }
    Ok(out)
}

fn npm(data: &Value) -> Result<Vec<Candidate>, String> {
    let name = data["name"].as_str().ok_or("missing npm package name")?;
    let versions = data["versions"].as_object().ok_or("missing npm versions")?;
    versions
        .iter()
        .map(|(version, record)| {
            let dist = &record["dist"];
            let url = dist["tarball"].as_str().ok_or("missing npm tarball")?;
            transport::public_url(url)?;
            Version::parse(version).map_err(|_| "invalid npm version")?;
            Ok(Candidate {
                url: url.into(),
                version: Some(version.clone()),
                npm_name: Some(name.into()),
                integrity: dist["integrity"].as_str().map(str::to_string),
                ..Candidate::default()
            })
        })
        .collect()
}
