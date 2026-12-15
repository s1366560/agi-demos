use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::folders::Roots;
use crate::plugins::{
    dev_workspace_fs::validate_mounted_root, scoped_subprocess::ScopedHostSubprocessAdapter,
};
use agistack_core::fs_port::{FileSystemPort, FsObservation, FsVersion, FsWriteIntent};
use agistack_core::ports::ToolHost;
use agistack_core::tool_definition::ToolDefinition;
use agistack_core::{SandboxMode, SubprocessPort};
use agistack_mcp::McpManager;
use agistack_runtime::{
    validate_json_schema, EventEnvelope, PrincipalContext, RuntimeResult, ScopedHostApi,
};
use agistack_tools_builtin::{
    exec_tools::tool_bash_with_options, BashExecOptions, BuiltinToolCallOptions, BuiltinToolsHost,
    SandboxBackendMode,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{authorize, error, principal, text, FILE_GRANT, MCP, MCP_GRANT, ROOT, WORKSPACE};

pub(super) use agistack_bot_protocol::WORKSPACE_TOOLS as NAMES;

fn fingerprint(root: &Path, def: &ToolDefinition, image: &str) -> RuntimeResult<String> {
    let metadata = root
        .metadata()
        .map_err(|_| error("Workspace unavailable"))?;
    #[cfg(unix)]
    let id = {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), metadata.ino())
    };
    #[cfg(not(unix))]
    let id = metadata.created().ok();
    let image = if def.name == "bash" { image } else { "" };
    let bytes =
        serde_json::to_vec(&(root, id, def, image)).map_err(|_| error("Cannot identify tool"))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

// This separate, user-initiated import capability is not in the Bot model's
// tool catalog and does not grant network access to any tool or sandbox.
pub(in crate::plugins) fn register_reference(host: &ScopedHostApi) -> RuntimeResult<()> {
    use super::{PUBLIC_HTTPS, REFERENCE, REFERENCE_GRANT};
    if !super::enabled(host, &[REFERENCE]) {
        return Ok(());
    }
    let h = host.clone();
    host.events_handle(
        REFERENCE,
        Arc::new(move |env| {
            let host = h.clone();
            Box::pin(async move {
                authorize(&host, &env, REFERENCE_GRANT)?;
                host.require_capability(&env.tenant_id, PUBLIC_HTTPS)?;
                let url = text(&env.payload, "url")?;
                let body = agistack_tools_builtin::reference::fetch_public_reference(url)
                    .await
                    .map_err(|_| error("Public HTTPS text import failed"))?;
                authorize(&host, &env, REFERENCE_GRANT)?;
                host.require_capability(&env.tenant_id, PUBLIC_HTTPS)?;
                Ok(json!({"body":body}))
            })
        }),
    )
}

// to_principal() maps a local IPC owner to "system". The desktop
// picker also needs the exact IPC origin from the authenticated envelope.
// Preserve the existing privilege check even for an inconsistent envelope.
fn folder_actor(env: &EventEnvelope) -> RuntimeResult<PrincipalContext> {
    let mut actor = principal(env)?;
    if env.caller_superadmin && env.caller_auth_method == "local_ipc" {
        actor.auth_method.clone_from(&env.caller_auth_method);
    }
    Ok(actor)
}

