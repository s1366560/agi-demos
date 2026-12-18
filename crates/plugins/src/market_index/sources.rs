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
    Directory { path: PathBuf, base_url: String },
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
    pub published_at: Option<String>,
    pub stars: Option<u64>,
    pub forks: Option<u64>,
    pub repo_url: Option<String>,
    pub homepage: Option<String>,
}

pub(super) fn github_api_auth_for_url(
    url: &agistack_net_guard::url::Url,
    token: Option<&str>,
) -> Option<String> {
    if url.scheme() == "https" && url.host_str() == Some("api.github.com") && url.port().is_none() {
        token
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| format!("Bearer {t}"))
    } else {
        None
    }
}

pub(super) fn github_repo_metadata_url(releases_url: &str) -> Option<String> {
    let parsed = agistack_net_guard::url::Url::parse(releases_url).ok()?;
    if parsed.scheme() != "https"
        || parsed.host_str() != Some("api.github.com")
        || parsed.port().is_some()
    {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.collect();
    if segs.len() >= 4
        && segs[0] == "repos"
        && !segs[1].is_empty()
        && !segs[2].is_empty()
        && segs[3] == "releases"
    {
        Some(format!(
            "https://api.github.com/repos/{}/{}",
            segs[1], segs[2]
        ))
    } else {
        None
    }
}

async fn metadata(fetch: &impl Fetch, url: &str) -> Result<Value, String> {
    let public = transport::web_url(url, &agistack_net_guard::NetGuardPolicy::global())?;
    if public.scheme() != "https" {
        return Err("metadata requires HTTPS".into());
    }
    let token = std::env::var("GITHUB_TOKEN").ok();
    let auth = github_api_auth_for_url(&public, token.as_deref());
    let bytes = fetch
        .get(url, "application/json", auth.as_deref(), MAX_INDEX)
        .await?
        .body()?;
    serde_json::from_slice(&bytes).map_err(|e| format!("invalid release metadata: {e}"))
}

async fn git_releases(
    fetch: &impl Fetch,
    url: &str,
    repo_api: Option<&str>,
) -> Result<Vec<Candidate>, String> {
    const PAGE_SIZE: usize = 100;
    const MAX_PAGES: usize = 10;

    // Only expand the canonical GitHub list. Explicit pages, release details
    // and other providers retain their configured single-request semantics.
    if repo_api.is_none_or(|api| url != format!("{api}/releases?per_page={PAGE_SIZE}")) {
        return releases(&metadata(fetch, url).await?);
    }

    let mut candidates = Vec::new();
    for page in 1..=MAX_PAGES {
        // Keep the original origin, path, URL validation and credential scope.
        // Never forward the API token to a server-supplied pagination link.
        let endpoint = if page == 1 {
            url.to_owned()
        } else {
            format!("{url}&page={page}")
        };
        let body = metadata(fetch, &endpoint).await?;
        let items = body
            .as_array()
            .filter(|rows| {
                rows.len() <= PAGE_SIZE
                    && rows.iter().all(|row| {
                        row["tag_name"].is_string()
                            && (row["draft"] == true || row["assets"].is_array())
                    })
            })
            .ok_or_else(|| format!("invalid GitHub releases page {page}"))?;
        candidates.extend(releases(&body)?);
        if items.len() < PAGE_SIZE {
            return Ok(candidates);
        }
    }
    Err("GitHub release page limit reached before the end of the list".into())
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
            Self::Directory { path, base_url } => {
                transport::public_url(&base_url)?;
                let dir = root.join(path);
                let meta = std::fs::symlink_metadata(&dir)
                    .map_err(|e| format!("directory source {}: {e}", dir.display()))?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err("directory source must be a real directory".into());
                }
                let mut entries: Vec<(String, PathBuf)> = Vec::new();
                for item in std::fs::read_dir(&dir).map_err(|e| e.to_string())? {
                    let item = item.map_err(|e| e.to_string())?;
                    let item_path = item.path();
                    let item_meta =
                        std::fs::symlink_metadata(&item_path).map_err(|e| e.to_string())?;
                    if item_meta.file_type().is_symlink() || !item_meta.is_file() {
                        continue;
                    }
                    let Some(name) = item_path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if name.ends_with(".agipkg") {
                        entries.push((name.to_owned(), item_path));
                    }
                }
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                let prefix = base_url.trim_end_matches('/');
                Ok(entries
                    .into_iter()
                    .map(|(name, item_path)| Candidate {
                        path: Some(item_path),
                        url: format!("{prefix}/{name}"),
                        ..Candidate::default()
                    })
                    .collect())
            }
            Self::Git { url } => {
                let repo_api = github_repo_metadata_url(&url);
                let mut list = git_releases(fetch, &url, repo_api.as_deref()).await?;
                if let Some(repo_api) = repo_api {
                    if let Ok(repo) = metadata(fetch, &repo_api).await {
                        let stars = repo["stargazers_count"].as_u64();
                        let forks = repo["forks_count"].as_u64();
                        let repo_url = repo["html_url"]
                            .as_str()
                            .filter(|s| s.starts_with("https://"))
                            .map(str::to_owned);
                        let homepage = repo["homepage"]
                            .as_str()
                            .filter(|s| s.starts_with("https://"))
                            .map(str::to_owned);
                        for cand in &mut list {
                            cand.stars = stars;
                            cand.forks = forks;
                            cand.repo_url = repo_url.clone();
                            cand.homepage = homepage.clone();
                        }
                    }
                }
                Ok(list)
            }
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
                            published_at: entry.published_at,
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
        let published_at = release["published_at"]
            .as_str()
            .or_else(|| release["released_at"].as_str())
            .map(str::to_owned);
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
                published_at: published_at.clone(),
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
