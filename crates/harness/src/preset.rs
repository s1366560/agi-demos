//! Native Rust YAML loader for declarative Agent Presets (`profiles/presets/builtins.yaml`).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresetCatalogFile {
    pub schema_version: u32,
    pub presets: Vec<AgentPreset>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentPreset {
    pub id: String,
    pub name: String,
    pub display_name: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default = "default_max_iterations")]
    pub max_iterations: u32,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default = "default_allowed_skills")]
    pub allowed_skills: Vec<String>,
    #[serde(default)]
    pub excluded_skills: Vec<String>,
    #[serde(default)]
    pub allowed_mcp_servers: Vec<String>,
    #[serde(default)]
    pub can_spawn: bool,
    #[serde(default)]
    pub max_spawn_depth: u32,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_discoverable")]
    pub discoverable: bool,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default)]
    pub system_prompt: String,
}

fn default_discoverable() -> bool {
    true
}

fn default_allowed_skills() -> Vec<String> {
    vec!["*".to_string()]
}

fn default_model() -> String {
    "inherit".to_string()
}

fn default_max_iterations() -> u32 {
    24
}

impl AgentPreset {
    pub fn permits_tool(&self, tool_name: &str) -> bool {
        self.allowed_tools
            .iter()
            .any(|pattern| pattern == "*" || pattern == tool_name)
    }

    pub fn permits_skill(&self, skill_name: &str) -> bool {
        if self.excluded_skills.iter().any(|s| s == skill_name) {
            return false;
        }
        self.allowed_skills
            .iter()
            .any(|pattern| pattern == "*" || pattern == skill_name)
    }

    pub fn fallback_default() -> Self {
        Self {
            id: "builtin:all-access".into(),
            name: "agistack".into(),
            display_name: "AGI Stack".into(),
            model: "inherit".into(),
            temperature: Some(0.2),
            max_tokens: Some(8192),
            max_iterations: 99_999,
            allowed_tools: vec!["*".into()],
            allowed_skills: vec!["*".into()],
            excluded_skills: vec![],
            allowed_mcp_servers: vec!["*".into()],
            can_spawn: true,
            max_spawn_depth: 6,
            enabled: true,
            discoverable: true,
            metadata: BTreeMap::new(),
            system_prompt: "You are AGI Stack, a unified engineering agent. Use available tools deliberately, verify every change with executable checks, and keep answers concise.".into(),
        }
    }
}

/// Registry of loaded agent presets indexed by `id` and `name`.
#[derive(Debug, Clone, Default)]
pub struct PresetCatalog {
    by_id: BTreeMap<String, AgentPreset>,
    by_name: BTreeMap<String, String>,
}

impl PresetCatalog {
    pub fn from_yaml_str(raw: &str) -> Result<Self, String> {
        let parsed: PresetCatalogFile =
            serde_yaml::from_str(raw).map_err(|e| format!("invalid preset YAML: {e}"))?;
        let mut catalog = Self::default();
        for preset in parsed.presets {
            catalog.insert(preset);
        }
        Ok(catalog)
    }

    pub fn from_yaml_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("read preset YAML {}: {e}", path.display()))?;
        Self::from_yaml_str(&raw)
    }

    pub fn builtin_default() -> Self {
        let mut catalog = Self::default();
        catalog.insert(AgentPreset::fallback_default());
        catalog
    }

    pub fn insert(&mut self, preset: AgentPreset) {
        self.by_name.insert(preset.name.clone(), preset.id.clone());
        self.by_id.insert(preset.id.clone(), preset);
    }

    pub fn get(&self, id_or_name: &str) -> Option<&AgentPreset> {
        self.by_id.get(id_or_name).or_else(|| {
            self.by_name
                .get(id_or_name)
                .and_then(|id| self.by_id.get(id))
        })
    }

    /// Presentation only. Internal agents still resolve hidden presets by ID or name.
    pub fn discoverable(&self) -> impl Iterator<Item = &AgentPreset> {
        self.by_id.values().filter(|p| p.enabled && p.discoverable)
    }

    pub fn list(&self) -> Vec<&AgentPreset> {
        self.by_id.values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_harvested_builtins_yaml_cleanly() {
        let raw = include_str!("../../../profiles/presets/builtins.yaml");
        let catalog = PresetCatalog::from_yaml_str(raw).unwrap();
        let default = catalog
            .get("builtin:all-access")
            .expect("builtin:all-access");
        assert!(default.permits_tool("read"));
        assert!(default.permits_skill("rust-perf"));
        assert!(default.can_spawn);
        let planner = catalog
            .get("builtin:workspace-planner")
            .expect("builtin:workspace-planner");
        assert!(!planner.permits_skill("rust-perf"));
        assert!(catalog.list().len() >= 3);
        assert_eq!(catalog.discoverable().count(), 2);
    }

    #[test]
    fn preset_skill_allowlist_and_exclusions_enforced() {
        let catalog = PresetCatalog::from_yaml_str(
            r#"
schema_version: 1
presets:
  - id: selective
    name: selective
    display_name: Selective
    allowed_skills: ['*']
    excluded_skills: ['secret-skill']
    enabled: true
"#,
        )
        .unwrap();
        let p = catalog.get("selective").unwrap();
        assert!(p.permits_skill("rust-perf"));
        assert!(!p.permits_skill("secret-skill"));
    }

    #[test]
    fn legacy_presets_are_visible_unless_disabled() {
        let catalog = PresetCatalog::from_yaml_str(
            r#"
schema_version: 1
presets:
  - { id: legacy, name: legacy, display_name: Legacy, enabled: true }
  - { id: disabled, name: disabled, display_name: Disabled, enabled: false, discoverable: true }
"#,
        )
        .unwrap();
        assert_eq!(
            catalog
                .discoverable()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            vec!["legacy"]
        );
    }
}
