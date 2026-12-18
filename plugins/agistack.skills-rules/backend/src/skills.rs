//! Progressive `SKILL.md` ecosystem: scans `.agents/skills/*/SKILL.md` and
//! `~/.agistack/skills/*/SKILL.md`, exposes a tiny KV-cache-safe index reminder,
//! and loads full instructions/resources on demand via `load_skill` &
//! `read_skill_resource` with strict directory containment.

use crate::catalog::{read_text, ScanReport, MAX_SKILL_BYTES};
use agistack_plugin_sdk::native::{PluginHttpRequest, PluginHttpResponse};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub use agistack_skills_rules_contracts::{LOAD_SKILL_TOOL, READ_SKILL_RESOURCE_TOOL};
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub source_scope: String,
    pub enabled: bool,
    pub allowed_tools: Vec<String>,
    pub resources: Vec<String>,
}

#[derive(Debug, Clone)]
struct LoadedSkill {
    summary: SkillSummary,
    root_dir: PathBuf,
    body_markdown: String,
}

#[derive(Debug, Default, Deserialize)]
struct SkillFrontmatter {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    allowed_tools: Vec<String>,
    #[serde(default)]
    resources: Vec<String>,
}

pub(super) type Toggles = Arc<RwLock<BTreeMap<String, bool>>>;

#[derive(Clone, Default)]
pub struct SkillCatalog {
    roots: Arc<RwLock<Vec<(PathBuf, String)>>>,
    skills: Arc<RwLock<BTreeMap<String, LoadedSkill>>>,
    scan: Arc<RwLock<ScanReport>>,
    pub(super) toggles: Toggles,
}

