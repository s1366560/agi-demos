use std::sync::atomic::{AtomicBool, Ordering};
use std::{sync::Arc, time::Duration};

use agistack_core::agent::session::{ContentBlock, ToolCallSpec};
use agistack_core::agent::tool_pipeline::{
    PostExecutePolicy, PreExecutePolicy, PreToolDecision, ToolExecutionPipeline, ToolExecutionView,
    ToolPipelineOutcome, ToolRiskMetadata, ToolStep,
};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_runtime::{EffectState, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use agistack_tools_builtin::BuiltinToolsHost;
use async_trait::async_trait;
use serde_json::{json, Value};

use super::{error, providers::NAMES, text, FILE_GRANT, MCP, MCP_GRANT, ROOT, WORKSPACE};
use crate::plugins::{mcp_plugin::MCP_PLUGIN_ID, tools_workspace::TOOLS_PLUGIN_ID};

pub(in crate::plugins) fn mcp_enabled(host: &ScopedHostApi, principal: &PrincipalContext) -> bool {
    principal.tenant_id == "default"
        && if host.runtime_profile().eq_ignore_ascii_case("cloud") {
            principal.is_platform_superadmin()
        } else {
            matches!(principal.role.as_str(), "owner" | "admin")
        }
        && host
            .check_principal_permission(principal, MCP_GRANT)
            .is_ok()
}

pub(in crate::plugins) async fn directories(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    path: &str,
) -> RuntimeResult<Vec<String>> {
    let path = if path.is_empty() { "." } else { path };
    let response = host
        .events_request_to(principal, TOOLS_PLUGIN_ID, ROOT, json!({"directory":path}))
        .await?;
    serde_json::from_value(response["directories"].clone())
        .map_err(|_| error("Workspace provider returned invalid directories"))
}

pub(in crate::plugins) async fn system_folder(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    path: &str,
    resolve_only: bool,
) -> RuntimeResult<agistack_bot_protocol::BotFolder> {
    let response = host
        .events_request_to(
            principal,
            TOOLS_PLUGIN_ID,
            ROOT,
            json!({"directory":path,"system":true,"resolve":resolve_only}),
        )
        .await?;
    serde_json::from_value(response)
        .map_err(|_| error("Workspace provider returned invalid folder"))
}

pub(in crate::plugins) async fn catalog(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
) -> RuntimeResult<Value> {
    catalog_for(host, principal, ".").await
}

pub(in crate::plugins) async fn catalog_for(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    folder: &str,
) -> RuntimeResult<Value> {
    checked_catalog(host, principal, folder, false).await
}

pub(in crate::plugins) async fn checked_catalog(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    folder: &str,
    check_terminal: bool,
) -> RuntimeResult<Value> {
    let workspace = host
        .events_request_to(
            principal,
            TOOLS_PLUGIN_ID,
            ROOT,
            json!({"workspace":folder,"check_terminal":check_terminal}),
        )
        .await
        .unwrap_or(Value::Null);
    let mcp = mcp_enabled(host, principal);
    let catalog = host
        .events_run_intercept(
            principal,
            "tools.catalog",
            json!({"tools":[]}),
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        )
        .await?;
    let mut tools = Vec::new();
    for entry in catalog["tools"].as_array().into_iter().flatten() {
        let Some(name) = entry["name"].as_str() else {
            continue;
        };
        let binding = match entry["plugin_id"].as_str() {
            Some(TOOLS_PLUGIN_ID) if NAMES.contains(&name) => &workspace["bindings"][name],
            Some(MCP_PLUGIN_ID) if mcp && name.starts_with("mcp__") => &entry["binding"],
            _ => continue,
        };
        if binding.as_str().is_none_or(|b| b.len() != 64) {
            continue;
        }
        let mut tool = json!({
            "name":name, "description":entry["description"], "parameters":entry["input_schema"],
            "binding":binding, "risk":serde_json::from_value::<ToolRiskMetadata>(entry.clone()).unwrap_or_default(),
        });
        if check_terminal && name == "bash" {
            tool["available"] = json!(workspace["terminal_available"] == true);
        }
        tools.push(tool);
    }
    Ok(json!({
        "tools":tools,
        "root":workspace["root"].as_str().unwrap_or_default(),
        "system_folders":workspace["system_folders"] == true,
    }))
}

struct Dispatch {
    host: ScopedHostApi,
    principal: PrincipalContext,
    payload: Value,
    name: String,
    limit: Duration,
    terminal_ready: Option<bool>,
    uncertain: AtomicBool,
    observation: std::sync::OnceLock<Value>,
}

impl Dispatch {
    fn authorized(&self) -> bool {
        if self.name.starts_with("mcp__") {
            mcp_enabled(&self.host, &self.principal)
        } else {
            NAMES.contains(&self.name.as_str())
                && self
                    .host
                    .check_principal_permission(&self.principal, FILE_GRANT)
                    .is_ok()
        }
    }
}

#[async_trait]
impl PreExecutePolicy for Dispatch {
    async fn evaluate(&self, exec: &ToolExecutionView) -> PreToolDecision {
        if self.host.effects().state() != EffectState::Active || self.payload["cancelled"] == true {
            return PreToolDecision::Cancel;
        }
        if !self.authorized()
            || (self.name == "bash" && self.terminal_ready.is_none())
            || self.payload["binding"]
                .as_str()
                .is_none_or(|v| v.is_empty())
            || !exec.arguments.is_object()
        {
            return PreToolDecision::Deny {
                code: "BOT_GRANT".into(),
                reason: "Missing or invalid Bot tool grant".into(),
            };
        }
        let policy = self.host.events_run_intercept(
            &self.principal,
            "tools.pipeline",
            json!({"session_id":exec.session_id,"call_id":exec.call_id,"tool":exec.name,
                "arguments":*exec.arguments,"denied_reason":null,"read_only":exec.risk.read_only,
                "mutating":exec.risk.mutating,"elevated":exec.risk.elevated}),
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        );
        match tokio::time::timeout(self.limit, policy).await {
            Ok(Ok(reply))
                if reply.get("denied_reason") == Some(&Value::Null)
                    && self.terminal_ready == Some(false) =>
            {
                PreToolDecision::Deny {
                    code: "SANDBOX_UNAVAILABLE".into(),
                    reason: "Terminal sandbox unavailable. Command not started.".into(),
                }
            }
            Ok(Ok(reply)) if reply.get("denied_reason") == Some(&Value::Null) => {
                PreToolDecision::Allow
            }
            _ => PreToolDecision::Deny {
                code: "BOT_POLICY".into(),
                reason: "Policy denied the tool or could not be verified".into(),
            },
        }
    }
}

#[async_trait]
impl ToolHost for Dispatch {
    fn list_tools(&self) -> Vec<String> {
        vec![self.name.clone()]
    }
    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        if tool != self.name || self.host.effects().state() != EffectState::Active {
            return Err(CoreError::Tool("Bot tool unavailable".into()));
        }
        let (owner, topic) = if tool.starts_with("mcp__") {
            (MCP_PLUGIN_ID, MCP)
        } else {
            (TOOLS_PLUGIN_ID, WORKSPACE)
        };
        let mut input = self.payload.clone();
        input["arguments"] = serde_json::from_str(input_json)
            .map_err(|_| CoreError::Tool("Invalid tool arguments".into()))?;
        // Writeback authorizations can change while catalog lookup or
        // interception is pending. Reject here so the tool presenter and
        // post-policies still see a definitive denial before any dispatch.
        if let Some(endpoint) = input.get("endpoint") {
            if tool != "write"
                || endpoint["workspace"] != "changes"
                || self
                    .host
                    .check_principal_permission(&self.principal, "agistack.bot-acp:use")
                    .is_err()
                || !matches!(
                    tokio::time::timeout(
                        self.limit,
                        super::changes::validate_endpoint(&self.host, &self.principal, endpoint,)
                    )
                    .await,
                    Ok(Ok(()))
                )
            {
                return Err(CoreError::Tool("ACP writeback grant unavailable".into()));
            }
        }
        if !self.authorized() || self.host.effects().state() != EffectState::Active {
            return Err(CoreError::Tool("Bot tool grant revoked".into()));
        }
        let invocation = self
            .host
            .events_request_to(&self.principal, owner, topic, input);
        let reply = match tokio::time::timeout(self.limit, invocation).await {
            Ok(Ok(v)) if v["outcome_unknown"] != true => v,
            Ok(Err(e)) => return Err(CoreError::Tool(e.to_string())),
            _ => {
                self.uncertain.store(true, Ordering::Relaxed);
                return Err(CoreError::Tool(
                    "Tool outcome unknown. Check the target before retrying.".into(),
                ));
            }
        };
        if reply["observation"].is_object() && owner == TOOLS_PLUGIN_ID {
            let _ = self.observation.set(reply["observation"].clone());
            if tool == "read" {
                return super::read_receipt::bound(&reply, &self.payload);
            }
        }
        reply["output"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| CoreError::Tool("Missing tool output".into()))
    }
}

