use super::error;
use agistack_core::fs_port::FileSystemPort;
use agistack_plugin_sdk::native::RuntimeResult;
use agistack_tools_builtin::LocalFileSystemAdapter;
use serde_json::{json, Value};
use std::path::Path;
pub(super) async fn snapshot(root: &Path) -> RuntimeResult<Value> {
    let dir = root.to_path_buf();
    let paths = tokio::task::spawn_blocking(move || {
        let mut stack = vec![dir.clone()];
        let mut files = vec![];
        let mut total = 0;
        let mut visited = 0;
        let invalid = || error("Unsafe or unsupported workspace snapshot");
        while let Some(parent) = stack.pop() {
            if parent.canonicalize().map_err(|_| invalid())? != parent {
                return Err(invalid());
            }
            for entry in parent.read_dir().map_err(|_| invalid())? {
                let entry = entry.map_err(|_| invalid())?;
                visited += 1;
                if visited > 4096 {
                    return Err(invalid());
                }
                if entry.file_name().as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                let meta = entry.metadata().map_err(|_| invalid())?;
                let path = entry.path();
                if meta.is_dir() {
                    stack.push(path);
                    continue;
                }
                if !meta.is_file() {
                    return Err(invalid());
                }
                total += meta.len();
                if files.len() >= 256 || meta.len() > 262144 || total > 2097152 {
                    return Err(error("Workspace snapshot exceeds limits"));
                }
                files.push(
                    path.strip_prefix(&dir)
                        .ok()
                        .and_then(Path::to_str)
                        .ok_or_else(invalid)?
                        .to_owned(),
                );
            }
        }
        files.sort();
        Ok(files)
    })
    .await
    .map_err(|_| error("Snapshot worker unavailable"))??;
    let fs = LocalFileSystemAdapter::new(root);
    let mut files = Vec::new();
    let mut size = 0;
    for path in paths {
        let target = fs
            .resolve(&path, None)
            .await
            .map_err(|_| error("Invalid snapshot path"))?;
        if Path::new(&target.target_key) != root.join(&path) {
            return Err(error("Snapshot target changed"));
        }
        let (bytes, version) = fs
            .read(&target)
            .await
            .map_err(|_| error("Snapshot unavailable"))?;
        size += bytes.len();
        if bytes.len() > 262144 || size > 2097152 || bytes.contains(&0) {
            return Err(error("Invalid snapshot file"));
        }
        let content = String::from_utf8(bytes)
            .map_err(|_| error("Only UTF-8 text snapshots are supported"))?;
        files.push(json!({"path":path,"version":version,"content":content}));
    }
    Ok(Value::Array(files))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn snapshot_excludes_hidden_and_binds_versions() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        std::fs::write(dir.join(".env"), "private").unwrap();
        std::fs::write(dir.join("a"), "one").unwrap();
        let first = snapshot(&dir).await.unwrap();
        assert_eq!(first.as_array().unwrap().len(), 1);
        std::fs::write(dir.join("a"), "two").unwrap();
        assert_ne!(
            first[0]["version"],
            snapshot(&dir).await.unwrap()[0]["version"]
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("a"), dir.join("b")).unwrap();
            assert!(snapshot(&dir).await.is_err());
        }
    }
}
