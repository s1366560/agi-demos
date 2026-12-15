//! Multi-folder workspace registry state and validation helpers for
//! `agistack.dev-workspace`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agistack_contracts::{WorkspaceFolderDto, WorkspaceInfoDto, WorkspaceProfileDto};
use serde_json::{json, Value};

use super::dev_workspace_fs::{
    read_git_branch, validate_mounted_root, validate_workspace_root_allowed,
    workspace_folder_labels,
};

const MAX_RECENT_WORKSPACES: usize = 12;

#[derive(Debug, Clone)]
pub(super) struct WorkspaceRegistryState {
    workspace_ids: BTreeMap<String, String>,
    pub(super) revision: u32,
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
            let primary = PathBuf::from(ws_key);
            if validate_mounted_root(&primary).is_err() {
                continue;
            };
            let mut folders = vec![primary.clone()];
            for raw in raw_folders {
                let p = PathBuf::from(raw);
                if validate_mounted_root(&p).is_ok() && !folders.contains(&p) {
                    folders.push(p);
                }
            }
            workspaces.insert(path_to_string(&primary), folders);
        }

        let mut recent = Vec::new();
        recent.push(root_str.clone());
        for raw in initial_recent {
            let p = PathBuf::from(raw);
            if validate_mounted_root(&p).is_err() {
                continue;
            };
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
            workspace_ids: workspaces
                .keys()
                .map(|k| (k.clone(), uuid::Uuid::new_v4().to_string()))
                .collect(),
            revision: 1,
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
                    workspace_id: self.workspace_ids.get(&key).cloned(),
                    primary_root: key,
                    name,
                    folders,
                }
            })
            .collect();

        WorkspaceInfoDto {
            workspace_id: self.workspace_ids.get(&cur_key).cloned(),
            revision: Some(self.revision),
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
            "workspace_ids": self.workspace_ids,
            "revision": self.revision,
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
        self.workspace_ids
            .entry(primary_str.clone())
            .or_insert_with(|| uuid::Uuid::new_v4().to_string());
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
        let mut folders = self
            .workspaces
            .get(&old_key)
            .cloned()
            .ok_or_else(|| "unknown workspace".to_string())?;
        if make_primary {
            folders.retain(|p| p != &folder);
            folders.insert(0, folder);
        } else if !folders.contains(&folder) {
            folders.push(folder);
        }
        self.store_folders(old_key, folders)
    }

    pub(super) fn remove_folder(
        &mut self,
        target_ws: Option<&str>,
        folder_raw: &str,
    ) -> Result<bool, String> {
        let old_key = self.resolve_target_key(target_ws);
        let target_canon = canonicalize_or_keep(&PathBuf::from(folder_raw));
        let mut folders = self
            .workspaces
            .get(&old_key)
            .cloned()
            .ok_or_else(|| "unknown workspace".to_string())?;
        let before = folders.len();
        folders.retain(|p| p != &target_canon && path_to_string(p) != folder_raw);
        if folders.len() == before {
            return Err(format!("folder '{folder_raw}' is not in workspace"));
        }
        if folders.is_empty() {
            return Err("workspace must contain at least one folder".into());
        }
        self.store_folders(old_key, folders)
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
        self.store_folders(old_key, folders)
    }

    fn store_folders(&mut self, old_key: String, folders: Vec<PathBuf>) -> Result<bool, String> {
        let active = old_key == self.current_key();
        let new_key = path_to_string(&folders[0]);
        if new_key != old_key && self.workspaces.contains_key(&new_key) {
            return Err("workspace primary conflict".into());
        }
        let id = self
            .workspace_ids
            .remove(&old_key)
            .ok_or("unknown workspace")?;
        self.workspace_ids.insert(new_key.clone(), id);
        self.workspaces.remove(&old_key);
        for slot in &mut self.recent {
            if slot == &old_key {
                *slot = new_key.clone();
            }
        }
        if active {
            self.current_root = folders[0].clone();
            self.bump_recent(&new_key);
        }
        self.workspaces.insert(new_key, folders);
        Ok(active)
    }

    pub(super) fn event_payload(&self) -> Value {
        json!({"root":self.current_key(),"roots":self.active_root_strings(),
          "workspace_id":self.workspace_ids.get(&self.current_key()),"revision": self.revision})
    }

    pub(super) fn restore(&self, saved: Value) -> Result<Self, String> {
        #[derive(serde::Deserialize)]
        struct Saved {
            current_root: Option<PathBuf>,
            #[serde(default)]
            revision: u32,
            #[serde(default)]
            recent: Vec<String>,
            #[serde(default)]
            workspaces: BTreeMap<String, Vec<String>>,
            #[serde(default)]
            workspace_ids: BTreeMap<String, String>,
        }
        let cfg: Saved =
            serde_json::from_value(saved).map_err(|_| "invalid workspace configuration")?;
        // Legacy records may lack a current root. An invalid saved grant
        // must never reactivate a previously removed CLI root.
        let root = cfg
            .current_root
            .unwrap_or_else(|| self.current_root.clone());
        validate_mounted_root(&root)?;
        let mut state = Self::new(root, cfg.recent, cfg.workspaces);
        let mut seen = std::collections::BTreeSet::new();
        for (path, id) in cfg.workspace_ids {
            let id = uuid::Uuid::parse_str(&id).map_err(|_| "invalid workspace id")?;
            if !seen.insert(id) {
                return Err("duplicate workspace id".into());
            }
            if let Some(value) = state.workspace_ids.get_mut(&path) {
                *value = id.to_string();
            }
        }
        state.revision = cfg
            .revision
            .checked_add(1)
            .ok_or("workspace revision exhausted")?;
        Ok(state)
    }

    pub(super) fn remove_recent(&mut self, target: &str) {
        let cur = self.current_key();
        self.recent.retain(|p| p != target);
        if target != cur {
            self.workspace_ids.remove(target);
            self.workspaces.remove(target);
        }
    }
}

