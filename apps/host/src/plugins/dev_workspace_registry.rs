//! Multi-folder workspace registry state and validation helpers for
//! `agistack.dev-workspace`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agistack_api::contracts::{WorkspaceFolderDto, WorkspaceInfoDto, WorkspaceProfileDto};
use serde_json::{json, Value};

use super::dev_workspace_fs::{
    read_git_branch, validate_workspace_root_allowed, workspace_folder_labels,
};

const MAX_RECENT_WORKSPACES: usize = 12;

#[derive(Debug, Clone)]
pub(super) struct WorkspaceRegistryState {
    pub(super) current_root: PathBuf,
    pub(super) recent: Vec<String>,
    pub(super) workspaces: BTreeMap<String, Vec<PathBuf>>,
}

impl WorkspaceRegistryState {
    pub(super) fn new(
        workspace_root: PathBuf,
        initial_recent: Vec<String>,
        initial_workspaces: BTreeMap<String, Vec<String>>,
    ) -> Self {
        let canon = canonicalize_or_keep(&workspace_root);
        let root_str = path_to_string(&canon);

        let mut workspaces = BTreeMap::<String, Vec<PathBuf>>::new();
        for (ws_key, raw_folders) in initial_workspaces {
            let key_canon = canonicalize_or_keep(&PathBuf::from(&ws_key));
            let key_str = path_to_string(&key_canon);
            let mut folders = Vec::new();
            for raw in raw_folders {
                let p = canonicalize_or_keep(&PathBuf::from(raw));
                if p.is_dir() && !folders.contains(&p) {
                    folders.push(p);
                }
            }
            if !folders.is_empty() {
                let primary_key = path_to_string(&folders[0]);
                workspaces.insert(primary_key, folders);
            } else if key_canon.is_dir() {
                workspaces.insert(key_str, vec![key_canon]);
            }
        }

        let mut recent = Vec::new();
        recent.push(root_str.clone());
        for raw in initial_recent {
            let p = canonicalize_or_keep(&PathBuf::from(raw));
            let s = path_to_string(&p);
            if !s.is_empty() && !recent.contains(&s) {
                recent.push(s.clone());
            }
            workspaces.entry(s).or_insert_with(|| vec![p]);
        }
        for key in workspaces.keys() {
            if !recent.contains(key) {
                recent.push(key.clone());
            }
        }
        recent.truncate(MAX_RECENT_WORKSPACES);

        workspaces
            .entry(root_str.clone())
            .or_insert_with(|| vec![canon.clone()]);

        Self {
            current_root: canon,
            recent,
            workspaces,
        }
    }

    pub(super) fn current_key(&self) -> String {
        path_to_string(&self.current_root)
    }