pub(in crate::plugins) fn register_workspace(
    host: &ScopedHostApi,
    startup: PathBuf,
    config: Arc<BuiltinToolsHost>,
) -> RuntimeResult<()> {
    if !super::enabled(host, &[ROOT, WORKSPACE]) {
        return Ok(());
    }
    let roots = Arc::new(Roots::new(startup, host.runtime_profile()));
    let h = host.clone();
    let allowed = roots.clone();
    let tools = config.clone();
    host.events_handle(
        ROOT,
        Arc::new(move |env| {
            let h = h.clone();
            let allowed = allowed.clone();
            let tools = tools.clone();
            Box::pin(async move {
                authorize(&h, &env, FILE_GRANT)?;
                let actor = folder_actor(&env)?;
                let directory = if env.payload.get("directory").is_some() {
                    Some(text(&env.payload, "directory")?.to_string())
                } else {
                    None
                };
                let snapshot = env.payload["snapshot"] == true;
                let inventory = env.payload["source_inventory"] == true;
                if inventory && (snapshot || directory.is_some()) {
                    return Err(error("Conflicting workspace requests"));
                }
                if inventory {
                    text(&env.payload, "workspace")?;
                }
                let folder = env.payload["workspace"].as_str().unwrap_or(".").to_string();
                let system = env.payload["system"] == true;
                let resolve_only = env.payload["resolve"] == true;
                let image = tools.docker_image();
                let probe =
                    (env.payload["check_terminal"] == true).then(|| (actor.clone(), image.clone()));
                let mut result = tokio::task::spawn_blocking(move || {
                    if let Some(dir) = directory {
                        return Ok(json!(allowed.browse(&actor, &dir, system, resolve_only)?));
                    }
                    let system_folders = allowed.system_folders(&actor);
                    let root = match allowed.workspace(&actor, &folder) {
                        Ok(root) => root,
                        // A missing/blocked startup root cannot disable the local picker.
                        Err(_) if system_folders && folder == "." && !snapshot && !inventory => {
                            return Ok(json!({"system_folders":true}));
                        }
                        Err(e) => return Err(e),
                    };
                    let mut bindings = json!({});
                    for &name in NAMES {
                        if let Some(def) = tools.tool_definition(name) {
                            bindings[name] = json!(fingerprint(&root, &def, &image)?);
                        }
                    }
                    if inventory {
                        return super::inventory::collect(&root, &bindings);
                    }
                    Ok(json!({"root":root,"bindings":bindings,"system_folders":system_folders}))
                })
                .await
                .map_err(|_| error("Workspace directory worker unavailable"))??;
                if let Some((actor, image)) =
                    probe.filter(|_| result["bindings"]["bash"].is_string())
                {
                    result["terminal_available"] = json!(h
                        .sandbox_image_available(&actor, &image)
                        .await
                        .unwrap_or(false));
                }
                if snapshot && env.payload.get("directory").is_none() {
                    let root = PathBuf::from(text(&result, "root")?);
                    result["files"] = if let Some(paths) = env.payload.get("selected") {
                        result["selected_files_v1"] = json!(true);
                        super::selection::collect(
                            &root,
                            paths,
                            env.payload["changes"] == true,
                            env.payload["metadata_only"] == true,
                        )
                        .await?
                    } else {
                        super::changes::snapshot(&root).await?
                    };
                }
                authorize(&h, &env, FILE_GRANT)?;
                Ok(result)
            })
        }),
    )?;
    let h = host.clone();
    host.events_handle(
        WORKSPACE,
        Arc::new(move |env| {
            let roots = roots.clone();
            let config = config.clone();
            let h = h.clone();
            Box::pin(async move {
                authorize(&h, &env, FILE_GRANT)?;
                let actor = folder_actor(&env)?;
                let granted = actor.clone();
                let folder = text(&env.payload, "workspace")?.to_owned();
                let root = tokio::task::spawn_blocking(move || roots.workspace(&granted, &folder))
                    .await
                    .map_err(|_| error("Workspace authorization worker unavailable"))??;
                authorize(&h, &env, FILE_GRANT)?;
                let image = config.docker_image();
                let scoped = ScopedHostSubprocessAdapter::new(
                    h,
                    actor,
                    SandboxBackendMode::Docker.as_str(),
                    image.clone(),
                );
                dispatch(&root, &config, env.payload, &image, Some(&scoped)).await
            })
        }),
    )
}