struct BoundOutput;

#[async_trait]
impl PostExecutePolicy for BoundOutput {
    async fn transform(
        &self,
        _: &ToolExecutionView,
        mut outcome: ToolPipelineOutcome,
    ) -> ToolPipelineOutcome {
        for block in &mut outcome.content {
            if let ContentBlock::Text { text } = block {
                if let Some((index, _)) = text.char_indices().nth(32_768) {
                    text.truncate(index);
                    text.push_str("\n[output truncated]");
                }
            }
        }
        outcome
    }
}

pub(in crate::plugins) async fn execute(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    payload: Value,
) -> RuntimeResult<Value> {
    let name = text(&payload, "tool")?.to_string();
    let limit = Duration::from_millis(
        payload["timeout_ms"]
            .as_u64()
            .unwrap_or(30000)
            .clamp(1, 120000),
    );
    let call = ToolCallSpec {
        name: name.clone(),
        call_id: payload["call_id"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        raw_arguments: payload["arguments"].to_string(),
    };
    let session_id = format!(
        "bot:{}",
        payload["task_id"].as_str().unwrap_or(&call.call_id)
    );
    // Derive risk from the current provider catalog, never from the request.
    // Both providers independently revalidate the exact binding before dispatch.
    let (risk, terminal_ready) = if payload["cancelled"] == true {
        (ToolRiskMetadata::fail_closed(), None)
    } else {
        tokio::time::timeout(
            limit,
            checked_catalog(
                host,
                principal,
                payload["workspace"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .unwrap_or("."),
                name == "bash",
            ),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|catalog| {
            let entry = catalog["tools"]
                .as_array()?
                .iter()
                .find(|entry| entry["name"] == name && entry["binding"] == payload["binding"])?;
            let risk = serde_json::from_value(entry["risk"].clone()).unwrap_or_default();
            Some((risk, entry["available"].as_bool()))
        })
        .unwrap_or((ToolRiskMetadata::fail_closed(), None))
    };
    let step = ToolStep::from_definitions(vec![ToolDefinition::name_only(&name)], &[])
        .with_risk(&name, risk);
    let dispatch = Arc::new(Dispatch {
        host: host.clone(),
        principal: principal.clone(),
        payload,
        name,
        limit,
        terminal_ready,
        uncertain: AtomicBool::new(false),
        observation: std::sync::OnceLock::new(),
    });
    let mut pipe = ToolExecutionPipeline::default();
    pipe.add_pre_policy(dispatch.clone());
    pipe.add_presenter(BuiltinToolsHost::presenter());
    pipe.add_post_policy(Arc::new(BoundOutput));
    let outcome = pipe
        .execute_call(&session_id, &call, &step, dispatch.as_ref(), None, None)
        .await;
    let Some(ContentBlock::Text { text }) = outcome.content.first() else {
        return Err(error("Missing Bot tool result"));
    };
    if outcome.is_error && dispatch.uncertain.load(Ordering::Relaxed) {
        return Err(RuntimeError::Other(text.clone()));
    }
    let read_receipt = (dispatch.name == "read").then(|| {
        super::read_receipt::receipt(
            &dispatch.payload,
            &call.call_id,
            text,
            outcome.is_error || dispatch.observation.get().is_none(),
        )
    });
    let code = outcome.error.as_ref().map(|e| e.code.as_str());
    let mut response = json!({"output":text,"read_receipt": read_receipt,"observation":dispatch.observation.get(),"presentation":outcome.meta,"denied":outcome.is_error,"code":code});
    if dispatch.terminal_ready == Some(false) && code == Some("SANDBOX_UNAVAILABLE") {
        response["execution"] = json!("not_started");
    }
    Ok(response)
}
