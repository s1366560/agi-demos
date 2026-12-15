//! Only the workspace provider opens files. Only an authorized bridge receives a copy.
use super::{error, text, ROOT};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};

const ACP: &str = "bot.acp.v1";
const PROVIDER: &str = "agistack.bot-acp";

async fn endpoints(host: &ScopedHostApi, p: &PrincipalContext) -> RuntimeResult<Value> {
    host.events_request_to(p, PROVIDER, ACP, json!({"action":"list"}))
        .await
}

fn verify(list: &Value, grant: &Value) -> RuntimeResult<()> {
    let target = text(grant, "target")?;
    let endpoint = list["endpoints"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["target"] == target)
        .ok_or_else(|| error("Endpoint unavailable"))?;
    if endpoint["transport"] != "docker_stdio"
        || grant["transport"] != "docker_stdio"
        || text(grant, "binding")? != text(endpoint, "binding")?
        || (grant["allow_network"] == true && endpoint["allow_network"] != true)
        || !matches!(
            (text(grant, "workspace")?, text(endpoint, "workspace")?),
            ("none", _) | ("read", "read" | "changes") | ("changes", "changes")
        )
    {
        return Err(error("Endpoint permission changed"));
    }
    Ok(())
}

pub(super) async fn validate_endpoint(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    grant: &Value,
) -> RuntimeResult<()> {
    verify(&endpoints(host, p).await?, grant)
}

const ENDPOINT: &str = "ACP_ENDPOINT_UNAVAILABLE";
const SNAPSHOT: &str = "ACP_SNAPSHOT_REJECTED";
const SELECTION: &str = "ACP_SELECTION_CHANGED";

pub async fn preview_acp(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    input: Value,
) -> RuntimeResult<Value> {
    let list = endpoints(host, p).await?;
    verify(&list, &input["grant"])?;
    if list["selected_files_v1"] != true || !available(&list, &input["grant"]["target"]) {
        return Err(error("ACP selection unavailable"));
    }
    let (selection, _) = super::selection::read(host, p, &input, true).await?;
    Ok(json!(selection))
}

fn available(list: &Value, target: &Value) -> bool {
    list["endpoints"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|e| e["target"] == *target && e["available"] == true)
}

// This boundary must stay entirely before the first request carrying start.
// Any error after it, even a capacity refusal, can follow a durable reservation.
async fn prepare_start(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    input: &mut Value,
) -> Result<Option<Value>, &'static str> {
    let list = endpoints(host, p).await.map_err(|_| ENDPOINT)?;
    if !available(&list, &input["target"]) {
        return Err(ENDPOINT);
    }
    let grant = input["grant"].clone();
    let restricted = input.get("selection").is_some();
    if restricted
        && (list["selected_files_v1"] != true || grant.is_null() || grant["workspace"] == "none")
    {
        return Err(SELECTION);
    }
    let mut baseline = None;
    if grant.is_null() {
        let endpoint = list["endpoints"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| e["target"] == input["target"])
            .ok_or(ENDPOINT)?;
        input["binding"] = endpoint["binding"].clone();
        input["workspace"] = json!("none");
        input["allow_network"] = json!(false);
    } else {
        if input["target"] != grant["target"] {
            return Err(ENDPOINT);
        }
        verify(&list, &grant).map_err(|_| ENDPOINT)?;
        input["binding"] = grant["binding"].clone();
        input["workspace"] = grant["workspace"].clone();
        input["allow_network"] = grant["allow_network"].clone();
        if grant["workspace"] != "none" {
            let dir = text(input, "directory").map_err(|_| SNAPSHOT)?;
            let can = |name: &str| {
                input["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|n| n == name)
            };
            if !can("read") || (grant["workspace"] == "changes" && !can("write")) {
                return Err(SNAPSHOT);
            }
            let mut data = if restricted {
                super::selection::read(host, p, input, false)
                    .await
                    .map_err(|_| SELECTION)?
                    .1
            } else {
                host.events_request_to(
                    p,
                    "agistack.tools-workspace",
                    ROOT,
                    json!({"snapshot":true,"workspace":dir}),
                )
                .await
                .map_err(|_| SNAPSHOT)?
            };
            let files = data["files"].take();
            if !files.is_array() {
                return Err(SNAPSHOT);
            }
            if grant["workspace"] == "changes" {
                baseline = Some(
                    json!({"root":data["root"],"binding":data["bindings"]["write"],"files":files}),
                );
            }
            input["files"] = files;
        }
    }
    if let Some(obj) = input.as_object_mut() {
        for key in ["grant", "directory", "tools", "selection"] {
            obj.remove(key);
        }
    }
    Ok(baseline)
}

pub async fn dispatch_acp(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    mut input: Value,
) -> RuntimeResult<Value> {
    let mut baseline = None;
    if input["action"] == "start" {
        if let Some(obj) = input.as_object_mut() {
            obj.remove("files");
        }
        baseline = match prepare_start(host, p, &mut input).await {
            Ok(snapshot) => snapshot,
            Err(code) => return Ok(json!({"execution":"not_started","code":code})),
        };
    }
    let mut result = host.events_request_to(p, PROVIDER, ACP, input).await?;
    // These fields belong exclusively to this adapter, never to the peer.
    if let Some(reply) = result.as_object_mut() {
        for key in ["execution", "code", "baseline"] {
            reply.remove(key);
        }
        if let Some(snapshot) = baseline {
            reply.insert("baseline".into(), snapshot);
        }
    }
    Ok(result)
}

// Bound both the walk and its serialized input. Hidden configuration and links never leave the host.
