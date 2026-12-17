//! DSH metadata only. No imports, registry fetches, npm scripts or Git clones.
use crate::market::MarketPluginSummary;
use agistack_net_guard::url::Url;
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn label(v: &Value) -> Option<&str> {
    v.as_str()
        .or_else(|| v["en"].as_str())
        .or_else(|| v.as_object()?.values().find_map(Value::as_str))
        .filter(|s| !s.trim().is_empty())
}

fn relative(s: &str) -> bool {
    !s.contains(['\\', ':', '\0'])
        && s.strip_prefix("./")
            .unwrap_or(s)
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
}

fn safe_web(s: &str) -> bool {
    Url::parse(s).is_ok_and(|u| {
        matches!(u.scheme(), "https" | "http")
            && u.username().is_empty()
            && u.password().is_none()
            && u.fragment().is_none()
            && u.query().is_none()
    })
}

fn source_type(source: &Value) -> Option<&'static str> {
    match source["type"].as_str()? {
        "npm"
            if source
                .get("registry")
                .is_none_or(|v| v.as_str().is_some_and(safe_web)) =>
        {
            Some("npm")
        }
        "git"
            if source["url"]
                .as_str()
                .is_some_and(|u| u.starts_with("https://") && safe_web(u))
                && source["commit"].as_str().is_some_and(|s| {
                    s.len() == 40
                        && s.bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                })
                && source
                    .get("path")
                    .is_none_or(|p| p.as_str().is_some_and(relative)) =>
        {
            Some("git")
        }
        _ => None,
    }
}

/// Translate the supported metadata subset to read-only search results.
/// Never pass through an install_spec, URL, runtime, or grants supplied by a source.
pub(crate) fn index(
    body: &Value,
    index_id: &str,
    base: &str,
) -> Result<Vec<MarketPluginSummary>, String> {
    if body["format"] != 1 || body.get("packages").is_some() {
        return Err("$.format: expected unambiguous DSH format 1".into());
    }
    label(&body["title"]).ok_or("$.title: missing market title")?;
    let plugins = body["plugins"]
        .as_array()
        .ok_or("$.plugins: expected array")?;
    let mut names = BTreeSet::new();
    let mut packages = Vec::new();
    for (i, p) in plugins.iter().enumerate() {
        let at = format!("$.plugins[{i}]");
        let name = p["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && names.insert(*s))
            .ok_or_else(|| format!("{at}.name: missing or duplicate name"))?;
        let entries = p["versions"]
            .as_array()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("{at}.versions: expected nonempty array"))?;
        let mut versions = Vec::new();
        let mut seen = BTreeSet::new();
        let mut sources = BTreeSet::new();
        for (j, v) in entries.iter().enumerate() {
            let path = format!("{at}.versions[{j}]");
            let version = v["version"]
                .as_str()
                .filter(|s| semver::Version::parse(s).is_ok() && seen.insert(*s))
                .ok_or_else(|| format!("{path}.version: invalid or duplicate version"))?;
            let timestamp = v["publishTimestamp"]
                .as_u64()
                .and_then(|s| i64::try_from(s).ok())
                .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
                .ok_or_else(|| format!("{path}.publishTimestamp: invalid timestamp"))?;
            sources.insert(
                source_type(&v["source"])
                    .ok_or_else(|| format!("{path}.source: invalid npm or git source"))?,
            );
            versions.push(json!({"version":version,"published_at":timestamp.to_rfc3339()}));
        }
        let icon = p["icon"]
            .as_str()
            .and_then(|s| Url::parse(base).ok()?.join(s).ok())
            .filter(|url| safe_web(url.as_str()))
            .map(|u| u.to_string());
        // An opaque preview key prevents merging foreign versions with a
        // similarly named installed package or another index.
        let id = crate::market_download::sha256_hex(
            &serde_json::to_vec(&(index_id, name)).map_err(|e| e.to_string())?,
        );
        packages.push(json!({"id":format!("dsh-preview-{id}"),"name":name,"versions":versions,
            "icon":icon,"author":p["author"].as_str(),"description":label(&p["description"]).or_else(||label(&p["title"])),
            "category":"DSH","keywords":sources}));
    }
    let mut items = crate::market_parsers::parse_dsh_v1_index(
        &json!({"version":1,"packages":packages}),
        index_id,
        base,
    )?;
    for item in &mut items {
        item.install_spec.clear();
    }
    Ok(items)
}

/// Offline inspection deliberately omits scripts, arbitrary fields and secrets.
pub fn preview(metadata: &Value, base: &str) -> Result<Value, String> {
    if metadata.get("format").is_some() || metadata.get("packages").is_some() {
        let items = crate::market_parsers::parse_dsh_v1_index(metadata, "preview", base)?;
        return Ok(
            json!({"kind":if metadata.get("format").is_some() {"dsh"} else {"agistack"},"items":items}),
        );
    }
    let name = metadata["name"]
        .as_str()
        .ok_or("$.name: missing package name")?;
    let version = metadata["version"]
        .as_str()
        .ok_or("$.version: missing package version")?;
    semver::Version::parse(version).map_err(|_| "$.version: expected SemVer")?;
    let dsh = metadata["dsh"]
        .as_object()
        .ok_or("$.dsh: missing DSH metadata")?;
    if dsh.get("manifestVersion").is_some_and(|v| v != 1) {
        return Err("$.dsh.manifestVersion: unsupported version".into());
    }
    let patches = patch_files(&metadata["dsh"]["bundle"]["patch"])?;
    Ok(
        json!({"kind":"dsh-package","name":name,"version":version,"patches":patches,"installable":false}),
    )
}

pub(crate) fn patch_files(patch: &Value) -> Result<Vec<String>, String> {
    let entries = match patch {
        Value::Null => return Ok(Vec::new()),
        Value::Array(arr) => arr.as_slice(),
        _ => std::slice::from_ref(patch),
    };
    entries
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| relative(s))
                .map(|s| s.strip_prefix("./").unwrap_or(s).to_owned())
                .ok_or_else(|| "$.dsh.bundle.patch: expected a relative package path".into())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sources_cannot_supply_install_targets() {
        let mut data = json!({"format":1,"title":"M","plugins":[{"name":"p","icon":"p.svg","versions":[{
            "version":"1.0.0","publishTimestamp":1,"source":{"type":"npm"},"downloadUrl":"https://invalid.example/tool.agipkg"
        }]}]});
        let items = index(&data, "a", "https://example.org/i/index.json").unwrap();
        assert_eq!(
            items[0].icon_url.as_deref(),
            Some("https://example.org/i/p.svg")
        );
        assert!(items[0].install_spec.is_empty());
        assert!(items[0].versions[0].download_url.is_none());
        data["plugins"][0]["versions"][0]["source"] = json!({"type":"git","url":"https://example.org/repo","commit":"a".repeat(40),"path":"../private"});
        assert!(index(&data, "a", "").is_err());
        assert!(patch_files(&json!(["./a", "../b"])).is_err());
    }
}
