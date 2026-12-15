//! Only the workspace provider touches file bytes. Preview returns metadata
//! only. The dispatcher compares a fresh, subject-bound preview before send.
use super::{error, text, ROOT};
use agistack_bot_protocol::{BotAcpFile, BotAcpPaths, BotAcpSelection};
use agistack_core::fs_port::FileSystemPort;
use agistack_runtime::{PrincipalContext, RuntimeResult, ScopedHostApi};
use agistack_tools_builtin::LocalFileSystemAdapter;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

fn rejected() -> agistack_runtime::RuntimeError {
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

pub(super) async fn read(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    input: &Value,
    preview: bool,
) -> RuntimeResult<(BotAcpSelection, Value)> {
    let req = if preview { input } else { &input["selection"] };
    let request: BotAcpPaths =
        serde_json::from_value(req["request"].clone()).map_err(|_| rejected())?;
    let bot_version = serde_json::from_value(req["bot_version"].clone()).map_err(|_| rejected())?;
    let grant = &input["grant"];
    let changes = grant["workspace"] == "changes";
    if grant["target"] != request.target
        || !(changes || grant["workspace"] == "read")
        || !request.valid(changes)
    {
        return Err(rejected());
    }
    let mut data = host
        .events_request_to(
            p,
            "agistack.tools-workspace",
            ROOT,
            json!({
                "snapshot":true,"workspace":text(input,"directory")?,"selected":request,
                "changes":changes,"metadata_only":preview
            }),
        )
        .await?;
    if data["selected_files_v1"] != true {
        return Err(rejected());
    }
    let read_binding = text(&data["bindings"], "read")?;
    let write_binding = if changes {
        text(&data["bindings"], "write")?
    } else {
        ""
    };
    let rows = data["files"].as_array().ok_or_else(rejected)?;
    if rows.len() != request.paths.len() {
        return Err(rejected());
    }
    let mut files = Vec::new();
    for (row, path) in rows.iter().zip(&request.paths) {
        if row["path"] != *path || !preview && !row["content"].is_string() {
            return Err(rejected());
        }
        files.push(BotAcpFile {
            path: path.clone(),
            size: serde_json::from_value(row["size"].clone()).map_err(|_| rejected())?,
            version: text(row, "version")?.into(),
        });
    }
    let digest = Sha256::digest(
        json!([
            p.tenant_id,
            p.user_id,
            bot_version,
            request,
            files,
            read_binding,
            write_binding,
            grant["binding"],
            grant["workspace"],
            grant["allow_network"]
        ])
        .to_string()
        .as_bytes(),
    );
    let selected = BotAcpSelection {
        request,
        bot_version,
        binding: format!("{digest:x}"),
        workspace: text(grant, "workspace")?.into(),
        allow_network: grant["allow_network"] == true,
        files,
    };
    if !preview && json!(selected) != *req {
        return Err(rejected());
    }
    for file in data["files"].as_array_mut().ok_or_else(rejected)? {
        file.as_object_mut().ok_or_else(rejected)?.remove("size");
    }
    Ok((selected, data))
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
