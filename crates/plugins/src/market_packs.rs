//! Official Plugin Market Starter Packs, dependency-aware install planner,
//! and topological batch installation support.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::fiber_bridge::PluginInstallRequest;
use crate::manager::PluginManager;
use crate::market::{MarketPluginSummary, MarketSearchQuery};
use crate::task_queue::PluginTaskSnapshot;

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
        description: "Multi-folder workspace, Git diff review, plan mode, LSP intelligence, MCP client, and QuickJS PTC.",
        category: "developer-tools",
        plugins: &[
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

/// Canonical mapping from `capability:*` targets to official market provider IDs.
fn capability_provider_id(target: &str) -> Option<&'static str> {
    match target {
        "capability:llm" => Some("agistack.llm-router"),
        "capability:agent-runtime" => Some("agistack.agent-runtime"),
        "capability:workspace-tools" => Some("agistack.tools-workspace"),
        "capability:dev-workspace" | "capability:terminals" => Some("agistack.dev-workspace"),
        "capability:memory" => Some("agistack.memory-graph"),
        "capability:mcp" => Some("agistack.mcp"),
        "capability:bot" => Some("agistack.bot"),
        _ => None,
    }
}

/// Known required dependencies for official plugins when market index metadata
/// does not inline full manifest dependency arrays.
fn known_required_deps(plugin_id: &str) -> &'static [&'static str] {
    match plugin_id {
        "agistack.deliverables" | "agistack.plan-todo" | "agistack.subagent-team" => {
            &["agistack.agent-runtime"]
        }
        "agistack.bot-agent-bridge" => &["agistack.agent-runtime"],
        "agistack.bot" => &["agistack.bot-agent-bridge"],
        "agistack.bot-acp" => &["agistack.agent-runtime"],
        _ => &[],
    }
}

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

    /// Expand pack IDs (e.g. `pack:core-agent`) or plugin IDs into a
    /// dependency-ordered install plan.
    pub async fn resolve_install_plan(&self, specs: &[String]) -> InstallPlan {
        let installed: BTreeSet<String> = self
            .list_plugins()
            .await
            .into_iter()
            .map(|p| p.id)
            .collect();

        let catalog_page = self
            .search_market(&MarketSearchQuery {
                page: 1,
                page_size: 200,
                ..Default::default()
            })
            .await;
        let catalog: BTreeMap<String, MarketPluginSummary> = catalog_page
            .items
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect();

        let mut expanded = Vec::new();
        for raw in specs {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(pack_id) = trimmed.strip_prefix("pack:") {
                if let Some(pack) = OFFICIAL_PACKS.iter().find(|p| p.id == pack_id) {
                    for pid in pack.plugins {
                        expanded.push((*pid).to_string());
                    }
                    continue;
                }
            }
            if let Some(pack) = OFFICIAL_PACKS.iter().find(|p| p.id == trimmed) {
                for pid in pack.plugins {
                    expanded.push((*pid).to_string());
                }
                continue;
            }
            expanded.push(trimmed.to_string());
        }

        let mut order: Vec<String> = Vec::new();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut required_by: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut unresolved: Vec<String> = Vec::new();

        fn visit(
            id: &str,
            catalog: &BTreeMap<String, MarketPluginSummary>,
            visited: &mut BTreeSet<String>,
            order: &mut Vec<String>,
            required_by: &mut BTreeMap<String, BTreeSet<String>>,
            unresolved: &mut Vec<String>,
        ) {
            let target = capability_provider_id(id).unwrap_or(id);
            if !visited.insert(target.to_string()) {
                return;
            }
            for dep in known_required_deps(target) {
                required_by
                    .entry((*dep).to_string())
                    .or_default()
                    .insert(target.to_string());
                visit(dep, catalog, visited, order, required_by, unresolved);
            }
            if !catalog.contains_key(target)
                && !target.contains("://")
                && !target.ends_with(".agipkg")
            {
                unresolved.push(target.to_string());
            }
            order.push(target.to_string());
        }

        for item in &expanded {
            visit(
                item,
                &catalog,
                &mut visited,
                &mut order,
                &mut required_by,
                &mut unresolved,
            );
        }

        let mut steps = Vec::with_capacity(order.len());
        let mut to_install_count = 0usize;
        for pid in order {
            let already = installed.contains(&pid);
            if !already {
                to_install_count += 1;
            }
            let summary = catalog.get(&pid);
            steps.push(InstallPlanStep {
                plugin_id: pid.clone(),
                name: summary
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| pid.clone()),
                version: summary
                    .map(|s| s.version.clone())
                    .unwrap_or_else(|| "latest".into()),
                runtime_kind: summary
                    .map(|s| format!("{:?}", s.kind).to_lowercase())
                    .unwrap_or_else(|| "wasm_module".into()),
                already_installed: already,
                required_by: required_by
                    .get(&pid)
                    .map(|s| s.iter().cloned().collect())
                    .unwrap_or_default(),
                permissions: Vec::new(),
                official: summary.is_some_and(|s| {
                    s.index_id == "agistack-github" || s.index_id == "agistack-official"
                }),
            });
        }

        InstallPlan {
            requested: specs.to_vec(),
            steps,
            unresolved,
            to_install_count,
        }
    }

    /// Resolve dependencies and enqueue FIFO install tasks in topological order.
    pub async fn enqueue_batch_install(
        self: &Arc<Self>,
        specs: &[String],
        accept_risk: bool,
        allow_incompatible: bool,
    ) -> Result<BatchInstallResult, String> {
        let plan = self.resolve_install_plan(specs).await;
        let mut enqueued_tasks = Vec::new();
        let mut skipped_already_installed = Vec::new();

        for step in &plan.steps {
            if step.already_installed {
                skipped_already_installed.push(step.plugin_id.clone());
                continue;
            }
            if plan.unresolved.contains(&step.plugin_id) {
                continue;
            }
            let task = self.enqueue_install(PluginInstallRequest {
                spec: step.plugin_id.clone(),
                allow_incompatible,
                accept_risk,
                risk_reason: None,
            })?;
            enqueued_tasks.push(task);
        }

        Ok(BatchInstallResult {
            requested: plan.requested,
            enqueued_tasks,
            skipped_already_installed,
            unresolved: plan.unresolved,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_runtime::HostKernel;

    #[tokio::test]
    async fn resolve_install_plan_expands_packs_and_dependencies_topologically() {
        let dir = tempfile::tempdir().unwrap();
        let kernel = HostKernel::new("desktop");
        let ptc = Arc::new(agistack_ptc_wasm::WasmtimePtcRuntime::new());
        let pm = PluginManager::new("desktop", dir.path(), kernel, ptc);

        let packs = pm.list_market_packs().await;
        assert_eq!(packs.len(), 4);
        assert_eq!(packs[0].id, "core-agent");
        assert_eq!(packs[0].installed_count, 0);
        assert_eq!(packs[0].total_count, 3);

        let plan = pm
            .resolve_install_plan(&["agistack.deliverables".to_string()])
            .await;
        let ids: Vec<&str> = plan.steps.iter().map(|s| s.plugin_id.as_str()).collect();
        assert_eq!(ids, vec!["agistack.agent-runtime", "agistack.deliverables"]);
        assert_eq!(
            plan.steps[0].required_by,
            vec!["agistack.deliverables".to_string()]
        );

        let pack_plan = pm
            .resolve_install_plan(&["pack:core-agent".to_string()])
            .await;
        let pack_ids: Vec<&str> = pack_plan
            .steps
            .iter()
            .map(|s| s.plugin_id.as_str())
            .collect();
        assert_eq!(
            pack_ids,
            vec![
                "agistack.llm-router",
                "agistack.agent-runtime",
                "agistack.tools-workspace",
            ]
        );
    }

    #[tokio::test]
    async fn first_boot_provisioner_skips_when_marker_already_completed() {
        let dir = tempfile::tempdir().unwrap();
        let kernel = HostKernel::new("desktop");
        let ptc = Arc::new(agistack_ptc_wasm::WasmtimePtcRuntime::new());
        let pm = PluginManager::new("desktop", dir.path(), kernel, ptc);

        let first = pm.provision_default_plugins(&[], None, false).await;
        assert!(first.completed);
        assert_eq!(first.status, crate::BootstrapStatus::Completed);

        // Even if default_plugins is passed on a subsequent boot, completed marker prevents re-install.
        let second = pm
            .provision_default_plugins(&["agistack.llm-router".to_string()], None, false)
            .await;
        assert!(second.completed);
        assert!(second.installed_plugins.is_empty());
    }
}
