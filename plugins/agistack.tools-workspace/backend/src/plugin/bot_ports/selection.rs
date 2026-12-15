//! Only the workspace provider touches file bytes. Preview returns metadata
//! only. The dispatcher compares a fresh, subject-bound preview before send.
use super::error;
use agistack_bot_protocol::BotAcpPaths;
use agistack_core::fs_port::FileSystemPort;
use agistack_plugin_sdk::native::RuntimeResult;
use agistack_tools_builtin::LocalFileSystemAdapter;
use serde_json::{json, Value};
use std::path::Path;

fn rejected() -> agistack_plugin_sdk::native::RuntimeError {
    error("Selected ACP files unavailable")
}

pub(super) async fn collect(
    root: &Path,
    request: &Value,
    changes: bool,
    metadata_only: bool,
) -> RuntimeResult<Value> {
    let paths: BotAcpPaths = serde_json::from_value(request.clone()).map_err(|_| rejected())?;
    if !paths.valid(changes) {
        return Err(rejected());
    }
    let fs = LocalFileSystemAdapter::new(root);
    let mut total = 0;
    let mut files = Vec::new();
    for (i, path) in paths.paths.iter().chain(&paths.create).enumerate() {
        let target = fs.resolve(path, None).await.map_err(|_| rejected())?;
        if Path::new(&target.target_key) != root.join(path) {
            return Err(rejected());
        }
        let meta = tokio::fs::symlink_metadata(&target.target_key).await;
        if i >= paths.paths.len() {
            if !matches!(meta,Err(ref e) if e.kind()==std::io::ErrorKind::NotFound) {
                return Err(rejected());
            }
            continue;
        }
        let meta = meta.map_err(|_| rejected())?;
        if !meta.is_file() || meta.len() > 262144 {
            return Err(rejected());
        }
        let (bytes, version) = fs.read(&target).await.map_err(|_| rejected())?;
        total += bytes.len();
        if total > 2097152 || bytes.len() > 262144 || bytes.contains(&0) {
            return Err(rejected());
        }
        let content = String::from_utf8(bytes).map_err(|_| rejected())?;
        let mut file = json!({"path":path,"version":version,"size":content.len()});
        if !metadata_only {
            file["content"] = json!(content);
        }
        files.push(file);
    }
    Ok(Value::Array(files))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn selection_is_bounded_by_the_exact_files_not_the_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for n in 0..257 {
            std::fs::write(root.join(n.to_string()), "example").unwrap();
        }
        let mut r = json!({"paths":["17","42"],"editable":["17"],"create":["output"]});
        let preview = collect(&root, &r, true, true).await.unwrap();
        assert!(preview[0].get("content").is_none());
        let actual = collect(&root, &r, true, false).await.unwrap();
        assert_eq!(actual.as_array().unwrap().len(), 2);
        assert_eq!(actual[0]["path"], "17");
        assert_eq!(actual[1]["path"], "42");
        assert_eq!(actual[1]["content"], "example");
        assert_eq!(actual[1]["version"], preview[1]["version"]);
        std::fs::write(root.join("42"), "changed").unwrap();
        assert_ne!(
            collect(&root, &r, true, false).await.unwrap()[1]["version"],
            preview[1]["version"]
        );
        assert!(collect(&root, &r, false, false).await.is_err());
        for p in [
            "43",
            "17",
            ".hidden",
            "../new",
            "a/../../new",
            "/new",
            "b\\file",
        ] {
            r["create"] = json!([p]);
            assert!(collect(&root, &r, true, false).await.is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("17"), root.join("link")).unwrap();
            assert!(collect(&root, &json!({"paths":["link"]}), false, false)
                .await
                .is_err());
        }
    }
}
