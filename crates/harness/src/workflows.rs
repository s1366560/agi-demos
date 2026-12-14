//! Declarative multi-step Workflow engine supporting `agent_prompt`,
//! `ptc_script`, `parallel`, and `approval_gate` steps loaded from
//! `.agents/workflows/*.yaml` or registered dynamically via API.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowStep {
    AgentPrompt {
        id: String,
        prompt: String,
        #[serde(default)]
        preset_id: Option<String>,
    },
    PtcScript {
        id: String,
        source: String,
        #[serde(default)]
        allowed_tools: Vec<String>,
    },
    Parallel {
        id: String,
        branches: Vec<WorkflowStep>,
    },
    ApprovalGate {
        id: String,
        prompt: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowDefinition {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub steps: Vec<WorkflowStep>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowStepOutcome {
    pub step_id: String,
    pub kind: String,
    pub status: String,
    pub output: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRunResult {
    pub run_id: String,
    pub workflow_id: String,
    pub session_id: String,
    pub status: String,
    pub steps: Vec<WorkflowStepOutcome>,
}

/// Execution callback decoupling `WorkflowService` from concrete `HarnessRuntime`.
#[async_trait]
pub trait WorkflowExecutorPort: Send + Sync {
    async fn run_agent_prompt(
        &self,
        session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
    ) -> CoreResult<String>;

    async fn run_ptc_script(
        &self,
        session_id: &str,
        program_id: &str,
        source: &str,
        allowed_tools: &[String],
    ) -> CoreResult<String>;

    fn request_gate_approval(&self, session_id: &str, gate_id: &str, prompt: &str) -> String;
}

#[derive(Default)]
struct WorkflowState {
    workspace_roots: Vec<std::path::PathBuf>,
    workspace_workflow_ids: Vec<String>,
    plugin_dirs: BTreeMap<String, std::path::PathBuf>,
    plugin_workflow_ids: BTreeMap<String, Vec<String>>,
    defs: BTreeMap<String, WorkflowDefinition>,
    runs: Vec<WorkflowRunResult>,
    persistence: Option<Arc<dyn crate::state_ports::StatePersistencePort>>,
}

#[derive(Clone, Default)]
pub struct WorkflowService {
    inner: Arc<RwLock<WorkflowState>>,
}

impl WorkflowService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn discover(workspace_root: &Path) -> Self {
        let svc = Self::new();
        if let Ok(mut guard) = svc.inner.write() {
            guard.workspace_roots = vec![workspace_root.to_path_buf()];
        }
        svc.reload();
        svc
    }

    /// Switch the workspace workflows root and rescan `.agents/workflows/*.yaml` live.
    pub fn set_workspace_root(&self, workspace_root: &Path) -> usize {
        self.set_workspace_roots(&[workspace_root.to_path_buf()])
    }

    /// Switch all mounted workspace folder roots and rescan `.agents/workflows/*.yaml` live.
    pub fn set_workspace_roots(&self, workspace_roots: &[std::path::PathBuf]) -> usize {
        let mut deduped = Vec::new();
        for r in workspace_roots {
            if !deduped.contains(r) {
                deduped.push(r.clone());
            }
        }
        if let Ok(mut guard) = self.inner.write() {
            guard.workspace_roots = deduped;
        }
        self.reload()
    }

    /// Hot-mount a plugin's workflows directory.
    pub fn register_plugin_dir(&self, plugin_id: &str, dir: std::path::PathBuf) -> usize {
        if let Ok(mut guard) = self.inner.write() {
            guard.plugin_dirs.insert(plugin_id.to_string(), dir);
        }
        self.reload()
    }

    /// Hot-unmount a plugin's workflows directory and remove its workflow definitions.
    pub fn unregister_plugin_dir(&self, plugin_id: &str) -> usize {
        if let Ok(mut guard) = self.inner.write() {
            guard.plugin_dirs.remove(plugin_id);
            if let Some(ids) = guard.plugin_workflow_ids.remove(plugin_id) {
                for id in ids {
                    guard.defs.remove(&id);
                }
            }
        }
        self.reload()
    }

    pub fn attach_persistence(
        &self,
        store: Arc<dyn crate::state_ports::StatePersistencePort>,
    ) -> CoreResult<()> {
        let defs = store.load_workflows()?;
        let runs = store.load_workflow_runs(50)?;
        if let Ok(mut guard) = self.inner.write() {
            for def in defs {
                guard.defs.insert(def.id.clone(), def);
            }
            guard.runs = runs;
            guard.persistence = Some(store);
        }
        Ok(())
    }

    /// Re-scan plugin workflow dirs and `.agents/workflows/*.{yaml,yml,json}` live
    /// while retaining dynamically registered/persisted definitions.
    pub fn reload(&self) -> usize {
        let (roots, plugin_dirs) = self
            .inner
            .read()
            .ok()
            .map(|g| (g.workspace_roots.clone(), g.plugin_dirs.clone()))
            .unwrap_or((Vec::new(), BTreeMap::new()));

        for (plugin_id, dir) in plugin_dirs {
            let loaded = load_workflows_from_dir(&dir);
            if let Ok(mut guard) = self.inner.write() {
                if let Some(old_ids) = guard.plugin_workflow_ids.remove(&plugin_id) {
                    for old in old_ids {
                        guard.defs.remove(&old);
                    }
                }
                let mut new_ids = Vec::new();
                for def in loaded {
                    new_ids.push(def.id.clone());
                    guard.defs.insert(def.id.clone(), def);
                }
                guard.plugin_workflow_ids.insert(plugin_id, new_ids);
            }
        }

        let mut loaded_ws = Vec::new();
        // Scan additional folders first, then primary folder last for highest precedence.
        for ws in roots.iter().rev() {
            let dir = ws.join(".agents").join("workflows");
            if dir
                .canonicalize()
                .is_ok_and(|path| ws.canonicalize().is_ok_and(|root| path.starts_with(root)))
            {
                loaded_ws.extend(load_workflows_from_dir(&dir));
            }
        }
        if let Ok(mut guard) = self.inner.write() {
            let old_ids = std::mem::take(&mut guard.workspace_workflow_ids);
            for old_id in old_ids {
                guard.defs.remove(&old_id);
            }
            for def in loaded_ws {
                guard.workspace_workflow_ids.push(def.id.clone());
                guard.defs.insert(def.id.clone(), def);
            }
        }
        self.list().len()
    }

    pub fn register(&self, def: WorkflowDefinition) -> WorkflowDefinition {
        let persist = if let Ok(mut guard) = self.inner.write() {
            guard.defs.insert(def.id.clone(), def.clone());
            guard.persistence.clone()
        } else {
            None
        };
        if let Some(store) = persist {
            let _ = store.save_workflow(&def);
        }
        def
    }

    pub fn list(&self) -> Vec<WorkflowDefinition> {
        self.inner
            .read()
            .map(|g| g.defs.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn list_runs(&self, limit: usize) -> Vec<WorkflowRunResult> {
        self.inner
            .read()
            .map(|g| g.runs.iter().take(limit.clamp(1, 200)).cloned().collect())
            .unwrap_or_default()
    }

    pub fn workspace_roots(&self) -> Vec<std::path::PathBuf> {
        self.inner
            .read()
            .map(|g| g.workspace_roots.clone())
            .unwrap_or_default()
    }

    /// Select a definition after restricting roots, before applying ID priority.
    /// Never change another concurrent session's workflow cache or run history.
    pub fn scoped_definitions(&self, roots: &[std::path::PathBuf]) -> Vec<WorkflowDefinition> {
        let scoped = Self::new();
        if let (Ok(current), Ok(mut target)) = (self.inner.read(), scoped.inner.write()) {
            target.plugin_dirs = current.plugin_dirs.clone();
            for (id, def) in &current.defs {
                if !current.workspace_workflow_ids.contains(id) {
                    target.defs.insert(id.clone(), def.clone());
                }
            }
        }
        scoped.set_workspace_roots(roots);
        scoped.list()
    }

    pub fn get(&self, id: &str) -> Option<WorkflowDefinition> {
        self.inner.read().ok().and_then(|g| g.defs.get(id).cloned())
    }

    pub async fn run(
        &self,
        workflow_id: &str,
        session_id: &str,
        executor: &dyn WorkflowExecutorPort,
    ) -> CoreResult<WorkflowRunResult> {
        let def = self
            .get(workflow_id)
            .ok_or_else(|| CoreError::Plan(format!("unknown workflow '{workflow_id}'")))?;
        self.run_definition(def, session_id, executor).await
    }

    pub async fn run_scoped(
        &self,
        workflow_id: &str,
        session_id: &str,
        roots: &[std::path::PathBuf],
        executor: &dyn WorkflowExecutorPort,
    ) -> CoreResult<WorkflowRunResult> {
        let def = self
            .scoped_definitions(roots)
            .into_iter()
            .find(|d| d.id == workflow_id)
            .ok_or_else(|| CoreError::Plan(format!("unknown workflow '{workflow_id}'")))?;
        self.run_definition(def, session_id, executor).await
    }

    async fn run_definition(
        &self,
        def: WorkflowDefinition,
        session_id: &str,
        executor: &dyn WorkflowExecutorPort,
    ) -> CoreResult<WorkflowRunResult> {
        let run_id = format!("wf-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let mut outcomes = Vec::new();
        let mut overall_status = "completed".to_string();

        for step in &def.steps {
            let (step_outcomes, paused) = execute_step(step, session_id, executor).await?;
            outcomes.extend(step_outcomes);
            if paused {
                overall_status = "awaiting_approval".to_string();
                break;
            }
        }

        let result = WorkflowRunResult {
            run_id,
            workflow_id: def.id,
            session_id: session_id.to_string(),
            status: overall_status,
            steps: outcomes,
        };

        let persist = if let Ok(mut guard) = self.inner.write() {
            guard.runs.insert(0, result.clone());
            if guard.runs.len() > 100 {
                guard.runs.truncate(100);
            }
            guard.persistence.clone()
        } else {
            None
        };
        if let Some(store) = persist {
            let _ = store.save_workflow_run(&result, Utc::now().timestamp_millis());
        }

        Ok(result)
    }
}

fn load_workflows_from_dir(dir: &Path) -> Vec<WorkflowDefinition> {
    let mut loaded = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return loaded;
    };
    let mut paths: Vec<std::path::PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_symlink() || !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(ext.as_str(), "yaml" | "yml" | "json") {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(def) = serde_yaml::from_str::<WorkflowDefinition>(&raw) {
                    loaded.push(def);
                }
            }
        }
    }
    loaded
}

fn execute_step<'a>(
    step: &'a WorkflowStep,
    session_id: &'a str,
    executor: &'a dyn WorkflowExecutorPort,
) -> futures::future::BoxFuture<'a, CoreResult<(Vec<WorkflowStepOutcome>, bool)>> {
    Box::pin(async move {
        match step {
            WorkflowStep::AgentPrompt {
                id,
                prompt,
                preset_id,
            } => {
                let out = executor
                    .run_agent_prompt(session_id, prompt, preset_id.as_deref())
                    .await?;
                Ok((
                    vec![WorkflowStepOutcome {
                        step_id: id.clone(),
                        kind: "agent_prompt".into(),
                        status: "completed".into(),
                        output: out,
                    }],
                    false,
                ))
            }
            WorkflowStep::PtcScript {
                id,
                source,
                allowed_tools,
            } => {
                let out = executor
                    .run_ptc_script(session_id, id, source, allowed_tools)
                    .await?;
                Ok((
                    vec![WorkflowStepOutcome {
                        step_id: id.clone(),
                        kind: "ptc_script".into(),
                        status: "completed".into(),
                        output: out,
                    }],
                    false,
                ))
            }
            WorkflowStep::Parallel { id, branches } => {
                let futs = branches
                    .iter()
                    .map(|branch| execute_step(branch, session_id, executor));
                let settled = futures::future::join_all(futs).await;
                let mut combined = Vec::new();
                let mut paused = false;
                for res in settled {
                    let (branch_out, branch_paused) = res?;
                    combined.extend(branch_out);
                    paused |= branch_paused;
                }
                let summary: Vec<Value> = combined
                    .iter()
                    .map(|o| json!({ "step_id": o.step_id, "status": o.status }))
                    .collect();
                combined.push(WorkflowStepOutcome {
                    step_id: id.clone(),
                    kind: "parallel".into(),
                    status: if paused {
                        "awaiting_approval".into()
                    } else {
                        "completed".into()
                    },
                    output: json!({ "branches": summary }).to_string(),
                });
                Ok((combined, paused))
            }
            WorkflowStep::ApprovalGate { id, prompt } => {
                let call_id = executor.request_gate_approval(session_id, id, prompt);
                Ok((
                    vec![WorkflowStepOutcome {
                        step_id: id.clone(),
                        kind: "approval_gate".into(),
                        status: "awaiting_approval".into(),
                        output: json!({
                            "approval_call_id": call_id,
                            "prompt": prompt,
                            "paused_at_ms": Utc::now().timestamp_millis(),
                        })
                        .to_string(),
                    }],
                    true,
                ))
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockExec;
    #[async_trait]
    impl WorkflowExecutorPort for MockExec {
        async fn run_agent_prompt(
            &self,
            _session_id: &str,
            prompt: &str,
            _preset_id: Option<&str>,
        ) -> CoreResult<String> {
            Ok(format!("agent:{prompt}"))
        }
        async fn run_ptc_script(
            &self,
            _session_id: &str,
            program_id: &str,
            _source: &str,
            _allowed_tools: &[String],
        ) -> CoreResult<String> {
            Ok(format!("ptc:{program_id}"))
        }
        fn request_gate_approval(&self, _session_id: &str, gate_id: &str, _prompt: &str) -> String {
            format!("gate-{gate_id}")
        }
    }

    #[tokio::test]
    async fn workflow_runs_parallel_ptc_and_pauses_at_approval_gate() {
        let svc = WorkflowService::new();
        svc.register(WorkflowDefinition {
            id: "release-check".into(),
            name: "Release Check".into(),
            description: "Run checks in parallel then ask approval".into(),
            steps: vec![
                WorkflowStep::Parallel {
                    id: "checks".into(),
                    branches: vec![
                        WorkflowStep::PtcScript {
                            id: "lint".into(),
                            source: "return { ok: true };".into(),
                            allowed_tools: vec![],
                        },
                        WorkflowStep::AgentPrompt {
                            id: "summary".into(),
                            prompt: "Summarize changelog".into(),
                            preset_id: None,
                        },
                    ],
                },
                WorkflowStep::ApprovalGate {
                    id: "confirm-tag".into(),
                    prompt: "Approve release tag?".into(),
                },
                WorkflowStep::AgentPrompt {
                    id: "after-gate".into(),
                    prompt: "Should not run yet".into(),
                    preset_id: None,
                },
            ],
        });

        let res = svc.run("release-check", "s-wf", &MockExec).await.unwrap();
        assert_eq!(res.status, "awaiting_approval");
        assert!(res.steps.iter().any(|s| s.step_id == "lint"));
        assert!(res.steps.iter().any(|s| s.step_id == "summary"));
        assert!(res.steps.iter().any(|s| s.step_id == "confirm-tag"));
        assert!(!res.steps.iter().any(|s| s.step_id == "after-gate"));
    }

    #[test]
    fn multi_folder_workflows_reload_and_prune_old_roots() {
        let base = std::env::temp_dir().join(format!("agistack-wf-multi-{}", uuid::Uuid::new_v4()));
        let folder_a = base.join("folder-a");
        let folder_b = base.join("folder-b");
        std::fs::create_dir_all(folder_a.join(".agents/workflows")).unwrap();
        std::fs::create_dir_all(folder_b.join(".agents/workflows")).unwrap();

        std::fs::write(
            folder_a.join(".agents/workflows/build-a.yaml"),
            "id: build-a\nname: Build A\ndescription: A\nsteps: []\n",
        )
        .unwrap();
        std::fs::write(
            folder_b.join(".agents/workflows/deploy-b.yaml"),
            "id: deploy-b\nname: Deploy B\ndescription: B\nsteps: []\n",
        )
        .unwrap();

        let svc = WorkflowService::new();
        svc.set_workspace_roots(&[folder_a.clone(), folder_b.clone()]);
        assert!(svc.get("build-a").is_some());
        assert!(svc.get("deploy-b").is_some());

        let selected = svc.scoped_definitions(std::slice::from_ref(&folder_b));
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id, "deploy-b");
        assert!(svc.get("build-a").is_some());

        // Removing folder_b prunes deploy-b cleanly.
        svc.set_workspace_roots(std::slice::from_ref(&folder_a));
        assert!(svc.get("build-a").is_some());
        assert!(svc.get("deploy-b").is_none());

        let _ = std::fs::remove_dir_all(&base);
    }
}