    pub(super) fn active_roots(&self) -> Vec<PathBuf> {
        let key = self.current_key();
        self.workspaces
            .get(&key)
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| vec![self.current_root.clone()])
    }

    pub(super) fn active_root_strings(&self) -> Vec<String> {
        self.active_roots()
            .iter()
            .map(|p| path_to_string(p))
            .collect()
    }

    fn build_folder_dtos(roots: &[PathBuf]) -> Vec<WorkspaceFolderDto> {
        let labeled = workspace_folder_labels(roots);
        labeled
            .into_iter()
            .enumerate()
            .map(|(idx, (name, path))| WorkspaceFolderDto {
                git_branch: read_git_branch(&path),
                path: path_to_string(&path),
                name,
                is_primary: idx == 0,
            })
            .collect()
    }

    pub(super) fn snapshot_dto(&self) -> WorkspaceInfoDto {
        let cur_key = self.current_key();
        let active_folders = Self::build_folder_dtos(&self.active_roots());

        let mut ordered_keys = Vec::new();
        ordered_keys.push(cur_key.clone());
        for r in &self.recent {
            if !ordered_keys.contains(r) {
                ordered_keys.push(r.clone());
            }
        }

        let workspaces = ordered_keys
            .into_iter()
            .map(|key| {
                let roots = self
                    .workspaces
                    .get(&key)
                    .filter(|v| !v.is_empty())
                    .cloned()
                    .unwrap_or_else(|| vec![PathBuf::from(&key)]);
                let folders = Self::build_folder_dtos(&roots);
                let name = folders
                    .first()
                    .map(|f| f.name.clone())
                    .unwrap_or_else(|| "workspace".to_string());
                WorkspaceProfileDto {
                    primary_root: key,
                    name,
                    folders,
                }
            })
            .collect();

        WorkspaceInfoDto {
            current_root: cur_key,
            folders: active_folders,
            recent_workspaces: self.recent.clone(),
            workspaces,
        }
    }

    pub(super) fn persist_json(&self) -> Value {
        let mut ws_map = serde_json::Map::new();
        for (k, folders) in &self.workspaces {
            let arr: Vec<Value> = folders
                .iter()
                .map(|p| Value::String(path_to_string(p)))
                .collect();
            ws_map.insert(k.clone(), Value::Array(arr));
        }
        json!({
            "current_root": self.current_key(),
            "recent": self.recent,
            "workspaces": ws_map,
        })
    }

    fn bump_recent(&mut self, key: &str) {
        self.recent.retain(|p| p != key);
        self.recent.insert(0, key.to_string());
        self.recent.truncate(MAX_RECENT_WORKSPACES);
    }

    pub(super) fn switch_workspace(
        &mut self,
        primary: PathBuf,
        explicit_folders: Option<Vec<PathBuf>>,
    ) {
        let primary_str = path_to_string(&primary);
        let folders = match explicit_folders {
            Some(list) if !list.is_empty() => {
                let mut merged = vec![primary.clone()];
                for p in list {
                    if !merged.contains(&p) {
                        merged.push(p);
                    }
                }
                merged
            }
            _ => self
                .workspaces
                .get(&primary_str)
                .filter(|v| !v.is_empty())
                .cloned()
                .unwrap_or_else(|| vec![primary.clone()]),
        };
        self.current_root = primary;
        self.workspaces.insert(primary_str.clone(), folders);
        self.bump_recent(&primary_str);
    }

    fn resolve_target_key(&self, target_ws: Option<&str>) -> String {
        match target_ws.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => path_to_string(&canonicalize_or_keep(&PathBuf::from(raw))),
            None => self.current_key(),
        }
    }

    pub(super) fn add_folder(
        &mut self,
        target_ws: Option<&str>,
        folder: PathBuf,
        make_primary: bool,
    ) -> Result<bool, String> {
        let old_key = self.resolve_target_key(target_ws);
        let is_active = old_key == self.current_key();
        let mut folders = self
            .workspaces
            .get(&old_key)
            .cloned()
            .unwrap_or_else(|| vec![PathBuf::from(&old_key)]);
        if make_primary {
            folders.retain(|p| p != &folder);
            folders.insert(0, folder);
        } else if !folders.contains(&folder) {
            folders.push(folder);
        }
        let new_primary = folders[0].clone();
        let new_key = path_to_string(&new_primary);

        if new_key != old_key {
            self.workspaces.remove(&old_key);
            for slot in &mut self.recent {
                if slot == &old_key {
                    *slot = new_key.clone();
                }
            }
            if is_active {
                self.current_root = new_primary;
            }
        }
        self.workspaces.insert(new_key.clone(), folders);
        if is_active {
            self.bump_recent(&new_key);
        }
        Ok(is_active)
    }

    pub(super) fn remove_folder(
        &mut self,
        target_ws: Option<&str>,
        folder_raw: &str,
    ) -> Result<bool, String> {
        let old_key = self.resolve_target_key(target_ws);
        let is_active = old_key == self.current_key();
        let target_canon = canonicalize_or_keep(&PathBuf::from(folder_raw));
        let mut folders = self
            .workspaces
            .get(&old_key)
            .cloned()
            .unwrap_or_else(|| vec![PathBuf::from(&old_key)]);
        let before = folders.len();
        folders.retain(|p| p != &target_canon && path_to_string(p) != folder_raw);
        if folders.len() == before {
            return Err(format!("folder '{folder_raw}' is not in workspace"));
        }
        if folders.is_empty() {
            return Err("workspace must contain at least one folder".into());
        }
        let new_primary = folders[0].clone();
        let new_key = path_to_string(&new_primary);

        if new_key != old_key {
            self.workspaces.remove(&old_key);
            for slot in &mut self.recent {
                if slot == &old_key {
                    *slot = new_key.clone();
                }
            }
            if is_active {
                self.current_root = new_primary;
            }
        }
        self.workspaces.insert(new_key.clone(), folders);
        if is_active {
            self.bump_recent(&new_key);
        }
        Ok(is_active)
    }

    pub(super) fn replace_folders(
        &mut self,
        target_ws: Option<&str>,
        folders: Vec<PathBuf>,
    ) -> Result<bool, String> {
        if folders.is_empty() {
            return Err("workspace must contain at least one folder".into());
        }
        let old_key = self.resolve_target_key(target_ws);
        let is_active = old_key == self.current_key();
        let new_primary = folders[0].clone();
        let new_key = path_to_string(&new_primary);

        if new_key != old_key {
            self.workspaces.remove(&old_key);
            for slot in &mut self.recent {
                if slot == &old_key {
                    *slot = new_key.clone();
                }
            }
            if is_active {
                self.current_root = new_primary;
            }
        }
        self.workspaces.insert(new_key.clone(), folders);
        if is_active {
            self.bump_recent(&new_key);
        }
        Ok(is_active)
    }

    pub(super) fn remove_recent(&mut self, target: &str) {
        let cur = self.current_key();
        self.recent.retain(|p| p != target);
        if target != cur {
            self.workspaces.remove(target);
        }
    }
}

