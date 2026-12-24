//! Official Plugin Market Starter Packs, dependency-aware install planner,
//! and topological batch installation support.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::fiber_bridge::PluginInstallRequest;
use crate::manager::PluginManager;
use crate::market::MarketPluginSummary;
mod candidates;
mod plan;
use crate::task_queue::PluginTaskSnapshot;
pub(crate) use plan::provides;

fn official_key_id() -> Result<String, String> {
    let key = option_env!("AGISTACK_OFFICIAL_PUBLISHER_KEY")
        .unwrap_or(crate::agipkg::DEFAULT_OFFICIAL_PUBLISHER_KEY);
    crate::agipkg::parse_public_key_b64(key).map(|bytes| crate::agipkg::key_id_from_public(&bytes))
}

/// Accept only a complete, signed release from the verified default catalog.
pub(crate) fn official_remote(
    item: &MarketPluginSummary,
) -> Result<crate::ResolvedRemotePackage, String> {
    if item.install_spec != item.id || !agistack_runtime::is_valid_plugin_id(&item.id) {
        return Err("invalid or preview-only market entry".into());
    }
    let target_version = item
        .resolution
        .as_ref()
        .and_then(|r| r.latest_installable_version.as_deref())
        .unwrap_or(&item.version);
    let version = item
        .versions
        .iter()
        .find(|v| v.version == target_version)
        .ok_or("missing market release")?;
    let url = version
        .download_url
        .as_deref()
        .ok_or("missing release URL")?;
    let parsed = crate::market_index::transport::web_url(
        url,
        &agistack_net_guard::NetGuardPolicy::global(),
    )?;
    let hash = version.sha256.as_deref().ok_or("missing release digest")?;
    let hash = hash.strip_prefix("sha256:").unwrap_or(hash);
    if version.prerelease
        || !semver::Version::parse(&version.version).is_ok_and(|v| v.pre.is_empty())
        || parsed.scheme() != "https"
        || parsed.query().is_some()
        || hash.len() != 64
        || !hash.bytes().all(|c| c.is_ascii_hexdigit())
        || version.signer_key_id.as_deref() != Some(official_key_id()?.as_str())
    {
        return Err("invalid official package URL, digest or signer".into());
    }
    Ok(crate::ResolvedRemotePackage {
        expected_plugin_id: Some(item.id.clone()),
        expected_version: Some(version.version.clone()),
        expected_signer_key_id: version.signer_key_id.clone(),
        url: url.into(),
        expected_sha256: Some(hash.to_ascii_lowercase()),
        source_label: format!("market:{}", item.index_id),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketPackSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub plugin_ids: Vec<String>,
    pub installed_count: usize,
    pub total_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallPlanStep {
    #[serde(default)]
    pub permissions_optional: Vec<String>,
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    pub runtime_kind: String,
    pub already_installed: bool,
    pub required_by: Vec<String>,
    pub permissions: Vec<String>,
    pub official: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallPlan {
    pub plan_sha256: String,
    pub requested: Vec<String>,
    pub steps: Vec<InstallPlanStep>,
    pub unresolved: Vec<String>,
    pub to_install_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchInstallResult {
    pub requested: Vec<String>,
    pub enqueued_tasks: Vec<PluginTaskSnapshot>,
    pub skipped_already_installed: Vec<String>,
    pub unresolved: Vec<String>,
}

struct PackDefinition {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    category: &'static str,
    plugins: &'static [&'static str],
}

const OFFICIAL_PACKS: &[PackDefinition] = &[
    PackDefinition {
        id: "core-agent",
        name: "Core Agent Essentials",
        description: "LLM provider router, event-sourced Agent runtime, and confined workspace tools.",
        category: "runtime",
        plugins: &[
            "agistack.llm-router",
            "agistack.agent-runtime",
            "agistack.tools-workspace",
        ],
    },
    PackDefinition {
        id: "developer-workstation",
        name: "Developer Workstation",
        description: "Workspace sidebar, multi-folder workspace, Git diff review, plan mode, LSP intelligence, MCP client, and QuickJS PTC.",
        category: "developer-tools",
        plugins: &[
            "agistack.rightbar",
            "agistack.dev-workspace",
            "agistack.deliverables",
            "agistack.plan-todo",
            "agistack.lsp",
            "agistack.mcp",
            "agistack.ptc-wasm",
        ],
    },
    PackDefinition {
        id: "memory-and-workflows",
        name: "Memory, Knowledge Graph & Workflows",
        description: "Persistent vector/graph memory, scheduled jobs, subagent teams, skills, and reusable workflows.",
        category: "memory",
        plugins: &[
            "agistack.memory-graph",
            "agistack.orchestration",
            "agistack.skills-rules",
            "agistack.workflows",
            "agistack.subagent-team",
        ],
    },
    PackDefinition {
        id: "automation-and-bots",
        name: "Automation & Bot Channels",
        description: "Browser and desktop CUA automation plus Slack/Telegram/Discord/Feishu/ACP bot bridges.",
        category: "automation",
        plugins: &[
            "agistack.browser",
            "agistack.cua",
            "agistack.bot",
            "agistack.bot-agent-bridge",
            "agistack.bot-acp",
        ],
    },
];

impl PluginManager {
    /// Return official Starter Packs annotated with current installation progress.
    pub async fn list_market_packs(&self) -> Vec<MarketPackSummary> {
        let installed: BTreeSet<String> = self
            .list_plugins()
            .await
            .into_iter()
            .map(|p| p.id)
            .collect();

        OFFICIAL_PACKS
            .iter()
            .map(|pack| {
                let plugin_ids: Vec<String> =
                    pack.plugins.iter().map(|s| (*s).to_string()).collect();
                let installed_count = plugin_ids
                    .iter()
                    .filter(|id| installed.contains(*id))
                    .count();
                MarketPackSummary {
                    id: pack.id.to_string(),
                    name: pack.name.to_string(),
                    description: pack.description.to_string(),
                    category: pack.category.to_string(),
                    total_count: plugin_ids.len(),
                    installed_count,
                    plugin_ids,
                }
            })
            .collect()
    }

    pub async fn resolve_install_plan(&self, specs: &[String]) -> Result<InstallPlan, String> {
        Ok(self.prepare_market_batch(specs).await?.plan)
    }

    pub async fn enqueue_batch_install_at_digest(
        self: &Arc<Self>,
        specs: &[String],
        accept_risk: bool,
        allow_incompatible: bool,
        plan_sha256: &str,
    ) -> Result<BatchInstallResult, String> {
        self.enqueue_batch_install_with_notifications(
            specs,
            accept_risk,
            allow_incompatible,
            plan_sha256,
            &[],
        )
        .await
    }

    pub async fn enqueue_batch_install_with_notifications(
        self: &Arc<Self>,
        specs: &[String],
        accept_risk: bool,
        allow_incompatible: bool,
        plan_sha256: &str,
        notification_grants: &[String],
    ) -> Result<BatchInstallResult, String> {
        self.install_batch(
            specs,
            accept_risk,
            allow_incompatible,
            Some(plan_sha256),
            notification_grants,
        )
        .await
    }

    pub async fn enqueue_batch_install(
        self: &Arc<Self>,
        specs: &[String],
        accept_risk: bool,
        allow_incompatible: bool,
    ) -> Result<BatchInstallResult, String> {
        self.install_batch(specs, accept_risk, allow_incompatible, None, &[])
            .await
    }

    async fn install_batch(
        self: &Arc<Self>,
        specs: &[String],
        accept_risk: bool,
        allow_incompatible: bool,
        expected: Option<&str>,
        notification_grants: &[String],
    ) -> Result<BatchInstallResult, String> {
        if self.external_plugins_disabled() {
            return Err("external plugins disabled".into());
        }
        if accept_risk || allow_incompatible {
            return Err("exception approvals require individual package installation".into());
        }
        let plan::Resolved { plan, mut sources } = self.prepare_market_batch(specs).await?;
        if expected.is_some_and(|digest| digest != plan.plan_sha256) {
            return Err("install plan changed; preview again".into());
        }
        // The entire selection must match the digest-bound install plan before
        // enqueueing a single job. A race with a manual install never changes
        // the other installation's grants (only_missing).
        let grants: BTreeSet<_> = notification_grants.iter().collect();
        if grants.len() != notification_grants.len()
            || grants.iter().any(|id| {
                !plan.steps.iter().any(|step| {
                    !step.already_installed
                        && &step.plugin_id == *id
                        && step
                            .permissions_optional
                            .iter()
                            .any(|g| g == agistack_runtime::manifest::PERM_UI_NOTIFY)
                })
            })
        {
            return Err("invalid batch notification grants".into());
        }
        let mut result = BatchInstallResult {
            requested: plan.requested,
            enqueued_tasks: Vec::new(),
            skipped_already_installed: plan
                .steps
                .iter()
                .filter(|s| s.already_installed)
                .map(|s| s.plugin_id.clone())
                .collect(),
            unresolved: plan.unresolved,
        };
        if !result.unresolved.is_empty() {
            return Ok(result);
        }
        for step in plan.steps {
            if let Some(source) = sources.remove(&step.plugin_id) {
                let req = PluginInstallRequest {
                    spec: source.spec,
                    allow_incompatible: false,
                    accept_risk: false,
                    risk_reason: None,
                };
                let binding = Some(source.binding);
                result
                    .enqueued_tasks
                    .push(self.enqueue_missing_with_notifications(
                        req,
                        source.remote,
                        binding,
                        grants.contains(&step.plugin_id).then_some(true),
                    )?);
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
