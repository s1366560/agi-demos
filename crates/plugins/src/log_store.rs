//! Structured JSONL operation log store, `installed-versions.json` ledger, and
//! in-memory `PendingRestart` tracker (inspired by `dsh-plugin-hub`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_LOG_ENTRIES: usize = 2_000;
const MAX_LOG_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_LOG_MESSAGE_BYTES: usize = 2_048;
const MAX_LOG_DETAIL_STRING_BYTES: usize = 1_024;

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
    max_entries: usize,
    max_file_bytes: usize,
    entries: RwLock<Vec<(PluginLogEntry, usize)>>,
}

fn serialize_log_line(entry: &PluginLogEntry) -> Option<String> {
    serde_json::to_string(entry).ok()
}

fn trim_to_bounds(
    entries: &mut Vec<(PluginLogEntry, usize)>,
    max_entries: usize,
    max_file_bytes: usize,
) -> bool {
    let mut trimmed = false;
    if entries.len() > max_entries {
        let drain = entries.len() - max_entries;
        entries.drain(..drain);
        trimmed = true;
    }
    let mut total_bytes: usize = entries.iter().map(|(_, len)| *len).sum();
    while entries.len() > 1 && total_bytes > max_file_bytes {
        let (_, removed_bytes) = entries.remove(0);
        total_bytes = total_bytes.saturating_sub(removed_bytes);
        trimmed = true;
    }
    trimmed
}

#[cfg(unix)]
fn restrict_log_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_log_permissions(_path: &Path) {}

impl PluginLogStore {
    pub fn open(path: PathBuf) -> Self {
        Self::open_with_limits(path, MAX_LOG_ENTRIES, MAX_LOG_FILE_BYTES)
    }

    fn open_with_limits(path: PathBuf, max_entries: usize, max_file_bytes: usize) -> Self {
        let mut loaded = Vec::new();
        if let Ok(raw) = std::fs::read_to_string(&path) {
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(entry) = serde_json::from_str::<PluginLogEntry>(trimmed) {
                    let bytes = trimmed.len().saturating_add(1);
                    loaded.push((entry, bytes));
                }
            }
        }
        trim_to_bounds(&mut loaded, max_entries.max(1), max_file_bytes.max(1));
        Self {
            path,
            max_entries: max_entries.max(1),
            max_file_bytes: max_file_bytes.max(1),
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
        let raw_message = message.into();
        let entry = PluginLogEntry {
            timestamp_ms: Utc::now().timestamp_millis(),
            level: level.to_string(),
            category: category.to_string(),
            plugin_id: plugin_id.map(str::to_string),
            task_id: task_id.map(str::to_string),
            message: crate::log_redact::sanitize_and_bound_line(
                &raw_message,
                MAX_LOG_MESSAGE_BYTES,
            )
            .trim_end_matches('\n')
            .to_owned(),
            details: crate::log_redact::redact_json_value(&details, MAX_LOG_DETAIL_STRING_BYTES),
        };
        let Some(serialized) = serialize_log_line(&entry) else {
            return;
        };
        let line_bytes = serialized.len().saturating_add(1);
        let snapshot_to_rewrite = {
            let Ok(mut guard) = self.entries.write() else {
                return;
            };
            guard.push((entry, line_bytes));
            if trim_to_bounds(&mut guard, self.max_entries, self.max_file_bytes) {
                Some(
                    guard
                        .iter()
                        .map(|(item, _)| item.clone())
                        .collect::<Vec<_>>(),
                )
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
                if let Some(line) = serialize_log_line(item) {
                    buf.push_str(&line);
                    buf.push('\n');
                }
            }
            if crate::agipkg::write_atomic(&self.path, buf.as_bytes()).is_ok() {
                restrict_log_permissions(&self.path);
            }
        } else {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            {
                let _ = writeln!(f, "{serialized}");
                restrict_log_permissions(&self.path);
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
            .map(|(entry, _)| entry)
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
        if crate::agipkg::write_atomic(&self.path, b"").is_ok() {
            restrict_log_permissions(&self.path);
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn record_redacts_secrets_bounds_messages_and_persists_safely() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugin-hub.log");
        let store = PluginLogStore::open(path.clone());

        let long_msg = format!(
            "install failed Authorization: Bearer synthetic_tok_987654321 \
             url=https://user:pw_secret_42@registry.local/pkg\nforged_line {}",
            "x".repeat(3_000)
        );
        store.record(
            "warn",
            "install",
            Some("acme.demo"),
            Some("task-1"),
            long_msg,
            json!({
                "api_key": "as_sk_synthetic_secret_1",
                "error": "dial postgres://u:db_pw_77@db.local/app failed",
                "usage": { "prompt_tokens": 120 }
            }),
        );

        let entries = store.query(&PluginLogQuery::default());
        assert_eq!(entries.len(), 1);
        let item = &entries[0];
        assert!(!item.message.contains("synthetic_tok_987654321"));
        assert!(!item.message.contains("pw_secret_42"));
        assert!(!item.message.contains('\n'));
        assert!(item.message.len() <= MAX_LOG_MESSAGE_BYTES);
        assert_eq!(item.details["api_key"], "[REDACTED]");
        assert!(!item.details["error"].as_str().unwrap().contains("db_pw_77"));
        assert_eq!(item.details["usage"]["prompt_tokens"], 120);

        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(!on_disk.contains("synthetic_tok_987654321"));
        assert!(!on_disk.contains("pw_secret_42"));
        assert!(!on_disk.contains("as_sk_synthetic_secret_1"));
        assert!(!on_disk.contains("db_pw_77"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn enforces_both_entry_count_and_total_byte_caps_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugin-hub.log");
        let store = PluginLogStore::open_with_limits(path.clone(), 50, 700);

        for idx in 0..20 {
            store.record(
                "info",
                "lifecycle",
                Some("acme.demo"),
                None,
                format!("event-{idx:02} {}", "m".repeat(80)),
                json!({ "seq": idx }),
            );
        }

        let file_len = std::fs::metadata(&path).unwrap().len() as usize;
        assert!(
            file_len <= 700,
            "persisted log exceeded byte cap: {file_len} > 700"
        );
        let reloaded = PluginLogStore::open_with_limits(path, 50, 700);
        let entries = reloaded.query(&PluginLogQuery::default());
        assert!(!entries.is_empty());
        assert!(entries.len() < 20);
        assert_eq!(entries[0].details["seq"], 19);
    }
}