pub(super) fn canonicalize_or_keep(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

pub(super) fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub(super) fn validate_and_canonicalize_folder(raw: &str) -> Result<PathBuf, (u16, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err((400, "folder path is required".into()));
    }
    let candidate = PathBuf::from(trimmed);
    if !candidate.is_dir() {
        return Err((
            400,
            format!("workspace directory does not exist: {trimmed}"),
        ));
    }
    let canon = canonicalize_or_keep(&candidate);
    if let Err(err) = validate_workspace_root_allowed(&canon) {
        return Err((403, err));
    }
    Ok(canon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_registry_manages_multi_folder_lifecycle_and_primary_promotion() {
        let base = std::env::temp_dir().join(format!("agistack-wsreg-{}", uuid::Uuid::new_v4()));
        let dir_a = base.join("alpha");
        let dir_b = base.join("beta");
        let dir_c = base.join("gamma");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::create_dir_all(&dir_c).unwrap();

        let mut reg = WorkspaceRegistryState::new(dir_a.clone(), vec![], BTreeMap::new());
        assert_eq!(reg.active_roots().len(), 1);

        let active = reg
            .add_folder(None, dir_b.canonicalize().unwrap(), false)
            .unwrap();
        assert!(active);
        let snap = reg.snapshot_dto();
        assert_eq!(snap.folders.len(), 2);
        assert!(snap.folders[0].is_primary);
        assert_eq!(snap.folders[0].name, "alpha");
        assert!(!snap.folders[1].is_primary);
        assert_eq!(snap.folders[1].name, "beta");

        reg.add_folder(None, dir_c.canonicalize().unwrap(), true)
            .unwrap();
        let snap2 = reg.snapshot_dto();
        assert_eq!(snap2.folders.len(), 3);
        assert_eq!(snap2.folders[0].name, "gamma");
        assert!(snap2.folders[0].is_primary);

        reg.remove_folder(None, &snap2.folders[0].path).unwrap();
        let snap3 = reg.snapshot_dto();
        assert_eq!(snap3.folders.len(), 2);
        assert_eq!(snap3.folders[0].name, "alpha");

        reg.remove_folder(None, &snap3.folders[1].path).unwrap();
        let snap4 = reg.snapshot_dto();
        assert_eq!(snap4.folders.len(), 1);
        assert!(reg.remove_folder(None, &snap4.folders[0].path).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn dev_workspace_add_folder_propagates_to_deliverables_changes() {
        use std::process::Command;

        use agistack_api::state::HostWsRegistry;
        use agistack_runtime::{HostKernel, PluginHttpRequest, PrincipalContext};

        use crate::plugins::deliverables_team::{DeliverablesPlugin, DELIVERABLES_PLUGIN_ID};
        use crate::plugins::dev_workspace::{DevWorkspacePlugin, DEV_WORKSPACE_PLUGIN_ID};

        let base = std::env::temp_dir().join(format!("agistack-ws-deliv-{}", uuid::Uuid::new_v4()));
        let repo_a = base.join("repo-a");
        let repo_b = base.join("repo-b");
        for (dir, fname, init_body, edited_body) in [
            (&repo_a, "a.rs", "fn a() {}\n", "fn a() { /* edit */ }\n"),
            (&repo_b, "b.rs", "fn b() {}\n", "fn b() { /* edit */ }\n"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
            for args in [
                &["init", "-q"][..],
                &["config", "user.name", "Test"][..],
                &["config", "user.email", "test@example.com"][..],
            ] {
                assert!(Command::new("git")
                    .args(args)
                    .current_dir(dir)
                    .status()
                    .unwrap()
                    .success());
            }
            std::fs::write(dir.join(fname), init_body).unwrap();
            assert!(Command::new("git")
                .args(["add", fname])
                .current_dir(dir)
                .status()
                .unwrap()
                .success());
            assert!(Command::new("git")
                .args(["commit", "-q", "-m", "init"])
                .current_dir(dir)
                .status()
                .unwrap()
                .success());
            std::fs::write(dir.join(fname), edited_body).unwrap();
        }

        let kernel = HostKernel::new("test");
        let ws_plugin = std::sync::Arc::new(DevWorkspacePlugin::new_with_workspaces(
            repo_a.clone(),
            vec![],
            BTreeMap::new(),
            HostWsRegistry::new(),
        ));
        let deliv_plugin = std::sync::Arc::new(DeliverablesPlugin::new(repo_a.clone(), None));

        kernel.mount_plugin(ws_plugin, None, None).await.unwrap();
        kernel.mount_plugin(deliv_plugin, None, None).await.unwrap();

        let principal = PrincipalContext::local_desktop();
        let add_match = kernel
            .routes()
            .match_route(DEV_WORKSPACE_PLUGIN_ID, "POST", "/workspace/folders")
            .expect("POST /workspace/folders route");
        let add_res = (add_match.handler)(PluginHttpRequest {
            method: "POST".into(),
            plugin_id: DEV_WORKSPACE_PLUGIN_ID.into(),
            relative_path: "/workspace/folders".into(),
            full_path: format!("/api/v1/p/{DEV_WORKSPACE_PLUGIN_ID}/workspace/folders"),
            path_params: add_match.path_params,
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: serde_json::to_vec(&json!({
                "path": repo_b.to_string_lossy(),
                "workspace_root": repo_a.to_string_lossy(),
                "make_primary": false
            }))
            .unwrap(),
            principal: principal.clone(),
            trace_id: "t-add".into(),
        })
        .await;
        assert_eq!(add_res.status, 200);

        let changes_match = kernel
            .routes()
            .match_route(DELIVERABLES_PLUGIN_ID, "GET", "/changes")
            .expect("GET /changes route");
        let changes_res = (changes_match.handler)(PluginHttpRequest {
            method: "GET".into(),
            plugin_id: DELIVERABLES_PLUGIN_ID.into(),
            relative_path: "/changes".into(),
            full_path: format!("/api/v1/p/{DELIVERABLES_PLUGIN_ID}/changes"),
            path_params: changes_match.path_params,
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: vec![],
            principal,
            trace_id: "t-changes".into(),
        })
        .await;
        assert_eq!(changes_res.status, 200);
        let items: Vec<Value> = serde_json::from_slice(&changes_res.body).unwrap();
        assert!(
            items
                .iter()
                .any(|v| v["folder_name"] == "repo-a" && v["path"] == "a.rs"),
            "expected repo-a change in {items:?}"
        );
        assert!(
            items
                .iter()
                .any(|v| v["folder_name"] == "repo-b" && v["path"] == "b.rs"),
            "expected repo-b change in {items:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
