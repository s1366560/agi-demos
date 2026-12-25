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
const MAX_LOG_ENTRY_BYTES: usize = 16 * 1024;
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

struct LogStoreInner {
    entries: Vec<(PluginLogEntry, usize)>,
    needs_rewrite: bool,
}

/// Thread-safe JSONL operation log backed by `<profile_dir>/plugin-hub.log`.
pub struct PluginLogStore {
    path: PathBuf,
    max_entries: usize,
    max_file_bytes: usize,
    inner: RwLock<LogStoreInner>,
}

fn serialize_log_line(entry: &PluginLogEntry) -> Option<String> {
    serde_json::to_string(entry).ok()
}

fn serialized_line_bytes(line: &str) -> usize {
    line.len().saturating_add(1)
}

/// Ensure a single serialized JSONL record strictly fits within `max_entry_bytes`
/// (including trailing newline), summarizing oversized `details` and shrinking
/// `message` if needed, or rejecting the entry if even minimal metadata exceeds the cap.
fn bound_serialized_entry(
    mut entry: PluginLogEntry,
    max_entry_bytes: usize,
) -> Option<(PluginLogEntry, String)> {
    if let Some(line) = serialize_log_line(&entry) {
        if serialized_line_bytes(&line) <= max_entry_bytes {
            return Some((entry, line));
        }
    }

    // 1. Replace oversized structured details (e.g. wide arrays/objects) with a compact marker.
    entry.details = serde_json::json!({ "truncated": true });
    if let Some(line) = serialize_log_line(&entry) {
        if serialized_line_bytes(&line) <= max_entry_bytes {
            return Some((entry, line));
        }
    }

    // 2. Under tight byte budgets, drop details and shrink message so serialized bytes fit strictly.
    entry.details = Value::Null;
    let original_msg = std::mem::take(&mut entry.message);
    let empty_line = serialize_log_line(&entry)?;
    let overhead = serialized_line_bytes(&empty_line);
    if overhead > max_entry_bytes {
        return None;
    }
    let mut budget = max_entry_bytes - overhead;
    loop {
        entry.message = crate::log_redact::sanitize_and_bound_line(&original_msg, budget)
            .trim_end_matches('\n')
            .to_owned();
        if let Some(line) = serialize_log_line(&entry) {
            if serialized_line_bytes(&line) <= max_entry_bytes {
                return Some((entry, line));
            }
        }
        if budget == 0 {
            return None;
        }
        budget /= 2;
    }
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
    while !entries.is_empty() && total_bytes > max_file_bytes {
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
        let max_entries = max_entries.max(1);
        let max_file_bytes = max_file_bytes.max(1);
        let mut loaded = Vec::new();
        let mut needs_rewrite = false;
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if raw.len() > max_file_bytes {
                needs_rewrite = true;
            }
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(entry) = serde_json::from_str::<PluginLogEntry>(trimmed) {
                    let bytes = serialized_line_bytes(trimmed);
                    loaded.push((entry, bytes));
                } else {
                    needs_rewrite = true;
                }
            }
        }
        if trim_to_bounds(&mut loaded, max_entries, max_file_bytes) {
            needs_rewrite = true;
        }
        Self {
            path,
            max_entries,
            max_file_bytes,
            inner: RwLock::new(LogStoreInner {
                entries: loaded,
                needs_rewrite,
            }),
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
        let entry_cap = self.max_file_bytes.min(MAX_LOG_ENTRY_BYTES);
        let Some((entry, serialized)) = bound_serialized_entry(entry, entry_cap) else {
            return;
        };
        let line_bytes = serialized_line_bytes(&serialized);
        let snapshot_to_rewrite = {
            let Ok(mut guard) = self.inner.write() else {
                return;
            };
            guard.entries.push((entry, line_bytes));
            let trimmed = trim_to_bounds(&mut guard.entries, self.max_entries, self.max_file_bytes);
            if trimmed || guard.needs_rewrite {
                guard.needs_rewrite = false;
                Some(
                    guard
                        .entries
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
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        guard
            .entries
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
        if let Ok(mut guard) = self.inner.write() {
            guard.entries.clear();
            guard.needs_rewrite = false;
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

    #[test]
    fn single_oversized_entry_is_bounded_or_rejected_within_max_file_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugin-hub.log");
        let cap = 512usize;
        let store = PluginLogStore::open_with_limits(path.clone(), 50, cap);

        // Wide details array whose serialized JSON alone exceeds `cap`.
        let wide_items: Vec<Value> = (0..120)
            .map(|idx| json!({ "idx": idx, "status": "ok", "note": "ordinary_entry_value" }))
            .collect();
        store.record(
            "info",
            "lifecycle",
            Some("acme.demo"),
            Some("task-wide"),
            "wide operational summary",
            json!({ "items": wide_items }),
        );

        let file_len = std::fs::metadata(&path).unwrap().len() as usize;
        assert!(
            file_len <= cap,
            "single oversized entry exceeded byte cap: {file_len} > {cap}"
        );
        let entries = store.query(&PluginLogQuery::default());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].details["truncated"], true);

        // Even a single entry with both huge message and wide details stays <= cap.
        store.record(
            "warn",
            "lifecycle",
            Some("acme.demo"),
            None,
            "m".repeat(1_800),
            json!({ "items": (0..200).collect::<Vec<_>>() }),
        );
        let file_len_after = std::fs::metadata(&path).unwrap().len() as usize;
        assert!(
            file_len_after <= cap,
            "oversized message + details exceeded byte cap: {file_len_after} > {cap}"
        );

        // When cap is smaller than even minimal metadata overhead, entry is rejected cleanly.
        let tiny_path = dir.path().join("tiny.log");
        let tiny = PluginLogStore::open_with_limits(tiny_path.clone(), 10, 32);
        tiny.record(
            "info",
            "lifecycle",
            Some("acme.demo"),
            None,
            "cannot fit",
            json!({}),
        );
        assert!(tiny.query(&PluginLogQuery::default()).is_empty());
        assert!(!tiny_path.exists());
    }
}