async fn dispatch(
    root: &Path,
    config: &BuiltinToolsHost,
    payload: Value,
    image: &str,
    subprocess: Option<&dyn SubprocessPort>,
) -> RuntimeResult<Value> {
    let name = text(&payload, "tool")?;
    let tool = config
        .tool_definition(name)
        .filter(|_| NAMES.contains(&name))
        .ok_or_else(|| error("Bot tool not permitted"))?;
    let mut args = payload["arguments"].clone();
    validate_json_schema(
        tool.input_schema
            .as_ref()
            .ok_or_else(|| error("Missing tool schema"))?,
        &args,
        "$",
    )
    .map_err(|_| error("Invalid tool arguments"))?;
    let workspace = root.to_path_buf();
    let binding = text(&payload, "binding")?.to_string();
    let approved_image = image.to_string();
    let workspace = tokio::task::spawn_blocking(move || {
        validate_mounted_root(&workspace)
            .map_err(|_| error("Bot workspace unavailable or denied"))?;
        if binding != fingerprint(&workspace, &tool, &approved_image)? {
            return Err(error("Tool or workspace changed since approval"));
        }
        Ok(workspace)
    })
    .await
    .map_err(|_| error("Workspace authorization worker unavailable"))??;
    let mode = match config.sandbox_mode() {
        SandboxMode::ReadOnly => SandboxMode::ReadOnly,
        _ => SandboxMode::WorkspaceWrite,
    };
    if mode == SandboxMode::ReadOnly && name != "bash" && config.tool_risk(name).mutating {
        return Err(error("Workspace is read-only"));
    }
    let output = if name == "bash" {
        let network = payload["allow_network"].as_bool().unwrap_or(false);
        if network && !config.allow_network() {
            return Err(error("Network access is disabled in workspace settings"));
        }
        let timeout = payload["timeout_ms"]
            .as_u64()
            .unwrap_or(30000)
            .clamp(500, 120000);
        args["timeout_ms"] = json!(args["timeout_ms"].as_u64().unwrap_or(timeout).min(timeout));
        let scoped = subprocess.ok_or_else(|| error("Missing scoped sandbox"))?;
        tool_bash_with_options(
            &workspace,
            &args.to_string(),
            BashExecOptions {
                allow_network: network,
                backend: SandboxBackendMode::Docker,
                sandbox_mode: mode,
                subprocess: Some(scoped),
                docker_image: image,
                cancel: None,
            },
        )
        .await
    } else {
        let mut observed = None;
        if matches!(name, "write" | "edit" | "patch") {
            let fs = config.fs_adapter_for(&workspace);
            let path = text(&args, "path")?;
            let target = fs
                .resolve(path, None)
                .await
                .map_err(|e| error(&e.to_string()))?;
            if let Some(version) = payload["observation"]["version"].as_str() {
                if payload["observation"]["target"] != target.target_key {
                    return Err(error(
                        "FS_STALE_VERSION: File target changed since observation",
                    ));
                }
                observed = Some(FsObservation::Present {
                    version: FsVersion::new(version),
                });
            }
            let info = fs.stat(&target).await.map_err(|e| error(&e.to_string()))?;
            FsWriteIntent::validate(name, path, observed.as_ref(), info.as_ref())
                .map_err(|e| error(&e.to_string()))?;
        }
        // A single-root override preserves the task grant and the host's CAS lock pool.
        config
            .call_with_options(
                name,
                &args.to_string(),
                BuiltinToolCallOptions {
                    workspace_root: Some(&workspace),
                    fs_intent: FsWriteIntent::guarded(name, observed),
                    ..Default::default()
                },
            )
            .await
    }
    .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
    if name == "bash"
        && serde_json::from_str::<Value>(&output)
            .is_ok_and(|v| v["timed_out"] == true || v["cancelled"] == true)
    {
        return Ok(json!({"outcome_unknown":true}));
    }
    let mut result = json!({"output":output});
    if matches!(name, "read" | "write" | "edit" | "patch") {
        let meta: Value =
            serde_json::from_str(&output).map_err(|_| error("Missing file metadata"))?;
        result["observation"] =
            json!({"target":text(&meta,"resolved")?, "version":text(&meta,"fs_version")?});
    }
    Ok(result)
}

pub(in crate::plugins) fn register_mcp(
    host: &ScopedHostApi,
    manager: Arc<McpManager>,
) -> RuntimeResult<()> {
    let h = host.clone();
    host.events_handle(
        MCP,
        Arc::new(move |env| {
            let manager = manager.clone();
            let h = h.clone();
            Box::pin(async move {
                authorize(&h, &env, MCP_GRANT)?;
                let name = text(&env.payload, "tool")?;
                let binding = text(&env.payload, "binding")?;
                let args = env.payload["arguments"].clone();
                let schema = manager
                    .bound_definitions()
                    .await
                    .map_err(|_| error("MCP catalog unavailable"))?
                    .into_iter()
                    .find(|(def, key)| def.name == name && key == binding)
                    .and_then(|(def, _)| def.input_schema)
                    .ok_or_else(|| error("MCP tool changed after authorization"))?;
                validate_json_schema(&schema, &args, "$")
                    .map_err(|_| error("Invalid MCP arguments"))?;
                authorize(&h, &env, MCP_GRANT)?;
                let response = match manager.call_bound(name, binding, args).await {
                    Ok(response) => response,
                    Err(agistack_core::ports::CoreError::ToolObservation(reason)) => {
                        return Err(error(&reason))
                    }
                    Err(_) => return Ok(json!({"outcome_unknown":true})),
                };
                if response.get("isError").and_then(Value::as_bool) == Some(true) {
                    return Err(error("MCP tool returned an error"));
                }
                Ok(json!({"output":response.to_string()}))
            })
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn switches_never_retarget_granted_files() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::create_dir(root.join("other")).unwrap();
        std::fs::write(root.join("data"), "initial").unwrap();
        std::fs::write(root.join("other/data"), "switched").unwrap();
        let config = BuiltinToolsHost::new(&root, "default");
        let binding = fingerprint(&root, &config.tool_definition("read").unwrap(), "").unwrap();
        let mut payload =
            json!({"workspace":".","tool":"read","arguments":{"path":"data"},"binding":binding});
        config.set_workspace_root(root.join("other"));
        let output = dispatch(&root, &config, payload.clone(), "", None)
            .await
            .unwrap();
        assert!(output["output"].as_str().unwrap().contains("initial"));
        payload["binding"] = json!("stale");
        assert!(dispatch(&root, &config, payload, "", None).await.is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
