use std::sync::atomic::{AtomicBool, Ordering};
use std::{sync::Arc, time::Duration};

use agistack_core::agent::session::{ContentBlock, ToolCallSpec};
use agistack_core::agent::tool_pipeline::{
    PostExecutePolicy, PreExecutePolicy, PreToolDecision, ToolExecutionPipeline, ToolExecutionView,
    ToolPipelineOutcome, ToolPolicyDecision, ToolRiskMetadata, ToolStep,
};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_plugin_sdk::native::{
    EffectState, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
};
use agistack_tools_builtin::BuiltinToolsHost;
use async_trait::async_trait;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{error, mcp_enabled, text, FILE_GRANT, MCP, ROOT, WORKSPACE};
use super::{permission, provider, request};
use agistack_bot_protocol::WORKSPACE_TOOLS as NAMES;

pub async fn directories(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    path: &str,
) -> RuntimeResult<Vec<String>> {
    let path = if path.is_empty() { "." } else { path };
    let response = request(host, principal, ROOT, json!({"directory":path})).await?;
    serde_json::from_value(response["directories"].clone())
        .map_err(|_| error("Workspace provider returned invalid directories"))
}

pub async fn system_folder(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    path: &str,
    resolve_only: bool,
) -> RuntimeResult<agistack_bot_protocol::BotFolder> {
    let response = request(
        host,
        principal,
        ROOT,
        json!({"directory":path,"system":true,"resolve":resolve_only}),
    )
    .await?;
    serde_json::from_value(response)
        .map_err(|_| error("Workspace provider returned invalid folder"))
}

pub async fn catalog(host: &ScopedHostApi, principal: &PrincipalContext) -> RuntimeResult<Value> {
    catalog_for(host, principal, ".").await
}

pub async fn catalog_for(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    folder: &str,
) -> RuntimeResult<Value> {
    checked_catalog(host, principal, folder, false).await
}

pub async fn checked_catalog(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    folder: &str,
    check_terminal: bool,
) -> RuntimeResult<Value> {
    resolve_catalog(host, principal, folder, check_terminal, false).await
}

pub(in crate::plugin) async fn resolve_catalog(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    folder: &str,
    check_terminal: bool,
    client_sandbox: bool,
) -> RuntimeResult<Value> {
    let workspace = request(
        host,
        principal,
        ROOT,
        json!({"workspace":folder,"check_terminal":check_terminal,"client_sandbox":client_sandbox}),
    )
    .await
    .unwrap_or(Value::Null);
    let files = provider(host, &principal.tenant_id, WORKSPACE).ok();
    let mcp = provider(host, &principal.tenant_id, MCP)
        .ok()
        .filter(|_| mcp_enabled(host, principal));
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
            Some(id) if Some(id) == files.as_deref() && NAMES.contains(&name) => {
                &workspace["bindings"][name]
            }
            Some(id) if Some(id) == mcp.as_deref() && name.starts_with("mcp__") => {
                &entry["binding"]
            }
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
        "allow_network":workspace["allow_network"] == true,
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
    binding_verified: bool,
    approved_challenge: Option<String>,
    blocked: std::sync::OnceLock<Blocked>,
    uncertain: AtomicBool,
    observation: std::sync::OnceLock<Value>,
}

enum Blocked {
    Deny,
    Ask(String),
}

impl Dispatch {
    fn authorized(&self) -> bool {
        if self.name.starts_with("mcp__") {
            mcp_enabled(&self.host, &self.principal)
        } else {
            NAMES.contains(&self.name.as_str())
                && permission(&self.host, &self.principal, WORKSPACE, FILE_GRANT).is_ok()
        }
    }
}

