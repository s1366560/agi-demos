//! Session cards and the present_deliverable tool.
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use uuid::Uuid;

use crate::{DeliverableItem, PRESENT_DELIVERABLE_TOOL};

/// An implementation must check session ownership in the same transaction
/// as a tenant-scoped insert. A rejected insert must not update the cache.
pub trait DeliverableStore: Send + Sync {
    fn save_deliverable(&self, item: &DeliverableItem) -> CoreResult<()>;
    fn save_deliverable_for_tenant(
        &self,
        item: &DeliverableItem,
        expected_tenant: &str,
    ) -> CoreResult<bool>;
    fn load_deliverables(&self) -> CoreResult<Vec<DeliverableItem>>;
    fn delete_deliverables(&self, session_id: &str) -> CoreResult<()>;
}

#[derive(Default)]
struct DeliverablesState {
    items: BTreeMap<String, Vec<DeliverableItem>>,
    persistence: Option<Arc<dyn DeliverableStore>>,
}

#[derive(Clone, Default)]
pub struct DeliverablesService {
    inner: Arc<RwLock<DeliverablesState>>,
}

impl DeliverablesService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach_persistence(&self, store: Arc<dyn DeliverableStore>) -> CoreResult<()> {
        let rows = store.load_deliverables()?;
        {
            let mut guard = self
                .inner
                .write()
                .map_err(|_| CoreError::Storage("deliverables service lock poisoned".into()))?;
            guard.items.clear();
            for item in rows {
                guard
                    .items
                    .entry(item.session_id.clone())
                    .or_default()
                    .push(item);
            }
            guard.persistence = Some(store);
        }
        Ok(())
    }

    pub fn add(
        &self,
        session_id: &str,
        title: String,
        kind: String,
        content: String,
        path: Option<String>,
    ) -> CoreResult<DeliverableItem> {
        self.insert(None, session_id, title, kind, content, path)?
            .ok_or_else(|| CoreError::Storage("deliverable insert rejected".into()))
    }

    pub fn add_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        title: String,
        kind: String,
        content: String,
        path: Option<String>,
    ) -> CoreResult<Option<DeliverableItem>> {
        self.insert(
            Some(expected_tenant),
            session_id,
            title,
            kind,
            content,
            path,
        )
    }

    fn insert(
        &self,
        expected_tenant: Option<&str>,
        session_id: &str,
        title: String,
        kind: String,
        content: String,
        path: Option<String>,
    ) -> CoreResult<Option<DeliverableItem>> {
        let item = DeliverableItem {
            id: format!("deliv-{}", &Uuid::new_v4().simple().to_string()[..12]),
            session_id: session_id.to_string(),
            title,
            kind,
            content,
            path,
            created_at_ms: Utc::now().timestamp_millis(),
        };
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("deliverables service lock poisoned".into()))?;
        if let Some(store) = &guard.persistence {
            if let Some(tenant) = expected_tenant {
                if !store.save_deliverable_for_tenant(&item, tenant)? {
                    return Ok(None);
                }
            } else {
                store.save_deliverable(&item)?;
            }
        }
        guard
            .items
            .entry(session_id.to_string())
            .or_default()
            .push(item.clone());
        Ok(Some(item))
    }

    pub fn list(&self, session_id: &str) -> Vec<DeliverableItem> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.items.get(session_id).cloned())
            .unwrap_or_default()
    }

    pub fn remove_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.items.remove(session_id);
            if let Some(store) = &guard.persistence {
                let _ = store.delete_deliverables(session_id);
            }
        }
    }
}

pub struct DeliverablesTools {
    session_id: String,
    deliverables: DeliverablesService,
}

impl DeliverablesTools {
    pub fn new(session_id: impl Into<String>, deliverables: DeliverablesService) -> Self {
        Self {
            session_id: session_id.into(),
            deliverables,
        }
    }
}

#[async_trait]
impl ToolHost for DeliverablesTools {
    fn list_tools(&self) -> Vec<String> {
        vec![PRESENT_DELIVERABLE_TOOL.into()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == PRESENT_DELIVERABLE_TOOL).then(|| {
            ToolDefinition::new(
                PRESENT_DELIVERABLE_TOOL,
                "Present a structured deliverable card (markdown report, code snippet, HTML preview, diff, or file reference) to the user.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["title", "kind", "content"],
                    "properties": {
                        "title": { "type": "string", "minLength": 1 },
                        "kind": { "type": "string", "enum": ["markdown", "code", "html", "file_ref", "diff"] },
                        "content": { "type": "string" },
                        "path": { "type": "string" }
                    }
                }),
            )
        })
    }

    fn tool_risk(&self, name: &str) -> agistack_core::agent::tool_pipeline::ToolRiskMetadata {
        if name == PRESENT_DELIVERABLE_TOOL {
            agistack_core::agent::tool_pipeline::ToolRiskMetadata::safe_control()
        } else {
            agistack_core::agent::tool_pipeline::ToolRiskMetadata::fail_closed()
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        if tool != PRESENT_DELIVERABLE_TOOL {
            return Err(CoreError::Tool(format!(
                "unknown deliverables tool: {tool}"
            )));
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            title: String,
            kind: String,
            content: String,
            #[serde(default)]
            path: Option<String>,
        }
        let args: Args = serde_json::from_str(input_json)
            .map_err(|e| CoreError::Tool(format!("invalid present_deliverable args: {e}")))?;
        let item = self.deliverables.add(
            &self.session_id,
            args.title,
            args.kind,
            args.content,
            args.path,
        )?;
        serde_json::to_string(&item).map_err(|e| CoreError::Tool(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rejected;
    impl DeliverableStore for Rejected {
        fn save_deliverable(&self, _: &DeliverableItem) -> CoreResult<()> {
            Err(CoreError::Storage("write failed".into()))
        }
        fn save_deliverable_for_tenant(
            &self,
            _: &DeliverableItem,
            tenant: &str,
        ) -> CoreResult<bool> {
            assert_eq!(tenant, "original");
            // Ownership changed after the command was authorized.
            Ok(false)
        }
        fn load_deliverables(&self) -> CoreResult<Vec<DeliverableItem>> {
            Ok(vec![])
        }
        fn delete_deliverables(&self, _: &str) -> CoreResult<()> {
            Ok(())
        }
    }

    #[test]
    fn rejected_or_failed_writes_never_enter_the_live_cache() {
        let service = DeliverablesService::new();
        service.attach_persistence(Arc::new(Rejected)).unwrap();
        assert_eq!(
            service
                .add_for_tenant(
                    "s",
                    "original",
                    "title".into(),
                    "markdown".into(),
                    "private".into(),
                    None
                )
                .unwrap(),
            None
        );
        assert!(service
            .add(
                "s",
                "title".into(),
                "markdown".into(),
                "private".into(),
                None
            )
            .is_err());
        assert!(service.list("s").is_empty());
    }
}
