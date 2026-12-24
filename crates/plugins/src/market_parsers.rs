//! Dual-format Plugin Market Index parsers (DSH Format 1 `index.json` +
//! `dsh-plugin-hub` short-key API payload), safe package README reader, and
//! CJK-bigram-aware relevance scoring.

use std::path::Path;

use agistack_runtime::PluginRuntimeKind;
use serde_json::Value;

use crate::manifest::{sanitize_plugin_id, SemVer};
use crate::market::{MarketPluginSummary, MarketVersionEntry, LOCAL_SPEC_PREFIX};

const MAX_README_BYTES: usize = 1024 * 1024;

// DSH can use a display name as the install spec. Reject reserved identities
// for both freshly parsed records and caches created by older hosts.
pub(crate) fn valid_remote_item(item: &MarketPluginSummary) -> bool {
    [&item.name, &item.id, &item.install_spec]
        .iter()
        .all(|s| !s.trim_start().starts_with(LOCAL_SPEC_PREFIX))
        && item.versions.iter().all(|v| v.install_spec.is_none())
}

pub fn parse_dsh_v1_index(
    payload: &Value,
    index_id: &str,
    base_url: &str,
) -> Result<Vec<MarketPluginSummary>, String> {
    if payload.get("format").is_some() {
        return crate::dsh_preview::index(payload, index_id, base_url);
    }
    let obj = payload
        .as_object()
        .ok_or_else(|| "$: expected JSON object for DSH Format 1 index".to_string())?;
    let version = obj
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| "$.version: missing integer version field".to_string())?;
    if version != 1 {
        return Err(format!(
            "$.version: unsupported index format {version}, expected 1"
        ));
    }
    let packages = obj
        .get("packages")
        .and_then(Value::as_array)
        .ok_or_else(|| "$.packages: expected array of plugin entries".to_string())?;

    let mut out = Vec::with_capacity(packages.len());
    for (idx, pkg) in packages.iter().enumerate() {
        let p = pkg
            .as_object()
            .ok_or_else(|| format!("$.packages[{idx}]: expected object"))?;
        let name = p
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("$.packages[{idx}].name: required non-empty string"))?;
        let id = p
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| sanitize_plugin_id(name));

        let summary_platforms = extract_string_array(p.get("platforms"));
        let mut versions: Vec<MarketVersionEntry> = Vec::new();
        if let Some(arr) = p.get("versions").and_then(Value::as_array) {
            for (v_idx, v) in arr.iter().enumerate() {
                let Some(vo) = v.as_object() else {
                    continue;
                };
                let Some(ver) = vo
                    .get("version")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                else {
                    continue;
                };
                let engine_range = vo
                    .get("engines")
                    .and_then(|e| e.get("agistack").or_else(|| e.get("dsh")))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        vo.get("engine_range")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .or_else(|| {
                        vo.get("compatibility")?
                            .get("host_api")?
                            .as_str()
                            .map(str::to_owned)
                    });
                let prerelease = vo
                    .get("prerelease")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| ver.contains('-'));
                let contracts = parse_version_contracts(vo, &summary_platforms, idx, v_idx)?;
                versions.push(MarketVersionEntry {
                    install_spec: None,
                    signer_key_id: vo
                        .get("signer_key_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    version: ver,
                    prerelease,
                    engine_range,
                    published_at: vo
                        .get("publishedAt")
                        .or_else(|| vo.get("published_at"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    download_url: vo
                        .get("downloadUrl")
                        .or_else(|| vo.get("download_url"))
                        .or_else(|| vo.get("tarball"))
                        .and_then(Value::as_str)
                        .map(|raw| resolve_relative_url(base_url, raw)),
                    sha256: vo
                        .get("sha256")
                        .or_else(|| vo.get("checksum"))
                        .or_else(|| vo.get("integrity"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    contracts,
                    visibility: None,
                });
            }
        }

        // SemVer descending sort (newest stable first).
        versions.sort_by(
            |a, b| match (SemVer::parse(&a.version), SemVer::parse(&b.version)) {
                (Ok(sa), Ok(sb)) => sb.cmp(&sa),
                _ => b.version.cmp(&a.version),
            },
        );

        let latest_version = p
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| versions.first().map(|v| v.version.clone()))
            .unwrap_or_else(|| "0.1.0".to_string());
        let engine_range = p
            .get("engines")
            .and_then(|e| e.get("agistack").or_else(|| e.get("dsh")))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                versions
                    .iter()
                    .find(|v| v.version == latest_version)
                    .and_then(|v| v.engine_range.clone())
            });
        let icon_url = p
            .get("icon")
            .and_then(Value::as_str)
            .map(|rel| resolve_relative_url(base_url, rel));

        out.push(MarketPluginSummary {
            locales: p
                .get("locales")
                .and_then(Value::as_object)
                .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default(),
            id: id.clone(),
            name: name.to_string(),
            version: latest_version,
            description: p
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            author: p
                .get("author")
                .and_then(Value::as_str)
                .unwrap_or("community")
                .to_string(),
            category: p
                .get("category")
                .and_then(Value::as_str)
                .unwrap_or("extensions")
                .to_string(),
            kind: parse_plugin_kind(p.get("kind").and_then(Value::as_str)),
            keywords: extract_string_array(p.get("keywords")),
            index_id: index_id.to_string(),
            engine_range,
            platforms: summary_platforms,
            stars: p.get("stars").and_then(Value::as_u64).unwrap_or(0),
            forks: p.get("forks").and_then(Value::as_u64).unwrap_or(0),
            homepage: p
                .get("homepage")
                .and_then(Value::as_str)
                .map(str::to_string),
            repository: p
                .get("repository")
                .and_then(Value::as_str)
                .map(str::to_string),
            icon_url,
            updated_at: p
                .get("updatedAt")
                .or_else(|| p.get("updated_at"))
                .and_then(Value::as_str)
                .map(str::to_string),
            versions,
            install_spec: if p.get("install_spec").and_then(Value::as_str) == Some(&id)
                && agistack_runtime::is_valid_plugin_id(&id)
            {
                id.clone()
            } else {
                name.to_string()
            },
            installed: false,
            installed_version: None,
            update_available: false,
            compatibility: None,
            resolution: None,
        });
    }
    if !out.iter().all(valid_remote_item) {
        return Err("reserved local market identity in DSH index".into());
    }
    Ok(out)
}