impl SkillCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Scan workspace `.agents/skills` and optional user `~/.agistack/skills`.
    pub fn discover(workspace_root: &Path, user_skills_dir: Option<&Path>) -> Self {
        let catalog = Self::new();
        if let Ok(mut roots) = catalog.roots.write() {
            if let Some(user_dir) = user_skills_dir {
                roots.push((user_dir.to_path_buf(), "user".to_string()));
            }
            // Workspace skills take precedence over user skills of the same name.
            roots.push((
                workspace_root.join(".agents").join("skills"),
                "workspace".to_string(),
            ));
        }
        catalog.reload();
        catalog
    }

    /// Resolve name collisions *after* restricting discovery to the session.
    /// Copy enabled flags without sharing mutable indexes with concurrent sessions.
    pub fn scoped_to(&self, roots: &[PathBuf]) -> Self {
        self.with_mounts(roots, vec![])
    }

    pub(super) fn with_mounts(&self, roots: &[PathBuf], mounts: Vec<(String, PathBuf)>) -> Self {
        let snapshot = Self::new();
        if let (Ok(src), Ok(mut dest)) = (self.roots.read(), snapshot.roots.write()) {
            *dest = src.clone();
            dest.extend(
                mounts
                    .into_iter()
                    .map(|(id, path)| (path, format!("plugin:{id}"))),
            );
        }
        snapshot.set_workspace_roots(roots);
        if let (Ok(src), Ok(mut dest)) = (self.skills.read(), snapshot.skills.write()) {
            for (name, skill) in dest.iter_mut() {
                if let Some(original) = src.get(name) {
                    skill.summary.enabled = original.summary.enabled;
                }
            }
        }
        let flags = self.toggles.read().unwrap_or_else(|e| e.into_inner());
        for (name, enabled) in flags.iter() {
            snapshot.set_enabled(name, *enabled);
        }
        snapshot
    }

    pub(super) fn set_override(
        &self,
        name: &str,
        enabled: bool,
        current: impl FnOnce() -> bool,
    ) -> bool {
        let mut flags = self.toggles.write().unwrap_or_else(|e| e.into_inner());
        if !current() {
            return false;
        }
        flags.insert(name.into(), enabled);
        true
    }

    /// Rebind the workspace skills root and immediately rescan skills live.
    pub fn set_workspace_root(&self, workspace_root: &Path) -> usize {
        self.set_workspace_roots(&[workspace_root.to_path_buf()])
    }

    /// Rebind all workspace folder skill roots and immediately rescan skills live.
    /// Primary folder (index 0) is scanned last so it retains highest precedence.
    pub fn set_workspace_roots(&self, workspace_roots: &[PathBuf]) -> usize {
        if let Ok(mut roots) = self.roots.write() {
            roots.retain(|(_, scope)| scope != "workspace" && !scope.starts_with("workspace:"));
            let mut deduped = Vec::new();
            for r in workspace_roots {
                if !deduped.contains(r) {
                    deduped.push(r.clone());
                }
            }
            for (idx, root) in deduped.iter().enumerate().rev() {
                let scope = if idx == 0 {
                    "workspace".to_string()
                } else {
                    let name = root
                        .file_name()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("folder");
                    format!("workspace:{name}")
                };
                roots.push((root.join(".agents").join("skills"), scope));
            }
        }
        self.reload()
    }

    /// Hot-mount a plugin's skills directory (overridable by workspace skills).
    pub fn register_plugin_root(&self, plugin_id: &str, dir: PathBuf) -> usize {
        let scope_tag = format!("plugin:{plugin_id}");
        if let Ok(mut roots) = self.roots.write() {
            roots.retain(|(_, scope)| scope != &scope_tag);
            // Insert before workspace roots so workspace-local skills retain highest precedence.
            let insert_idx = roots
                .iter()
                .position(|(_, scope)| scope == "workspace" || scope.starts_with("workspace:"))
                .unwrap_or(roots.len());
            roots.insert(insert_idx, (dir, scope_tag));
        }
        self.reload()
    }

    /// Hot-unmount a plugin's skills directory.
    pub fn unregister_plugin_root(&self, plugin_id: &str) -> usize {
        let scope_tag = format!("plugin:{plugin_id}");
        if let Ok(mut roots) = self.roots.write() {
            roots.retain(|(_, scope)| scope != &scope_tag);
        }
        self.reload()
    }

    /// Re-scan configured skill directories live without restarting the host,
    /// preserving any existing enabled/disabled toggles.
    pub fn reload(&self) -> usize {
        let roots = self.roots.read().map(|g| g.clone()).unwrap_or_default();
        let prev_enabled: BTreeMap<String, bool> = self
            .skills
            .read()
            .map(|g| {
                g.iter()
                    .map(|(k, v)| (k.clone(), v.summary.enabled))
                    .collect()
            })
            .unwrap_or_default();

        let mut report = ScanReport::default();
        let mut fresh = BTreeMap::<String, LoadedSkill>::new();
        for (root, scope) in roots {
            scan_dir_into(&root, &scope, &mut fresh, &mut report);
        }
        for (name, skill) in &mut fresh {
            if let Some(prev) = prev_enabled.get(name) {
                skill.summary.enabled = *prev;
            }
        }
        let count = fresh.len();
        if let Ok(mut guard) = self.skills.write() {
            *guard = fresh;
            if let Ok(mut scan) = self.scan.write() {
                *scan = report;
            }
        }
        count
    }

    pub fn scan_dir(&self, root: &Path, scope: &str) {
        if let Ok(mut guard) = self.skills.write() {
            if let Ok(mut scan) = self.scan.write() {
                scan_dir_into(root, scope, &mut guard, &mut scan);
            }
        }
    }

    pub(super) fn page(&self, req: &PluginHttpRequest, revision: u32) -> PluginHttpResponse {
        let (Ok(skills), Ok(report)) = (self.skills.read(), self.scan.read()) else {
            return PluginHttpResponse::error(503, "skill index unavailable");
        };
        report.response(req, revision, skills.values().map(|s| &s.summary))
    }

    pub fn list(&self) -> Vec<SkillSummary> {
        self.skills
            .read()
            .map(|g| g.values().map(|s| s.summary.clone()).collect())
            .unwrap_or_default()
    }

    pub fn set_enabled(&self, name: &str, enabled: bool) -> Option<SkillSummary> {
        let mut guard = self.skills.write().ok()?;
        let skill = guard.get_mut(name)?;
        skill.summary.enabled = enabled;
        Some(skill.summary.clone())
    }

    /// Compact name+description index suitable for change-only `<system-reminder>`.
    pub fn render_index_reminder(&self) -> Option<String> {
        let enabled: Vec<SkillSummary> = self.list().into_iter().filter(|s| s.enabled).collect();
        if enabled.is_empty() {
            return None;
        }
        let mut lines = vec![
            "<system-reminder>".to_string(),
            "Available Skills (call `load_skill` to read full instructions when relevant):"
                .to_string(),
        ];
        for s in enabled {
            lines.push(format!("- {}: {}", s.name, s.description));
        }
        lines.push("</system-reminder>".to_string());
        Some(lines.join("\n"))
    }

    pub fn load_body(&self, name: &str) -> CoreResult<Value> {
        let guard = self
            .skills
            .read()
            .map_err(|_| CoreError::Tool("skill catalog lock poisoned".into()))?;
        let skill = guard
            .get(name)
            .filter(|s| s.summary.enabled)
            .ok_or_else(|| CoreError::Tool(format!("unknown or disabled skill '{name}'")))?;
        Ok(json!({
            "name": skill.summary.name,
            "description": skill.summary.description,
            "allowed_tools": skill.summary.allowed_tools,
            "resources": skill.summary.resources,
            "instructions": skill.body_markdown,
        }))
    }

    pub fn read_resource(&self, name: &str, rel_path: &str) -> CoreResult<String> {
        let root_dir = {
            let guard = self
                .skills
                .read()
                .map_err(|_| CoreError::Tool("skill catalog lock poisoned".into()))?;
            guard
                .get(name)
                .filter(|s| s.summary.enabled)
                .map(|s| s.root_dir.clone())
                .ok_or_else(|| CoreError::Tool(format!("unknown or disabled skill '{name}'")))?
        };

        let root_canon = root_dir
            .canonicalize()
            .map_err(|e| CoreError::Tool(format!("canonicalize skill dir: {e}")))?;
        if root_canon != root_dir {
            return Err(CoreError::Tool("skill directory changed".into()));
        }
        let target = root_canon.join(rel_path);
        let target_canon = target
            .canonicalize()
            .map_err(|e| CoreError::Tool(format!("skill resource '{rel_path}' not found: {e}")))?;
        if !target_canon.starts_with(&root_canon) {
            return Err(CoreError::Tool(format!(
                "path traversal denied: '{rel_path}' escapes skill '{name}'"
            )));
        }
        read_text(&target_canon, MAX_SKILL_BYTES, false)
            .map(|(s, _)| s)
            .map_err(|e| CoreError::Tool(format!("read skill resource '{rel_path}': {e}")))
    }
}

