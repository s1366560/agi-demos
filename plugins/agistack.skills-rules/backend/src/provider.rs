use super::{Mounts, SkillsRulesPlugin};
use crate::{SkillTools, LOAD_SKILL_TOOL, READ_SKILL_RESOURCE_TOOL};
use agistack_agent_runtime_contracts::{tool_invoke_topic, TOPIC_TOOLS_CATALOG};
use agistack_core::ports::ToolHost;
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};
use std::sync::Arc;

fn invalid() -> RuntimeError {
    RuntimeError::Other("invalid skills policy result".into())
}

pub(super) async fn policy(
    host: &ScopedHostApi,
    user: &PrincipalContext,
    op: &str,
    data: Value,
) -> RuntimeResult<Value> {
    if host.has_stream_policy() {
        host.stream_policy(user, op, data).await
    } else {
        crate::policy::dispatch(op, data).ok_or_else(invalid)
    }
}

impl SkillsRulesPlugin {
    pub(super) fn register_tools(&self, host: &ScopedHostApi, cloud: bool) -> RuntimeResult<()> {
        let api = host.clone();
        host.events_intercept(TOPIC_TOOLS_CATALOG,20,Arc::new(move|mut env,next|{
            let api=api.clone();
            Box::pin(async move{
                let mut tools=env.payload["tools"].as_array().cloned().unwrap_or_default();
                let entries=policy(&api,&env.to_principal(),"skills.catalog",Value::Null).await?;
                for name in [LOAD_SKILL_TOOL,READ_SKILL_RESOURCE_TOOL]{
                    let definition=&entries[name];
                    let description=definition["description"].as_str().ok_or_else(invalid)?;
                    let schema=definition["input_schema"].as_object().ok_or_else(invalid)?;
                    tools.push(json!({"plugin_id":api.plugin_id(),"name":name,"description":description,"input_schema":schema,
                        "read_only":true,"mutating":false,"elevated":false}));
                }
                env.payload["tools"]=Value::Array(tools);
                next(env).await
            })
        }))?;
        for name in [LOAD_SKILL_TOOL, READ_SKILL_RESOURCE_TOOL] {
            let api = host.clone();
            let skills = self.skills.clone();
            let rules = self.rules.clone();
            let mounts: Mounts = self.mounts.clone();
            host.events_handle(
                tool_invoke_topic(name),
                Arc::new(move |env| {
                    let api = api.clone();
                    let skills = skills.clone();
                    let rules = rules.clone();
                    let mounts = mounts.clone();
                    Box::pin(async move {
                        let (env, roots) = agistack_harness::event_bridge::resolve_tool_roots(
                            env,
                            rules.workspace_roots(),
                            cloud,
                        )
                        .await?;
                        let tools = SkillTools::new(mounts.skills(&api, &skills, &roots));
                        let args = env
                            .payload
                            .get("arguments")
                            .unwrap_or(&env.payload)
                            .to_string();
                        let mut output = tools
                            .call(name, &args)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        if name == LOAD_SKILL_TOOL {
                            let mut body: Value =
                                serde_json::from_str(&output).map_err(|_| invalid())?;
                            let result = policy(
                                &api,
                                &env.to_principal(),
                                "skills.instructions",
                                body["instructions"].take(),
                            )
                            .await?;
                            if !result.is_string() {
                                return Err(invalid());
                            }
                            body["instructions"] = result;
                            output = body.to_string();
                        }
                        Ok(json!({"output":output}))
                    })
                }),
            )?;
        }
        Ok(())
    }
}
