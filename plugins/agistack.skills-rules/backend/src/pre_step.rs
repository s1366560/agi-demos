//! Durable KV-cache-safe `agent.pre_step` skill catalog publisher and
//! deterministic `/name` slash-invocation handler.

use std::collections::BTreeSet;
use std::sync::Arc;

use agistack_core::agent::session::{ContentBlock, MessageSource, QueuedInput};
use agistack_harness::event_contracts::TOPIC_AGENT_PRE_STEP;
use agistack_plugin_sdk::native::{RuntimeResult, ScopedHostApi};
use agistack_skill_core::{
    catalog_description, digest_catalog_entries, extract_slash_skill_gestures, SkillCatalogEntry,
};
use agistack_skills_rules_contracts::{
    SkillCatalogEntryDto, SkillCatalogMetaDto, SKILL_CATALOG_PRODUCER, SKILL_INVOCATION_PRODUCER,
    SKILL_TOOL, TOPIC_SKILLS_ACTIVATED,
};
use serde_json::{json, Value};

use crate::plugin::{provider, SkillsRulesPlugin};
use crate::skills::{SkillCatalog, SkillOrigin};

impl SkillsRulesPlugin {
    pub(crate) fn register_pre_step(
        &self,
        host: &ScopedHostApi,
        is_cloud: bool,
    ) -> RuntimeResult<()> {
        let skills = self.skills.clone();
        let rules = self.rules.clone();
        let mounts = self.mounts.clone();
        let hub = self.hub.clone();
        let watcher = self.watcher.clone();
        let api = host.clone();

        host.events_intercept(
            TOPIC_AGENT_PRE_STEP,
            20,
            Arc::new(move |env, next| {
                let skills = skills.clone();
                let rules = rules.clone();
                let mounts = mounts.clone();
                let hub = hub.clone();
                let watcher = watcher.clone();
                let api = api.clone();
                Box::pin(async move {
                    let principal = env.to_principal();
                    let session_id = env
                        .payload
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let tool_names: Vec<String> = env
                        .payload
                        .get("tool_names")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let allowed_skills: Vec<String> = env
                        .payload
                        .get("allowed_skills")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_else(|| vec!["*".to_string()]);
                    let excluded_skills: Vec<String> = env
                        .payload
                        .get("excluded_skills")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let injected_history = env
                        .payload
                        .get("injected_history")
                        .cloned()
                        .unwrap_or(Value::Null);
                    let compacted_active: Vec<String> = env
                        .payload
                        .get("active_skills_compacted")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();

                    let roots = agistack_harness::event_bridge::resolve_call_roots(
                        &env,
                        rules.workspace_roots(),
                        is_cloud,
                    )
                    .unwrap_or_default();

                    // Run downstream admission guards first so we never inject into a rejected step.
                    let mut res = next(env).await?;
                    if res.get("reject").and_then(Value::as_bool).unwrap_or(false) {
                        return Ok(res);
                    }

                    let mut messages: Vec<QueuedInput> = res
                        .get("messages")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                        .unwrap_or_default();

                    // Build scoped skill catalog (even when `roots` is empty, user/plugin/runtime skills remain available!).
                    for r in &roots {
                        watcher.watch_project(r);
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
                    let (provider_candidates, providers_complete) = hub
                        .collect_provider_candidates(&api, &principal, &root_strs)
                        .await;
                    let complete = providers_complete && watcher.is_healthy();
                    let plugin_mounts = mounts.skill_dirs(&api);
                    let scoped = skills.materialize_view(
                        &roots,
                        plugin_mounts,
                        runtime_skills,
                        provider_candidates,
                        Some(&overrides.toggles),
                        Some(is_cloud),
                    );

                    // Phase A: Durable KV-cache-safe `skill-catalog` publication.
                    let has_skill_tool = tool_names.iter().any(|t| t == SKILL_TOOL);
                    let mut modified = false;
                    if has_skill_tool {
                        if let Some(catalog_msg) = build_catalog_message(
                            &api,
                            &principal,
                            &scoped,
                            &allowed_skills,
                            &excluded_skills,
                            &injected_history,
                            &compacted_active,
                            complete,
                        )
                        .await?
                        {
                            messages.push(catalog_msg);
                            modified = true;
                        }
                    }

                    // Phase B: Deterministic `/name` slash invocation on genuine User messages ONLY.
                    let mut invoked_names = Vec::new();
                    let mut seen_gestures = BTreeSet::new();
                    for msg in &messages {
                        if msg.source != MessageSource::User {
                            continue;
                        }
                        for block in &msg.content {
                            if let ContentBlock::Text { text } = block {
                                for candidate in extract_slash_skill_gestures(text) {
                                    if seen_gestures.insert(candidate.clone()) {
                                        invoked_names.push(candidate);
                                    }
                                }
                            }
                        }
                    }

                    for name in invoked_names {
                        if !skill_matches_policy(&name, &allowed_skills, &excluded_skills) {
                            continue;
                        }
                        let Some(rec) = scoped.get_record(&name) else {
                            continue;
                        };
                        if !rec.summary.enabled || !rec.invocation.user_invocable {
                            continue;
                        }
                        let def = match &rec.origin {
                            SkillOrigin::DynamicProvider { provider_key } => {
                                match hub
                                    .load_from_provider(&api, &principal, provider_key, &name)
                                    .await
                                {
                                    Ok(d) if d.summary.invocation.user_invocable => d,
                                    _ => continue,
                                }
                            }
                            _ => match scoped.load_fresh_definition(&name, false, true) {
                                Ok(d) => d,
                                Err(_) => continue,
                            },
                        };
                        let rendered = provider::policy(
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
                        let Some(xml) = rendered.as_str() else {
                            continue;
                        };
                        messages.push(QueuedInput {
                            message_id: format!("skill-invoke-{}", uuid::Uuid::new_v4()),
                            content: vec![ContentBlock::Text {
                                text: xml.to_string(),
                            }],
                            source: MessageSource::injected_structured(
                                SKILL_INVOCATION_PRODUCER,
                                "instructions",
                                json!({ "name": def.summary.name }),
                            ),
                        });
                        modified = true;
                        let _ = api
                            .events_publish(
                                &principal,
                                TOPIC_SKILLS_ACTIVATED,
                                json!({
                                    "session_id": session_id,
                                    "name": def.summary.name,
                                    "via": "slash",
                                }),
                            )
                            .await;
                    }

                    if modified {
                        res["messages"] =
                            serde_json::to_value(messages).unwrap_or(Value::Array(vec![]));
                    }
                    Ok(res)
                })
            }),
        )?;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
async fn build_catalog_message(
    api: &ScopedHostApi,
    principal: &agistack_plugin_sdk::native::PrincipalContext,
    scoped: &SkillCatalog,
    allowed_skills: &[String],
    excluded_skills: &[String],
    injected_history: &Value,
    compacted_active: &[String],
    complete: bool,
) -> RuntimeResult<Option<QueuedInput>> {
    let entries: Vec<SkillCatalogEntry> = scoped
        .list()
        .into_iter()
        .filter(|s| {
            s.enabled
                && s.invocation.model_invocable
                && skill_matches_policy(&s.name, allowed_skills, excluded_skills)
        })
        .map(|s| {
            let combined = match s
                .when_to_use
                .as_deref()
                .map(str::trim)
                .filter(|w| !w.is_empty())
            {
                Some(when) => format!("{} ({when})", s.description.trim()),
                None => s.description,
            };
            SkillCatalogEntry {
                name: s.name,
                description: catalog_description(&combined, 500),
            }
        })
        .collect();

    let digest = digest_catalog_entries(&entries, !complete);
    let prev = injected_history.get(SKILL_CATALOG_PRODUCER);
    let prev_meta = prev.and_then(|v| v.get("metadata"));
    let prev_digest = prev_meta
        .and_then(|m| m.get("digest"))
        .and_then(Value::as_str);
    let prev_incomplete = prev_meta
        .and_then(|m| m.get("incomplete"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let prev_had_entries = prev_meta
        .and_then(|m| m.get("entries"))
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());

    let (initial, form) = match prev_digest {
        None => {
            if entries.is_empty() && complete && compacted_active.is_empty() {
                return Ok(None);
            }
            (true, "catalog")
        }
        Some(prev_d) => {
            if prev_d == digest && prev_incomplete == !complete && compacted_active.is_empty() {
                return Ok(None);
            }
            if entries.is_empty() && !prev_had_entries && prev_incomplete == !complete {
                return Ok(None);
            }
            let form = if entries.is_empty() && prev_had_entries {
                "tombstone"
            } else {
                "update"
            };
            (false, form)
        }
    };

    let rendered = provider::policy(
        api,
        principal,
        "skills.catalog_message",
        json!({
            "initial": initial,
            "complete": complete,
            "entries": entries,
            "compacted_active": compacted_active,
        }),
    )
    .await?;
    let Some(text) = rendered.as_str() else {
        return Ok(None);
    };
    let meta = SkillCatalogMetaDto {
        entries: entries
            .into_iter()
            .map(|e| SkillCatalogEntryDto {
                name: e.name,
                description: e.description,
            })
            .collect(),
        update: !initial,
        incomplete: !complete,
        digest,
    };
    Ok(Some(QueuedInput {
        message_id: format!("skill-catalog-{}", uuid::Uuid::new_v4()),
        content: vec![ContentBlock::Text {
            text: text.to_string(),
        }],
        source: MessageSource::injected_structured(
            SKILL_CATALOG_PRODUCER,
            form,
            serde_json::to_value(meta).unwrap_or(Value::Null),
        ),
    }))
}

fn skill_matches_policy(name: &str, allowed: &[String], excluded: &[String]) -> bool {
    if excluded.iter().any(|p| p == "*" || p == name) {
        return false;
    }
    if allowed.is_empty() {
        return false;
    }
    allowed.iter().any(|p| p == "*" || p == name)
}
