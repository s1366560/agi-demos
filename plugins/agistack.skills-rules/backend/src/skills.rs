//! Progressive `SKILL.md` discovery and single `skill` tool backed by `agistack-skill-core`.
//!
//! Precedence (lowest rank wins):
//! 1. `.agistack/skills` (100)
//! 2. `.dsh/skills` (150)
//! 3. `.agents/skills` (200)
//! 4. Programmatic runtime skills (250)
//! 5. Dynamic EventBus providers (300 default)
//! 6. Mounted plugin directories (350)
//! 7. User `~/.agistack/skills` (400, skipping `.system`, disabled in `cloud` profile)
//! 8. User `~/.agents/skills` (500, disabled in `cloud` profile)

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_plugin_sdk::native::{PluginHttpRequest, PluginHttpResponse};
use agistack_skill_core::{
    parse_skill_markdown_with_fallback, ranks, render_skill_content, SkillCandidate,
    SkillDefinition, SkillInvocationPolicy, SkillResourceBase, SkillSummary as CoreSkillSummary,
};
use agistack_skills_rules_contracts::{SkillDetailDto, SkillSummaryDto};
use async_trait::async_trait;
use serde::Deserialize;

use crate::catalog::{read_text, ScanReport, MAX_SKILL_BYTES};
use crate::overrides::SkillOverrides;
use crate::skills_fs::{
    collect_bundled_resources, is_workspace_scope, scan_dir_into, summary_from_core,
};

pub use agistack_skills_rules_contracts::SKILL_TOOL;
pub type SkillSummary = SkillSummaryDto;