fn scan_dir_into(
    root: &Path,
    scope: &str,
    target: &mut BTreeMap<String, LoadedSkill>,
    scan: &mut ScanReport,
) {
    let Ok(canonical) = root.canonicalize() else {
        return;
    };
    if (scope == "workspace" || scope.starts_with("workspace:"))
        && root
            .ancestors()
            .nth(2)
            .and_then(|p| p.canonicalize().ok())
            .is_none_or(|base| !canonical.starts_with(base))
    {
        return;
    }
    let Ok(entries) = std::fs::read_dir(&canonical) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() || dir.is_symlink() {
            continue;
        }
        let skill_file = dir.join("SKILL.md");
        if !skill_file.is_file() || skill_file.is_symlink() {
            continue;
        }
        if let Some(raw) = scan.read(&skill_file, MAX_SKILL_BYTES, false) {
            if let Some(skill) = parse_skill_markdown(&dir, scope, &raw) {
                target.insert(skill.summary.name.clone(), skill);
            }
        }
    }
}

fn parse_skill_markdown(dir: &Path, scope: &str, raw: &str) -> Option<LoadedSkill> {
    let fallback_name = dir.file_name()?.to_string_lossy().to_string();
    let (fm, body) = split_frontmatter(raw);
    let parsed: SkillFrontmatter = fm
        .and_then(|yaml| serde_yaml::from_str(yaml).ok())
        .unwrap_or_default();

    let name = parsed
        .name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_name);
    let description = parsed
        .description
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("Workspace skill '{name}'"));

    let mut resources = parsed.resources;
    if resources.is_empty() {
        collect_bundled_resources(dir, dir, &mut resources);
        resources.sort();
    }

    Some(LoadedSkill {
        summary: SkillSummary {
            name,
            description,
            source_scope: scope.to_string(),
            enabled: true,
            allowed_tools: parsed.allowed_tools,
            resources,
        },
        root_dir: dir.to_path_buf(),
        body_markdown: body.trim().to_string(),
    })
}

fn split_frontmatter(raw: &str) -> (Option<&str>, &str) {
    let trimmed = raw.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    else {
        return (None, raw);
    };
    if let Some(idx) = rest.find("\n---") {
        let fm = &rest[..idx];
        let after = &rest[idx + 4..];
        let body = after.trim_start_matches(['\r', '\n']);
        (Some(fm), body)
    } else {
        (None, raw)
    }
}

