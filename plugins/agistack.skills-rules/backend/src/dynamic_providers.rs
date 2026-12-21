//! Dynamic runtime skills and external skill providers registered over
//! EventBus (`skills.register_runtime`, `skills.register_provider`, and
//! `skills.provider.invalidate`), strictly fenced to each caller plugin's
//! `(owner_plugin, activation_id)` lifecycle.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use agistack_skill_core::{
    ranks, validate_candidate, validate_definition, SkillCandidate, SkillDefinition,
    SkillInvocationPolicy, SkillResourceBase, SkillSummary as CoreSkillSummary,
};
use agistack_skills_rules_contracts::{
    TOPIC_SKILLS_CHANGED, TOPIC_SKILLS_PROVIDER_INVALIDATE, TOPIC_SKILLS_REGISTER_PROVIDER,
    TOPIC_SKILLS_REGISTER_RUNTIME, TOPIC_SKILLS_UNREGISTER_PROVIDER,
    TOPIC_SKILLS_UNREGISTER_RUNTIME,
};
use futures::future::join_all;
use serde::Deserialize;
use serde_json::{json, Map, Value};

const PROVIDER_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug)]
struct RuntimeEntry {
    owner: String,
    activation: u64,
    definition: SkillDefinition,
}

#[derive(Clone, Debug)]
struct ProviderEntry {
    owner: String,
    activation: u64,
    provider_id: String,
    rank: i32,
    list_topic: String,
    load_topic: String,
    order: usize,
}

#[derive(Debug, Default)]
struct DynamicState {
    runtime_skills: BTreeMap<String, RuntimeEntry>,
    providers: BTreeMap<String, ProviderEntry>,
    cached_candidates: BTreeMap<String, Vec<SkillCandidate>>,
    next_order: usize,
}

#[derive(Debug, Deserialize)]
struct RegisterRuntimePayload {
    name: String,
    description: String,
    #[serde(alias = "content")]
    body: String,
    #[serde(default)]
    when_to_use: Option<String>,
    #[serde(default, alias = "resource_base")]
    base: Option<SkillResourceBase>,
    #[serde(default)]
    invocation: Option<SkillInvocationPolicy>,
    #[serde(default)]
    allowed_tools: Vec<String>,
    #[serde(default)]
    resources: Vec<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    metadata: Option<Map<String, Value>>,
    #[serde(default)]
    activation_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RegisterProviderPayload {
    provider_id: String,
    #[serde(default = "default_provider_rank")]
    rank: i32,
    list_topic: String,
    load_topic: String,
    #[serde(default)]
    activation_id: Option<u64>,
}

fn default_provider_rank() -> i32 {
    ranks::CUSTOM
}

/// Shared registry for EventBus-registered runtime skills and dynamic skill providers.
#[derive(Clone, Default)]
pub(crate) struct DynamicSkillHub {
    state: Arc<Mutex<DynamicState>>,
}

impl DynamicSkillHub {
    pub fn register_handlers(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.register_runtime_handlers(host)?;
        self.register_provider_handlers(host)?;
        Ok(())
    }

