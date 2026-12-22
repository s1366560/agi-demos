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

use agistack_runtime::{EventEnvelope, PrincipalContext};
use chrono::Utc;
use serde::{Deserialize, Serialize};

mod install;
use crate::manager::PluginManager;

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

    fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        crate::agipkg::write_atomic(path, &bytes)
    }

    fn fail_marker(&mut self, err: String) {
        self.completed = false;
        self.current_plugin = None;
        self.status = BootstrapStatus::Failed;
        self.failed_plugins.insert("bootstrap".into(), err);
    }

    fn complete(&mut self) {
        self.current_plugin = None;
        self.completed = self.failed_plugins.is_empty();
        self.status = if self.completed {
            BootstrapStatus::Completed
        } else {
            BootstrapStatus::Failed
        };
    }
}

pub(crate) fn find_seed_archive(seed_dir: &Path, plugin_id: &str) -> Option<PathBuf> {
    if !agistack_runtime::is_valid_plugin_id(plugin_id) {
        return None;
    }
    let exact = seed_dir.join(format!("{plugin_id}.agipkg"));
    if exact.is_file() {
        return Some(exact);
    }
    let prefix = format!("{plugin_id}-");
    std::fs::read_dir(seed_dir)
        .ok()?
        .filter_map(|e| {
            let entry = e.ok()?;
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            let name = entry.file_name();
            let version = semver::Version::parse(
                name.to_str()?
                    .strip_prefix(&prefix)?
                    .strip_suffix(".agipkg")?,
            )
            .ok()?;
            version.pre.is_empty().then(|| (version, entry.path()))
        })
        .max()
        .map(|(_, path)| path)
}

impl PluginManager {
    pub fn bootstrap_state(&self) -> BootstrapState {
        self.bootstrap_state
            .read()
            .expect("bootstrap state")
            .clone()
    }

    // Completed profiles report blocked defaults in memory only. Leave the
    // completed marker intact so a repair never reinstalls removed plugins.
    pub(super) fn note_guest_repair(&self, id: &str) {
        let mut state = self.bootstrap_state.write().expect("bootstrap state");
        if state.status == BootstrapStatus::Failed
            && self
                .default_plugins_spec
                .read()
                .expect("default plugins")
                .is_empty()
            && state.failed_plugins.remove(id).is_some()
        {
            state.installed_plugins.push(id.to_owned());
            state.updated_at_ms = Utc::now().timestamp_millis();
            state.complete();
        }
    }

    fn marker_path(&self) -> PathBuf {
        self.profile_dir.join(BOOTSTRAP_MARKER_FILE)
    }

