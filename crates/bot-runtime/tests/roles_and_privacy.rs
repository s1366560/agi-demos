use agistack_bot_protocol::*;
use agistack_bot_runtime::*;
use agistack_runtime::journal::{JournalBatch, ScopedJournal};
use agistack_storage_sqlite::SqliteStore;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

#[path = "common/sqlite.rs"]
mod sqlite;

#[path = "roles_and_privacy/inbox_sections_cases.rs"]
mod inbox_sections_cases;
#[path = "roles_and_privacy/privacy_cases.rs"]
mod privacy_cases;
#[path = "roles_and_privacy/roles_cases.rs"]
mod roles_cases;

pub(crate) fn owner() -> Owner {
    Owner {
        tenant: "test".into(),
        user: "user".into(),
    }
}

pub(crate) fn caller() -> Caller {
    Caller {
        owner: owner(),
        auth: json!({"user":"user"}),
    }
}

pub(crate) fn msg(conversation_id: &str, text: &str) -> BotMessage {
    BotMessage {
        message_id: uuid::Uuid::new_v4().to_string(),
        conversation_id: conversation_id.into(),
        text: text.into(),
        ..Default::default()
    }
}

#[derive(Default)]
pub(crate) struct ScriptedPorts {
    pub llm: Mutex<VecDeque<Result<Value>>>,
    pub seen_prompts: Mutex<Vec<Value>>,
    pub seen_tools: Mutex<Vec<Value>>,
    pub checkouts: Mutex<Vec<Value>>,
    pub resolve_map: Mutex<BTreeMap<String, String>>,
    pub unresolved_paths: Mutex<std::collections::BTreeSet<String>>,
    pub catalog_tools: Mutex<Vec<Value>>,
    pub agent_calls: Mutex<Vec<Value>>,
}

impl ScriptedPorts {
    pub fn push_llm(&self, reply: Result<Value>) {
        self.llm.lock().unwrap().push_back(reply);
    }

    pub fn set_resolve(&self, from: &str, to: &str) {
        self.unresolved_paths.lock().unwrap().remove(from);
        self.resolve_map
            .lock()
            .unwrap()
            .insert(from.into(), to.into());
    }

    pub fn set_unresolved(&self, path: &str) {
        self.resolve_map.lock().unwrap().remove(path);
        self.unresolved_paths.lock().unwrap().insert(path.into());
    }

    pub fn set_checkouts(&self, list: Vec<Value>) {
        *self.checkouts.lock().unwrap() = list;
    }

    pub fn set_catalog_tools(&self, tools: Vec<Value>) {
        *self.catalog_tools.lock().unwrap() = tools;
    }
}

#[async_trait]
impl Ports for ScriptedPorts {
    async fn resolve_folder(&self, _: &Caller, path: &str) -> Option<String> {
        if self.unresolved_paths.lock().unwrap().contains(path) {
            return None;
        }
        self.resolve_map
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .or_else(|| Some(path.to_string()))
    }

