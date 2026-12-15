//! JS_ReadObject accepts trusted bytecode only. A cache file, including all
//! its hashes, is untrusted until matched against the digest of bytes produced
//! by this process. On restart the first use recompiles from verified source.
use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use agistack_core::ports::{CoreError, CoreResult};
use sha2::{Digest, Sha256};

use super::super::{MAX_VALIDATED_JS_SOURCE_BYTES, QUICKJS_PTC_WASM};
use super::guest::Guest;

const FORMAT: &[u8] = b"AGIQJSC\x01quickjs-ng-0.18.0\0";
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_ENTRIES: usize = 32;
type Hash = [u8; 32];

#[derive(Clone)]
enum Artifact {
    Memory(Arc<[u8]>),
    File { path: PathBuf, trusted: Hash },
}

static CACHE: Mutex<VecDeque<(Hash, Artifact)>> = Mutex::new(VecDeque::new());

fn header(source: &str, wrapped: &str) -> Vec<u8> {
    static ENGINE: OnceLock<Hash> = OnceLock::new();
    let mut out = FORMAT.to_vec();
    out.extend_from_slice(ENGINE.get_or_init(|| Sha256::digest(QUICKJS_PTC_WASM).into()));
    out.extend_from_slice(&Sha256::digest(source));
    out.extend_from_slice(&Sha256::digest(wrapped));
    out
}

pub(in crate::ptc) fn compile_artifact(source: &str, script: &str) -> CoreResult<Vec<u8>> {
    let code = get(source, script, None)?;
    let mut bytes = header(source, script);
    bytes.extend_from_slice(&code);
    Ok(bytes)
}

/// Only call after authenticating the archive and the publisher. A digest
/// match binds this bytecode to the engine and driver but is not a signature.
pub(super) fn compatible<'a>(source: &str, script: &str, bytes: &'a [u8]) -> Option<&'a [u8]> {
    if bytes.len() > MAX_BYTES
        || source.len() > MAX_VALIDATED_JS_SOURCE_BYTES
        || script.len() > MAX_BYTES
    {
        return None;
    }
    bytes
        .strip_prefix(header(source, script).as_slice())
        .filter(|code| !code.is_empty())
}

impl Artifact {
    fn read(&self, header: &[u8]) -> Option<Arc<[u8]>> {
        match self {
            Self::Memory(code) => Some(Arc::clone(code)),
            Self::File { path, trusted } => {
                if !fs::symlink_metadata(path).ok()?.is_file() {
                    return None;
                }
                let mut data = Vec::new();
                fs::File::open(path)
                    .ok()?
                    .take((MAX_BYTES + 1) as u64)
                    .read_to_end(&mut data)
                    .ok()?;
                if data.len() > MAX_BYTES || Hash::from(Sha256::digest(&data)) != *trusted {
                    return None;
                }
                data.strip_prefix(header).map(Arc::from)
            }
        }
    }
}

fn persist(dir: &Path, header: &[u8], bytes: &[u8]) -> std::io::Result<Artifact> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{:x}.qjsc", Sha256::digest(header)));
    let tmp = dir.join(format!(
        ".qjs-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::File::create_new(&tmp)?;
    let write = file.write_all(header).and_then(|_| file.write_all(bytes));
    drop(file);
    if let Err(e) = write.and_then(|_| fs::rename(&tmp, &path)) {
        let _ = fs::remove_file(tmp);
        return Err(e);
    }
    let trusted = Sha256::new()
        .chain_update(header)
        .chain_update(bytes)
        .finalize()
        .into();
    Ok(Artifact::File { path, trusted })
}

pub(super) fn get(source: &str, script: &str, dir: Option<&Path>) -> CoreResult<Arc<[u8]>> {
    if source.len() > MAX_VALIDATED_JS_SOURCE_BYTES || script.len() > MAX_BYTES {
        return Err(CoreError::Tool(
            "JavaScript source exceeds validation limit".into(),
        ));
    }
    let header = header(source, script);
    let key: Hash = Sha256::digest(&header).into();
    let cached = CACHE.lock().ok().and_then(|entries| {
        entries
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.clone())
    });
    let hit = cached.as_ref().and_then(|v| v.read(&header));
    let code = match hit {
        Some(bytes) if dir.is_none() => return Ok(bytes),
        Some(bytes) => bytes,
        None => Arc::from(Guest::compile(script)?),
    };
    if code.len() + header.len() > MAX_BYTES {
        return Err(CoreError::Tool(
            "QuickJS bytecode exceeds cache limit".into(),
        ));
    }
    // A read-only cache directory must not prevent activation. A changed
    // on-disk entry is replaced, never passed to the bytecode reader.
    let previous = match &cached {
        Some(Artifact::File { path, .. }) => path.parent(),
        _ => None,
    };
    let entry = dir
        .or(previous)
        .and_then(|dir| persist(dir, &header, &code).ok())
        .unwrap_or_else(|| Artifact::Memory(Arc::clone(&code)));
    if let Ok(mut entries) = CACHE.lock() {
        entries.retain(|(k, _)| *k != key);
        entries.push_front((key, entry));
        entries.truncate(MAX_ENTRIES);
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_real_bytecode_and_repairs_untrusted_cache_from_source() {
        let dir = std::env::temp_dir().join(format!("agistack-qjs-cache-{}", std::process::id()));
        let source = "async (req) => ({ unique: req.input + 42 })";
        let code = get(source, source, Some(&dir)).unwrap();
        assert_ne!(&*code, source.as_bytes());
        let file = dir.join(format!("{:x}.qjsc", Sha256::digest(header(source, source))));
        let original = fs::read(&file).unwrap();
        assert_eq!(&original[header(source, source).len()..], &*code);
        let mut changed = original.clone();
        *changed.last_mut().unwrap() ^= 1;
        fs::write(&file, changed).unwrap();
        assert_eq!(get(source, source, None).unwrap(), code);
        assert_eq!(fs::read(&file).unwrap(), original);
        assert_ne!(get(source, "async () => 22", None).unwrap(), code);
        assert!(get("bad-js", "async (", Some(&dir)).is_err());
        fs::remove_file(file).unwrap();
        let _ = fs::remove_dir(dir);
    }
}

#[cfg(test)]
mod artifact_tests {
    use super::*;

    #[test]
    fn portable_bytecode_requires_a_matching_engine_source_and_driver() {
        let source = "const value = 7;";
        let driver = "async function run(){return 7}";
        let mut packed = compile_artifact(source, driver).unwrap();
        assert_eq!(packed, compile_artifact(source, driver).unwrap());
        assert!(compatible("other", driver, &packed).is_none());
        assert!(compatible(source, "other", &packed).is_none());
        assert!(compatible(source, driver, &packed[..10]).is_none());
        assert_eq!(
            compatible(source, driver, &packed).unwrap(),
            &*get(source, driver, None).unwrap()
        );
        packed[FORMAT.len()] ^= 1;
        assert!(compatible(source, driver, &packed).is_none());
    }
}
