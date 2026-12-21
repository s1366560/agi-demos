use std::collections::{BTreeMap, BTreeSet, VecDeque};

use agistack_plugin_abi::ScopePath;
use serde_json::Value;

use crate::model::{
    is_usable_on_host, ranks, validate_candidate, validate_runtime_skill, SkillCandidate,
    SkillDefinition, SkillError, SkillErrorCode, SkillLookupOptions, SkillRegistration,
    SkillSummary, RUNTIME_PROVIDER_NAME,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredProviderMeta {
    pub name: String,
    pub order: u64,
    pub registration_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRegistration {
    pub scope: ScopePath,
    pub name: String,
    pub registration_id: u64,
}

#[derive(Debug, Clone, Default)]
pub struct SkillLayer {
    pub providers: BTreeMap<String, RegisteredProviderMeta>,
    pub runtime: BTreeMap<String, SkillDefinition>,
}

impl SkillLayer {
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty() && self.runtime.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct LayerCollectionInput {
    pub scope: ScopePath,
    pub provider_candidates: Vec<(String, u64, Vec<SkillCandidate>)>,
    pub complete: bool,
}

#[derive(Debug, Clone)]
pub struct MergeOutcome {
    pub winners: BTreeMap<String, (ScopePath, String, SkillCandidate)>,
    pub summaries: Vec<SkillSummary>,
    pub complete: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SkillCatalogCache {
    max_entries: usize,
    order: VecDeque<String>,
    entries: BTreeMap<String, MergeOutcome>,
}

impl SkillCatalogCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            order: VecDeque::new(),
            entries: BTreeMap::new(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&MergeOutcome> {
        self.entries.get(key)
    }

    pub fn insert(&mut self, key: String, value: MergeOutcome) {
        if let Some(existing) = self.entries.get_mut(&key) {
            *existing = value;
            return;
        }
        while self.entries.len() >= self.max_entries {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }

    pub fn clear(&mut self) {
        self.order.clear();
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct SkillRegistryState {
    layers: BTreeMap<ScopePath, SkillLayer>,
    revision: u64,
    next_order: u64,
    next_registration_id: u64,
    cache: SkillCatalogCache,
}

impl Default for SkillRegistryState {
    fn default() -> Self {
        Self::new(128)
    }
}

impl SkillRegistryState {
    pub fn new(cache_max_entries: usize) -> Self {
        Self {
            layers: BTreeMap::new(),
            revision: 0,
            next_order: 0,
            next_registration_id: 1,
            cache: SkillCatalogCache::new(cache_max_entries),
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn register_provider(
        &mut self,
        scope: ScopePath,
        name: impl Into<String>,
    ) -> Result<ProviderRegistration, SkillError> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err(SkillError::new(
                SkillErrorCode::SkillInvalidDefinition,
                "skill provider name must be non-empty",
            ));
        }
        if name == RUNTIME_PROVIDER_NAME {
            return Err(SkillError::new(
                SkillErrorCode::ReservedProviderName,
                format!("\"{RUNTIME_PROVIDER_NAME}\" is reserved for runtime skill registrations"),
            ));
        }
        let layer = self.layers.entry(scope.clone()).or_default();
        if layer.providers.contains_key(&name) {
            return Err(SkillError::new(
                SkillErrorCode::DuplicateProvider,
                format!("a skill provider named \"{name}\" is already registered in this scope"),
            ));
        }
        let order = self.next_order;
        self.next_order += 1;
        let registration_id = self.next_registration_id;
        self.next_registration_id += 1;
        layer.providers.insert(
            name.clone(),
            RegisteredProviderMeta {
                name: name.clone(),
                order,
                registration_id,
            },
        );
        self.invalidate();
        Ok(ProviderRegistration {
            scope,
            name,
            registration_id,
        })
    }

    pub fn unregister_provider(&mut self, reg: &ProviderRegistration) -> bool {
        let removed = if let Some(layer) = self.layers.get_mut(&reg.scope) {
            let matches = layer
                .providers
                .get(&reg.name)
                .is_some_and(|meta| meta.registration_id == reg.registration_id);
            if matches {
                layer.providers.remove(&reg.name);
                true
            } else {
                false
            }
        } else {
            false
        };
        if removed {
            if self
                .layers
                .get(&reg.scope)
                .is_some_and(SkillLayer::is_empty)
            {
                self.layers.remove(&reg.scope);
            }
            self.invalidate();
        }
        removed
    }

    pub fn is_provider_active(&self, reg: &ProviderRegistration) -> bool {
        self.layers
            .get(&reg.scope)
            .and_then(|layer| layer.providers.get(&reg.name))
            .is_some_and(|meta| meta.registration_id == reg.registration_id)
    }

    pub fn invalidate_for_provider(&mut self, reg: &ProviderRegistration) -> bool {
        if self.is_provider_active(reg) {
            self.invalidate();
            true
        } else {
            false
        }
    }

    pub fn invalidate(&mut self) -> u64 {
        self.revision += 1;
        self.cache.clear();
        self.revision
    }

    /// Registers an in-memory runtime skill into `scope` (first-wins per scope layer).
    /// Returns `Ok(true)` if inserted, `Ok(false)` if a runtime skill with the same name already exists.
    pub fn register_runtime(
        &mut self,
        scope: ScopePath,
        reg: SkillRegistration,
    ) -> Result<bool, SkillError> {
        validate_runtime_skill(&reg)?;
        let layer = self.layers.entry(scope).or_default();
        if layer.runtime.contains_key(&reg.name) {
            return Ok(false);
        }
        let definition = SkillDefinition {
            summary: SkillSummary {
                name: reg.name.clone(),
                description: reg.description,
                when_to_use: reg.when_to_use,
                invocation: reg.invocation.unwrap_or_default(),
                source: reg.source,
                provider: reg
                    .provider
                    .unwrap_or_else(|| RUNTIME_PROVIDER_NAME.to_string()),
                enabled: true,
                path: reg.path,
                resource_base: reg.resource_base,
                allowed_tools: reg.allowed_tools,
                resources: reg.resources,
                version: reg.version,
            },
            content: reg.content,
            metadata: reg.metadata,
        };
        layer.runtime.insert(reg.name, definition);
        self.invalidate();
        Ok(true)
    }

    pub fn unregister_runtime(&mut self, scope: &ScopePath, name: &str) -> bool {
        let removed = self
            .layers
            .get_mut(scope)
            .is_some_and(|layer| layer.runtime.remove(name).is_some());
        if removed {
            if self.layers.get(scope).is_some_and(SkillLayer::is_empty) {
                self.layers.remove(scope);
            }
            self.invalidate();
        }
        removed
    }

    pub fn runtime_definition(&self, scope: &ScopePath, name: &str) -> Option<&SkillDefinition> {
        self.layers
            .get(scope)
            .and_then(|layer| layer.runtime.get(name))
    }

    pub fn layer(&self, scope: &ScopePath) -> Option<&SkillLayer> {
        self.layers.get(scope)
    }

    /// Returns scopes ordered farthest-first (`Global` -> `Tenant` -> `Workspace` -> `Session` -> `Agent`).
    pub fn scope_chain_farthest_first(&self, scope: &ScopePath) -> Vec<ScopePath> {
        let mut chain = scope.ancestors();
        chain.reverse();
        chain
    }

    pub fn cache_key(&self, scope: &ScopePath, cwd: Option<&str>, revision: u64) -> String {
        let chain = self.scope_chain_farthest_first(scope);
        serde_json::json!({
            "cwd": cwd,
            "scopes": chain,
            "revision": revision,
        })
        .to_string()
    }

    pub fn cached(&self, key: &str, lookup: &SkillLookupOptions) -> Option<&MergeOutcome> {
        if lookup.host.is_some() {
            return None;
        }
        self.cache.get(key)
    }

    pub fn cache_store(&mut self, key: String, lookup: &SkillLookupOptions, outcome: MergeOutcome) {
        if lookup.host.is_none() && outcome.complete {
            self.cache.insert(key, outcome);
        }
    }

    /// Merges collected layer candidates (farthest-first) with runtime registrations.
    ///
    /// Host eligibility (`host_is_only_machine`) is evaluated BEFORE within-layer
    /// same-name deduplication so an unusable local candidate never shadows a usable
    /// remote candidate of the same name.
    pub fn merge_layers(
        &self,
        inputs: Vec<LayerCollectionInput>,
        lookup: &SkillLookupOptions,
    ) -> Result<MergeOutcome, SkillError> {
        let mut merged: BTreeMap<String, (ScopePath, String, SkillCandidate)> = BTreeMap::new();
        let mut warnings = Vec::new();
        let mut complete = true;

        for input in inputs {
            if !input.complete {
                complete = false;
            }
            let mut indexed: Vec<(i32, u64, usize, String, SkillCandidate)> = Vec::new();

            if let Some(layer) = self.layers.get(&input.scope) {
                for (local_order, def) in layer.runtime.values().enumerate() {
                    let candidate = SkillCandidate {
                        summary: def.summary.clone(),
                        rank: ranks::RUNTIME,
                        locator: Value::String(def.summary.name.clone()),
                        metadata: def.metadata.clone(),
                    };
                    if is_usable_on_host(lookup, candidate.summary.resource_base.as_ref()) {
                        indexed.push((
                            candidate.rank,
                            0,
                            local_order,
                            RUNTIME_PROVIDER_NAME.to_string(),
                            candidate,
                        ));
                    }
                }
            }

            for (provider_name, provider_order, candidates) in input.provider_candidates {
                for (local_order, candidate) in candidates.into_iter().enumerate() {
                    validate_candidate(&candidate, &provider_name)?;
                    if !is_usable_on_host(lookup, candidate.summary.resource_base.as_ref()) {
                        continue;
                    }
                    indexed.push((
                        candidate.rank,
                        provider_order.saturating_add(1),
                        local_order,
                        provider_name.clone(),
                        candidate,
                    ));
                }
            }

            indexed.sort_by_key(|a| (a.0, a.1, a.2));

            let mut seen_in_layer = BTreeSet::new();
            for (_rank, _p_order, _l_order, provider_name, candidate) in indexed {
                let name = candidate.summary.name.clone();
                if !seen_in_layer.insert(name.clone()) {
                    warnings.push(format!(
                        "skill \"{name}\" from {} ignored because a higher-priority skill already exists",
                        candidate.summary.source
                    ));
                    continue;
                }
                merged.insert(name, (input.scope.clone(), provider_name, candidate));
            }
        }

        let summaries: Vec<SkillSummary> = merged
            .values()
            .map(|(_, _, candidate)| candidate.summary.clone())
            .collect();

        Ok(MergeOutcome {
            winners: merged,
            summaries,
            complete,
            warnings,
        })
    }
}
