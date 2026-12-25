//! Tool invocation, pipeline policy and session cleanup.
use agistack_agent_runtime_contracts::{
    normalize_tenant_id, tool_invoke_topic, AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_SESSION_DELETED,
    TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG, TOPIC_TOOLS_PIPELINE,
};
use agistack_core::agent::tool_pipeline::ToolPolicyDecision;
use agistack_core::ports::ToolHost;
use agistack_plugin_sdk::native::{RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};
use std::sync::Arc;

use crate::service::scoped::runtime_error;
use crate::{
    ExecutionMode, PlanTodoPlugin, PlanTodoTools, TodoItem, TodoStatus, PLUGIN_ID,
    SUBMIT_PLAN_TOOL, TODO_READ_TOOL, TODO_WRITE_TOOL,
};

impl PlanTodoPlugin {
    pub(crate) fn register_tools(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        // Advertise tools via `tools.catalog`.
        let sample = PlanTodoTools::new("__schema__", self.plans.clone(), self.todos.clone());
        let defs: Vec<Value> = sample
            .tool_definitions()
            .unwrap_or_default()
            .into_iter()
            .map(|d| {
                json!({
                    "plugin_id": PLUGIN_ID,
                    "name": d.name,
                    "description": d.description,
                    "input_schema": d.input_schema,
                    "read_only": d.name == TODO_READ_TOOL,
                    "mutating": false,
                    "elevated": false,
                })
            })
            .collect();
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            25,
            Arc::new(move |mut env, next| {
                let extra = defs.clone();
                Box::pin(async move {
                    let mut arr = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    arr.extend(extra);
                    env.payload["tools"] = Value::Array(arr);
                    next(env).await
                })
            }),
        )?;

