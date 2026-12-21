//! Multi-folder workspace registry state and validation helpers for
//! `agistack.dev-workspace`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agistack_dev_workspace_contracts::{
    WorkspaceFolderDto, WorkspaceInfoDto, WorkspaceProfileDto, WorkspaceSnapshot,
};
use serde_json::{json, Value};

use agistack_core::fs_port::workspace::workspace_root_labels as workspace_folder_labels;

pub(crate) mod bot;

#[cfg(all(test, unix))]
mod tests;

/// The host retains filesystem authority. Resolving a new folder and
/// revalidating an existing mount are distinct operations: an existing mount
/// must never silently follow a symlink to a different directory.
pub trait WorkspaceFolderPort: Clone + Send + Sync + 'static {
    fn canonicalize_or_keep(path: &Path) -> PathBuf;
    fn mounted(path: &Path) -> Result<(), String>;
    fn resolve(raw: &str) -> Result<PathBuf, (u16, String)>;
    fn branch(path: &Path) -> Option<String>;
}

const MAX_RECENT_WORKSPACES: usize = 12;

#[derive(Debug, Clone)]
pub struct WorkspaceRegistryState<P: WorkspaceFolderPort> {
    folders: std::marker::PhantomData<P>,
    workspace_ids: BTreeMap<String, String>,
    /// Keyed by stable ID, so promoting a different primary preserves the name.
    workspace_names: BTreeMap<String, String>,
    pub(crate) revision: u32,
    current_root: PathBuf,
    recent: Vec<String>,
    workspaces: BTreeMap<String, Vec<PathBuf>>,
}

