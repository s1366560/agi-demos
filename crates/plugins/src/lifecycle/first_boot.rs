//! First-boot default core plugin provisioning (`FirstBootProvisioner`).
//!
//! On a fresh profile directory (no `.bootstrap-state.json` marker and empty
//! `installed/`), automatically provisions the profile's `default_plugins`
//! (preferring local signed `.agipkg` files in `--seed-plugins-dir`, falling
//! back to the signed GitHub Pages market index). Once completed, writes
//! `.bootstrap-state.json` so any plugin the user later uninstalls is NEVER
//! forcibly reinstalled on restart.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::{EventEnvelope, PrincipalContext};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::fiber_bridge::PluginInstallRequest;
use crate::manager::PluginManager;
use crate::task_queue::PluginTaskStatus;

pub const TOPIC_HOST_BOOTSTRAP_PROGRESS: &str = "host.bootstrap.progress";
const BOOTSTRAP_MARKER_FILE: &str = ".bootstrap-state.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapStatus {
    #[default]
    Idle,
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BootstrapState {
    pub completed: bool,
    pub status: BootstrapStatus,
    #[serde(default)]
    pub requested_plugins: Vec<String>,
    #[serde(default)]
    pub installed_plugins: Vec<String>,
    #[serde(default)]
    pub failed_plugins: BTreeMap<String, String>,
    #[serde(default)]
    pub current_plugin: Option<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl BootstrapState {
    pub fn load(path: &Path) -> Option<Self> {
        let raw = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }
}

fn find_seed_archive(seed_dir: &Path, plugin_id: &str) -> Option<PathBuf> {
    let prefix = format!("{plugin_id}-");
    let exact = format!("{plugin_id}.agipkg");
    let entries = std::fs::read_dir(seed_dir).ok()?;
    let mut matches: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|path| {
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                return false;
            };
            path.is_file()
                && name.ends_with(".agipkg")
                && (name == exact || name.starts_with(&prefix))
        })
        .collect();
    matches.sort();
    matches.pop()
}

fn has_any_installed_dir(installed_dir: &Path) -> bool {
    std::fs::read_dir(installed_dir)
        .ok()
        .map(|mut it| it.any(|e| e.ok().is_some_and(|d| d.path().is_dir())))
        .unwrap_or(false)
}