#[async_trait]
impl PreExecutePolicy for Dispatch {
    async fn evaluate(&self, exec: &ToolExecutionView) -> PreToolDecision {
        if self.host.effects().state() != EffectState::Active || self.payload["cancelled"] == true {
            return PreToolDecision::Cancel;
        }
        if !self.binding_verified
            || !self.authorized()
            || (self.name == "bash" && self.terminal_ready.is_none())
            || self.payload["binding"]
                .as_str()
                .is_none_or(|v| v.is_empty())
            || !exec.arguments.is_object()
        {
            let _ = self.blocked.set(Blocked::Deny);
            return PreToolDecision::Deny {
                code: "BOT_GRANT".into(),
                reason: "Missing or invalid Bot tool grant".into(),
            };
        }
        let request = json!({
            "task_id": self.payload["task_id"].as_str().unwrap_or(&exec.call_id),
            "call_id":exec.call_id,"tool":exec.name,
            "arguments":*exec.arguments,"denied_reason":null,"read_only":exec.risk.read_only,
            "mutating":exec.risk.mutating,"elevated":exec.risk.elevated
        });
        let policy = self
            .host
            .events_run_task_policy(&self.principal, request.clone());
        let decision = match tokio::time::timeout(self.limit, policy).await {
            Ok(Ok(reply)) => ToolPolicyDecision::from_response(&reply),
            Err(_) => PreToolDecision::Deny {
                code: "BOT_POLICY_TIMEOUT".into(),
                reason: "Policy verification timed out. Tool not started.".into(),
            },
            Ok(Err(_)) => PreToolDecision::Deny {
                code: "BOT_POLICY_UNAVAILABLE".into(),
                reason: "Policy verification unavailable. Tool not started.".into(),
            },
        };
        match decision {
            PreToolDecision::Deny { .. } => {
                let _ = self.blocked.set(Blocked::Deny);
                decision
            }
            PreToolDecision::Allow | PreToolDecision::Ask { .. }
                if self.terminal_ready == Some(false) =>
            {
                PreToolDecision::Deny {
                    code: "SANDBOX_UNAVAILABLE".into(),
                    reason: "Terminal sandbox unavailable. Command not started.".into(),
                }
            }
            PreToolDecision::Ask { ref reason } => {
                // A prior user decision applies only to this exact request.
                // Always evaluate the live policy first, including after restart.
                let challenge = json!([
                    request,
                    reason,
                    self.payload["binding"],
                    self.payload["workspace"],
                    self.payload["allow_network"]
                ]);
                let digest = format!("{:x}", Sha256::digest(challenge.to_string()));
                if self.approved_challenge.as_ref() == Some(&digest) {
                    return PreToolDecision::Allow;
                }
                let _ = self.blocked.set(Blocked::Ask(digest));
                decision
            }
            _ => decision,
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
        let topic = if tool.starts_with("mcp__") {
            MCP
        } else {
            WORKSPACE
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
                || permission(
                    &self.host,
                    &self.principal,
                    "bot.acp.v1",
                    "agistack.bot-acp:use",
                )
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
        let invocation = request(&self.host, &self.principal, topic, input);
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
        if reply["observation"].is_object() && topic == WORKSPACE {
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

pub async fn execute(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    mut payload: Value,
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
    let (risk, terminal_ready, binding_verified) = if payload["cancelled"] == true {
        (ToolRiskMetadata::fail_closed(), None, false)
    } else {
        tokio::time::timeout(
            limit,
            resolve_catalog(
                host,
                principal,
                payload["workspace"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .unwrap_or("."),
                name == "bash",
                payload["client_sandbox"] == true,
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
            Some((risk, entry["available"].as_bool(), true))
        })
        .unwrap_or((ToolRiskMetadata::fail_closed(), None, false))
    };
    let approved_challenge = payload
        .as_object_mut()
        .and_then(|obj| obj.remove("approved_policy"))
        .and_then(|v| v.as_str().map(str::to_owned));
    let step = ToolStep::from_definitions(vec![ToolDefinition::name_only(&name)], &[])
        .with_risk(&name, risk);
    let dispatch = Arc::new(Dispatch {
        host: host.clone(),
        principal: principal.clone(),
        payload,
        name,
        limit,
        terminal_ready,
        binding_verified,
        approved_challenge,
        blocked: std::sync::OnceLock::new(),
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
    // A provider error code alone is never evidence of non-execution.
    if let Some(blocked) = dispatch.blocked.get() {
        response["execution"] = json!("not_started");
        match blocked {
            Blocked::Deny => response["policy"] = json!("deny"),
            Blocked::Ask(challenge) => {
                response["policy"] = json!("ask");
                response["policy_challenge"] = json!(challenge);
            }
        }
    } else if dispatch.terminal_ready == Some(false) && code == Some("SANDBOX_UNAVAILABLE") {
        response["execution"] = json!("not_started");
    }
    Ok(response)
}
