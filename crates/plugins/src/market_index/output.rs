//! Stage metadata in memory, publish content-addressed icons first, then
//! replace the index. Delete only verified assets of the preceding index.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use super::{read_file, sha256_hex, MAX_INDEX};

const MAX_ICON: usize = 256 * 1024;

pub(super) struct Icon {
    pub url: String,
    pub(super) bytes: Vec<u8>,
}

fn icon_path(id: &str, bytes: &[u8]) -> String {
    format!("icons/{id}-{}.svg", &sha256_hex(bytes)[..8])
}

pub(super) fn icon(id: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<Icon>, String> {
    let Some(bytes) = files.get("icon.svg") else {
        return Ok(None);
    };
    let text = std::str::from_utf8(bytes).map_err(|_| "invalid UTF-8 SVG")?;
    if !agistack_runtime::is_valid_plugin_id(id) || bytes.len() > MAX_ICON || !text.contains("<svg")
    {
        return Err("invalid plugin id or SVG icon (256 KiB maximum)".into());
    }
    validate_svg(text)?;
    if bytes.len() <= 16 * 1024 {
        Ok(Some(Icon {
            url: format!("data:image/svg+xml;base64,{}", STANDARD.encode(bytes)),
            bytes: Vec::new(),
        }))
    } else {
        Ok(Some(Icon {
            url: icon_path(id, bytes),
            bytes: bytes.clone(),
        }))
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temp = path.with_file_name(format!(".index-{}.tmp", uuid::Uuid::new_v4()));
    let mut file = fs::File::create_new(&temp).map_err(|e| e.to_string())?;
    let result = file
        .write_all(bytes)
        .and_then(|_| file.sync_all())
        .and_then(|_| {
            drop(file);
            fs::rename(&temp, path)
        });
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|e| format!("write {}: {e}", path.display()))
}

fn stale_icons(old: &Value, root: &Path, keep: &BTreeSet<&str>) -> Vec<PathBuf> {
    let mut stale = Vec::new();
    for entry in old["packages"].as_array().into_iter().flatten() {
        let (Some(id), Some(url)) = (entry["id"].as_str(), entry["icon"].as_str()) else {
            continue;
        };
        if !agistack_runtime::is_valid_plugin_id(id) || keep.contains(url) {
            continue;
        }
        let Some(hash) = url
            .strip_prefix(&format!("icons/{id}-"))
            .and_then(|v| v.strip_suffix(".svg"))
        else {
            continue;
        };
        if hash.len() != 8 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let path = root.join(url);
        if read_file(&path, MAX_ICON).is_ok_and(|bytes| icon_path(id, &bytes) == url) {
            stale.push(path);
        }
    }
    stale
}

pub(super) fn publish(path: &Path, index: &Value, icons: Vec<Icon>) -> Result<(), String> {
    let mut data = serde_json::to_vec_pretty(index).map_err(|e| e.to_string())?;
    data.push(b'\n');
    if data.len() > MAX_INDEX {
        return Err("generated index exceeds 8 MiB".into());
    }
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let directory = root.join("icons");
    if directory
        .symlink_metadata()
        .is_ok_and(|meta| !meta.is_dir())
    {
        return Err("icons must be a real directory".into());
    }
    let old = read_file(path, MAX_INDEX)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    let keep = icons.iter().map(|i| i.url.as_str()).collect();
    let stale = stale_icons(&old, root, &keep);
    for icon in icons.iter().filter(|i| !i.bytes.is_empty()) {
        fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        let file = root.join(&icon.url);
        if file.symlink_metadata().is_ok() {
            if read_file(&file, MAX_ICON)? != icon.bytes {
                return Err("icon file collision".into());
            }
        } else {
            write_atomic(&file, &icon.bytes)?;
        }
    }
    write_atomic(path, &data)?;
    for file in stale {
        fs::remove_file(file).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(super) fn sig_path(index_path: &Path) -> PathBuf {
    let mut os = index_path.as_os_str().to_os_string();
    os.push(".sig");
    PathBuf::from(os)
}

pub(super) fn sign_index(index_path: &Path, key_path: &Path) -> Result<String, String> {
    let bytes = read_file(index_path, MAX_INDEX)?;
    let (key_id, sig_bytes) = crate::agipkg::sign_detached(&bytes, key_path)?;
    write_atomic(&sig_path(index_path), &sig_bytes)?;
    Ok(key_id)
}

pub(crate) fn verify_index_bytes(
    index_bytes: &[u8],
    sig_bytes: &[u8],
    trusted_keys: Option<&Path>,
    expected_pubkey: Option<&str>,
) -> Result<(String, bool), String> {
    crate::agipkg::verify_detached(index_bytes, sig_bytes, trusted_keys, expected_pubkey)
}

// A standalone SVG can be opened as a document under the market origin.
fn validate_svg(text: &str) -> Result<(), String> {
    use xmlparser::{ElementEnd, Token, Tokenizer};
    const INVALID: &str = "market icons must be passive, self-contained SVG";
    let mut stack = Vec::new();
    let mut root = false;
    for token in Tokenizer::from(text) {
        match token.map_err(|_| INVALID)? {
            Token::ElementStart { prefix, local, .. } => {
                let name = local.as_str();
                if !prefix.is_empty()
                    || stack.len() >= 64
                    || (stack.is_empty() && (root || name != "svg"))
                    || !matches!(
                        name,
                        "svg"
                            | "g"
                            | "title"
                            | "desc"
                            | "defs"
                            | "symbol"
                            | "use"
                            | "path"
                            | "rect"
                            | "line"
                            | "circle"
                            | "ellipse"
                            | "polygon"
                            | "polyline"
                            | "linearGradient"
                            | "radialGradient"
                            | "stop"
                            | "mask"
                            | "clipPath"
                            | "text"
                            | "tspan"
                            | "pattern"
                    )
                {
                    return Err(INVALID.into());
                }
                root = true;
                stack.push(name);
            }
            Token::Attribute {
                prefix,
                local,
                value,
                ..
            } => {
                let key = local.as_str().to_ascii_lowercase();
                let raw = value.as_str();
                if (prefix.as_str() == "xmlns"
                    && key == "xlink"
                    && raw == "http://www.w3.org/1999/xlink")
                    || (key == "xmlns" && raw == "http://www.w3.org/2000/svg")
                {
                    continue;
                }
                let val = raw.to_ascii_lowercase();
                if !(prefix.is_empty() || prefix.as_str() == "xlink" && key == "href")
                    || key.starts_with("on")
                    || matches!(key.as_str(), "xmlns" | "style" | "src" | "base")
                    || (key == "href" && !val.starts_with('#'))
                    || val.contains(['&', '\\', ':', '@'])
                    || val.contains("/*")
                    || (val.contains("url")
                        && !(val.starts_with("url(#")
                            && val.ends_with(')')
                            && val.matches('(').count() == 1))
                {
                    return Err(INVALID.into());
                }
            }
            Token::ElementEnd { end, .. } => match end {
                ElementEnd::Close(prefix, name)
                    if !prefix.is_empty() || stack.pop() != Some(name.as_str()) =>
                {
                    return Err(INVALID.into())
                }
                ElementEnd::Empty => {
                    stack.pop().ok_or(INVALID)?;
                }
                _ => {}
            },
            Token::Comment { .. } | Token::Text { .. } => {}
            Token::Declaration { encoding, .. }
                if encoding.is_none_or(|e| e.as_str().eq_ignore_ascii_case("utf-8")) => {}
            _ => return Err(INVALID.into()),
        }
    }
    if !root || !stack.is_empty() {
        return Err(INVALID.into());
    }
    Ok(())
}
