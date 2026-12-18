//! Structured JSONL operation log store, `installed-versions.json` ledger, and
//! in-memory `PendingRestart` tracker (inspired by `dsh-plugin-hub`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_LOG_ENTRIES: usize = 2_000;

/// Single structured JSONL operation log entry persisted in `plugin-hub.log`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginLogEntry {
    pub timestamp_ms: i64,
    pub level: String,
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub message: String,
    #[serde(default)]
    pub details: Value,
}

/// Filter parameters for querying `plugin-hub.log`.
#[derive(Debug, Clone, Default)]
pub struct PluginLogQuery {
    pub category: Option<String>,
    pub level: Option<String>,
    pub plugin_id: Option<String>,
    pub limit: usize,
}

/// Thread-safe JSONL operation log backed by `<profile_dir>/plugin-hub.log`.
pub struct PluginLogStore {
    path: PathBuf,
    entries: RwLock<Vec<PluginLogEntry>>,
}

impl PluginLogStore {
    pub fn open(path: PathBuf) -> Self {
        let mut loaded = Vec::new();
        if let Ok(raw) = std::fs::read_to_string(&path) {
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(entry) = serde_json::from_str::<PluginLogEntry>(trimmed) {
                    loaded.push(entry);
                }
            }
        }
        if loaded.len() > MAX_LOG_ENTRIES {
            let drain = loaded.len() - MAX_LOG_ENTRIES;
            loaded.drain(..drain);
        }
        Self {
            path,
            entries: RwLock::new(loaded),
        }
    }

    pub fn record(
        &self,
        level: &str,
        category: &str,
        plugin_id: Option<&str>,
        task_id: Option<&str>,
        message: impl Into<String>,
        details: Value,
    ) {
        let entry = PluginLogEntry {
            timestamp_ms: Utc::now().timestamp_millis(),
            level: level.to_string(),
            category: category.to_string(),
            plugin_id: plugin_id.map(str::to_string),
            task_id: task_id.map(str::to_string),
            message: message.into(),
            details,
        };
        let snapshot_to_rewrite = {
            let Ok(mut guard) = self.entries.write() else {
                return;
            };
            guard.push(entry.clone());
            if guard.len() > MAX_LOG_ENTRIES {
                let drain = guard.len() - MAX_LOG_ENTRIES;
                guard.drain(..drain);
                Some(guard.clone())
            } else {
                None
            }
        };

        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Some(all) = snapshot_to_rewrite {
            let mut buf = String::new();
            for item in &all {
                if let Ok(line) = serde_json::to_string(item) {
                    buf.push_str(&line);
                    buf.push('\n');
                }
            }
            let _ = std::fs::write(&self.path, buf);
        } else if let Ok(line) = serde_json::to_string(&entry) {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            {
                let _ = writeln!(f, "{line}");
            }
        }
    }

    pub fn query(&self, filter: &PluginLogQuery) -> Vec<PluginLogEntry> {
        let limit = if filter.limit == 0 {
            100
        } else {
            filter.limit.clamp(1, 500)
        };
        let Ok(guard) = self.entries.read() else {
            return Vec::new();
        };
        guard
            .iter()
            .rev()
            .filter(|e| {
                filter
                    .category
                    .as_deref()
                    .is_none_or(|c| e.category.eq_ignore_ascii_case(c))
            })
            .filter(|e| {
                filter
                    .level
                    .as_deref()
                    .is_none_or(|l| e.level.eq_ignore_ascii_case(l))
            })
            .filter(|e| {
                filter
                    .plugin_id
                    .as_deref()
                    .is_none_or(|p| e.plugin_id.as_deref() == Some(p))
            })
            .take(limit)
            .cloned()
            .collect()
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.entries.write() {
            guard.clear();
        }
        let _ = std::fs::write(&self.path, "");
    }
}

/// Persistent version & provenance record stored in `installed-versions.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledVersionRecord {
    pub plugin_id: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    pub source: String,
    pub installed_at_ms: i64,
    pub updated_at_ms: i64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_trust: Option<crate::agipkg::PackageTrust>,
}

/// The default remains in packages for compatibility with existing readers.
/// A preceding release is addressable only by an existing binding or rollback.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParallelRelease {
    pub installation: String,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<InstalledVersionRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unavailable_optional: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InstalledVersionsLedger {
    #[serde(default)]
    pub packages: BTreeMap<String, InstalledVersionRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parallel: BTreeMap<String, ParallelRelease>,
}

impl InstalledVersionsLedger {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create dir: {e}"))?;
        }
        let raw = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::agipkg::write_atomic(path, raw.as_bytes())
    }
}

/// Pure in-memory restart/reload notification item (resets cleanly on host boot).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRestartItem {
    pub plugin_id: String,
    pub reason: String,
    pub needs_restart: bool,
    pub needs_reload: bool,
    pub recorded_at_ms: i64,
}
