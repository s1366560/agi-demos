//! `models.dev` catalog data source, disk cache, and zero-friction provider resolver.
//!
//! Fetches and caches provider + model metadata from `https://models.dev`:
//! - `GET {base_url}/catalog.json?type=all` (preferred: combined providers + canonical models)
//! - `GET {base_url}/api.json?type=all` (fallback: provider-indexed catalog)
//! - `GET {base_url}/models.json?type=all` (canonical provider-agnostic model metadata)
//! - Logos: `{base_url}/logos/{provider}.svg` and `{base_url}/logos/labs/{lab}.svg`
//!
//! Ships a compact curated offline snapshot (`models_dev_builtin.json`) so first boot
//! and air-gapped environments work immediately while live sync updates the full catalog.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_MODELS_DEV_BASE_URL: &str = "https://models.dev";
pub const MODELS_DEV_API_PATH: &str = "/api.json?type=all";
pub const MODELS_DEV_MODELS_PATH: &str = "/models.json?type=all";
pub const MODELS_DEV_CATALOG_PATH: &str = "/catalog.json?type=all";
pub const MODELS_DEV_CACHE_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const BUILTIN_CATALOG_JSON: &str = include_str!("../models_dev_builtin.json");

static BUILTIN_CATALOG: OnceLock<Arc<ModelsDevCatalog>> = OnceLock::new();

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelsDevCost {
    #[serde(default)]
    pub input: Option<f64>,
    #[serde(default)]
    pub output: Option<f64>,
    #[serde(default)]
    pub reasoning: Option<f64>,
    #[serde(default)]
    pub cache_read: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
    #[serde(default)]
    pub input_audio: Option<f64>,
    #[serde(default)]
    pub output_audio: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelsDevLimit {
    #[serde(default)]
    pub context: u64,
    #[serde(default)]
    pub input: Option<u64>,
    #[serde(default)]
    pub output: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelsDevModalities {
    #[serde(default)]
    pub input: Vec<String>,
    #[serde(default)]
    pub output: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelsDevModelProviderOverride {
    #[serde(default)]
    pub npm: Option<String>,
    #[serde(default)]
    pub api: Option<String>,
    #[serde(default)]
    pub shape: Option<String>,
    #[serde(default)]
    pub headers: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelsDevModel {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default, rename = "type")]
    pub model_type: Option<String>,
    #[serde(default)]
    pub canonical_model_id: Option<String>,
    #[serde(default)]
    pub attachment: bool,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub tool_call: bool,
    #[serde(default)]
    pub structured_output: Option<bool>,
    #[serde(default)]
    pub temperature: Option<bool>,
    #[serde(default)]
    pub open_weights: bool,
    #[serde(default)]
    pub knowledge: Option<String>,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub last_updated: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub cost: Option<ModelsDevCost>,
    #[serde(default)]
    pub limit: Option<ModelsDevLimit>,
    #[serde(default)]
    pub modalities: Option<ModelsDevModalities>,
    #[serde(default)]
    pub provider: Option<ModelsDevModelProviderOverride>,
}

impl ModelsDevModel {
    pub fn display_name(&self) -> &str {
        if self.name.trim().is_empty() {
            &self.id
        } else {
            &self.name
        }
    }

    pub fn supports_vision(&self) -> bool {
        self.modalities.as_ref().is_some_and(|m| {
            m.input
                .iter()
                .any(|item| item == "image" || item.starts_with("image/"))
        })
    }

    pub fn supports_text_output(&self) -> bool {
        match &self.modalities {
            None => true,
            Some(m) if m.output.is_empty() => true,
            Some(m) => m
                .output
                .iter()
                .any(|item| item == "text" || item.starts_with("text/")),
        }
    }

    pub fn is_deprecated(&self) -> bool {
        self.status
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("deprecated"))
    }

    pub fn is_chat_eligible(&self) -> bool {
        if self.is_deprecated() || !self.supports_text_output() {
            return false;
        }
        match self.model_type.as_deref() {
            None | Some("chat") => true,
            Some(_) => false,
        }
    }

    pub fn context_limit(&self) -> u64 {
        self.limit.as_ref().map(|l| l.context).unwrap_or(0)
    }

    pub fn output_limit(&self) -> u64 {
        self.limit.as_ref().and_then(|l| l.output).unwrap_or(0)
    }

    pub fn lab(&self) -> Option<String> {
        self.canonical_model_id
            .as_deref()
            .and_then(|cid| cid.split('/').next())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelsDevCanonicalModel {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default, rename = "type")]
    pub model_type: Option<String>,
    #[serde(default)]
    pub attachment: Option<bool>,
    #[serde(default)]
    pub reasoning: Option<bool>,
    #[serde(default)]
    pub tool_call: Option<bool>,
    #[serde(default)]
    pub structured_output: Option<bool>,
    #[serde(default)]
    pub temperature: Option<bool>,
    #[serde(default)]
    pub open_weights: Option<bool>,
    #[serde(default)]
    pub knowledge: Option<String>,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub last_updated: Option<String>,
    #[serde(default)]
    pub limit: Option<ModelsDevLimit>,
    #[serde(default)]
    pub modalities: Option<ModelsDevModalities>,
}

impl ModelsDevCanonicalModel {
    pub fn lab(&self) -> Option<String> {
        self.id
            .split('/')
            .next()
            .filter(|s| !s.is_empty() && self.id.contains('/'))
            .map(str::to_string)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelsDevProvider {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub npm: Option<String>,
    #[serde(default)]
    pub api: Option<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub doc: Option<String>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelsDevModel>,
}

mod registry;
mod resolve;

pub use registry::{
    current_time_ms, find_env_key_for_provider, ModelsDevRegistry, ModelsDevSyncStatus,
};
pub use resolve::{ResolvedModelConfig, ResolvedProviderEndpoint};

/// Complete parsed `models.dev` catalog (providers + canonical provider-agnostic models).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelsDevCatalog {
    #[serde(default)]
    pub models: BTreeMap<String, ModelsDevCanonicalModel>,
    #[serde(default)]
    pub providers: BTreeMap<String, ModelsDevProvider>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalModelOffering {
    pub provider_id: String,
    pub provider_name: String,
    pub model_id: String,
    pub model: ModelsDevModel,
}

#[derive(Debug, Clone)]
pub struct CanonicalModelEntry {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub lab: Option<String>,
    pub family: Option<String>,
    pub reasoning: bool,
    pub tool_call: bool,
    pub attachment: bool,
    pub open_weights: bool,
    pub context_limit: u64,
    pub output_limit: u64,
    pub offerings: Vec<CanonicalModelOffering>,
}

impl ModelsDevCatalog {
    /// Built-in curated offline snapshot embedded in the binary.
    pub fn builtin() -> Arc<Self> {
        Arc::clone(BUILTIN_CATALOG.get_or_init(|| {
            Arc::new(
                Self::from_json_str(BUILTIN_CATALOG_JSON)
                    .expect("embedded models_dev_builtin.json must parse cleanly"),
            )
        }))
    }

    /// Parse either `catalog.json` (`{ providers, models }`) or `api.json` (`{ provider_id: Provider }`).
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(raw)
            .map_err(|e| format!("invalid models.dev catalog JSON: {e}"))?;
        let obj = value
            .as_object()
            .ok_or_else(|| "models.dev catalog JSON root must be an object".to_string())?;

        let mut catalog = if obj.get("providers").and_then(Value::as_object).is_some() {
            serde_json::from_value::<Self>(value)
                .map_err(|e| format!("failed to parse models.dev catalog.json: {e}"))?
        } else {
            let mut providers = BTreeMap::new();
            for (key, val) in obj {
                if let Ok(mut provider) = serde_json::from_value::<ModelsDevProvider>(val.clone()) {
                    if provider.id.trim().is_empty() {
                        provider.id = key.clone();
                    }
                    providers.insert(key.clone(), provider);
                }
            }
            if providers.is_empty() {
                return Err("models.dev api.json contained zero valid providers".to_string());
            }
            Self {
                models: BTreeMap::new(),
                providers,
            }
        };

        catalog.normalize_ids();
        Ok(catalog)
    }

    /// Merge canonical models from `models.json?type=all` into an existing catalog.
    pub fn merge_models_json(&mut self, raw: &str) -> Result<(), String> {
        let parsed: BTreeMap<String, ModelsDevCanonicalModel> = serde_json::from_str(raw)
            .map_err(|e| format!("failed to parse models.dev models.json: {e}"))?;
        for (id, mut meta) in parsed {
            if meta.id.trim().is_empty() {
                meta.id = id.clone();
            }
            self.models.insert(id, meta);
        }
        Ok(())
    }

    fn normalize_ids(&mut self) {
        for (pid, provider) in &mut self.providers {
            if provider.id.trim().is_empty() {
                provider.id = pid.clone();
            }
            for (mid, model) in &mut provider.models {
                if model.id.trim().is_empty() {
                    model.id = mid.clone();
                }
            }
        }
        for (mid, model) in &mut self.models {
            if model.id.trim().is_empty() {
                model.id = mid.clone();
            }
        }
    }

    /// Normalize legacy AGI Stack provider aliases to canonical `models.dev` provider IDs.
    pub fn canonical_provider_id(raw: &str) -> String {
        let norm = raw.trim().to_ascii_lowercase();
        match norm.as_str() {
            "gemini" => "google".to_string(),
            "openai-responses" => "openai_responses".to_string(),
            _ => norm,
        }
    }

    pub fn provider(&self, raw_id: &str) -> Option<&ModelsDevProvider> {
        let canonical = Self::canonical_provider_id(raw_id);
        self.providers.get(&canonical).or_else(|| {
            let trimmed = raw_id.trim().to_ascii_lowercase();
            self.providers.get(&trimmed)
        })
    }

    pub fn total_model_count(&self) -> usize {
        self.providers.values().map(|p| p.models.len()).sum()
    }

    pub fn logo_url(base_url: &str, provider_id: &str) -> String {
        let base = base_url.trim().trim_end_matches('/');
        format!("{base}/logos/{provider_id}.svg")
    }

    pub fn lab_logo_url(base_url: &str, lab: &str) -> String {
        let base = base_url.trim().trim_end_matches('/');
        format!("{base}/logos/labs/{lab}.svg")
    }

    /// List canonical models paired with all providers serving each model.
    pub fn search_canonical_models(
        &self,
        query: Option<&str>,
        require_tools: bool,
        require_vision: bool,
        require_reasoning: bool,
        limit: usize,
    ) -> Vec<CanonicalModelEntry> {
        let mut offerings_by_canonical: BTreeMap<String, Vec<CanonicalModelOffering>> =
            BTreeMap::new();

        for provider in self.providers.values() {
            for model in provider.models.values() {
                if !model.is_chat_eligible() {
                    continue;
                }
                let canonical_key = model
                    .canonical_model_id
                    .clone()
                    .unwrap_or_else(|| format!("{}/{}", provider.id, model.id));
                offerings_by_canonical
                    .entry(canonical_key)
                    .or_default()
                    .push(CanonicalModelOffering {
                        provider_id: provider.id.clone(),
                        provider_name: provider.display_name().to_string(),
                        model_id: model.id.clone(),
                        model: model.clone(),
                    });
            }
        }

        let needle = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_ascii_lowercase);

        let mut results = Vec::new();
        for (cid, mut offerings) in offerings_by_canonical {
            offerings.sort_by(|a, b| a.provider_id.cmp(&b.provider_id));
            let canonical_meta = self.models.get(&cid);
            let primary = &offerings[0].model;

            let name = canonical_meta
                .map(|c| c.name.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| primary.display_name())
                .to_string();
            let description = canonical_meta
                .and_then(|c| c.description.clone())
                .or_else(|| primary.description.clone());
            let family = canonical_meta
                .and_then(|c| c.family.clone())
                .or_else(|| primary.family.clone());
            let lab = canonical_meta
                .and_then(ModelsDevCanonicalModel::lab)
                .or_else(|| primary.lab())
                .or_else(|| {
                    cid.split('/')
                        .next()
                        .filter(|_| cid.contains('/'))
                        .map(str::to_string)
                });
            let reasoning = canonical_meta
                .and_then(|c| c.reasoning)
                .unwrap_or(primary.reasoning);
            let tool_call = canonical_meta
                .and_then(|c| c.tool_call)
                .unwrap_or(primary.tool_call);
            let attachment = canonical_meta
                .and_then(|c| c.attachment)
                .unwrap_or(primary.attachment);
            let open_weights = canonical_meta
                .and_then(|c| c.open_weights)
                .unwrap_or(primary.open_weights);
            let has_vision = canonical_meta
                .and_then(|c| c.modalities.as_ref())
                .map(|m| {
                    m.input
                        .iter()
                        .any(|i| i == "image" || i.starts_with("image/"))
                })
                .unwrap_or_else(|| offerings.iter().any(|o| o.model.supports_vision()));

            if require_tools && !tool_call {
                continue;
            }
            if require_vision && !has_vision {
                continue;
            }
            if require_reasoning && !reasoning {
                continue;
            }
            if let Some(q) = &needle {
                let hay = format!(
                    "{} {} {} {} {}",
                    cid,
                    name,
                    family.as_deref().unwrap_or(""),
                    description.as_deref().unwrap_or(""),
                    offerings
                        .iter()
                        .map(|o| format!("{} {}", o.provider_id, o.provider_name))
                        .collect::<Vec<_>>()
                        .join(" ")
                )
                .to_ascii_lowercase();
                if !hay.contains(q) {
                    continue;
                }
            }

            let context_limit = canonical_meta
                .and_then(|c| c.limit.as_ref())
                .map(|l| l.context)
                .filter(|&n| n > 0)
                .unwrap_or_else(|| {
                    offerings
                        .iter()
                        .map(|o| o.model.context_limit())
                        .max()
                        .unwrap_or(0)
                });
            let output_limit = canonical_meta
                .and_then(|c| c.limit.as_ref())
                .and_then(|l| l.output)
                .filter(|&n| n > 0)
                .unwrap_or_else(|| {
                    offerings
                        .iter()
                        .map(|o| o.model.output_limit())
                        .max()
                        .unwrap_or(0)
                });

            results.push(CanonicalModelEntry {
                id: cid,
                name,
                description,
                lab,
                family,
                reasoning,
                tool_call,
                attachment,
                open_weights,
                context_limit,
                output_limit,
                offerings,
            });
        }

        results.sort_by(|a, b| {
            b.offerings
                .len()
                .cmp(&a.offerings.len())
                .then_with(|| b.tool_call.cmp(&a.tool_call))
                .then_with(|| a.name.cmp(&b.name))
        });
        if limit > 0 && results.len() > limit {
            results.truncate(limit);
        }
        results
    }
}