    fn existing_profile(&self) -> Result<bool, String> {
        let check = || -> std::io::Result<bool> {
            if self.patch_path.try_exists()? || self.ledger_path.try_exists()? {
                return Ok(true);
            }
            for item in std::fs::read_dir(&self.installed_dir)? {
                if item?.file_type()?.is_dir() {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        check().map_err(|e| e.to_string())
    }

    // A claimed run is visible before the HTTP server or a retry response can
    // advertise it. The durable marker precedes the first queue mutation.
    fn begin_bootstrap(
        &self,
        defaults: &[String],
        seed: Option<&Path>,
        skip: bool,
    ) -> (BootstrapState, bool) {
        let mut current = self.bootstrap_state.write().expect("bootstrap state");
        let mut configured = self.default_plugins_spec.write().expect("default plugins");
        if current.status == BootstrapStatus::Running && !configured.is_empty() {
            return (current.clone(), false);
        }
        *self.seed_plugins_dir.write().expect("seed directory") = seed.map(Path::to_path_buf);
        configured.clear();
        if skip || self.external_plugins_disabled() {
            *current = BootstrapState::default();
            current.complete();
            return (current.clone(), false);
        }
        let marker = self.marker_path();
        let prepare = || -> Result<BootstrapState, String> {
            let prior = match std::fs::read(&marker) {
                Ok(bytes) => Some(
                    serde_json::from_slice::<BootstrapState>(&bytes)
                        .map_err(|_| "invalid bootstrap marker, repair before retrying")?,
                ),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.to_string()),
            };
            if let Some(state) = prior.as_ref().filter(|s| s.completed) {
                return Ok(state.clone());
            }
            let existing = prior.is_none() && self.existing_profile()?;
            let mut state = BootstrapState {
                requested_plugins: defaults.to_vec(),
                installed_plugins: prior.map(|s| s.installed_plugins).unwrap_or_default(),
                status: BootstrapStatus::Running,
                updated_at_ms: Utc::now().timestamp_millis(),
                ..Default::default()
            };
            if existing || defaults.is_empty() {
                state.complete();
            }
            state.save(&marker)?;
            Ok(state)
        };
        match prepare() {
            Ok(mut state) => {
                // An old completed marker protects all user choices. Report an
                // invalid on-disk default without reopening automatic install.
                if state.completed {
                    for id in defaults {
                        if let Some(reason) = self.blocked_install(id).unwrap_or_else(Some) {
                            state.failed_plugins.insert(id.clone(), reason);
                        }
                    }
                    if !state.failed_plugins.is_empty() {
                        // This is a repair of existing packages, not a replay of
                        // the historical defaults from the completed marker.
                        state.requested_plugins = state.failed_plugins.keys().cloned().collect();
                        state.installed_plugins.clear();
                    }
                    state.complete();
                }
                if state.status == BootstrapStatus::Running {
                    *configured = defaults.to_vec();
                }
                *current = state;
            }
            Err(err) => current.fail_marker(err),
        }
        (current.clone(), current.status == BootstrapStatus::Running)
    }

    fn claim_retry(&self) -> (BootstrapState, bool) {
        let mut current = self.bootstrap_state.write().expect("bootstrap state");
        let configured = self.default_plugins_spec.read().expect("default plugins");
        if current.status != BootstrapStatus::Failed
            || current.completed
            || configured.is_empty()
            || self.external_plugins_disabled()
        {
            return (current.clone(), false);
        }
        current.failed_plugins.clear();
        current.status = BootstrapStatus::Running;
        current.updated_at_ms = Utc::now().timestamp_millis();
        if let Err(err) = current.save(&self.marker_path()) {
            current.fail_marker(err);
        }
        (current.clone(), current.status == BootstrapStatus::Running)
    }

    fn start_claimed(self: &Arc<Self>, (state, claimed): (BootstrapState, bool)) -> BootstrapState {
        if claimed {
            let pm = Arc::clone(self);
            let snapshot = state.clone();
            tokio::spawn(async move {
                pm.run_bootstrap_install(snapshot).await;
            });
        }
        state
    }

    pub fn start_default_plugins(
        self: &Arc<Self>,
        defaults: &[String],
        seed: Option<&Path>,
        skip: bool,
    ) -> BootstrapState {
        self.start_claimed(self.begin_bootstrap(defaults, seed, skip))
    }

    pub fn start_bootstrap_retry(self: &Arc<Self>) -> BootstrapState {
        self.start_claimed(self.claim_retry())
    }

    pub async fn provision_default_plugins(
        self: &Arc<Self>,
        defaults: &[String],
        seed: Option<&Path>,
        skip: bool,
    ) -> BootstrapState {
        let (state, claimed) = self.begin_bootstrap(defaults, seed, skip);
        if claimed {
            self.run_bootstrap_install(state).await
        } else {
            state
        }
    }

    pub async fn retry_first_boot(self: &Arc<Self>) -> BootstrapState {
        let (state, claimed) = self.claim_retry();
        if claimed {
            self.run_bootstrap_install(state).await
        } else {
            state
        }
    }

    async fn record_progress(&self, state: &mut BootstrapState) -> bool {
        state.updated_at_ms = Utc::now().timestamp_millis();
        let saved = match state.save(&self.marker_path()) {
            Ok(()) => true,
            Err(err) => {
                state.fail_marker(err);
                false
            }
        };
        *self.bootstrap_state.write().expect("bootstrap state") = state.clone();
        if let Ok(payload) = serde_json::to_value(&*state) {
            let env = EventEnvelope::new(
                TOPIC_HOST_BOOTSTRAP_PROGRESS,
                "host",
                &PrincipalContext::system(),
                payload,
            );
            let _ = self.kernel.events().publish(env).await;
        }
        saved
    }

    async fn run_bootstrap_install(self: &Arc<Self>, mut state: BootstrapState) -> BootstrapState {
        let seed = self
            .seed_plugins_dir
            .read()
            .expect("seed directory")
            .clone();
        let mut catalog = None;
        for id in state.requested_plugins.clone() {
            // A user may already have removed or disabled a successful step.
            if state.installed_plugins.contains(&id) {
                continue;
            }
            state.current_plugin = Some(id.clone());
            if !self.record_progress(&mut state).await {
                return state;
            }
            match self
                .install_default(&id, seed.as_deref(), &mut catalog)
                .await
            {
                Ok(()) => state.installed_plugins.push(id),
                Err(err) => {
                    tracing::warn!(plugin=%id,error=%err,"first-boot default plugin install failed");
                    state.failed_plugins.insert(id, err);
                }
            }
            if !self.record_progress(&mut state).await {
                return state;
            }
        }
        state.complete();
        self.record_progress(&mut state).await;
        state
    }
}

#[cfg(test)]
mod tests;