        // Handle tool invocations (`submit_plan`, `todo_read`, `todo_write`).
        for tool_name in [SUBMIT_PLAN_TOOL, TODO_READ_TOOL, TODO_WRITE_TOOL] {
            let plans = self.plans.clone();
            let todos = self.todos.clone();
            let tool_host = host.clone();
            let tname = tool_name.to_string();
            host.events_handle(
                tool_invoke_topic(tool_name),
                Arc::new(move |env| {
                    let plans_c = plans.clone();
                    let todos_c = todos.clone();
                    let name = tname.clone();
                    let caller_host = tool_host.clone();
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        // Guard reads even when the profile has no persistence adapter.
                        // Writes also fence ownership in the storage transaction.
                        let caller_tenant = crate::events::authorize_event_session(
                            &caller_host,
                            &env,
                            sid,
                            &plans_c,
                        )
                        .await?;
                        let scoped = !env.caller_superadmin || plans_c.documents.is_some();
                        let out = if scoped && name == SUBMIT_PLAN_TOOL {
                            let title = args
                                .get("title")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .ok_or_else(|| {
                                    env.reject_tool("invalid submit_plan args: missing title")
                                })?
                                .to_string();
                            let content_markdown = args
                                .get("content_markdown")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .ok_or_else(|| {
                                    env.reject_tool(
                                        "invalid submit_plan args: missing content_markdown",
                                    )
                                })?
                                .to_string();
                            let doc = plans_c
                                .submit(sid, &caller_tenant, title, content_markdown)
                                .await
                                .map_err(runtime_error)?
                                .ok_or_else(|| RuntimeError::PermissionDenied {
                                    plugin: PLUGIN_ID.to_string(),
                                    capability: format!("{PLUGIN_ID}:write"),
                                    reason: format!(
                                        "session '{sid}' deleted or not owned by caller tenant"
                                    ),
                                })?;
                            serde_json::to_string(&doc).unwrap_or_default()
                        } else if name == TODO_READ_TOOL {
                            let items = todos_c
                                .read_items(sid, &caller_tenant)
                                .await
                                .map_err(runtime_error)?;
                            json!({ "items": items }).to_string()
                        } else if scoped && name == TODO_WRITE_TOOL {
                            let items: Vec<TodoItem> = serde_json::from_value(
                                args.get("items").cloned().unwrap_or(Value::Null),
                            )
                            .map_err(|e| {
                                env.reject_tool(format!("invalid todo_write args: {e}"))
                            })?;
                            let written = todos_c
                                .write_items(sid, &caller_tenant, &items)
                                .await
                                .map_err(runtime_error)?;
                            if !written {
                                return Err(RuntimeError::PermissionDenied {
                                    plugin: PLUGIN_ID.to_string(),
                                    capability: format!("{PLUGIN_ID}:write"),
                                    reason: format!(
                                        "session '{sid}' deleted or not owned by caller tenant"
                                    ),
                                });
                            }
                            let completed = items
                                .iter()
                                .filter(|i| i.status == TodoStatus::Completed)
                                .count();
                            json!({
                                "total": items.len(),
                                "completed": completed,
                                "items": items,
                            })
                            .to_string()
                        } else {
                            let raw = serde_json::to_string(&args)
                                .map_err(|e| RuntimeError::Other(e.to_string()))?;
                            let th = PlanTodoTools::new(sid, plans_c, todos_c);
                            th.call(&name, &raw).await.map_err(|e| match e {
                                agistack_core::ports::CoreError::ToolRejected(msg) => {
                                    env.reject_tool(msg)
                                }
                                other => RuntimeError::Other(other.to_string()),
                            })?
                        };
                        Ok(json!({ "output": out }))
                    })
                }),
            )?;
        }

        Ok(())
    }

    pub(crate) fn register_interceptors(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        // Intercept `tools.pipeline` to enforce the same read-only policy.
        {
            let plans = self.plans.clone();
            host.events_intercept(
                TOPIC_TOOLS_PIPELINE,
                10,
                Arc::new(move |mut env, next| {
                    let plans_c = plans.clone();
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let tool = env
                            .payload
                            .get("tool")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        // Fail closed for omitted risk metadata.
                        if crate::policies::blocks_tool(
                            plans_c.read_mode(sid, &normalize_tenant_id(&env.tenant_id)).await.map_err(runtime_error)?, &tool,
                            env.payload["mutating"].as_bool().unwrap_or(true),
                            env.payload["elevated"].as_bool().unwrap_or(true),
                        ) {
                            let reason = format!(
                                "PLAN_MODE_ACTIVE: tool '{tool}' is blocked in Plan Mode. Call `submit_plan` for approval first."
                            );
                            let code = "PLAN_MODE_ACTIVE";
                            env.payload["decision"] = json!(ToolPolicyDecision::Deny {
                                code: code.into(),
                                reason: reason.clone(),
                            });
                            // Older callers still inspect these two fields.
                            env.payload["denied_code"] = json!(code);
                            env.payload["denied_reason"] = Value::String(reason);
                            return Ok(env.payload);
                        }
                        next(env).await
                    })
                }),
            )?;
        }

        // Intercept `prompt.assemble` to inject active Plan Mode reminder.
        {
            let plans = self.plans.clone();
            host.events_intercept(
                TOPIC_PROMPT_ASSEMBLE,
                25,
                Arc::new(move |mut env, next| {
                    let plans_c = plans.clone();
                    Box::pin(async move {
                        if env.payload.get("phase").and_then(Value::as_str)
                            == Some("runtime_reminder")
                        {
                            let sid = env
                                .payload
                                .get("session_id")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if plans_c.read_mode(sid, &normalize_tenant_id(&env.tenant_id)).await.map_err(runtime_error)? == ExecutionMode::Plan {
                                let mut sections = env
                                    .payload
                                    .get("sections")
                                    .and_then(Value::as_array)
                                    .cloned()
                                    .unwrap_or_default();
                                sections.push(Value::String(
                                    "Execution Mode: PLAN MODE (read-only). Analyze the codebase and call `submit_plan` when ready for user approval.".into(),
                                ));
                                env.payload["sections"] = Value::Array(sections);
                            }
                        }
                        next(env).await
                    })
                }),
            )?;
        }

        // Evict per-session plan, mode, and todo caches synchronously on session delete.
        {
            let plans = self.plans.clone();
            let todos = self.todos.clone();
            host.events_subscribe(
                TOPIC_AGENT_SESSION_DELETED,
                "*",
                Arc::new(move |env| {
                    let plans_c = plans.clone();
                    let todos_c = todos.clone();
                    Box::pin(async move {
                        if env.source_plugin != AGENT_RUNTIME_PLUGIN_ID {
                            return;
                        }
                        if let Some(sid) = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            plans_c.remove_session(sid);
                            todos_c.remove_session(sid);
                        }
                    })
                }),
            )?;
        }

        Ok(())
    }
}
