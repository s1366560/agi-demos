//! Only the workspace provider touches file bytes. Preview returns metadata
//! only. The dispatcher compares a fresh, subject-bound preview before send.
use super::{error, text, ROOT};
use agistack_bot_protocol::{BotAcpFile, BotAcpPaths, BotAcpSelection};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn rejected() -> agistack_plugin_sdk::native::RuntimeError {
    error("Selected ACP files unavailable")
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