    fn register_runtime_handlers(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let hub = self.clone();
        let api = host.clone();
        host.events_handle(
            TOPIC_SKILLS_REGISTER_RUNTIME,
            Arc::new(move |env| {
                let hub = hub.clone();
                let api = api.clone();
                Box::pin(async move {
                    let owner = env.source_plugin.clone();
                    if owner.trim().is_empty() {
                        return Err(RuntimeError::Other("missing source plugin".into()));
                    }
                    let req: RegisterRuntimePayload = serde_json::from_value(env.payload.clone())
                        .map_err(|e| RuntimeError::Other(format!("invalid runtime skill: {e}")))?;
                    let activation = resolve_activation(&api, &owner, req.activation_id)?;
                    let source = format!("runtime:{owner}");
                    let def = SkillDefinition {
                        summary: CoreSkillSummary {
                            name: req.name.trim().to_string(),
                            description: req.description.trim().to_string(),
                            when_to_use: req.when_to_use,
                            invocation: req.invocation.unwrap_or_default(),
                            source: source.clone(),
                            provider: "runtime".to_string(),
                            enabled: true,
                            path: None,
                            resource_base: req.base,
                            allowed_tools: req.allowed_tools,
                            resources: req.resources,
                            version: req.version,
                        },
                        content: req.body,
                        metadata: req.metadata,
                    };
                    validate_definition(&def).map_err(|e| RuntimeError::Other(e.to_string()))?;

                    let name = def.summary.name.clone();
                    {
                        let mut guard = hub.state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(existing) = guard.runtime_skills.get(&name) {
                            let still_live = api
                                .execution_activation(&existing.owner)
                                .is_none_or(|cur| cur == existing.activation);
                            if still_live
                                && (existing.owner != owner || existing.activation != activation)
                            {
                                return Err(RuntimeError::Other(format!(
                                    "SKILL_DUPLICATE: runtime skill '{name}' is already registered by '{}'",
                                    existing.owner
                                )));
                            }
                        }
                        guard.runtime_skills.insert(
                            name.clone(),
                            RuntimeEntry {
                                owner: owner.clone(),
                                activation,
                                definition: def,
                            },
                        );
                    }
                    if activation > 0 {
                        let cleanup = hub.clone();
                        let skill_name = name.clone();
                        let owner_clone = owner.clone();
                        let _ = api.on_activation_dispose(&owner, activation, move || {
                            cleanup.remove_runtime(&owner_clone, activation, &skill_name);
                        });
                    }
                    let _ = api
                        .events_publish(
                            &env.to_principal(),
                            TOPIC_SKILLS_CHANGED,
                            json!({ "reason": "runtime_registered", "name": name }),
                        )
                        .await;
                    Ok(json!({ "registered": true, "name": name }))
                })
            }),
        )?;

        let hub = self.clone();
        let api = host.clone();
        host.events_handle(
            TOPIC_SKILLS_UNREGISTER_RUNTIME,
            Arc::new(move |env| {
                let hub = hub.clone();
                let api = api.clone();
                Box::pin(async move {
                    let owner = env.source_plugin.clone();
                    let name = env
                        .payload
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| RuntimeError::Other("missing skill name".into()))?;
                    let activation = resolve_activation(
                        &api,
                        &owner,
                        env.payload.get("activation_id").and_then(Value::as_u64),
                    )
                    .unwrap_or(0);
                    let removed = hub.remove_runtime(&owner, activation, name);
                    if removed {
                        let _ = api
                            .events_publish(
                                &env.to_principal(),
                                TOPIC_SKILLS_CHANGED,
                                json!({ "reason": "runtime_unregistered", "name": name }),
                            )
                            .await;
                    }
                    Ok(json!({ "unregistered": removed, "name": name }))
                })
            }),
        )?;
        Ok(())
    }

