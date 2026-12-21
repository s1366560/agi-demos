//! EventBus tool catalog & single `skill` tool execution handler.

use std::sync::Arc;

use agistack_agent_runtime_contracts::{tool_invoke_topic, TOPIC_TOOLS_CATALOG};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use agistack_skill_core::is_valid_skill_name;
use agistack_skills_rules_contracts::{SKILL_TOOL, TOPIC_SKILLS_ACTIVATED};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{legacy, DynamicSkillHub, Mounts, SkillCatalog, SkillsRulesPlugin};
use crate::skills::SkillOrigin;
use std::path::PathBuf;

fn invalid() -> RuntimeError {
    RuntimeError::Other("invalid skills policy result".into())
}

pub(crate) async fn policy(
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillToolArgs {
    name: String,
}

pub(super) fn register_catalog(
    host: &ScopedHostApi,
    priority: i32,
    names: &'static [&'static str],
) -> RuntimeResult<()> {
    let api = host.clone();
    host.events_intercept(
        TOPIC_TOOLS_CATALOG,
        priority,
        Arc::new(move |mut env, next| {
            let api = api.clone();
            Box::pin(async move {
                let mut tools = env.payload["tools"].as_array().cloned().unwrap_or_default();
                let entries =
                    policy(&api, &env.to_principal(), "skills.catalog", Value::Null).await?;
                for &name in names {
                    let definition = &entries[name];
                    let description = definition["description"].as_str().ok_or_else(invalid)?;
                    let schema = definition["input_schema"].as_object().ok_or_else(invalid)?;
                    tools.push(json!({
                        "plugin_id": api.plugin_id(),
                        "name": name,
                        "description": description,
                        "input_schema": schema,
                        "read_only": true,
                        "mutating": false,
                        "elevated": false,
                    }));
                }
                env.payload["tools"] = Value::Array(tools);
                next(env).await
            })
        }),
    )?;

    Ok(())
}

impl SkillsRulesPlugin {
    pub(super) async fn materialize_for_principal(
        api: &ScopedHostApi,
        skills: &SkillCatalog,
        mounts: &Mounts,
        hub: &DynamicSkillHub,
        principal: &PrincipalContext,
        roots: &[PathBuf],
        is_cloud: bool,
    ) -> (SkillCatalog, u64) {
        if legacy::supports(&api.manifest().version) {
            return legacy::view(api, skills, mounts, principal, roots).await;
        }
        let root_strs: Vec<String> = roots
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let tenant_ov = skills
            .overrides
            .load_for_tenant(api, &principal.tenant_id)
            .await;
        let runtime_skills = hub.active_runtime_skills(api);
        let (provider_candidates, _) = hub
            .collect_provider_candidates(api, principal, &root_strs)
            .await;
        let catalog = skills.materialize_view(
            roots,
            mounts.skill_dirs(api),
            runtime_skills,
            provider_candidates,
            Some(&tenant_ov.toggles),
            Some(is_cloud),
        );
        (catalog, tenant_ov.revision)
    }

    pub(super) fn register_tools(&self, host: &ScopedHostApi, cloud: bool) -> RuntimeResult<()> {
        register_catalog(host, 20, &[SKILL_TOOL])?;
        let api = host.clone();
        let skills = self.skills.clone();
        let rules = self.rules.clone();
        let mounts = self.mounts.clone();
        let hub = self.hub.clone();
        host.events_handle(
            tool_invoke_topic(SKILL_TOOL),
            Arc::new(move |env| {
                let api = api.clone();
                let skills = skills.clone();
                let rules = rules.clone();
                let mounts = mounts.clone();
                let hub = hub.clone();
                Box::pin(async move {
                    let principal = env.to_principal();
                    let session_id = env
                        .payload
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let (env, roots) = agistack_harness::event_bridge::resolve_tool_roots(
                        env,
                        rules.workspace_roots(),
                        cloud,
                    )
                    .await?;
                    let raw_args = env.payload.get("arguments").unwrap_or(&env.payload);
                    let args: SkillToolArgs = serde_json::from_value(raw_args.clone())
                        .map_err(|e| RuntimeError::Other(format!("invalid skill args: {e}")))?;
                    let name = args.name.trim();
                    if !is_valid_skill_name(name) {
                        return Err(RuntimeError::Other(format!(
                            "SKILL_INVALID_NAME: '{name}' is not a valid kebab-case skill name"
                        )));
                    }

                    let root_strs: Vec<String> = roots
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    let overrides = skills
                        .overrides
                        .load_for_tenant(&api, &principal.tenant_id)
                        .await;
                    let runtime_skills = hub.active_runtime_skills(&api);
                    let (provider_candidates, _) = hub
                        .collect_provider_candidates(&api, &principal, &root_strs)
                        .await;
                    let scoped = skills.materialize_view(
                        &roots,
                        mounts.skill_dirs(&api),
                        runtime_skills,
                        provider_candidates,
                        Some(&overrides.toggles),
                        Some(cloud),
                    );

                    let rec = scoped.get_record(name).ok_or_else(|| {
                        RuntimeError::Other(format!("SKILL_NOT_FOUND: unknown skill '{name}'"))
                    })?;
                    if !rec.summary.enabled {
                        return Err(RuntimeError::Other(format!(
                            "SKILL_DISABLED: skill '{name}' is disabled"
                        )));
                    }
                    if !rec.invocation.model_invocable {
                        return Err(RuntimeError::Other(format!(
                            "SKILL_MODEL_INVOCATION_DISABLED: skill '{name}' can only be invoked explicitly via /{name}"
                        )));
                    }

                    let def = match &rec.origin {
                        SkillOrigin::DynamicProvider { provider_key } => {
                            let loaded = hub
                                .load_from_provider(&api, &principal, provider_key, name)
                                .await
                                .map_err(RuntimeError::Other)?;
                            if !loaded.summary.invocation.model_invocable {
                                return Err(RuntimeError::Other(format!(
                                    "SKILL_MODEL_INVOCATION_DISABLED: skill '{name}' disabled model invocation"
                                )));
                            }
                            loaded
                        }
                        _ => scoped
                            .load_fresh_definition(name, true, false)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?,
                    };

                    let rendered = policy(
                        &api,
                        &principal,
                        "skills.instructions",
                        json!({
                            "name": def.summary.name,
                            "provider": def.summary.provider,
                            "content": def.content,
                            "base": def.summary.resource_base,
                        }),
                    )
                    .await?;
                    let output = rendered.as_str().ok_or_else(invalid)?.to_string();

                    let _ = api
                        .events_publish(
                            &principal,
                            TOPIC_SKILLS_ACTIVATED,
                            json!({
                                "session_id": session_id,
                                "name": def.summary.name,
                                "via": "tool",
                            }),
                        )
                        .await;
                    Ok(json!({ "output": output }))
                })
            }),
        )?;
        Ok(())
    }
}
