//! Declarative multi-step Workflow engine supporting `agent_prompt`,
//! `ptc_script`, `parallel`, and `approval_gate` steps loaded from
//! `.agents/workflows/*.yaml` or registered dynamically via API.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use agistack_core::ports::{CoreError, CoreResult};
#[cfg(test)]
use async_trait::async_trait;
#[cfg(test)]
use serde_json::json;

mod checkpoint;
mod recovery;
pub(crate) use checkpoint::RunIdentity;
pub(crate) use recovery::retention;

use crate::{
    WorkflowDefinition, WorkflowExecutorPort, WorkflowRunResult, WorkflowStep, WorkflowStepOutcome,
    WorkflowStore,
};
#[derive(Clone, Default)]
struct WorkflowState {
    workspace_roots: Vec<std::path::PathBuf>,
    workspace_workflow_ids: Vec<String>,
    plugin_dirs: BTreeMap<String, std::path::PathBuf>,
    plugin_workflow_ids: BTreeMap<String, Vec<String>>,
    defs: BTreeMap<String, WorkflowDefinition>,
    runs: Vec<WorkflowRunResult>,
    // Only for services opened without a persistence port. Display history is bounded.
    checkpoints: BTreeMap<String, WorkflowRunResult>,
    receipts: BTreeMap<(String, String), WorkflowRunResult>,
    persistence: Option<Arc<dyn WorkflowStore>>,
}

#[derive(Clone, Default)]
pub struct WorkflowService {
    inner: Arc<RwLock<WorkflowState>>,
    writer: Option<Arc<recovery::Writer>>,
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

    pub fn attach_persistence(&self, store: Arc<dyn WorkflowStore>) -> CoreResult<()> {
        let defs = store.load_workflows()?;
        Self::recover_interrupted(store.as_ref())?;
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("workflow lock poisoned".into()))?;
        for def in defs {
            guard.defs.insert(def.id.clone(), def);
        }
        guard.runs.clear();
        guard.checkpoints.clear();
        guard.receipts.clear();
        guard.persistence = Some(store);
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
        let _ = self.save_definition(def.clone());
        def
    }

    pub(crate) fn save_definition(&self, def: WorkflowDefinition) -> CoreResult<()> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("workflow lock poisoned".into()))?;
        if let Some(store) = &guard.persistence {
            store.save_workflow(&def)?;
        }
        guard.defs.insert(def.id.clone(), def);
        Ok(())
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
            .map(|g| match &g.persistence {
                Some(store) => store
                    .load_workflow_runs(limit.clamp(1, 200))
                    .unwrap_or_default(),
                None => g.runs.iter().take(limit.clamp(1, 200)).cloned().collect(),
            })
            .unwrap_or_default()
    }

    pub fn cancel_run(&self, run_id: &str) -> CoreResult<Option<WorkflowRunResult>> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("workflow lock poisoned".into()))?;
        let current = match &guard.persistence {
            Some(store) => store.load_workflow_run(run_id, None)?,
            None => guard.checkpoints.get(run_id).cloned(),
        };
        let Some(mut run) = current else {
            return Ok(None);
        };
        if !matches!(
            run.status.as_str(),
            "running" | "awaiting_approval" | "resumable"
        ) {
            return Ok(None);
        }
        let expected = run.clone();
        run.status = "cancelled".into();
        if let Some(store) = &guard.persistence {
            if !store.advance_workflow_run(&expected, &run)? {
                return Ok(None);
            }
        } else {
            guard.checkpoints.insert(run.run_id.clone(), run.clone());
            guard.runs.retain(|r| r.run_id != run.run_id);
            guard.runs.insert(0, run.clone());
            guard.runs.truncate(100);
        }
        Ok(Some(run))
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
        self.run_definition(&def, session_id, executor, "", None)
            .await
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
        self.run_definition(&def, session_id, executor, "", None)
            .await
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

#[cfg(test)]
#[path = "service/tests.rs"]
mod checkpoint_tests;