    fn register_provider_handlers(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let hub = self.clone();
        let api = host.clone();
        host.events_handle(
            TOPIC_SKILLS_REGISTER_PROVIDER,
            Arc::new(move |env| {
                let hub = hub.clone();
                let api = api.clone();
                Box::pin(async move {
                    let owner = env.source_plugin.clone();
                    if owner.trim().is_empty() {
                        return Err(RuntimeError::Other("missing source plugin".into()));
                    }
                    let req: RegisterProviderPayload = serde_json::from_value(env.payload.clone())
                        .map_err(|e| RuntimeError::Other(format!("invalid skill provider: {e}")))?;
                    if req.provider_id.trim().is_empty()
                        || req.list_topic.trim().is_empty()
                        || req.load_topic.trim().is_empty()
                    {
                        return Err(RuntimeError::Other(
                            "provider_id, list_topic, and load_topic are required".into(),
                        ));
                    }
                    let activation = resolve_activation(&api, &owner, req.activation_id)?;
                    let key = format!("{owner}:{}", req.provider_id.trim());
                    {
                        let mut guard = hub.state.lock().unwrap_or_else(|e| e.into_inner());
                        let order = guard.next_order;
                        guard.next_order += 1;
                        guard.providers.insert(
                            key.clone(),
                            ProviderEntry {
                                owner: owner.clone(),
                                activation,
                                provider_id: req.provider_id.trim().to_string(),
                                rank: req.rank,
                                list_topic: req.list_topic.trim().to_string(),
                                load_topic: req.load_topic.trim().to_string(),
                                order,
                            },
                        );
                        guard.cached_candidates.remove(&key);
                    }
                    if activation > 0 {
                        let cleanup = hub.clone();
                        let cleanup_key = key.clone();
                        let _ = api.on_activation_dispose(&owner, activation, move || {
                            cleanup.remove_provider_by_key(&cleanup_key, activation);
                        });
                    }
                    let _ = api
                        .events_publish(
                            &env.to_principal(),
                            TOPIC_SKILLS_CHANGED,
                            json!({ "reason": "provider_registered", "provider_id": key }),
                        )
                        .await;
                    Ok(json!({ "registered": true, "provider_key": key }))
                })
            }),
        )?;

        let hub = self.clone();
        let api = host.clone();
        host.events_handle(
            TOPIC_SKILLS_UNREGISTER_PROVIDER,
            Arc::new(move |env| {
                let hub = hub.clone();
                let api = api.clone();
                Box::pin(async move {
                    let owner = env.source_plugin.clone();
                    let provider_id = env
                        .payload
                        .get("provider_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| RuntimeError::Other("missing provider_id".into()))?;
                    let key = format!("{owner}:{}", provider_id.trim());
                    let removed = hub.remove_provider_any(&key, &owner);
                    if removed {
                        let _ = api
                            .events_publish(
                                &env.to_principal(),
                                TOPIC_SKILLS_CHANGED,
                                json!({ "reason": "provider_unregistered", "provider_id": key }),
                            )
                            .await;
                    }
                    Ok(json!({ "unregistered": removed }))
                })
            }),
        )?;

        let hub = self.clone();
        let api = host.clone();
        host.events_subscribe(
            TOPIC_SKILLS_PROVIDER_INVALIDATE,
            "*",
            Arc::new(move |env| {
                let hub = hub.clone();
                let api = api.clone();
                Box::pin(async move {
                    let owner = env.source_plugin.clone();
                    let provider_id = env.payload.get("provider_id").and_then(Value::as_str);
                    hub.invalidate_for_owner(&owner, provider_id);
                    let _ = api
                        .events_publish(
                            &env.to_principal(),
                            TOPIC_SKILLS_CHANGED,
                            json!({ "reason": "provider_invalidated", "owner": owner }),
                        )
                        .await;
                })
            }),
        )?;
        Ok(())
    }

    pub fn active_runtime_skills(&self, api: &ScopedHostApi) -> Vec<SkillDefinition> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .runtime_skills
            .values()
            .filter(|entry| {
                entry.activation == 0
                    || api.execution_activation(&entry.owner) == Some(entry.activation)
            })
            .map(|entry| entry.definition.clone())
            .collect()
    }

    /// Concurrently collect candidates from all active dynamic providers with
    /// per-provider timeout isolation (`complete = false` if any fails or times out).
    pub async fn collect_provider_candidates(
        &self,
        api: &ScopedHostApi,
        principal: &PrincipalContext,
        workspace_roots: &[String],
    ) -> (Vec<(i32, usize, String, Vec<SkillCandidate>)>, bool) {
        let providers: Vec<(String, ProviderEntry, Option<Vec<SkillCandidate>>)> = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .providers
                .iter()
                .filter(|(_, p)| {
                    p.activation == 0 || api.execution_activation(&p.owner) == Some(p.activation)
                })
                .map(|(k, p)| {
                    (
                        k.clone(),
                        p.clone(),
                        guard.cached_candidates.get(k).cloned(),
                    )
                })
                .collect()
        };
        if providers.is_empty() {
            return (Vec::new(), true);
        }

        let tasks = providers.into_iter().map(|(key, entry, cached)| {
            let api = api.clone();
            let principal = principal.clone();
            let roots = workspace_roots.to_vec();
            async move {
                if let Some(items) = cached {
                    return (key, entry, Ok(items), true);
                }
                let fut = api.events_request_to(
                    &principal,
                    &entry.owner,
                    &entry.list_topic,
                    json!({
                        "provider_id": entry.provider_id,
                        "workspace_roots": roots,
                    }),
                );
                match tokio::time::timeout(PROVIDER_TIMEOUT, fut).await {
                    Ok(Ok(val)) => {
                        let complete = val.get("complete").and_then(Value::as_bool).unwrap_or(true);
                        let raw_items = val
                            .get("candidates")
                            .or_else(|| val.get("skills"))
                            .cloned()
                            .unwrap_or(Value::Array(vec![]));
                        let parsed: Vec<SkillCandidate> =
                            serde_json::from_value::<Vec<SkillCandidate>>(raw_items)
                                .unwrap_or_default()
                                .into_iter()
                                .filter(|c| validate_candidate(c, &entry.provider_id).is_ok())
                                .collect();
                        (key, entry, Ok(parsed), complete)
                    }
                    Ok(Err(err)) => (key, entry, Err(err.to_string()), false),
                    Err(_) => (key, entry, Err("provider timeout".into()), false),
                }
            }
        });

