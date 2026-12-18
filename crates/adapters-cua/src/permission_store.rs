//! Durable per-application consent store and system-input policy (mirroring DSH `permission-store.ts`).
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use agistack_cua_contracts::{
    CuaApplicationDecision, CuaApplicationGrantDto, CuaApplicationStateDto, CuaSystemInputConfigDto,
};
use serde::{Deserialize, Serialize};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Access check outcome before dispatching a CUA operation for an application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CuaAccessOutcome {
    Allowed,
    Denied,
    NeedsConsent,
}

/// Consent choice recorded by a user or unattended harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CuaConsentChoice {
    AlwaysAllow,
    SessionOnly,
    AlwaysDeny,
    DenyOnce,
}

/// Application identity metadata supplied at selection time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CuaAppDescriptor {
    pub id: String,
    pub app_name: String,
    pub executable_path: Option<String>,
    pub icon_target: Option<String>,
    /// Provider-qualified attributes for connected-component matching (excluding reserved `cua.id`).
    pub attributes: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedGrantRecord {
    id: String,
    app_name: String,
    executable_path: Option<String>,
    icon_target: Option<String>,
    decision: CuaApplicationDecision,
    #[serde(default)]
    attributes: BTreeMap<String, Vec<String>>,
    updated_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedStoreFile {
    #[serde(default = "default_system_input_blocked")]
    system_input_blocked: bool,
    #[serde(default)]
    records: BTreeMap<String, PersistedGrantRecord>,
}

fn default_system_input_blocked() -> bool {
    true
}

impl Default for PersistedStoreFile {
    fn default() -> Self {
        Self {
            system_input_blocked: true,
            records: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Default)]
struct StoreInner {
    persisted: PersistedStoreFile,
    /// Session-only grants: session_id -> set of app IDs (never persisted to disk).
    session_grants: BTreeMap<String, BTreeSet<String>>,
    /// Session refusals (cleared on retry_approval or session reset).
    session_refusals: BTreeMap<String, BTreeSet<String>>,
}

/// Thread-safe, atomic-JSON durable permission store for Computer Use.
pub struct CuaPermissionStore {
    path: Option<PathBuf>,
    system_input_locked: bool,
    inner: Mutex<StoreInner>,
}

impl CuaPermissionStore {
    /// Open a durable permission store backed by `path` (creating parent dirs on write).
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let persisted = load_file(&path).unwrap_or_default();
        Self {
            path: Some(path),
            system_input_locked: false,
            inner: Mutex::new(StoreInner {
                persisted,
                ..Default::default()
            }),
        }
    }

    /// Create an in-memory store (reports `persistence_available: false`).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            system_input_locked: false,
            inner: Mutex::new(StoreInner::default()),
        }
    }

    #[must_use]
    pub fn with_system_input_locked(mut self, locked: bool) -> Self {
        self.system_input_locked = locked;
        self
    }

    pub fn persistence_available(&self) -> bool {
        self.path.is_some()
    }

    pub fn system_input_config(&self) -> CuaSystemInputConfigDto {
        let guard = self.inner.lock().expect("permission store lock");
        CuaSystemInputConfigDto {
            blocked: guard.persisted.system_input_blocked,
            writable: !self.system_input_locked,
            supported: true,
        }
    }

    pub fn system_input_blocked(&self) -> bool {
        let guard = self.inner.lock().expect("permission store lock");
        guard.persisted.system_input_blocked
    }

    pub fn set_system_input_blocked(
        &self,
        blocked: bool,
    ) -> Result<CuaSystemInputConfigDto, String> {
        if self.system_input_locked {
            return Err(
                "system_input_blocked is read-only under the active provider policy".into(),
            );
        }
        let mut guard = self.inner.lock().expect("permission store lock");
        let mut updated = guard.persisted.clone();
        updated.system_input_blocked = blocked;
        self.flush_locked(&updated)?;
        guard.persisted = updated;
        Ok(CuaSystemInputConfigDto {
            blocked,
            writable: true,
            supported: true,
        })
    }

    /// Check authorization precedence matching DSH:
    /// saved denial -> saved grant -> session refusal -> session grant -> NeedsConsent.
    pub fn check_access(
        &self,
        session_id: &str,
        app_id: &str,
        attributes: &BTreeMap<String, Vec<String>>,
    ) -> CuaAccessOutcome {
        let guard = self.inner.lock().expect("permission store lock");
        let matched = find_connected_records(&guard.persisted.records, app_id, attributes);
        if matched
            .iter()
            .any(|r| r.decision == CuaApplicationDecision::AlwaysDeny)
        {
            return CuaAccessOutcome::Denied;
        }
        if matched
            .iter()
            .any(|r| r.decision == CuaApplicationDecision::AlwaysAllow)
        {
            return CuaAccessOutcome::Allowed;
        }
        if guard
            .session_refusals
            .get(session_id)
            .is_some_and(|set| set.contains(app_id))
        {
            return CuaAccessOutcome::Denied;
        }
        if guard
            .session_grants
            .get(session_id)
            .is_some_and(|set| set.contains(app_id))
        {
            return CuaAccessOutcome::Allowed;
        }
        CuaAccessOutcome::NeedsConsent
    }

    /// Record a consent decision for an application.
    pub fn record_decision(
        &self,
        session_id: &str,
        app: &CuaAppDescriptor,
        choice: CuaConsentChoice,
    ) -> Result<(), String> {
        let mut guard = self.inner.lock().expect("permission store lock");
        match choice {
            CuaConsentChoice::DenyOnce => Ok(()),
            CuaConsentChoice::SessionOnly => {
                guard
                    .session_refusals
                    .entry(session_id.to_string())
                    .or_default()
                    .remove(&app.id);
                guard
                    .session_grants
                    .entry(session_id.to_string())
                    .or_default()
                    .insert(app.id.clone());
                Ok(())
            }
            CuaConsentChoice::AlwaysAllow | CuaConsentChoice::AlwaysDeny => {
                let decision = if choice == CuaConsentChoice::AlwaysAllow {
                    CuaApplicationDecision::AlwaysAllow
                } else {
                    CuaApplicationDecision::AlwaysDeny
                };
                let mut sanitized_attrs = app.attributes.clone();
                sanitized_attrs.remove("cua.id");
                let record = PersistedGrantRecord {
                    id: app.id.clone(),
                    app_name: app.app_name.clone(),
                    executable_path: app.executable_path.clone(),
                    icon_target: app.icon_target.clone(),
                    decision,
                    attributes: sanitized_attrs,
                    updated_at_ms: now_ms(),
                };
                let mut updated = guard.persisted.clone();
                updated.records.insert(app.id.clone(), record);
                self.flush_locked(&updated)?;
                guard.persisted = updated;
                for grants in guard.session_grants.values_mut() {
                    grants.remove(&app.id);
                }
                Ok(())
            }
        }
    }

    /// List persisted grants and refusals (session-only grants are intentionally omitted).
    pub fn application_state(&self) -> CuaApplicationStateDto {
        let guard = self.inner.lock().expect("permission store lock");
        let mut grants = Vec::new();
        let mut refusals = Vec::new();
        for rec in guard.persisted.records.values() {
            let dto = CuaApplicationGrantDto {
                id: rec.id.clone(),
                app_name: rec.app_name.clone(),
                executable_path: rec.executable_path.clone(),
                icon_target: rec.icon_target.clone(),
                decision: rec.decision,
                updated_at_ms: rec.updated_at_ms,
            };
            match rec.decision {
                CuaApplicationDecision::AlwaysAllow => grants.push(dto),
                CuaApplicationDecision::AlwaysDeny => refusals.push(dto),
            }
        }
        grants.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms).then(a.id.cmp(&b.id)));
        refusals.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms).then(a.id.cmp(&b.id)));
        CuaApplicationStateDto {
            grants,
            refusals,
            persistence_available: self.persistence_available(),
        }
    }

    /// Remove saved always-allow consent (and connected attribute records) without interrupting active sessions.
    pub fn revoke(&self, app_id: &str) -> Result<bool, String> {
        let mut guard = self.inner.lock().expect("permission store lock");
        let keys = connected_keys_for_id(&guard.persisted.records, app_id);
        let mut updated = guard.persisted.clone();
        updated.records.retain(|key, rec| {
            rec.decision != CuaApplicationDecision::AlwaysAllow || !keys.contains(key)
        });
        let mut removed = updated.records.len() != guard.persisted.records.len();
        if removed {
            self.flush_locked(&updated)?;
            guard.persisted = updated;
        }
        for grants in guard.session_grants.values_mut() {
            let before = grants.len();
            grants.retain(|key| !keys.contains(key));
            removed |= before != grants.len();
        }
        Ok(removed)
    }

    /// Clear saved always-deny decisions and session refusals so future selections prompt again.
    pub fn retry_approval(&self, app_id: &str) -> Result<bool, String> {
        let mut guard = self.inner.lock().expect("permission store lock");
        let keys = connected_keys_for_id(&guard.persisted.records, app_id);
        let mut updated = guard.persisted.clone();
        updated.records.retain(|key, rec| {
            rec.decision != CuaApplicationDecision::AlwaysDeny || !keys.contains(key)
        });
        let mut removed = updated.records.len() != guard.persisted.records.len();
        if removed {
            self.flush_locked(&updated)?;
            guard.persisted = updated;
        }
        for set in guard.session_refusals.values_mut() {
            let before = set.len();
            set.retain(|key| !keys.contains(key));
            removed |= before != set.len();
        }
        Ok(removed)
    }

    /// Clear session-only grants and refusals for a disposed session.
    pub fn clear_session(&self, session_id: &str) {
        let mut guard = self.inner.lock().expect("permission store lock");
        guard.session_grants.remove(session_id);
        guard.session_refusals.remove(session_id);
    }

    fn flush_locked(&self, persisted: &PersistedStoreFile) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create permission store dir: {e}"))?;
        }
        let body = serde_json::to_vec_pretty(persisted)
            .map_err(|e| format!("failed to serialize permission store: {e}"))?;
        let mut suffix = [0; 16];
        getrandom::getrandom(&mut suffix).map_err(|e| format!("permission store nonce: {e}"))?;
        let tmp = path.with_extension(format!("{:032x}.tmp", u128::from_le_bytes(suffix)));
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&tmp)
            .map_err(|e| format!("failed to create permission store tmp file: {e}"))?;
        let result = file.write_all(&body).and_then(|()| file.sync_all());
        drop(file);
        if let Err(e) = result.and_then(|()| std::fs::rename(&tmp, path)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "failed to atomically replace permission store: {e}"
            ));
        }
        Ok(())
    }
}