#[derive(Debug, Clone)]
pub(crate) enum SkillOrigin {
    LocalFile {
        source_file: PathBuf,
        root_dir: Option<PathBuf>,
        editable: bool,
    },
    Runtime(Box<SkillDefinition>),
    DynamicProvider {
        provider_key: String,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct LoadedSkill {
    pub summary: SkillSummary,
    pub rank: i32,
    pub provider_order: usize,
    pub local_order: usize,
    pub origin: SkillOrigin,
    pub raw_markdown: String,
    pub base: Option<SkillResourceBase>,
    pub invocation: SkillInvocationPolicy,
}

/// Cross-platform user home directory (`HOME` on Unix, `USERPROFILE` on Windows).
pub(crate) fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Ordered user skill roots for non-cloud profiles: `(path, scope, rank, skip_system)`.
pub(crate) fn default_user_skill_roots(is_cloud: bool) -> Vec<(PathBuf, String, i32, bool)> {
    if is_cloud {
        return Vec::new();
    }
    let Some(home) = user_home_dir() else {
        return Vec::new();
    };
    vec![
        (
            home.join(".agistack").join("skills"),
            "user".to_string(),
            ranks::USER_AGISTACK,
            true,
        ),
        (
            home.join(".agents").join("skills"),
            "user-agents".to_string(),
            ranks::USER_AGENTS,
            false,
        ),
    ]
}

#[derive(Clone, Debug)]
pub(crate) struct ConfiguredRoot {
    pub(crate) dir: PathBuf,
    pub(crate) scope: String,
    pub(crate) rank: i32,
    pub(crate) skip_system: bool,
    pub(crate) workspace_boundary: Option<PathBuf>,
    pub(crate) editable: bool,
}

#[derive(Clone, Default)]
pub struct SkillCatalog {
    roots: Arc<RwLock<Vec<ConfiguredRoot>>>,
    skills: Arc<RwLock<BTreeMap<String, LoadedSkill>>>,
    scan: Arc<RwLock<ScanReport>>,
    pub(crate) overrides: SkillOverrides,
    cloud_mode: bool,
}

impl SkillCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn for_profile(workspace_root: &Path, is_cloud: bool) -> Self {
        let mut catalog = Self::new();
        catalog.cloud_mode = is_cloud;
        if let Ok(mut roots) = catalog.roots.write() {
            for (dir, scope, rank, skip_system) in default_user_skill_roots(is_cloud) {
                roots.push(ConfiguredRoot {
                    dir,
                    scope,
                    rank,
                    skip_system,
                    workspace_boundary: None,
                    editable: false,
                });
            }
        }
        catalog.set_workspace_roots(&[workspace_root.to_path_buf()]);
        catalog
    }

    /// Scan workspace skill roots and optional user skills directory.
    pub fn discover(workspace_root: &Path, user_skills_dir: Option<&Path>) -> Self {
        let catalog = Self::new();
        if let Ok(mut roots) = catalog.roots.write() {
            if let Some(user_dir) = user_skills_dir {
                roots.push(ConfiguredRoot {
                    dir: user_dir.to_path_buf(),
                    scope: "user".to_string(),
                    rank: ranks::USER_AGISTACK,
                    skip_system: true,
                    workspace_boundary: None,
                    editable: false,
                });
            }
        }
        catalog.set_workspace_roots(&[workspace_root.to_path_buf()]);
        catalog
    }

    /// Resolve name collisions after restricting discovery to the session's workspace roots.
    /// The original guest could only read directory bundles from .agents,
    /// mounted packages and the desktop user's .agistack directory.
    pub(crate) fn legacy_view(
        &self,
        roots: &[PathBuf],
        mounts: Vec<(String, PathBuf)>,
        toggles: &BTreeMap<String, bool>,
        cloud: bool,
    ) -> Self {
        let mut sources: Vec<_> = roots
            .iter()
            .map(|root| ConfiguredRoot {
                dir: root.join(".agents/skills"),
                scope: "workspace".into(),
                rank: ranks::PROJECT_AGENTS,
                skip_system: false,
                workspace_boundary: Some(root.clone()),
                editable: false,
            })
            .collect();
        sources.extend(mounts.into_iter().map(|(id, dir)| ConfiguredRoot {
            dir,
            scope: format!("plugin:{id}"),
            rank: ranks::PLUGIN,
            skip_system: false,
            workspace_boundary: None,
            editable: false,
        }));
        if !cloud {
            if let Ok(configured) = self.roots.read() {
                sources.extend(configured.iter().filter(|r| r.scope == "user").cloned());
            }
        }
        let mut report = ScanReport::default();
        let mut bundles = BTreeMap::new();
        for (idx, source) in sources.iter().enumerate() {
            scan_dir_into(source, idx, &mut bundles, &mut report, true);
        }
        for (name, enabled) in toggles {
            if let Some(skill) = bundles.get_mut(name) {
                skill.summary.enabled = *enabled;
            }
        }
        Self {
            skills: Arc::new(RwLock::new(bundles)),
            scan: Arc::new(RwLock::new(report)),
            ..Self::new()
        }
    }

    pub fn scoped_to(&self, roots: &[PathBuf]) -> Self {
        self.with_mounts(roots, vec![])
    }

    pub(crate) fn with_mounts(&self, roots: &[PathBuf], mounts: Vec<(String, PathBuf)>) -> Self {
        self.materialize_view(roots, mounts, vec![], vec![], None, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn materialize_view(
        &self,
        workspace_roots: &[PathBuf],
        mounts: Vec<(String, PathBuf)>,
        runtime_skills: Vec<SkillDefinition>,
        dynamic_providers: Vec<(i32, usize, String, Vec<SkillCandidate>)>,
        tenant_overrides: Option<&BTreeMap<String, bool>>,
        is_cloud_override: Option<bool>,
    ) -> Self {
        let is_cloud = is_cloud_override.unwrap_or(self.cloud_mode);
        let mut snapshot = Self::new();
        snapshot.cloud_mode = is_cloud;
        if let (Ok(src), Ok(mut dest)) = (self.roots.read(), snapshot.roots.write()) {
            *dest = src
                .iter()
                .filter(|r| {
                    !is_workspace_scope(&r.scope) && (!is_cloud || !r.scope.starts_with("user"))
                })
                .cloned()
                .collect();
            for (id, path) in mounts {
                dest.push(ConfiguredRoot {
                    dir: path,
                    scope: format!("plugin:{id}"),
                    rank: ranks::PLUGIN,
                    skip_system: false,
                    workspace_boundary: None,
                    editable: false,
                });
            }
        }
        snapshot.set_workspace_roots(workspace_roots);
        snapshot.merge_dynamic_entries(runtime_skills, dynamic_providers);

        if let (Ok(src), Ok(mut dest)) = (self.skills.read(), snapshot.skills.write()) {
            for (name, skill) in dest.iter_mut() {
                if let Some(original) = src.get(name) {
                    skill.summary.enabled = original.summary.enabled;
                }
            }
        }
        let default_overrides = self.overrides.snapshot_for_tenant("default");
        let active_toggles = tenant_overrides.unwrap_or(&default_overrides.toggles);
        for (name, enabled) in active_toggles {
            snapshot.set_enabled(name, *enabled);
        }
        snapshot
    }

    fn merge_dynamic_entries(
        &self,
        runtime_skills: Vec<SkillDefinition>,
        dynamic_providers: Vec<(i32, usize, String, Vec<SkillCandidate>)>,
    ) {
        if runtime_skills.is_empty() && dynamic_providers.is_empty() {
            return;
        }
        let Ok(mut skills) = self.skills.write() else {
            return;
        };
        let mut candidates: Vec<LoadedSkill> = skills.values().cloned().collect();
        for (idx, def) in runtime_skills.into_iter().enumerate() {
            let summary = summary_from_core(&def.summary, true);
            let base = def.summary.resource_base.clone();
            let invocation = def.summary.invocation;
            let raw = def.content.clone();
            candidates.push(LoadedSkill {
                summary,
                rank: ranks::RUNTIME,
                provider_order: 1000,
                local_order: idx,
                origin: SkillOrigin::Runtime(Box::new(def)),
                raw_markdown: raw,
                base,
                invocation,
            });
        }
        for (rank, order, provider_key, items) in dynamic_providers {
            for (idx, cand) in items.into_iter().enumerate() {
                let mut summary = summary_from_core(&cand.summary, true);
                summary.source_scope = format!("provider:{provider_key}");
                summary.provider = Some(provider_key.clone());
                let base = cand.summary.resource_base;
                let invocation = cand.summary.invocation;
                candidates.push(LoadedSkill {
                    summary,
                    rank: cand.rank.min(rank),
                    provider_order: 2000 + order,
                    local_order: idx,
                    origin: SkillOrigin::DynamicProvider {
                        provider_key: provider_key.clone(),
                    },
                    raw_markdown: String::new(),
                    base,
                    invocation,
                });
            }
        }
        candidates.sort_by(|a, b| {
            a.rank
                .cmp(&b.rank)
                .then_with(|| a.provider_order.cmp(&b.provider_order))
                .then_with(|| a.local_order.cmp(&b.local_order))
                .then_with(|| a.summary.name.cmp(&b.summary.name))
        });
        let mut resolved = BTreeMap::new();
        for item in candidates {
            resolved.entry(item.summary.name.clone()).or_insert(item);
        }
        *skills = resolved;
    }

    #[cfg(test)]
    pub(crate) fn set_override(
        &self,
        name: &str,
        enabled: bool,
        current: impl FnOnce() -> bool,
    ) -> bool {
        self.overrides
            .set_memory_override("default", name, enabled, current)
    }

    pub fn set_workspace_root(&self, workspace_root: &Path) -> usize {
        self.set_workspace_roots(&[workspace_root.to_path_buf()])
    }

    /// Rebind all workspace folder skill roots and rescan.
    /// Primary folder (index 0) retains highest precedence across `.agistack/skills`,
    /// `.dsh/skills`, and `.agents/skills`.
    pub fn set_workspace_roots(&self, workspace_roots: &[PathBuf]) -> usize {
        if let Ok(mut roots) = self.roots.write() {
            roots.retain(|r| !is_workspace_scope(&r.scope));
            let mut deduped = Vec::new();
            for r in workspace_roots {
                if !deduped.contains(r) {
                    deduped.push(r.clone());
                }
            }
            for (idx, root) in deduped.iter().enumerate() {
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
                let folder_offset = (idx as i32).min(40);
                let editable = idx == 0;
                for (sub, base_rank) in [
                    ([".agistack", "skills"], ranks::PROJECT_AGISTACK),
                    ([".dsh", "skills"], ranks::PROJECT_DSH),
                    ([".agents", "skills"], ranks::PROJECT_AGENTS),
                ] {
                    roots.push(ConfiguredRoot {
                        dir: root.join(sub[0]).join(sub[1]),
                        scope: scope.clone(),
                        rank: base_rank + folder_offset,
                        skip_system: false,
                        workspace_boundary: Some(root.clone()),
                        editable,
                    });
                }
            }
        }
        self.reload()
    }

    pub fn register_plugin_root(&self, plugin_id: &str, dir: PathBuf) -> usize {
        let scope_tag = format!("plugin:{plugin_id}");
        if let Ok(mut roots) = self.roots.write() {
            roots.retain(|r| r.scope != scope_tag);
            roots.push(ConfiguredRoot {
                dir,
                scope: scope_tag,
                rank: ranks::PLUGIN,
                skip_system: false,
                workspace_boundary: None,
                editable: false,
            });
        }
        self.reload()
    }

    pub fn unregister_plugin_root(&self, plugin_id: &str) -> usize {
        let scope_tag = format!("plugin:{plugin_id}");
        if let Ok(mut roots) = self.roots.write() {
            roots.retain(|r| r.scope != scope_tag);
        }
        self.reload()
    }

    pub fn reload(&self) -> usize {
        let mut roots = self.roots.read().map(|g| g.clone()).unwrap_or_default();
        roots.sort_by_key(|r| r.rank);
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
        for (provider_order, root) in roots.iter().enumerate() {
            scan_dir_into(root, provider_order, &mut fresh, &mut report, false);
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

    pub(crate) fn set_cloud_mode(&self, is_cloud: bool) {
        if !is_cloud {
            return;
        }
        if let Ok(mut roots) = self.roots.write() {
            roots.retain(|r| !r.scope.starts_with("user"));
        }
        self.reload();
    }

    pub(crate) fn page(&self, req: &PluginHttpRequest, revision: u32) -> PluginHttpResponse {
        let (Ok(skills), Ok(report)) = (self.skills.read(), self.scan.read()) else {
            return PluginHttpResponse::error(503, "skill index unavailable");
        };
        let user_only = req
            .query_param("user_invocable_only")
            .is_some_and(|v| v == "true" || v == "1");
        let items: Vec<&SkillSummary> = skills
            .values()
            .filter(|s| !user_only || (s.summary.enabled && s.summary.invocation.user_invocable))
            .map(|s| &s.summary)
            .collect();
        let mut resp = report.response(req, revision, items.into_iter());
        if resp.status == 200 {
            if let Ok(encoded) = serde_json::to_string(&*report) {
                resp.headers
                    .insert("x-agistack-skills-scan".to_string(), encoded);
            }
        }
        resp
    }

    pub fn list(&self) -> Vec<SkillSummary> {
        self.skills
            .read()
            .map(|g| g.values().map(|s| s.summary.clone()).collect())
            .unwrap_or_default()
    }

    pub(crate) fn get_record(&self, name: &str) -> Option<LoadedSkill> {
        self.skills.read().ok()?.get(name).cloned()
    }

    pub fn set_enabled(&self, name: &str, enabled: bool) -> Option<SkillSummary> {
        let mut guard = self.skills.write().ok()?;
        let skill = guard.get_mut(name)?;
        skill.summary.enabled = enabled;
        Some(skill.summary.clone())
    }

    /// Re-read a local skill fresh from disk (TOCTOU-safe) and verify name + policy.
    pub(crate) fn load_fresh_definition(
        &self,
        name: &str,
        require_model_invocable: bool,
        require_user_invocable: bool,
    ) -> CoreResult<SkillDefinition> {
        let rec = self
            .get_record(name)
            .filter(|s| s.summary.enabled)
            .ok_or_else(|| {
                CoreError::Tool(format!(
                    "SKILL_NOT_FOUND: unknown or disabled skill '{name}'"
                ))
            })?;
        if require_model_invocable && !rec.invocation.model_invocable {
            return Err(CoreError::Tool(format!(
                "SKILL_MODEL_INVOCATION_DISABLED: skill '{name}' can only be invoked explicitly by the user via /{name}"
            )));
        }
        if require_user_invocable && !rec.invocation.user_invocable {
            return Err(CoreError::Tool(format!(
                "SKILL_USER_INVOCATION_DISABLED: skill '{name}' is not user-invocable"
            )));
        }
        match &rec.origin {
            SkillOrigin::Runtime(def) => Ok((**def).clone()),
            SkillOrigin::LocalFile {
                source_file,
                root_dir,
                ..
            } => {
                if source_file.is_symlink() {
                    return Err(CoreError::Tool(format!(
                        "SKILL_SYMLINK_REJECTED: skill '{name}' source file is a symlink"
                    )));
                }
                let (raw, _) = read_text(source_file, MAX_SKILL_BYTES, false)
                    .map_err(|e| CoreError::Tool(format!("read skill '{name}': {e}")))?;
                let fallback_name = root_dir
                    .as_ref()
                    .and_then(|d| d.file_name())
                    .or_else(|| source_file.file_stem())
                    .and_then(|s| s.to_str());
                let parsed = parse_skill_markdown_with_fallback(&raw, fallback_name)
                    .map_err(|e| CoreError::Tool(format!("invalid skill '{name}': {e}")))?;
                if parsed.name != name {
                    return Err(CoreError::Tool(format!(
                        "SKILL_NAME_MISMATCH: skill '{name}' changed name on disk to '{}'",
                        parsed.name
                    )));
                }
                if require_model_invocable && !parsed.invocation.model_invocable {
                    return Err(CoreError::Tool(format!(
                        "SKILL_MODEL_INVOCATION_DISABLED: skill '{name}' disabled model invocation on disk"
                    )));
                }
                if require_user_invocable && !parsed.invocation.user_invocable {
                    return Err(CoreError::Tool(format!(
                        "SKILL_USER_INVOCATION_DISABLED: skill '{name}' disabled user invocation on disk"
                    )));
                }
                Ok(SkillDefinition {
                    summary: CoreSkillSummary {
                        name: parsed.name,
                        description: parsed.description,
                        when_to_use: parsed.when_to_use,
                        invocation: parsed.invocation,
                        source: rec.summary.source_scope.clone(),
                        provider: rec
                            .summary
                            .provider
                            .clone()
                            .unwrap_or_else(|| "filesystem".to_string()),
                        enabled: true,
                        path: rec.summary.path.clone(),
                        resource_base: rec.base.clone(),
                        allowed_tools: parsed.allowed_tools,
                        resources: parsed.resources,
                        version: parsed.version,
                    },
                    content: parsed.content,
                    metadata: parsed.metadata,
                })
            }
            SkillOrigin::DynamicProvider { .. } => Err(CoreError::Tool(format!(
                "SKILL_DYNAMIC_PROVIDER_REQUIRED: skill '{name}' must be loaded via dynamic provider"
            ))),
        }
    }

    /// Load full detail (markdown content + lazily listed bundled resources) for Workbench inspection.
    pub(crate) fn load_detail(&self, name: &str, revision: u64) -> Option<SkillDetailDto> {
        let rec = self.get_record(name)?;
        let (content, resources, editable) = match &rec.origin {
            SkillOrigin::LocalFile {
                source_file,
                root_dir,
                editable,
            } => {
                let raw = read_text(source_file, MAX_SKILL_BYTES, false)
                    .map(|(s, _)| s)
                    .unwrap_or_else(|_| rec.raw_markdown.clone());
                let mut res = rec.summary.resources.clone();
                if res.is_empty() {
                    if let Some(dir) = root_dir {
                        collect_bundled_resources(dir, dir, &mut res);
                        res.sort();
                    }
                }
                (raw, res, *editable)
            }
            SkillOrigin::Runtime(def) => {
                (def.content.clone(), def.summary.resources.clone(), false)
            }
            SkillOrigin::DynamicProvider { .. } => (
                rec.raw_markdown.clone(),
                rec.summary.resources.clone(),
                false,
            ),
        };
        let mut summary = rec.summary;
        summary.resources = resources;
        Some(SkillDetailDto {
            summary,
            content,
            revision,
            editable,
        })
    }

    /// Render canonical `<skill_content>` for a skill via the single `skill` tool.
    pub fn load_skill_xml(&self, name: &str) -> CoreResult<String> {
        let def = self.load_fresh_definition(name, true, false)?;
        Ok(render_skill_content(
            &def.summary.name,
            &def.summary.provider,
            def.summary.resource_base.as_ref(),
            &def.content,
        ))
    }

    /// Create or update a local workspace skill under `<workspace_root>/.agents/skills/<name>/SKILL.md`.
    pub(crate) fn upsert_workspace_skill(
        workspace_root: &Path,
        name: &str,
        raw_content: &str,
    ) -> Result<PathBuf, (u16, String)> {
        crate::skills_fs::upsert_workspace_skill(workspace_root, name, raw_content)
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
        name == SKILL_TOOL
    }

    fn list_tools(&self) -> Vec<String> {
        vec![SKILL_TOOL.into()]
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
            SKILL_TOOL => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    name: String,
                }
                let args: Args = serde_json::from_str(input_json)
                    .map_err(|e| CoreError::Tool(format!("invalid skill args: {e}")))?;
                self.catalog.load_skill_xml(&args.name)
            }
            other => Err(CoreError::Tool(format!("unknown skill tool: {other}"))),
        }
    }
}

#[cfg(test)]
#[path = "skills_tests.rs"]
mod tests;