fn parse_version_contracts(
    vo: &serde_json::Map<String, Value>,
    summary_platforms: &[String],
    pkg_idx: usize,
    ver_idx: usize,
) -> Result<Option<crate::compat_resolver::MarketVersionContracts>, String> {
    let raw_contracts = vo.get("contracts");
    let raw_hints = vo.get("compatibility_hints");
    if raw_contracts.is_none() && raw_hints.is_none() {
        return Ok(None);
    }

    let mut parsed = match raw_contracts {
        Some(raw) => {
            if !raw.is_object() {
                return Err(format!(
                    "$.packages[{pkg_idx}].versions[{ver_idx}].contracts: expected object"
                ));
            }
            let contracts: crate::compat_resolver::MarketVersionContracts =
                serde_json::from_value(raw.clone()).map_err(|e| {
                    format!("$.packages[{pkg_idx}].versions[{ver_idx}].contracts: {e}")
                })?;
            let semantic = agistack_runtime::CompatibilityContracts {
                service_contracts: contracts.service_contracts.clone(),
                profiles: contracts.profiles.clone(),
                required_capabilities: contracts.required_capabilities.clone(),
            };
            semantic
                .validate()
                .map_err(|e| format!("$.packages[{pkg_idx}].versions[{ver_idx}].contracts: {e}"))?;
            if let Some(host_api) = contracts.host_api.as_deref() {
                agistack_runtime::contract_version_satisfies("0.0.0", host_api).map_err(|e| {
                    format!("$.packages[{pkg_idx}].versions[{ver_idx}].contracts.host_api: {e}")
                })?;
            }
            contracts
        }
        None => crate::compat_resolver::MarketVersionContracts {
            platforms: summary_platforms.to_vec(),
            ..Default::default()
        },
    };

    if let Some(raw_hints) = raw_hints {
        let hints = raw_hints.as_object().ok_or_else(|| {
            format!(
                "$.packages[{pkg_idx}].versions[{ver_idx}].compatibility_hints: expected object"
            )
        })?;
        if let Some(val) = hints.get("min_host_version") {
            let s = val.as_str().ok_or_else(|| {
                format!("$.packages[{pkg_idx}].versions[{ver_idx}].compatibility_hints.min_host_version: expected string")
            })?;
            if parsed.min_host_version.is_none() {
                parsed.min_host_version = Some(s.to_owned());
            }
        }
        if let Some(val) = hints.get("min_client_version") {
            let s = val.as_str().ok_or_else(|| {
                format!("$.packages[{pkg_idx}].versions[{ver_idx}].compatibility_hints.min_client_version: expected string")
            })?;
            if parsed.min_client_version.is_none() {
                parsed.min_client_version = Some(s.to_owned());
            }
        }
        if let Some(val) = hints.get("verified_baselines") {
            let arr = val.as_array().ok_or_else(|| {
                format!("$.packages[{pkg_idx}].versions[{ver_idx}].compatibility_hints.verified_baselines: expected array")
            })?;
            let mut baselines = Vec::with_capacity(arr.len());
            for (b_idx, item) in arr.iter().enumerate() {
                let s = item.as_str().ok_or_else(|| {
                    format!("$.packages[{pkg_idx}].versions[{ver_idx}].compatibility_hints.verified_baselines[{b_idx}]: expected string")
                })?;
                baselines.push(s.to_owned());
            }
            if parsed.verified_baselines.is_empty() {
                parsed.verified_baselines = baselines;
            }
        }
    }

    Ok(Some(parsed))
}

