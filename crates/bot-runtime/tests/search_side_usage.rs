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

#[path = "search_side_usage/search_and_new_part.rs"]
mod search_and_new_part;
#[path = "search_side_usage/side_chat.rs"]
mod side_chat;
#[path = "search_side_usage/usage_and_batch_model.rs"]
mod usage_and_batch_model;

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
pub(crate) struct TestPorts {
    pub llm_queue: Mutex<VecDeque<Result<Value>>>,
    pub tool_queue: Mutex<VecDeque<Result<Value>>>,
    pub seen_llm_inputs: Mutex<Vec<Value>>,
    pub seen_prompts: Mutex<Vec<Value>>,
    pub seen_tools: Mutex<Vec<Value>>,
    pub hold_requests: Mutex<Vec<String>>,
    pub hold_tools: Mutex<Vec<String>>,
    pub hold_entered: Arc<Notify>,
    pub hold_release: Arc<Notify>,
    pub tool_hold_entered: Arc<Notify>,
    pub tool_hold_release: Arc<Notify>,
    pub side_barrier: Mutex<Option<Arc<tokio::sync::Barrier>>>,
}

impl TestPorts {
    pub fn push_llm(&self, reply: Result<Value>) {
        self.llm_queue.lock().unwrap().push_back(reply);
    }

    pub fn push_tool(&self, reply: Result<Value>) {
        self.tool_queue.lock().unwrap().push_back(reply);
    }

    pub fn hold_request(&self, text: &str) {
        self.hold_requests.lock().unwrap().push(text.into());
    }

    pub fn hold_tool(&self, tool_name: &str) {
        self.hold_tools.lock().unwrap().push(tool_name.into());
    }

    pub fn set_side_barrier(&self, count: usize) {
        *self.side_barrier.lock().unwrap() = Some(Arc::new(tokio::sync::Barrier::new(count)));
    }

    pub async fn wait_hold_entered(&self) {
        tokio::time::timeout(Duration::from_secs(5), self.hold_entered.notified())
            .await
            .expect("timed out waiting for held LLM request");
    }

    pub async fn wait_tool_hold_entered(&self) {
        tokio::time::timeout(Duration::from_secs(5), self.tool_hold_entered.notified())
            .await
            .expect("timed out waiting for held tool execution");
    }
}

#[async_trait]
impl Ports for TestPorts {
    async fn request(&self, _: &Caller, topic: &str, input: Value) -> Result<Value> {
        match topic {
            "tools.catalog" => Ok(json!({
                "root": ".",
                "tools": [
                    {"name": "read", "binding": "b-read", "available": true},
                    {"name": "list", "binding": "b-list", "available": true}
                ],
                "system_folders": false
            })),
            "tools.invoke" => {
                let tool_name = input["tool"].as_str().unwrap_or("").to_owned();
                let should_hold = {
                    let mut holds = self.hold_tools.lock().unwrap();
                    if let Some(pos) = holds.iter().position(|h| *h == tool_name) {
                        holds.remove(pos);
                        true
                    } else {
                        false
                    }
                };
                if should_hold {
                    let released = self.tool_hold_release.notified();
                    tokio::pin!(released);
                    released.as_mut().enable();
                    self.tool_hold_entered.notify_one();
                    tokio::time::timeout(Duration::from_secs(5), released)
                        .await
                        .expect("timed out waiting for tool hold release");
                }
                self.tool_queue
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| Ok(json!({"output": "tool ok"})))
            }
            "llm.bot.generate" => {
                let prompt: Value =
                    serde_json::from_str(input["prompt"].as_str().unwrap_or("{}")).unwrap();
                let req_text = prompt["request"].as_str().unwrap_or("").to_owned();
                self.seen_llm_inputs.lock().unwrap().push(input.clone());
                self.seen_prompts.lock().unwrap().push(prompt.clone());
                self.seen_tools.lock().unwrap().push(input["tool"].clone());
                if input["tool"]["name"] == "bot_side_answer" {
                    let barrier = self.side_barrier.lock().unwrap().clone();
                    if let Some(b) = barrier {
                        let _ = tokio::time::timeout(Duration::from_secs(5), b.wait())
                            .await
                            .expect("timed out waiting at side_barrier");
                        // Return question-correlated answer so concurrent assertions are deterministic.
                        let q = prompt["question"].as_str().unwrap_or("");
                        if !q.is_empty() && self.llm_queue.lock().unwrap().is_empty() {
                            return side_ok(&format!("Answer for: {q}"), 40, 20);
                        }
                    }
                }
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
                    .unwrap_or_else(|| answer_ok("ok", 10, 5))
            }
            _ => Ok(json!({})),
        }
    }
}

pub(crate) fn answer_ok(text: &str, input_tokens: u64, output_tokens: u64) -> Result<Value> {
    Ok(json!({
        "arguments": {
            "action": "answer",
            "text": text,
            "verified": true,
            "verification": "checked"
        },
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "usage": input_tokens + output_tokens
    }))
}

pub(crate) fn side_ok(answer: &str, input_tokens: u64, output_tokens: u64) -> Result<Value> {
    Ok(json!({
        "arguments": {
            "answer": answer
        },
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "usage": input_tokens + output_tokens
    }))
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
            let hist = rt.all_task_history(owner, 0).await.unwrap();
            if let Some(run) = hist.into_iter().find(|r| r.task.task_id == task_id) {
                if run.task.state.terminal() {
                    return run.task;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for task terminal")
}

pub(crate) async fn define_bot(
    rt: &Runtime,
    c: &Caller,
    name: &str,
    provider: &str,
    model: &str,
) -> BotDefinition {
    rt.define_for(
        c,
        BotDefinition {
            name: name.into(),
            provider: provider.into(),
            model: model.into(),
            ..Default::default()
        },
        Default::default(),
    )
    .await
    .unwrap()
}