        let results = join_all(tasks).await;
        let mut all_complete = true;
        let mut out = Vec::new();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for (key, entry, res, complete) in results {
            if !complete {
                all_complete = false;
            }
            match res {
                Ok(candidates) => {
                    if complete {
                        guard
                            .cached_candidates
                            .insert(key.clone(), candidates.clone());
                    }
                    out.push((entry.rank, entry.order, key, candidates));
                }
                Err(_) => {
                    all_complete = false;
                }
            }
        }
        (out, all_complete)
    }

    /// Load a skill definition from a dynamic provider by provider key and skill name.
    pub async fn load_from_provider(
        &self,
        api: &ScopedHostApi,
        principal: &PrincipalContext,
        provider_key: &str,
        name: &str,
    ) -> Result<SkillDefinition, String> {
        let entry = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .providers
                .get(provider_key)
                .filter(|p| {
                    p.activation == 0 || api.execution_activation(&p.owner) == Some(p.activation)
                })
                .cloned()
        }
        .ok_or_else(|| format!("skill provider '{provider_key}' unavailable"))?;

        let resp = tokio::time::timeout(
            PROVIDER_TIMEOUT,
            api.events_request_to(
                principal,
                &entry.owner,
                &entry.load_topic,
                json!({
                    "provider_id": entry.provider_id,
                    "name": name,
                }),
            ),
        )
        .await
        .map_err(|_| format!("skill provider '{provider_key}' load timed out"))?
        .map_err(|e| format!("skill provider '{provider_key}' load failed: {e}"))?;

        let mut def: SkillDefinition = serde_json::from_value(resp)
            .map_err(|e| format!("invalid skill definition from '{provider_key}': {e}"))?;
        if def.summary.source.is_empty() {
            def.summary.source = format!("provider:{}", entry.provider_id);
        }
        if def.summary.provider.is_empty() {
            def.summary.provider = entry.provider_id.clone();
        }
        validate_definition(&def).map_err(|e| e.to_string())?;
        if def.summary.name != name {
            return Err(format!(
                "SKILL_NAME_MISMATCH: provider returned '{}' for requested '{name}'",
                def.summary.name
            ));
        }
        Ok(def)
    }

    fn remove_runtime(&self, owner: &str, activation: u64, name: &str) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let matches = guard.runtime_skills.get(name).is_some_and(|e| {
            e.owner == owner && (activation == 0 || e.activation == 0 || e.activation == activation)
        });
        if matches {
            guard.runtime_skills.remove(name);
            true
        } else {
            false
        }
    }

    fn remove_provider_by_key(&self, key: &str, activation: u64) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .providers
            .get(key)
            .is_some_and(|p| p.activation == activation)
        {
            guard.providers.remove(key);
            guard.cached_candidates.remove(key);
        }
    }

    fn remove_provider_any(&self, key: &str, owner: &str) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.providers.get(key).is_some_and(|p| p.owner == owner) {
            guard.providers.remove(key);
            guard.cached_candidates.remove(key);
            true
        } else {
            false
        }
    }

    fn invalidate_for_owner(&self, owner: &str, provider_id: Option<&str>) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match provider_id {
            Some(pid) => {
                let key = format!("{owner}:{}", pid.trim());
                guard.cached_candidates.remove(&key);
            }
            None => {
                let prefix = format!("{owner}:");
                guard
                    .cached_candidates
                    .retain(|k, _| !k.starts_with(&prefix));
            }
        }
    }
}

fn resolve_activation(
    api: &ScopedHostApi,
    owner: &str,
    requested: Option<u64>,
) -> RuntimeResult<u64> {
    if let Some(current) = api.execution_activation(owner) {
        if let Some(req) = requested {
            if req != current {
                return Err(RuntimeError::Other("invalid plugin activation".into()));
            }
        }
        return Ok(current);
    }
    Ok(requested.unwrap_or(0))
}
