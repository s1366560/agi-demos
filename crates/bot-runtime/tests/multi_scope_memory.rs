use agistack_bot_protocol::*;
use agistack_bot_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[path = "common/sqlite.rs"]
pub(crate) mod sqlite;

#[path = "multi_scope_memory/direct_and_secrets.rs"]
mod direct_and_secrets;
#[path = "multi_scope_memory/isolation_and_revocation.rs"]
mod isolation_and_revocation;
#[path = "multi_scope_memory/journal_and_budgets.rs"]
mod journal_and_budgets;

pub(crate) fn owner() -> Owner {
    Owner {
        tenant: "test-tenant".into(),
        user: uuid::Uuid::new_v4().to_string(),
    }
}

pub(crate) fn caller() -> Caller {
    Caller {
        owner: owner(),
        auth: json!({"user": "user"}),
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
pub(crate) struct MemoryTestPorts {
    pub llm_queue: Mutex<VecDeque<Result<Value>>>,
    pub seen_prompts: Mutex<Vec<Value>>,
    pub seen_tools: Mutex<Vec<Value>>,
    pub hold_requests: Mutex<Vec<String>>,
    pub hold_entered: Arc<Notify>,
    pub hold_release: Arc<Notify>,
}

impl MemoryTestPorts {
    pub fn push_llm(&self, reply: Result<Value>) {
        self.llm_queue.lock().unwrap().push_back(reply);
    }

    pub fn hold_request(&self, text: &str) {
        self.hold_requests.lock().unwrap().push(text.into());
    }

    pub async fn wait_hold_entered(&self) {
        tokio::time::timeout(Duration::from_secs(5), self.hold_entered.notified())
            .await
            .expect("timed out waiting for held LLM request");
    }
}

#[async_trait]
impl Ports for MemoryTestPorts {
    async fn request(&self, _: &Caller, topic: &str, input: Value) -> Result<Value> {
        match topic {
            "tools.catalog" => Ok(json!({"root": ".", "tools": [], "system_folders": false})),
            "llm.bot.generate" => {
                let prompt: Value =
                    serde_json::from_str(input["prompt"].as_str().unwrap_or("{}")).unwrap();
                let req_text = prompt["request"].as_str().unwrap_or("").to_owned();
                self.seen_prompts.lock().unwrap().push(prompt);
                self.seen_tools.lock().unwrap().push(input["tool"].clone());
                let should_hold = {
                    let mut holds = self.hold_requests.lock().unwrap();
                    if let Some(pos) = holds.iter().position(|h| *h == req_text) {
                        holds.remove(pos);
                        true
                    } else {
                        false
                    }
                };
                if should_hold {
                    let released = self.hold_release.notified();
                    tokio::pin!(released);
                    released.as_mut().enable();
                    self.hold_entered.notify_one();
                    tokio::time::timeout(Duration::from_secs(5), released)
                        .await
                        .expect("timed out waiting for hold release");
                }
                self.llm_queue
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| answer_ok("ok"))
            }
            _ => Ok(json!({})),
        }
    }
}

pub(crate) async fn wait_task_terminal(rt: &Runtime, owner: &Owner, task_id: &str) -> BotTask {
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let snap = rt.snapshot(owner, 0).await.unwrap();
            if let Some(task) = snap.tasks.into_iter().find(|t| t.task_id == task_id) {
                if task.state.terminal() {
                    return task;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for task terminal")
}

pub(crate) fn mem_action(payload: Value) -> Result<Value> {
    Ok(json!({
        "arguments": {
            "action": "memory_action",
            "text": "",
            "memory_action": payload
        },
        "usage": 12
    }))
}

pub(crate) fn answer_ok(text: &str) -> Result<Value> {
    Ok(json!({
        "arguments": {
            "action": "answer",
            "text": text,
            "verified": true,
            "verification": "verified"
        },
        "usage": 8
    }))
}