impl PluginManager {
    pub fn bootstrap_state(&self) -> BootstrapState {
        self.bootstrap_state
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn configure_default_plugins(
        &self,
        default_plugins: Vec<String>,
        seed_dir: Option<PathBuf>,
    ) {
        if let Ok(mut g) = self.default_plugins_spec.write() {
            *g = default_plugins;
        }
        if let Ok(mut g) = self.seed_plugins_dir.write() {
            *g = seed_dir;
        }
    }

    fn marker_path(&self) -> PathBuf {
        self.profile_dir.join(BOOTSTRAP_MARKER_FILE)
    }

    async fn emit_bootstrap_progress(&self, state: &BootstrapState) {
        if let Ok(payload) = serde_json::to_value(state) {
            let env = EventEnvelope::new(
                TOPIC_HOST_BOOTSTRAP_PROGRESS,
                "host",
                &PrincipalContext::system(),
                payload,
            );
            let _ = self.kernel.events().publish(env).await;
        }
    }

    fn set_bootstrap_state(&self, state: BootstrapState, persist: bool) {
        if persist {
            state.save(&self.marker_path());
        }
        if let Ok(mut g) = self.bootstrap_state.write() {
            *g = state;
        }
    }

    /// Provision `default_plugins` once on a fresh installation.
    ///
    /// Skips silently if `skip` is true, `default_plugins` is empty, a
    /// `.bootstrap-state.json` marker with `completed == true` already exists,
    /// or `installed/` already contains user-installed packages.
    pub async fn provision_default_plugins(
        self: &Arc<Self>,
        default_plugins: &[String],
        seed_dir: Option<&Path>,
        skip: bool,
    ) -> BootstrapState {
        self.configure_default_plugins(default_plugins.to_vec(), seed_dir.map(Path::to_path_buf));

        let marker = self.marker_path();
        if let Some(existing) = BootstrapState::load(&marker) {
            if existing.completed {
                self.set_bootstrap_state(existing.clone(), false);
                return existing;
            }
        }

        if skip || default_plugins.is_empty() || has_any_installed_dir(&self.installed_dir) {
            let state = BootstrapState {
                completed: true,
                status: BootstrapStatus::Completed,
                requested_plugins: default_plugins.to_vec(),
                installed_plugins: Vec::new(),
                failed_plugins: BTreeMap::new(),
                current_plugin: None,
                updated_at_ms: Utc::now().timestamp_millis(),
            };
            self.set_bootstrap_state(state.clone(), !skip);
            return state;
        }

        self.run_bootstrap_install(default_plugins, seed_dir).await
    }

    /// Retry provisioning any missing `default_plugins` (e.g. after network
    /// recovery from an offline first boot).
    pub async fn retry_first_boot(self: &Arc<Self>) -> BootstrapState {
        let default_plugins = self
            .default_plugins_spec
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let seed_dir = self.seed_plugins_dir.read().ok().and_then(|g| g.clone());
        if default_plugins.is_empty() {
            return self.bootstrap_state();
        }
        self.run_bootstrap_install(&default_plugins, seed_dir.as_deref())
            .await
    }

    async fn run_bootstrap_install(
        self: &Arc<Self>,
        default_plugins: &[String],
        seed_dir: Option<&Path>,
    ) -> BootstrapState {
        let mut state = BootstrapState {
            completed: false,
            status: BootstrapStatus::Running,
            requested_plugins: default_plugins.to_vec(),
            installed_plugins: Vec::new(),
            failed_plugins: BTreeMap::new(),
            current_plugin: None,
            updated_at_ms: Utc::now().timestamp_millis(),
        };
        self.set_bootstrap_state(state.clone(), false);
        self.emit_bootstrap_progress(&state).await;

        let needs_remote = default_plugins.iter().any(|id| {
            !self.installed_dir.join(id).is_dir()
                && seed_dir
                    .and_then(|dir| find_seed_archive(dir, id))
                    .is_none()
        });
        if needs_remote {
            let _ = self.market.refresh_indexes(None).await;
        }

        for plugin_id in default_plugins {
            if self.installed_dir.join(plugin_id).is_dir() {
                state.installed_plugins.push(plugin_id.clone());
                continue;
            }
            state.current_plugin = Some(plugin_id.clone());
            state.updated_at_ms = Utc::now().timestamp_millis();
            self.set_bootstrap_state(state.clone(), false);
            self.emit_bootstrap_progress(&state).await;

            let spec = seed_dir
                .and_then(|dir| find_seed_archive(dir, plugin_id))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| plugin_id.clone());

            let req = PluginInstallRequest {
                spec,
                allow_incompatible: false,
                accept_risk: false,
                risk_reason: None,
            };
            match self.enqueue_install(req) {
                Ok(task) => match self.wait_for_task(&task.id, Duration::from_secs(120)).await {
                    Ok(()) => {
                        state.installed_plugins.push(plugin_id.clone());
                    }
                    Err(err) => {
                        tracing::warn!(
                            plugin = %plugin_id,
                            error = %err,
                            "first-boot default plugin install failed"
                        );
                        state.failed_plugins.insert(plugin_id.clone(), err);
                    }
                },
                Err(err) => {
                    state.failed_plugins.insert(plugin_id.clone(), err);
                }
            }
            state.updated_at_ms = Utc::now().timestamp_millis();
            self.set_bootstrap_state(state.clone(), false);
            self.emit_bootstrap_progress(&state).await;
        }

        state.current_plugin = None;
        state.updated_at_ms = Utc::now().timestamp_millis();
        if state.failed_plugins.is_empty() {
            state.completed = true;
            state.status = BootstrapStatus::Completed;
            self.set_bootstrap_state(state.clone(), true);
        } else {
            state.completed = false;
            state.status = BootstrapStatus::Failed;
            self.set_bootstrap_state(state.clone(), true);
        }
        self.emit_bootstrap_progress(&state).await;
        let _ = json!({ "bootstrap": &state });
        state
    }

    async fn wait_for_task(&self, task_id: &str, timeout: Duration) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(snap) = self.tasks.get(task_id) {
                match snap.status {
                    PluginTaskStatus::Done => return Ok(()),
                    PluginTaskStatus::Failed => {
                        return Err(snap
                            .error
                            .unwrap_or_else(|| "plugin install task failed".into()));
                    }
                    PluginTaskStatus::Cancelled => {
                        return Err("plugin install task cancelled".into());
                    }
                    PluginTaskStatus::Pending | PluginTaskStatus::Running => {}
                }
            } else {
                return Err(format!("task '{task_id}' not found"));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!("timed out waiting for task '{task_id}'"));
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }
}
