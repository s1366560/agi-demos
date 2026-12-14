//! Shared session metadata encoding and one-time legacy ownership reconciliation.
use agistack_core::agent::session::SessionVisibility;
use serde_json::{json, Value};
use std::collections::HashMap;
use uuid::Uuid;

pub fn encode(v: &SessionVisibility) -> String {
    if v.is_public() {
        return String::new();
    }
    serde_json::to_string(v).expect("visibility contains only strings")
}

pub fn decode(raw: &str) -> SessionVisibility {
    if raw.is_empty() {
        return SessionVisibility::Tenant;
    }
    match serde_json::from_str(raw) {
        Ok(v @ SessionVisibility::PluginPrivate { .. }) => v,
        _ => SessionVisibility::LegacyUnresolved,
    }
}

pub const HISTORY: &str = "SELECT tenant,owner,body FROM plugin_journal_state WHERE plugin_id='agistack.bot'
 UNION ALL SELECT tenant,owner,body FROM plugin_journal_entries WHERE plugin_id='agistack.bot' AND category IN ('summary','closed')";

#[derive(Default)]
pub struct LegacySessions {
    owners: HashMap<(String, String), SessionVisibility>,
}

impl LegacySessions {
    pub fn observe(&mut self, tenant: &str, owner: &str, body: &str) {
        let Ok(row) = serde_json::from_str::<Value>(body) else {
            return;
        };
        if tenant.trim().is_empty() || owner.trim().is_empty() {
            return;
        }
        if let Some(jobs) = row["jobs"].as_object() {
            for job in jobs.values() {
                self.observe_task(tenant, owner, &job["task"]);
            }
        } else {
            self.observe_task(tenant, owner, row.get("task").unwrap_or(&row));
        }
    }

    fn observe_task(&mut self, tenant: &str, owner: &str, task: &Value) {
        let (Some(id), Some(target)) = (task["task_id"].as_str(), task["target"].as_str()) else {
            return;
        };
        if !target.starts_with("agent:") || id.is_empty() {
            return;
        }
        let name = json!([tenant, owner, id, target]);
        let key = format!(
            "delegated-v1-{}",
            Uuid::new_v5(&Uuid::NAMESPACE_OID, name.to_string().as_bytes())
        );
        let visibility = SessionVisibility::PluginPrivate {
            plugin_id: "agistack.bot-agent-bridge".into(),
            user_id: owner.into(),
        };
        self.owners
            .entry((tenant.to_string(), key))
            .and_modify(|v| {
                if *v != visibility {
                    *v = SessionVisibility::LegacyUnresolved;
                }
            })
            .or_insert(visibility);
    }

    pub fn resolve(&self, tenant: &str, sid: &str) -> SessionVisibility {
        let Some(suffix) = sid.strip_prefix("delegated-v1-") else {
            return SessionVisibility::Tenant;
        };
        let Ok(uuid) = Uuid::parse_str(suffix) else {
            return SessionVisibility::Tenant;
        };
        if uuid.get_version_num() != 5 || uuid.hyphenated().to_string() != suffix {
            return SessionVisibility::Tenant;
        }
        self.owners
            .get(&(tenant.into(), sid.into()))
            .cloned()
            .unwrap_or(SessionVisibility::LegacyUnresolved)
    }
}

#[test]
fn only_proven_legacy_ownership_is_granted() {
    let name = json!(["tenant", "user", "task", "agent:x"]);
    let key = format!(
        "delegated-v1-{}",
        Uuid::new_v5(&Uuid::NAMESPACE_OID, name.to_string().as_bytes())
    );
    let mut legacy = LegacySessions::default();
    legacy.observe(
        "tenant",
        "user",
        r#"{"jobs":{"task":{"task":{"task_id":"task","target":"agent:x"}}}}"#,
    );
    assert!(legacy.resolve("tenant", "delegated-v1-public").is_public());
    assert_eq!(
        legacy.resolve("other", &key),
        SessionVisibility::LegacyUnresolved
    );
    let v = legacy.resolve("tenant", &key);
    assert!(matches!(&v,SessionVisibility::PluginPrivate{user_id,..} if user_id=="user"));
    assert_eq!(decode(&encode(&v)), v);
    assert_eq!(decode("invalid"), SessionVisibility::LegacyUnresolved);
}