/// Normalize compact `dsh-plugin-hub` (`api.dsh-plugin.org`) short-key catalog payloads:
/// `s=stars, o=owner/author, n=name, vr=version, c=category, t=tags/keywords,
/// f=forks, d=description, r=repository, v=verified, u=updated, a=added, sg=slug, fk=kind`.
pub fn parse_dsh_hub_catalog(
    payload: &Value,
    index_id: &str,
) -> Result<Vec<MarketPluginSummary>, String> {
    let arr = payload
        .as_array()
        .or_else(|| payload.get("items").and_then(Value::as_array))
        .or_else(|| payload.get("plugins").and_then(Value::as_array))
        .ok_or_else(|| {
            "$: expected array or {items|plugins} array for DSH Hub catalog".to_string()
        })?;

    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let o = item
            .as_object()
            .ok_or_else(|| format!("$[{idx}]: expected object"))?;
        let name = o
            .get("n")
            .or_else(|| o.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("$[{idx}].n: missing plugin name"))?;
        let id = o
            .get("sg")
            .or_else(|| o.get("id"))
            .and_then(Value::as_str)
            .map(sanitize_plugin_id)
            .unwrap_or_else(|| sanitize_plugin_id(name));
        let version = o
            .get("vr")
            .or_else(|| o.get("version"))
            .and_then(Value::as_str)
            .unwrap_or("0.1.0")
            .to_string();
        let author = o
            .get("o")
            .or_else(|| o.get("author"))
            .and_then(Value::as_str)
            .unwrap_or("community")
            .to_string();
        let description = o
            .get("d")
            .or_else(|| o.get("description"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let category = o
            .get("c")
            .or_else(|| o.get("category"))
            .and_then(Value::as_str)
            .unwrap_or("extensions")
            .to_string();
        let keywords = extract_string_array(o.get("t").or_else(|| o.get("keywords")));
        let stars = o
            .get("s")
            .or_else(|| o.get("stars"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let forks = o
            .get("f")
            .or_else(|| o.get("forks"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let repository = o
            .get("r")
            .or_else(|| o.get("repository"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let updated_at = o
            .get("u")
            .or_else(|| o.get("updated_at"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let kind = parse_plugin_kind(
            o.get("fk")
                .or_else(|| o.get("kind"))
                .and_then(Value::as_str),
        );

        out.push(MarketPluginSummary {
            locales: Default::default(),
            id,
            name: name.to_string(),
            version: version.clone(),
            description,
            author,
            category,
            kind,
            keywords,
            index_id: index_id.to_string(),
            engine_range: o.get("e").and_then(Value::as_str).map(str::to_string),
            platforms: Vec::new(),
            stars,
            forks,
            homepage: repository.clone(),
            repository,
            icon_url: None,
            updated_at: updated_at.clone(),
            versions: vec![MarketVersionEntry {
                install_spec: None,
                signer_key_id: None,
                prerelease: version.contains('-'),
                version,
                engine_range: None,
                published_at: updated_at,
                download_url: o
                    .get("downloadUrl")
                    .or_else(|| o.get("download_url"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                sha256: o
                    .get("sha256")
                    .or_else(|| o.get("checksum"))
                    .or_else(|| o.get("integrity"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                contracts: None,
                visibility: None,
            }],
            install_spec: name.to_string(),
            installed: false,
            installed_version: None,
            update_available: false,
            compatibility: None,
            resolution: None,
        });
    }
    if !out.iter().all(valid_remote_item) {
        return Err("reserved local market identity in hub catalog".into());
    }
    Ok(out)
}

/// Safely read a plugin package's `README.md` (1 MiB cap, traversal guard, frontmatter strip).
pub fn read_package_readme(package_dir: &Path) -> Option<String> {
    let root_canon = package_dir.canonicalize().ok()?;
    for candidate in ["README.md", "readme.md", "README.zh-CN.md"] {
        let p = root_canon.join(candidate);
        let Ok(canon) = p.canonicalize() else {
            continue;
        };
        if !canon.starts_with(&root_canon) || !canon.is_file() {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canon) else {
            continue;
        };
        if meta.len() as usize > MAX_README_BYTES {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&canon) {
            return Some(strip_yaml_frontmatter(&raw));
        }
    }
    None
}

fn strip_yaml_frontmatter(raw: &str) -> String {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix("---") {
        if let Some(end_idx) = rest.find("\n---") {
            return rest[end_idx + 4..].trim_start().to_string();
        }
    }
    raw.to_string()
}

/// CJK-bigram-aware relevance scoring across plugin id, name, description, keywords, and category.
pub fn score_plugin_match(item: &MarketPluginSummary, query: &str) -> i64 {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return 100;
    }
    let id_l = item.id.to_lowercase();
    let name_l = item.name.to_lowercase();
    let desc_l = item.description.to_lowercase();
    let cat_l = item.category.to_lowercase();
    let kw_l: Vec<String> = item.keywords.iter().map(|k| k.to_lowercase()).collect();

    let mut score = 0i64;
    if id_l == q || name_l == q {
        score += 500;
    } else if id_l.contains(&q) || name_l.contains(&q) {
        score += 220;
    }
    if desc_l.contains(&q) {
        score += 120;
    }
    if cat_l.contains(&q) {
        score += 80;
    }
    if kw_l.iter().any(|k| k == &q) {
        score += 180;
    } else if kw_l.iter().any(|k| k.contains(&q)) {
        score += 90;
    }

    // Tokenize whitespace words and CJK bigrams for multilingual queries.
    let tokens = tokenize_cjk_aware(&q);
    let haystack = format!("{id_l} {name_l} {desc_l} {cat_l} {}", kw_l.join(" "));
    let mut matched_tokens = 0i64;
    for tok in &tokens {
        if haystack.contains(tok.as_str()) {
            matched_tokens += 1;
        }
    }
    if !tokens.is_empty() && matched_tokens == tokens.len() as i64 {
        score += 60 + matched_tokens * 15;
    } else if matched_tokens > 0 {
        score += matched_tokens * 10;
    }
    score
}

fn tokenize_cjk_aware(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut ascii_buf = String::new();
    let mut cjk_chars: Vec<char> = Vec::new();

    let flush_cjk = |chars: &mut Vec<char>, out: &mut Vec<String>| {
        if chars.len() == 1 {
            out.push(chars[0].to_string());
        } else if chars.len() >= 2 {
            for win in chars.windows(2) {
                out.push(win.iter().collect());
            }
        }
        chars.clear();
    };

    for ch in text.chars() {
        if is_cjk(ch) {
            if !ascii_buf.is_empty() {
                tokens.push(std::mem::take(&mut ascii_buf));
            }
            cjk_chars.push(ch);
        } else if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            flush_cjk(&mut cjk_chars, &mut tokens);
            ascii_buf.push(ch);
        } else {
            if !ascii_buf.is_empty() {
                tokens.push(std::mem::take(&mut ascii_buf));
            }
            flush_cjk(&mut cjk_chars, &mut tokens);
        }
    }
    if !ascii_buf.is_empty() {
        tokens.push(ascii_buf);
    }
    flush_cjk(&mut cjk_chars, &mut tokens);
    tokens
}

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

fn resolve_relative_url(base_url: &str, rel: &str) -> String {
    if rel.starts_with("oci://")
        || rel.starts_with("data:image/svg+xml;base64,")
        || rel.starts_with("http://")
        || rel.starts_with("https://")
    {
        return rel.to_string();
    }
    if let Some((prefix, _)) = base_url.rsplit_once('/') {
        format!(
            "{prefix}/{}",
            rel.trim_start_matches("./").trim_start_matches('/')
        )
    } else {
        rel.to_string()
    }
}

fn extract_string_array(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_plugin_kind(raw: Option<&str>) -> PluginRuntimeKind {
    match raw.unwrap_or("").to_ascii_lowercase().as_str() {
        "native_module" | "native" => PluginRuntimeKind::NativeModule,
        "wasm_module" => PluginRuntimeKind::WasmModule,
        "wasm_js" | "wasm" | "js" => PluginRuntimeKind::WasmJs,
        "mcp" => PluginRuntimeKind::Mcp,
        _ => PluginRuntimeKind::Declarative,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_dsh_v1_index_with_semver_desc_sorting_and_json_path_errors() {
        let bad = json!({ "version": 2, "packages": [] });
        let err = parse_dsh_v1_index(&bad, "idx", "https://example.com/index.json").unwrap_err();
        assert!(err.contains("$.version"));

        let good = json!({
            "version": 1,
            "generatedAt": "2026-04-01T00:00:00Z",
            "packages": [
                {
                    "name": "@dsh/plugin-alpha",
                    "description": "Alpha helper",
                    "icon": "./icons/alpha.png",
                    "versions": [
                        { "version": "1.0.0" },
                        {
                            "version": "1.10.0",
                            "engines": { "dsh": "^0.2.0" },
                            "downloadUrl": "./archives/alpha-1.10.0.tar.gz",
                            "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                        },
                        { "version": "1.2.0" }
                    ]
                }
            ]
        });
        let parsed =
            parse_dsh_v1_index(&good, "dsh-idx", "https://market.example.com/v1/index.json")
                .unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].version, "1.10.0");
        assert_eq!(
            parsed[0].icon_url.as_deref(),
            Some("https://market.example.com/v1/icons/alpha.png")
        );
        assert_eq!(parsed[0].versions[0].version, "1.10.0");
        assert_eq!(
            parsed[0].versions[0].download_url.as_deref(),
            Some("https://market.example.com/v1/archives/alpha-1.10.0.tar.gz")
        );
        assert_eq!(
            parsed[0].versions[0].sha256.as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(parsed[0].versions[2].version, "1.0.0");
    }

    #[test]
    fn normalizes_dsh_plugin_hub_short_key_payload() {
        let payload = json!([
            {
                "n": "@dshplugin/code-review",
                "sg": "code-review",
                "o": "dshplugin",
                "vr": "2.4.4",
                "c": "productivity",
                "d": "中文代码审查助手",
                "t": ["review", "代码审查"],
                "s": 312,
                "f": 27,
                "r": "https://github.com/dshplugin/code-review",
                "u": "2026-04-05T12:00:00Z",
                "fk": "wasm_js"
            }
        ]);
        let items = parse_dsh_hub_catalog(&payload, "hub").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "code-review");
        assert_eq!(items[0].version, "2.4.4");
        assert_eq!(items[0].stars, 312);
        assert_eq!(items[0].kind, PluginRuntimeKind::WasmJs);
        assert!(score_plugin_match(&items[0], "代码审查") > 100);
    }
}
