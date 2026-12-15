//! Metadata only. The workspace provider enumerates the bound root, never a
//! path from a model. File contents still require the ordinary read pipeline.
use super::{error, text, ROOT};
use crate::plugins::{dev_workspace_fs::validate_mounted_root, tools_workspace::TOOLS_PLUGIN_ID};
use agistack_runtime::{PrincipalContext, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

pub(in crate::plugins) async fn source_inventory(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    folder: &str,
) -> RuntimeResult<Value> {
    host.events_request_to(
        principal,
        TOOLS_PLUGIN_ID,
        ROOT,
        json!({"workspace":folder, "source_inventory":true}),
    )
    .await
}

// A static, content-free policy. It mirrors the build and private directories
// of this project and also works outside Git. Do not parse project files,
// execute a VCS, or return excluded paths to the caller.
fn skip_directory(name: &str) -> bool {
    matches!(
        name,
        "target"
            | "node_modules"
            | "vendor"
            | "dist"
            | "build"
            | "out"
            | "coverage"
            | "__pycache__"
            | "venv"
            | "logs"
            | "tmp"
            | "cache"
            | "credentials"
            | "secrets"
            | "credential_vault"
            | "keys"
            | "private"
            | "bower_components"
    )
}

fn source_file(dir: &str, name: &str) -> bool {
    if matches!(
        name,
        "package-lock.json"
            | "npm-shrinkwrap.json"
            | "pnpm-lock.yaml"
            | "composer.lock"
            | "bun.lock"
            | "cargo.lock"
            | "yarn.lock"
    ) {
        return false;
    }
    if matches!(
        name,
        "dockerfile"
            | "makefile"
            | "gnumakefile"
            | "jenkinsfile"
            | "justfile"
            | "rakefile"
            | "gemfile"
            | "go.mod"
            | "cmakelists.txt"
            | "build"
            | "workspace"
    ) || dir == ".githooks" && !name.contains('.')
    {
        return true;
    }
    let Some((base, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if matches!(
        ext,
        "json" | "jsonc" | "yaml" | "yml" | "toml" | "ini" | "xml" | "properties"
    ) && (base.split(['.', '_', '-']).any(|s| {
        matches!(
            s,
            "secret"
                | "secrets"
                | "credential"
                | "credentials"
                | "token"
                | "password"
                | "key"
                | "private"
                | "local"
                | "keystore"
                | "env"
                | "serviceaccount"
        )
    }) || base.contains("service-account")
        || base.contains("service_account"))
    {
        return false;
    }
    const TYPES: &str = "rs ts tsx mts cts js mjs cjs jsx vue svelte astro css scss sass less html htm
        py pyi pyw rb php pl pm lua ex exs erl hrl hs ml mli fs fsx r jl swift objc kt kts java scala
        c h cc hh cpp hpp cxx hxx m mm cs go dart zig cu asm s sql graphql gql proto thrift sol
        sh bash zsh fish ps1 cmd bat awk tcl groovy gradle mk cmake dockerfile tf hcl
        toml yaml yml json jsonc xml properties ini";
    TYPES.split_ascii_whitespace().any(|v| v == ext)
}

const MAX_ENTRIES: usize = 100_000;
const MAX_PATH_BYTES: usize = 2 * 1024 * 1024;
const MAX_DEPTH: usize = 64;

#[derive(Default)]
struct Inventory {
    visited: usize,
    excluded: usize,
    bytes: usize,
    files: BTreeMap<String, (u64, Value)>,
}

fn unavailable<T>(_: T) -> agistack_runtime::RuntimeError {
    error("Incomplete workspace inventory. A directory or file could not be inspected.")
}

impl Inventory {
    fn entry(
        &mut self,
        dir: &str,
        name: &str,
        is_dir: bool,
        is_file: bool,
    ) -> RuntimeResult<Option<String>> {
        self.visited += 1;
        if self.visited > MAX_ENTRIES {
            return Err(error("Workspace inventory exceeds the entry limit"));
        }
        let lower = name.to_ascii_lowercase();
        let ci_root = dir.is_empty() && is_dir && matches!(name, ".github" | ".githooks");
        let eligible = if is_dir {
            !skip_directory(&lower)
        } else {
            is_file && source_file(dir, &lower)
        };
        if !eligible || name.starts_with('.') && !ci_root {
            self.excluded += 1;
            return Ok(None);
        }
        if name.contains(['\\', ':']) || name.chars().any(char::is_control) {
            return Err(error("Workspace inventory has an unsupported path"));
        }
        let path = if dir.is_empty() {
            name.to_owned()
        } else {
            format!("{dir}/{name}")
        };
        self.bytes += path.len();
        if self.bytes > MAX_PATH_BYTES {
            return Err(error("Workspace inventory exceeds the pathname limit"));
        }
        Ok(Some(path))
    }

    #[cfg(unix)]
    fn walk(&mut self, fd: &std::os::fd::OwnedFd, dir: &str, depth: usize) -> RuntimeResult<()> {
        use rustix::fs::{openat, statat, AtFlags, Dir, FileType, Mode};
        if depth > MAX_DEPTH {
            return Err(error(
                "Workspace inventory exceeds the directory depth limit",
            ));
        }
        for entry in Dir::read_from(fd).map_err(unavailable)? {
            let entry = entry.map_err(unavailable)?;
            let name = entry.file_name().to_str().map_err(unavailable)?;
            if matches!(name, "." | "..") {
                continue;
            }
            let info = statat(fd, name, AtFlags::SYMLINK_NOFOLLOW).map_err(unavailable)?;
            let kind = FileType::from_raw_mode(info.st_mode);
            let is_dir = kind == FileType::Directory;
            let Some(path) = self.entry(dir, name, is_dir, kind == FileType::RegularFile)? else {
                continue;
            };
            if is_dir {
                // Open each child relative to the pinned parent without following links.
                let child =
                    openat(fd, name, directory_flags(), Mode::empty()).map_err(unavailable)?;
                self.walk(&child, &path, depth + 1)?;
            } else {
                let size = u64::try_from(info.st_size).map_err(unavailable)?;
                self.files.insert(
                    path,
                    (
                        size,
                        json!([info.st_dev, info.st_ino, info.st_mtime, info.st_mtime_nsec]),
                    ),
                );
            }
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn walk(&mut self, root: &Path, dir: &str, depth: usize) -> RuntimeResult<()> {
        let parent = root.join(dir);
        if depth > MAX_DEPTH || parent.canonicalize().map_err(unavailable)? != parent {
            return Err(error("Workspace inventory directory unavailable"));
        }
        for item in parent.read_dir().map_err(unavailable)? {
            let item = item.map_err(unavailable)?;
            let name = item.file_name();
            let info = item.metadata().map_err(unavailable)?;
            let Some(path) = self.entry(
                dir,
                name.to_str().ok_or_else(|| unavailable(()))?,
                info.is_dir(),
                info.is_file(),
            )?
            else {
                continue;
            };
            if info.is_dir() {
                self.walk(root, &path, depth + 1)?;
            } else {
                self.files.insert(
                    path,
                    (
                        info.len(),
                        json!([info.created().ok(), info.modified().map_err(unavailable)?]),
                    ),
                );
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
fn directory_flags() -> rustix::fs::OFlags {
    use rustix::fs::OFlags;
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

pub(super) fn collect(root: &Path, bindings: &Value) -> RuntimeResult<Value> {
    let read = text(bindings, "read")?;
    let list = text(bindings, "list")?;
    validate_mounted_root(root).map_err(unavailable)?;
    let mut index = Inventory::default();
    #[cfg(unix)]
    {
        let fd = rustix::fs::open(root, directory_flags(), rustix::fs::Mode::empty())
            .map_err(unavailable)?;
        index.walk(&fd, "", 0)?;
    }
    #[cfg(not(unix))]
    index.walk(root, "", 0)?;
    validate_mounted_root(root).map_err(unavailable)?;
    // Ordered JSON tuples distinguish different path boundaries. The digest
    // tracks metadata changes only. It is not proof of a successful read.
    let fingerprint = Sha256::digest(serde_json::to_vec(&index.files).map_err(unavailable)?);
    let (paths, sizes): (Vec<_>, Vec<_>) = index
        .files
        .into_iter()
        .map(|(k, (size, _))| (k, size))
        .unzip();
    Ok(
        json!({"paths":paths,"sizes":sizes,"fingerprint":format!("{fingerprint:x}"),
        "excluded":index.excluded,"read_binding":read,"list_binding":list}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn source_inventory_scope_order_and_metadata_drift() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let allowed = [
            ".githooks/pre-commit",
            ".github/workflows/build.yml",
            "Cargo.toml",
            "Makefile",
            "app/generated/model.ts",
            "src/secrets.rs",
            "tests/unit.py",
        ];
        let omitted = [
            ".agistack-data/private.json",
            ".codex/local.rs",
            ".env.example",
            "credentials.json",
            "keys/file.js",
            "config/production.secret.toml",
            "service-account.json",
            "test/.env.json",
            "Cargo.lock",
            "notes.md",
            "node_modules/dependency/foo.js",
            "app/dist/bundle.js",
            "target/debug/build.rs",
        ];
        for (n, file) in allowed.iter().chain(&omitted).enumerate() {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, vec![n as u8; n + 1]).unwrap();
        }
        #[cfg(unix)]
        let directory = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            fs::write(directory.path().join("outside.rs"), "ignored").unwrap();
            std::os::unix::fs::symlink(directory.path(), root.join("symlink")).unwrap();
            std::os::unix::fs::symlink(root.join("Makefile"), root.join("copy.rs")).unwrap();
        }
        let bindings = json!({"read":"bound read","list":"bound list"});
        let before = collect(&root, &bindings).unwrap();
        assert_eq!(before["paths"], json!(allowed));
        assert_eq!(before["sizes"], json!([1, 2, 3, 4, 5, 6, 7]));
        assert!(before["excluded"].as_u64().unwrap() >= omitted.len() as u64);
        fs::write(root.join(".env.json"), "omitted").unwrap();
        assert_eq!(
            before["fingerprint"],
            collect(&root, &bindings).unwrap()["fingerprint"]
        );
        let tmp = root.join("other.tmp");
        fs::write(&tmp, "abcdef").unwrap();
        fs::remove_file(root.join("src/secrets.rs")).unwrap();
        fs::rename(tmp, root.join("src/secrets.rs")).unwrap();
        let changed = collect(&root, &bindings).unwrap();
        assert_eq!(before["sizes"], changed["sizes"]);
        assert_ne!(before["fingerprint"], changed["fingerprint"]);
        assert!(collect(&root, &json!({"list":"bound list"})).is_err());
    }

    #[test]
    fn source_inventory_limits_fail_instead_of_silently_truncating() {
        let mut deep = Inventory {
            bytes: MAX_PATH_BYTES,
            ..Default::default()
        };
        assert!(deep.entry("src", "main.rs", false, true).is_err());
        let mut wide = Inventory {
            visited: MAX_ENTRIES,
            ..Default::default()
        };
        assert!(wide.entry("src", "main.rs", false, true).is_err());
    }
}