pub(super) fn checked_roots(
    state: &std::sync::RwLock<WorkspaceRegistryState>,
) -> Result<Vec<PathBuf>, agistack_runtime::PluginHttpResponse> {
    use agistack_runtime::PluginHttpResponse;
    let roots = state
        .read()
        .map_err(|_| PluginHttpResponse::error(500, "workspace lock poisoned"))?
        .active_roots();
    for root in &roots {
        validate_mounted_root(root).map_err(|msg| PluginHttpResponse::error(403, msg))?;
    }
    Ok(roots)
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
    let canon = candidate
        .canonicalize()
        .map_err(|e| (400u16, format!("failed to resolve workspace path: {e}")))?;
    if let Err(err) = validate_workspace_root_allowed(&canon) {
        return Err((403, err));
    }
    Ok(canon)
}

pub(super) fn validated_folders(raw: &[String]) -> Result<Vec<PathBuf>, (u16, String)> {
    let mut roots = Vec::new();
    for folder in raw {
        let canon = validate_and_canonicalize_folder(folder)?;
        if !roots.contains(&canon) {
            roots.push(canon);
        }
    }
    Ok(roots)
}

/// Accept global workspace changes only from the authenticated workspace plugin.
/// The single-root form remains valid for older publishers.
pub(super) fn event_roots(env: &agistack_runtime::EventEnvelope) -> Vec<PathBuf> {
    if !env.caller_superadmin || env.source_plugin != super::dev_workspace::DEV_WORKSPACE_PLUGIN_ID
    {
        return Vec::new();
    }
    let paths = match env.payload.get("roots") {
        Some(roots) => match serde_json::from_value::<Vec<String>>(roots.clone()) {
            Ok(paths) if !paths.is_empty() => paths,
            _ => return Vec::new(),
        },
        None => match env.payload.get("root").and_then(Value::as_str) {
            Some(path) => vec![path.to_string()],
            None => return Vec::new(),
        },
    };
    if env.payload.get("roots").is_some() {
        let roots: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        if roots
            .iter()
            .any(|root| validate_mounted_root(root).is_err())
        {
            return Vec::new();
        }
        roots
    } else {
        validated_folders(&paths).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_events_require_trusted_source_and_authorized_folders() {
        use crate::plugins::dev_workspace::DEV_WORKSPACE_PLUGIN_ID;
        use agistack_runtime::{EventEnvelope, PrincipalContext};
        let dir = std::env::temp_dir().join(format!("agistack-ws-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut env = EventEnvelope::new(
            "workspace.switched",
            DEV_WORKSPACE_PLUGIN_ID,
            &PrincipalContext::local_desktop(),
            json!({"root": dir}),
        );
        assert_eq!(event_roots(&env), vec![dir.canonicalize().unwrap()]);
        env.payload = json!({"root": dir, "roots": [dir, "/"]});
        assert!(event_roots(&env).is_empty());
        env.payload = json!({"roots": [dir], "caller_superadmin": true});
        env.caller_superadmin = false;
        assert!(event_roots(&env).is_empty());
        env.caller_superadmin = true;
        env.source_plugin = "plugin.other".into();
        assert!(event_roots(&env).is_empty());
        std::fs::remove_dir(dir).unwrap();
    }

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

    #[cfg(unix)]
    #[test]
    fn persisted_workspace_rejects_redirected_and_unauthorized_folders() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let primary = base.join("primary");
        let redirected = base.join("secondary");
        let outside = base.join("other");
        std::fs::create_dir(&primary).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, &redirected).unwrap();
        let saved = BTreeMap::from([(
            path_to_string(&primary),
            vec![
                path_to_string(&primary),
                path_to_string(&redirected),
                "/".into(),
                ".".into(),
            ],
        )]);
        let state = WorkspaceRegistryState::new(
            primary.clone(),
            vec![path_to_string(&redirected), "/".into()],
            saved,
        );
        assert_eq!(state.active_roots(), vec![primary.clone()]);
        assert_eq!(state.recent, vec![path_to_string(&primary)]);
    }

    #[tokio::test]
    async fn dev_workspace_add_folder_propagates_to_deliverables_changes() {
        use std::process::Command;

        use agistack_runtime::{HostKernel, PluginHttpRequest, PrincipalContext};

        use crate::plugins::deliverables::{DeliverablesFactory, DELIVERABLES_PLUGIN_ID};
        use crate::plugins::dev_workspace::{DevWorkspacePlugin, DEV_WORKSPACE_PLUGIN_ID};
        use agistack_runtime::PluginFactory;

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
        let storage = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
        let harness = agistack_harness::HarnessRuntime::new(
            agistack_harness::HarnessConfig::default(),
            std::sync::Arc::new(storage.sessions()),
            std::sync::Arc::new(crate::mock_model::LocalEchoModel),
        )
        .into_arc();
        let agent =
            crate::plugins::agent_runtime::AgentRuntimePlugin::new(harness, "read_only".into());
        kernel
            .mount_plugin(std::sync::Arc::new(agent), None, None)
            .await
            .unwrap();
        let ws_plugin = std::sync::Arc::new(DevWorkspacePlugin::new(repo_a.clone()));
        let deliv_plugin = DeliverablesFactory::new(repo_a.clone(), None).build();

        let provider = kernel.mount_plugin(ws_plugin, None, None).await.unwrap();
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
        let items: Vec<Value> = serde_json::from_slice(changes_res.body_bytes()).unwrap();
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

        use crate::plugins::cloud_hardening_tests::call_plugin_json;
        let entry = items.iter().find(|v| v["path"] == "b.rs").unwrap();
        let request = json!({"path": entry["path"], "folder_root":entry["folder_root"],
            "revision":entry["revision"], "file_version":entry["file_version"]});
        let revert = |body| {
            call_plugin_json(
                &kernel,
                DELIVERABLES_PLUGIN_ID,
                "POST",
                "/revert",
                Some(body),
            )
        };
        let mut legacy = request.clone();
        legacy.as_object_mut().unwrap().remove("file_version");
        assert_eq!(revert(legacy).await.0, 409);
        assert!(entry["file_version"].is_string());
        let path = repo_b.join("b.rs");
        std::fs::write(&path, "new work").unwrap();
        assert_eq!(revert(request.clone()).await.0, 409);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new work");

        let (status, latest) =
            call_plugin_json(&kernel, DELIVERABLES_PLUGIN_ID, "GET", "/changes", None).await;
        assert_eq!(status, 200);
        let latest = latest
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["path"] == "b.rs")
            .unwrap();
        // Revoke either participant's operation after review. The approved
        // path and file version are not an authorization token.
        for (plugin, permission) in [
            (DELIVERABLES_PLUGIN_ID, "event:request:workspace.revert"),
            (DEV_WORKSPACE_PLUGIN_ID, "event:handle:workspace.revert"),
        ] {
            let grants = kernel.permissions().plugin_grants(plugin);
            kernel
                .permissions()
                .set_plugin_grants(plugin, grants.iter().filter(|p| *p != permission).cloned());
            assert_eq!(revert(latest.clone()).await.0, 403);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "new work");
            kernel.permissions().set_plugin_grants(plugin, grants);
        }
        assert_eq!(revert(latest.clone()).await.0, 200);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "fn b() {}\n");
        let entry = items.iter().find(|v| v["path"] == "a.rs").unwrap();
        let (status, _) = call_plugin_json(
            &kernel,
            DEV_WORKSPACE_PLUGIN_ID,
            "POST",
            "/workspace/switch",
            Some(json!({"path":repo_b})),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(revert(entry.clone()).await.0, 409);
        assert_eq!(
            std::fs::read_to_string(repo_a.join("a.rs")).unwrap(),
            "fn a() { /* edit */ }\n"
        );

        // Losing the dynamic provider must not re-enable the startup path.
        provider.dispose().await;
        assert_eq!(
            call_plugin_json(&kernel, DELIVERABLES_PLUGIN_ID, "GET", "/changes", None)
                .await
                .0,
            503
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
