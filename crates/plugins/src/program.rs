//! Signed, target-specific stdio programs. Only the CLI looks for build
//! outputs. Installation never resolves a signed entry via PATH or settings.
use agistack_runtime::{PluginManifestV2, PluginRuntimeKind};
use ring::digest;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

// Preserve the existing archive limits, including for unstripped debug binaries.
const CHUNK: usize = 12 * 1024 * 1024;
const LIMIT: u64 = 48 * 1024 * 1024;

pub(crate) struct Program {
    pub path: PathBuf,
    pub sha256: String,
    _root: tempfile::TempDir,
}

fn err(e: impl std::fmt::Display) -> String {
    format!("MCP program: {e}")
}
fn target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}
fn valid_target(key: &str) -> bool {
    key.len() <= 64
        && key.split_once('-').is_some_and(|(os, arch)| {
            [os, arch].iter().all(|v| {
                !v.is_empty()
                    && v.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
}
fn filename(name: &str, platform: &str) -> String {
    if platform.starts_with("windows-") {
        format!("{name}.exe")
    } else {
        name.into()
    }
}
fn part_path(name: &str, platform: &str, index: usize) -> String {
    format!("backend/programs/{platform}/{name}/{index}.part")
}

fn checked_name(raw: &Value) -> Result<&str, String> {
    let name = raw["program"]
        .as_str()
        .ok_or("missing signed MCP program")?;
    if !(1..=96).contains(&name.len())
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || raw["sidecar_bin"] != name
        || raw["transport"] != "stdio"
        || ["command", "program_sha256", "url"]
            .iter()
            .any(|key| raw.get(key).is_some())
    {
        return Err("invalid signed MCP program declaration".into());
    }
    Ok(name)
}

pub(crate) fn check_transport(m: &PluginManifestV2) -> Result<(), String> {
    let signed = m.runtime.parallel && m.runtime.kind == PluginRuntimeKind::Mcp;
    if signed && m.runtime.mcp_servers.is_empty() {
        return Err("missing signed MCP program".into());
    }
    let mut programs = std::collections::BTreeSet::new();
    for raw in &m.runtime.mcp_servers {
        if !signed {
            if raw.get("program").is_some()
                || raw.get("program_variants").is_some()
                || raw.get("program_sha256").is_some()
            {
                return Err("signed program requires parallel MCP".into());
            }
            continue;
        }
        if !programs.insert(checked_name(raw)?) {
            return Err("duplicate MCP program".into());
        }
    }
    Ok(())
}

/// A publisher may supply multiple targets under programs/<os>-<arch>/. For
/// first party builds the matching sibling of the CLI is the local variant.
/// The lookup is limited to conventional MCP siblings and never searches PATH.
pub fn stage_program(source: &Path, stage: &Path, raw: &mut Value) -> Result<(), String> {
    let name = checked_name(raw)?;
    if raw.get("program_variants").is_some() {
        return Err("program_variants is generated".into());
    }
    let supplied = source.join("programs");
    let mut candidates = BTreeMap::new();
    if supplied.try_exists().map_err(err)? {
        if !supplied.symlink_metadata().map_err(err)?.is_dir() {
            return Err("invalid programs directory".into());
        }
        for dir in fs::read_dir(&supplied).map_err(err)? {
            let dir = dir.map_err(err)?;
            let key = dir
                .file_name()
                .into_string()
                .map_err(|_| "invalid program target")?;
            if !valid_target(&key) || !dir.file_type().map_err(err)?.is_dir() {
                return Err("invalid MCP program target".into());
            }
            let binary = dir.path().join(filename(name, &key));
            if binary.try_exists().map_err(err)? {
                candidates.insert(key, binary);
            }
        }
    } else if name.starts_with("agistack-") && name.ends_with("-mcp") {
        let bin = std::env::current_exe()
            .map_err(err)?
            .with_file_name(filename(name, &target()));
        candidates.insert(target(), bin);
    }
    if candidates.is_empty() {
        return Err(format!("missing build output for {name}"));
    }
    let mut rows = BTreeMap::new();
    let mut remaining = crate::archive::MAX_ARCHIVE_TOTAL_BYTES;
    for (platform, path) in candidates {
        let limit = LIMIT.min(remaining);
        let bytes = crate::agipkg::read_file(&path, limit).map_err(|reason| {
            if path.symlink_metadata().is_ok_and(|s| s.is_file() && s.len() > limit) {
                return format!("{name} for {platform} exceeds {limit} bytes; strip debug symbols before packing");
            }
            format!(
                "build {name} for {platform} before packing, or supply programs/<os>-<arch>/{name}: {reason}"
            )
        })?;
        if bytes.is_empty() {
            return Err("empty program".into());
        }
        remaining -= bytes.len() as u64;
        for (i, chunk) in bytes.chunks(CHUNK).enumerate() {
            let part = stage.join(part_path(name, &platform, i));
            fs::create_dir_all(part.parent().ok_or("missing staging directory")?).map_err(err)?;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(part)
                .map_err(err)?
                .write_all(chunk)
                .map_err(err)?;
        }
        rows.insert(
            platform,
            json!({"bytes":bytes.len(),"sha256":crate::agipkg::sha256(&bytes)}),
        );
    }
    raw["program_variants"] = json!(rows);
    Ok(())
}

fn checked_size(row: &Value) -> Result<usize, String> {
    let size = row["bytes"]
        .as_u64()
        .filter(|n| (1..=LIMIT).contains(n))
        .ok_or("invalid MCP program size")?;
    if !row["sha256"]
        .as_str()
        .is_some_and(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("invalid MCP program digest".into());
    }
    Ok(size as usize)
}

pub(crate) fn validate(
    m: &PluginManifestV2,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    check_transport(m)?;
    if m.runtime.kind != PluginRuntimeKind::Mcp || !m.runtime.parallel {
        return Ok(());
    }
    for raw in &m.runtime.mcp_servers {
        let name = checked_name(raw)?;
        let variants = raw["program_variants"]
            .as_object()
            .filter(|v| !v.is_empty())
            .ok_or("missing signed MCP program variants")?;
        for (platform, row) in variants {
            if !valid_target(platform) {
                return Err("invalid MCP program target".into());
            }
            let size = checked_size(row)?;
            let mut hash = digest::Context::new(&digest::SHA256);
            for i in 0..size.div_ceil(CHUNK) {
                let part = part_path(name, platform, i);
                let bytes = files.get(&part).ok_or("missing program fragment")?;
                hash.update(bytes);
                if bytes.len() != CHUNK.min(size - i * CHUNK) {
                    return Err("missing or invalid program fragment".into());
                }
            }
            if row["sha256"] != crate::agipkg::digest_hex(hash.finish()) {
                return Err("signed MCP program digest mismatch".into());
            }
        }
    }
    Ok(())
}

/// Read exactly the signed fragments into a private, instance-owned file.
/// No writable executable exists and no installed file is made executable.
pub(crate) fn resolve(root: &Path, raw: &Value) -> Result<Option<Program>, String> {
    if raw.get("program").is_none() {
        return Ok(None);
    }
    let name = checked_name(raw)?;
    let platform = target();
    let row = raw["program_variants"]
        .get(&platform)
        .ok_or("MCP program unavailable on this target")?;
    let size = checked_size(row)?;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let private = builder.prefix("agistack-stdio-").tempdir().map_err(err)?;
    let path = private.path().join(filename(name, &platform));
    let mut output = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .map_err(err)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let base = root.canonicalize().map_err(err)?;
    for i in 0..size.div_ceil(CHUNK) {
        let part = base.join(part_path(name, &platform, i));
        if part.canonicalize().map_err(err)? != part {
            return Err("unsafe MCP program path".into());
        }
        let len = CHUNK.min(size - i * CHUNK);
        let chunk = crate::agipkg::read_file(&part, len as u64)?;
        if chunk.len() != len {
            return Err("truncated MCP program".into());
        }
        hash.update(&chunk);
        output.write_all(&chunk).map_err(err)?;
    }
    let sha256 = crate::agipkg::digest_hex(hash.finish());
    if row["sha256"] != sha256 {
        return Err("signed MCP program digest mismatch".into());
    }
    drop(output);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).map_err(err)?;
    }
    Ok(Some(Program {
        path,
        sha256,
        _root: private,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn raw() -> Value {
        json!({"name":"example","transport":"stdio","program":"agistack-example-mcp","sidecar_bin":"agistack-example-mcp"})
    }

    #[test]
    fn oversized_program_reports_the_size_limit_before_staging() {
        let stage = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let folder = source.path().join("programs").join(target());
        fs::create_dir_all(&folder).unwrap();
        fs::File::create(folder.join(filename("agistack-example-mcp", &target())))
            .unwrap()
            .set_len(LIMIT + 1)
            .unwrap();
        let error = stage_program(source.path(), stage.path(), &mut raw()).unwrap_err();
        assert!(error.contains(&format!("exceeds {LIMIT} bytes")), "{error}");
        assert_eq!(fs::read_dir(stage.path()).unwrap().count(), 0);
    }

    #[test]
    fn verified_program_is_owned_by_its_instance_and_rejects_changed_bytes() {
        let stage = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let file = source
            .path()
            .join("programs")
            .join(target())
            .join(filename("agistack-example-mcp", &target()));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"example program").unwrap();
        let mut server = raw();
        stage_program(source.path(), stage.path(), &mut server).unwrap();
        let first = resolve(stage.path(), &server).unwrap().unwrap();
        let second = resolve(stage.path(), &server).unwrap().unwrap();
        assert_eq!(first.sha256, second.sha256);
        assert_ne!(first.path, second.path);
        assert_eq!(fs::read(&first.path).unwrap(), b"example program");
        let path = first.path.clone();
        drop(first);
        assert!(!path.exists());
        assert!(second.path.exists());
        let part = part_path("agistack-example-mcp", &target(), 0);
        let mut manifest =
            PluginManifestV2::new("example.mcp", "Example", "1.0.0", PluginRuntimeKind::Mcp);
        manifest.runtime.parallel = true;
        manifest.runtime.mcp_servers = vec![server.clone()];
        let mut files = BTreeMap::from([(part.clone(), b"example program".to_vec())]);
        validate(&manifest, &files).unwrap();
        files.insert(part.clone(), b"changed program".to_vec());
        assert!(validate(&manifest, &files).is_err());
        fs::write(stage.path().join(part), b"changed program").unwrap();
        assert!(resolve(stage.path(), &server).is_err());
        server["program_variants"] = json!({});
        assert!(resolve(stage.path(), &server).is_err());
    }

    #[test]
    fn parallel_stdio_requires_signed_variants_and_forbids_program_override() {
        let mut m =
            PluginManifestV2::new("example.mcp", "Example", "1.0.0", PluginRuntimeKind::Mcp);
        m.runtime.parallel = true;
        m.runtime.mcp_servers = vec![raw()];
        assert!(crate::manifest::check_package_transport(&m).is_ok());
        assert!(validate(&m, &BTreeMap::new()).is_err());
        for key in ["command", "url"] {
            let mut bad = m.clone();
            bad.runtime.mcp_servers[0][key] = json!("/override");
            assert!(crate::manifest::check_package_transport(&bad).is_err());
        }
        m.runtime.mcp_servers[0]["program"] = json!("../untrusted");
        assert!(crate::manifest::check_package_transport(&m).is_err());
    }
}