fn load_file(path: &Path) -> Option<PersistedStoreFile> {
    let raw = std::fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn shares_attribute(a: &BTreeMap<String, Vec<String>>, b: &BTreeMap<String, Vec<String>>) -> bool {
    a.iter().any(|(k, vals)| {
        k != "cua.id"
            && b.get(k)
                .is_some_and(|other| vals.iter().any(|v| other.contains(v)))
    })
}

fn find_connected_records<'a>(
    records: &'a BTreeMap<String, PersistedGrantRecord>,
    app_id: &str,
    attributes: &BTreeMap<String, Vec<String>>,
) -> Vec<&'a PersistedGrantRecord> {
    records
        .values()
        .filter(|rec| rec.id == app_id || shares_attribute(&rec.attributes, attributes))
        .collect()
}

fn connected_keys_for_id(
    records: &BTreeMap<String, PersistedGrantRecord>,
    app_id: &str,
) -> Vec<String> {
    let mut keys = BTreeSet::new();
    if let Some(root) = records.get(app_id) {
        keys.insert(root.id.clone());
        for rec in records.values() {
            if shares_attribute(&root.attributes, &rec.attributes) {
                keys.insert(rec.id.clone());
            }
        }
    } else {
        keys.insert(app_id.to_string());
    }
    keys.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_app(id: &str, name: &str) -> CuaAppDescriptor {
        CuaAppDescriptor {
            id: id.into(),
            app_name: name.into(),
            executable_path: Some(format!("/Applications/{name}.app")),
            icon_target: Some(format!("/Applications/{name}.app")),
            attributes: BTreeMap::new(),
        }
    }

    #[test]
    fn persistence_errors_do_not_change_authorization() {
        let dir =
            std::env::temp_dir().join(format!("cua-failure-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("state.json");
        let store = CuaPermissionStore::open(&path);
        let app = sample_app("com.example.App", "Test");
        store
            .record_decision("s", &app, CuaConsentChoice::AlwaysDeny)
            .unwrap();
        // Force a failed atomic replace, even as a privileged test user.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(store.set_system_input_blocked(false).is_err());
        assert!(store.system_input_blocked());
        assert!(store.retry_approval(&app.id).is_err());
        assert!(store
            .record_decision("s", &app, CuaConsentChoice::AlwaysAllow)
            .is_err());
        assert_eq!(
            store.check_access("s", &app.id, &BTreeMap::new()),
            CuaAccessOutcome::Denied
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn durable_decision_supersedes_old_session_grants() {
        let store = CuaPermissionStore::in_memory();
        let app = sample_app("com.example.App", "Test");
        for choice in [CuaConsentChoice::SessionOnly, CuaConsentChoice::AlwaysAllow] {
            store.record_decision("s", &app, choice).unwrap();
        }
        assert!(store.revoke(&app.id).unwrap());
        assert_eq!(
            store.check_access("s", &app.id, &BTreeMap::new()),
            CuaAccessOutcome::NeedsConsent
        );
    }

    #[test]
    fn durable_grants_refusals_and_session_isolation() {
        let dir = std::env::temp_dir().join(format!("cua-perm-test-{}", now_ms()));
        let path = dir.join("cua_permissions.json");
        let store = CuaPermissionStore::open(&path);

        assert!(store.system_input_blocked());
        assert_eq!(
            store.check_access("s1", "com.apple.TextEdit", &BTreeMap::new()),
            CuaAccessOutcome::NeedsConsent
        );

        // Session-only grant is invisible to other sessions and omitted from saved state.
        store
            .record_decision(
                "s1",
                &sample_app("com.apple.TextEdit", "TextEdit"),
                CuaConsentChoice::SessionOnly,
            )
            .unwrap();
        assert_eq!(
            store.check_access("s1", "com.apple.TextEdit", &BTreeMap::new()),
            CuaAccessOutcome::Allowed
        );
        assert_eq!(
            store.check_access("s2", "com.apple.TextEdit", &BTreeMap::new()),
            CuaAccessOutcome::NeedsConsent
        );
        assert!(store.application_state().grants.is_empty());

        // Always allow persists across reopen and can be revoked.
        store
            .record_decision(
                "s1",
                &sample_app("com.apple.Notes", "Notes"),
                CuaConsentChoice::AlwaysAllow,
            )
            .unwrap();
        store
            .record_decision(
                "s1",
                &sample_app("com.apple.Mail", "Mail"),
                CuaConsentChoice::AlwaysDeny,
            )
            .unwrap();
        store.set_system_input_blocked(false).unwrap();

        let reopened = CuaPermissionStore::open(&path);
        assert!(!reopened.system_input_blocked());
        assert_eq!(
            reopened.check_access("s2", "com.apple.Notes", &BTreeMap::new()),
            CuaAccessOutcome::Allowed
        );
        assert_eq!(
            reopened.check_access("s2", "com.apple.Mail", &BTreeMap::new()),
            CuaAccessOutcome::Denied
        );
        let state = reopened.application_state();
        assert_eq!(state.grants.len(), 1);
        assert_eq!(state.refusals.len(), 1);
        assert!(state.persistence_available);

        assert!(reopened.revoke("com.apple.Notes").unwrap());
        assert_eq!(
            reopened.check_access("s2", "com.apple.Notes", &BTreeMap::new()),
            CuaAccessOutcome::NeedsConsent
        );
        assert!(reopened.retry_approval("com.apple.Mail").unwrap());
        assert_eq!(
            reopened.check_access("s2", "com.apple.Mail", &BTreeMap::new()),
            CuaAccessOutcome::NeedsConsent
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