    async fn request(&self, _: &Caller, topic: &str, input: Value) -> Result<Value> {
        match topic {
            "workspace.snapshot" => {
                let candidates = self.checkouts.lock().unwrap().clone();
                if let Some(binding) = input.get("binding") {
                    if let Some(found) = candidates
                        .into_iter()
                        .find(|c| c["binding"]["workspace_id"] == binding["workspace_id"])
                    {
                        return Ok(found);
                    }
                    return Err("checkout missing".into());
                }
                Ok(json!({"candidates": candidates}))
            }
            "tools.catalog" => {
                let ws = input["workspace"].as_str().unwrap_or(".");
                let root = self
                    .resolve_map
                    .lock()
                    .unwrap()
                    .get(ws)
                    .cloned()
                    .unwrap_or_else(|| ws.to_string());
                let tools = self.catalog_tools.lock().unwrap().clone();
                Ok(json!({"root": root, "tools": tools, "system_folders": true}))
            }
            "bot.agent.v1" => {
                if input["action"] == "list" {
                    return Ok(json!({"targets": ["agent:default"]}));
                }
                self.agent_calls.lock().unwrap().push(input);
                Ok(json!({"status": "completed", "accepted": true, "text": "agent done"}))
            }
            "llm.bot.generate" => {
                let prompt: Value =
                    serde_json::from_str(input["prompt"].as_str().unwrap_or("{}")).unwrap();
                self.seen_prompts.lock().unwrap().push(prompt);
                self.seen_tools.lock().unwrap().push(input["tool"].clone());
                let next = self.llm.lock().unwrap().pop_front().unwrap_or_else(|| {
                    Ok(json!({
                        "arguments": {
                            "action": "answer",
                            "text": "ok",
                            "verified": true,
                            "verification": "default"
                        }
                    }))
                });
                next
            }
            "tools.invoke" => Ok(json!({"output": "tool ok", "denied": false})),
            _ => Err(format!("unsupported topic {topic}")),
        }
    }
}

pub(crate) fn serve(rt: &Runtime) -> tokio::task::JoinHandle<()> {
    let worker = rt.clone();
    tokio::spawn(async move { worker.serve().await })
}

pub(crate) async fn wait_task(
    rt: &Runtime,
    owner: &Owner,
    task_id: &str,
    expected: BotState,
) -> BotTask {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snap = rt.snapshot(owner, 0).await.unwrap();
        if let Some(task) = snap.tasks.into_iter().find(|t| t.task_id == task_id) {
            if task.state == expected {
                return task;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for task {task_id} to reach {expected:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub(crate) fn worktree_candidate(
    hex_byte: &str,
    name: &str,
    path: &str,
    source_root: &str,
) -> Value {
    json!({
        "id": hex_byte.repeat(32),
        "name": name,
        "current": false,
        "binding": {
            "workspace_id": format!("ws-{name}"),
            "revision": 1,
            "folders": [{
                "source_root": source_root,
                "path": path,
                "branch": "main",
                "head": "abc1234"
            }]
        }
    })
}

pub(crate) fn checkout_candidate(hex_byte: &str, name: &str, path: &str) -> Value {
    worktree_candidate(hex_byte, name, path, path)
}

#[tokio::test]
async fn legacy_account_json_deserializes_with_safe_defaults_and_cleans_orphan_sections() {
    let db = SqliteStore::open_in_memory().unwrap();
    let journal = ScopedJournal::owned("agistack.bot", Arc::new(db.journal()));
    let key = owner();
    let legacy = json!({
        "policy_version": 1,
        "seq": 5,
        "journal_seq": 5,
        "bots": {
            "old-bot": {
                "id": "old-bot",
                "version": 1,
                "name": "Legacy",
                "autonomous": true,
                "section_id": "deleted-orphan-section"
            }
        },
        "approvals": {},
        "rooms": {},
        "routines": {},
        "jobs": {},
        "events": [],
        "material_versions": {},
        "receipts": {},
        "read": {},
        "unread": {}
    })
    .to_string();
    assert!(journal
        .compare_and_append(
            &key.tenant,
            &key.user,
            JournalBatch {
                body: legacy,
                ..Default::default()
            }
        )
        .await
        .unwrap());

    let rt = Runtime::new(Store::new(journal), Arc::new(ScriptedPorts::default()));
    let snap = rt.snapshot(&key, 0).await.unwrap();
    assert_eq!(snap.sections.unwrap_or_default().len(), 0);
    assert_eq!(snap.private_archives.unwrap_or_default().len(), 0);
    assert_eq!(snap.bots.len(), 1);
    let old_bot = &snap.bots[0];
    assert_eq!(old_bot.is_main, None);
    assert_eq!(old_bot.private, None);
    assert_eq!(old_bot.model_blocked, None);
    assert_eq!(old_bot.section_id, None);
    assert_eq!(snap.inbox.unwrap().count, 0);
}