impl<P: WorkspaceFolderPort> WorkspaceRegistryState<P> {
    pub fn new(
        workspace_root: PathBuf,
        initial_recent: Vec<String>,
        initial_workspaces: BTreeMap<String, Vec<String>>,
    ) -> Self {
        let canon = P::canonicalize_or_keep(&workspace_root);
        let root_str = path_to_string(&canon);

        let mut workspaces = BTreeMap::<String, Vec<PathBuf>>::new();
        for (ws_key, raw_folders) in initial_workspaces {
            let primary = PathBuf::from(ws_key);
            if P::mounted(&primary).is_err() {
                continue;
            };
            let mut folders = vec![primary.clone()];
            for raw in raw_folders {
                let p = PathBuf::from(raw);
                if P::mounted(&p).is_ok() && !folders.contains(&p) {
                    folders.push(p);
                }
            }
            workspaces.insert(path_to_string(&primary), folders);
        }

        let mut recent = Vec::new();
        recent.push(root_str.clone());
        for raw in initial_recent {
            let p = PathBuf::from(raw);
            if P::mounted(&p).is_err() {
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
            folders: std::marker::PhantomData,
            workspace_names: BTreeMap::new(),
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

    pub fn current_root(&self) -> &Path {
        &self.current_root
    }

    pub fn revision(&self) -> u32 {
        self.revision
    }

    pub fn current_key(&self) -> String {
        path_to_string(&self.current_root)
    }

    pub fn active_roots(&self) -> Vec<PathBuf> {
        let key = self.current_key();
        self.workspaces
            .get(&key)
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| vec![self.current_root.clone()])
    }

    pub fn active_root_strings(&self) -> Vec<String> {
        self.active_roots()
            .iter()
            .map(|p| path_to_string(p))
            .collect()
    }

    pub fn profile_roots(&self, id: &str) -> Option<&[PathBuf]> {
        self.workspace_ids.iter().find_map(|(key, value)| {
            (value == id)
                .then(|| self.workspaces.get(key))
                .flatten()
                .map(Vec::as_slice)
        })
    }

    pub fn set_name(&mut self, target_ws: Option<&str>, name: &str) -> Result<(), String> {
        let key = self.resolve_target_key(target_ws)?;
        self.set_name_by_key(&key, name)
    }

    fn set_name_by_key(&mut self, key: &str, name: &str) -> Result<(), String> {
        let id = self.workspace_ids.get(key).ok_or("unknown workspace")?;
        let name = name.trim();
        if name.is_empty() {
            self.workspace_names.remove(id);
        } else if name.chars().any(char::is_control) {
            return Err("workspace name contains a control character".into());
        } else {
            self.workspace_names.insert(id.clone(), name.into());
        }
        Ok(())
    }

    fn build_folder_dtos(roots: &[PathBuf]) -> Vec<WorkspaceFolderDto> {
        let labeled = workspace_folder_labels(roots);
        labeled
            .into_iter()
            .enumerate()
            .map(|(idx, (name, path))| WorkspaceFolderDto {
                git_branch: P::branch(&path),
                path: path_to_string(&path),
                name,
                is_primary: idx == 0,
            })
            .collect()
    }

    pub fn snapshot_dto(&self) -> WorkspaceInfoDto {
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
                let workspace_id = self.workspace_ids.get(&key);
                let name = workspace_id
                    .and_then(|id| self.workspace_names.get(id))
                    .cloned()
                    .or_else(|| folders.first().map(|f| f.name.clone()))
                    .unwrap_or_else(|| "workspace".to_string());
                WorkspaceProfileDto {
                    workspace_id: workspace_id.cloned(),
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

    pub fn persist_json(&self) -> Value {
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
            "workspace_names": self.workspace_names,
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

    pub fn switch_workspace(&mut self, primary: PathBuf, explicit_folders: Option<Vec<PathBuf>>) {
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

    fn saved_path(&self, path: &Path) -> bool {
        self.workspaces.values().flatten().any(|root| root == path)
    }

    // A new alias may resolve to an authorized directory. A saved path is
    // already canonical and must never be redirected to another profile.
    pub(crate) fn resolve_folder(&self, raw: &str) -> Result<PathBuf, (u16, String)> {
        let path = P::resolve(raw)?;
        let requested = Path::new(raw.trim());
        if path != requested && self.saved_path(requested) {
            return Err((403, "workspace folder target changed".into()));
        }
        Ok(path)
    }

    pub(crate) fn resolve_folders(&self, raw: &[String]) -> Result<Vec<PathBuf>, (u16, String)> {
        collect_folders(raw, |folder| self.resolve_folder(folder))
    }

    fn resolve_target_key(&self, target_ws: Option<&str>) -> Result<String, String> {
        match target_ws.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => self
                .resolve_folder(raw)
                .map(|path| path_to_string(&path))
                .map_err(|(_, message)| message),
            None => Ok(self.current_key()),
        }
    }

    pub fn add_folder(
        &mut self,
        target_ws: Option<&str>,
        folder: PathBuf,
        make_primary: bool,
    ) -> Result<bool, String> {
        let old_key = self.resolve_target_key(target_ws)?;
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
        self.store_folders(old_key, folders, None)
    }

    pub fn remove_folder(
        &mut self,
        target_ws: Option<&str>,
        folder_raw: &str,
    ) -> Result<bool, String> {
        let old_key = self.resolve_target_key(target_ws)?;
        // Removing a stale mount must leave the symlink's destination intact.
        let raw = Path::new(folder_raw);
        let target = if self.saved_path(raw) {
            raw.to_owned()
        } else {
            P::canonicalize_or_keep(raw)
        };
        let mut folders = self
            .workspaces
            .get(&old_key)
            .cloned()
            .ok_or_else(|| "unknown workspace".to_string())?;
        let before = folders.len();
        folders.retain(|p| p != &target);
        if folders.len() == before {
            return Err(format!("folder '{folder_raw}' is not in workspace"));
        }
        if folders.is_empty() {
            return Err("workspace must contain at least one folder".into());
        }
        self.store_folders(old_key, folders, None)
    }

    pub fn replace_folders(
        &mut self,
        target_ws: Option<&str>,
        folders: Vec<PathBuf>,
    ) -> Result<bool, String> {
        self.edit_folders(target_ws, folders, None)
    }

    pub(crate) fn edit_folders(
        &mut self,
        target_ws: Option<&str>,
        folders: Vec<PathBuf>,
        name: Option<&str>,
    ) -> Result<bool, String> {
        if folders.is_empty() {
            return Err("workspace must contain at least one folder".into());
        }
        let old_key = self.resolve_target_key(target_ws)?;
        self.store_folders(old_key, folders, name)
    }

    fn store_folders(
        &mut self,
        old_key: String,
        folders: Vec<PathBuf>,
        name: Option<&str>,
    ) -> Result<bool, String> {
        let active = old_key == self.current_key();
        let new_key = path_to_string(&folders[0]);
        if new_key != old_key && self.workspaces.contains_key(&new_key) {
            return Err("workspace primary conflict".into());
        }
        for folder in &folders {
            P::mounted(folder)?;
        }
        if let Some(name) = name {
            self.set_name_by_key(&old_key, name)?;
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

    pub fn event_payload(&self) -> Value {
        json!(self.snapshot())
    }

    pub fn snapshot(&self) -> WorkspaceSnapshot {
        let root = self.current_key();
        WorkspaceSnapshot {
            workspace_id: self.workspace_ids[&root].clone(),
            root,
            roots: self.active_root_strings(),
            revision: self.revision,
        }
    }

    pub fn restore(&self, saved: Value) -> Result<Self, String> {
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
            #[serde(default)]
            workspace_names: BTreeMap<String, String>,
        }
        let cfg: Saved =
            serde_json::from_value(saved).map_err(|_| "invalid workspace configuration")?;
        // Legacy records may lack a current root. An invalid saved grant
        // must never reactivate a previously removed CLI root.
        let root = cfg
            .current_root
            .unwrap_or_else(|| self.current_root.clone());
        P::mounted(&root)?;
        let mut state = Self::new(root, cfg.recent, cfg.workspaces);
        let mut seen = std::collections::BTreeSet::new();
        for (path, id) in cfg.workspace_ids {
            let id = uuid::Uuid::parse_str(&id).map_err(|_| "invalid workspace id")?;
            if !seen.insert(id) {
                return Err("duplicate workspace id".into());
            }
            if let Some(value) = state.workspace_ids.get_mut(&path) {
                *value = id.to_string();
                if let Some(name) = cfg.workspace_names.get(value) {
                    state.workspace_names.insert(value.clone(), name.clone());
                }
            }
        }
        state.revision = cfg
            .revision
            .checked_add(1)
            .ok_or("workspace revision exhausted")?;
        Ok(state)
    }

    pub fn remove_recent(&mut self, target: &str) {
        let cur = self.current_key();
        self.recent.retain(|p| p != target);
        if target != cur {
            if let Some(id) = self.workspace_ids.remove(target) {
                self.workspace_names.remove(&id);
            }
            self.workspaces.remove(target);
        }
    }
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn validated_folders<P: WorkspaceFolderPort>(
    raw: &[String],
) -> Result<Vec<PathBuf>, (u16, String)> {
    collect_folders(raw, P::resolve)
}

fn collect_folders(
    raw: &[String],
    resolve: impl Fn(&str) -> Result<PathBuf, (u16, String)>,
) -> Result<Vec<PathBuf>, (u16, String)> {
    let mut roots = Vec::new();
    for folder in raw {
        let canon = resolve(folder)?;
        if !roots.contains(&canon) {
            roots.push(canon);
        }
    }
    Ok(roots)
}