fn collect_bundled_resources(root: &Path, current: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            collect_bundled_resources(root, &path, out);
        } else if path.is_file() && path.file_name().and_then(|s| s.to_str()) != Some("SKILL.md") {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

pub struct SkillTools {
    catalog: SkillCatalog,
}

impl SkillTools {
    pub fn new(catalog: SkillCatalog) -> Self {
        Self { catalog }
    }
}

#[async_trait]
impl ToolHost for SkillTools {
    fn guarantees_read_only(&self, name: &str) -> bool {
        matches!(name, LOAD_SKILL_TOOL | READ_SKILL_RESOURCE_TOOL)
    }

    fn list_tools(&self) -> Vec<String> {
        vec![LOAD_SKILL_TOOL.into(), READ_SKILL_RESOURCE_TOOL.into()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        let mut def = crate::policy::catalog().get_mut(name)?.take();
        Some(ToolDefinition::new(
            name,
            def["description"].as_str()?.to_owned(),
            def["input_schema"].take(),
        ))
    }

    fn tool_risk(&self, name: &str) -> agistack_core::agent::tool_pipeline::ToolRiskMetadata {
        use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
        if self.guarantees_read_only(name) {
            ToolRiskMetadata::read_only()
        } else {
            ToolRiskMetadata::fail_closed()
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        match tool {
            LOAD_SKILL_TOOL => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    name: String,
                }
                let args: Args = serde_json::from_str(input_json)
                    .map_err(|e| CoreError::Tool(format!("invalid load_skill args: {e}")))?;
                let val = self.catalog.load_body(&args.name)?;
                Ok(val.to_string())
            }
            READ_SKILL_RESOURCE_TOOL => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    name: String,
                    path: String,
                }
                let args: Args = serde_json::from_str(input_json).map_err(|e| {
                    CoreError::Tool(format!("invalid read_skill_resource args: {e}"))
                })?;
                self.catalog.read_resource(&args.name, &args.path)
            }
            other => Err(CoreError::Tool(format!("unknown skill tool: {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_catalog_cannot_reenable_a_disabled_skill() {
        let previous = SkillCatalog::new();
        let current = SkillCatalog {
            toggles: previous.toggles.clone(),
            ..SkillCatalog::new()
        };
        assert!(current.set_override("review", false, || true));
        assert!(!previous.set_override("review", true, || false));
        assert_eq!(current.toggles.read().unwrap().get("review"), Some(&false));
    }

    #[test]
    fn discovers_skill_md_loads_body_and_blocks_path_traversal() {
        let tmp =
            std::env::temp_dir().join(format!("agistack-skill-test-{}", uuid::Uuid::new_v4()));
        let skill_dir = tmp.join(".agents/skills/rust-perf");
        std::fs::create_dir_all(skill_dir.join("references")).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: rust-perf\ndescription: Profile Rust crates cleanly\n---\n# Rust Perf\nUse cargo bench.",
        )
        .unwrap();
        std::fs::write(skill_dir.join("references/checklist.txt"), "Measure first.").unwrap();
        std::fs::write(tmp.join("secret.txt"), "top-secret").unwrap();

        let catalog = SkillCatalog::discover(&tmp, None);
        assert_eq!(catalog.list().len(), 1);
        assert!(catalog
            .render_index_reminder()
            .unwrap()
            .contains("rust-perf"));

        let loaded = catalog.load_body("rust-perf").unwrap();
        assert!(loaded["instructions"]
            .as_str()
            .unwrap()
            .contains("Use cargo bench."));

        let res = catalog
            .read_resource("rust-perf", "references/checklist.txt")
            .unwrap();
        assert_eq!(res, "Measure first.");

        assert!(catalog
            .read_resource("rust-perf", "../../../secret.txt")
            .is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn multi_folder_skills_discover_all_roots_with_primary_precedence() {
        let base =
            std::env::temp_dir().join(format!("agistack-skill-multi-{}", uuid::Uuid::new_v4()));
        let primary = base.join("primary");
        let extra = base.join("extra");
        std::fs::create_dir_all(primary.join(".agents/skills/shared")).unwrap();
        std::fs::create_dir_all(extra.join(".agents/skills/shared")).unwrap();
        std::fs::create_dir_all(extra.join(".agents/skills/extra-only")).unwrap();

        std::fs::write(
            primary.join(".agents/skills/shared/SKILL.md"),
            "---\nname: shared\ndescription: Primary version\n---\nPrimary instructions",
        )
        .unwrap();
        std::fs::write(
            extra.join(".agents/skills/shared/SKILL.md"),
            "---\nname: shared\ndescription: Extra version\n---\nExtra instructions",
        )
        .unwrap();
        std::fs::write(
            extra.join(".agents/skills/extra-only/SKILL.md"),
            "---\nname: extra-only\ndescription: From secondary folder\n---\nSecondary instructions",
        )
        .unwrap();

        let catalog = SkillCatalog::discover(&primary, None);
        catalog.set_workspace_roots(&[primary.clone(), extra.clone()]);

        let primary_view = catalog.scoped_to(std::slice::from_ref(&primary));
        assert!(primary_view.load_body("extra-only").is_err());
        let extra_view = catalog.scoped_to(std::slice::from_ref(&extra));
        assert_eq!(
            extra_view.load_body("shared").unwrap()["instructions"],
            "Extra instructions"
        );
        let names: Vec<String> = catalog.list().into_iter().map(|s| s.name).collect();
        assert!(names.contains(&"shared".to_string()));
        assert!(names.contains(&"extra-only".to_string()));
        let shared = catalog.load_body("shared").unwrap();
        assert!(shared["instructions"]
            .as_str()
            .unwrap()
            .contains("Primary instructions"));

        let _ = std::fs::remove_dir_all(&base);
    }
}
