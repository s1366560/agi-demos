use agistack_bot_protocol::*;
use agistack_bot_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use tokio::sync::Notify;

#[path = "common/sqlite.rs"]
mod sqlite;

#[path = "group_work/goal_advance.rs"]
mod goal_advance;
#[path = "group_work/goal_durable_recovery.rs"]
mod goal_durable_recovery;
#[path = "group_work/goal_engine.rs"]
mod goal_engine;
#[path = "group_work/goal_verdict_and_resume.rs"]
mod goal_verdict_and_resume;
#[path = "group_work/review_fixes.rs"]
mod review_fixes;
#[path = "group_work/todos_board.rs"]
mod todos_board;

pub(crate) fn owner() -> Owner {
    Owner {
        tenant: "test".into(),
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

type LlmHandler = Box<dyn Fn(&Value, &Value, &str) -> Result<Value> + Send + Sync>;

pub(crate) struct GroupWorkPorts {
    pub llm_queue: Mutex<VecDeque<Result<Value>>>,
    pub llm_handler: Mutex<Option<LlmHandler>>,
    pub seen_prompts: Mutex<Vec<Value>>,
    pub seen_systems: Mutex<Vec<String>>,
    pub seen_tools: Mutex<Vec<Value>>,
    pub llm_calls: AtomicUsize,
    pub catalog_tools: Mutex<Vec<Value>>,
    pub tool_invocations: Mutex<Vec<Value>>,
    pub tool_invoke_err: Mutex<Option<String>>,
    pub hold_requests: Mutex<Vec<String>>,
    pub hold_entered: Arc<Notify>,
    pub hold_release: Arc<Notify>,
}

impl Default for GroupWorkPorts {
    fn default() -> Self {
        Self {
            llm_queue: Mutex::new(VecDeque::new()),
            llm_handler: Mutex::new(None),
            seen_prompts: Mutex::new(Vec::new()),
            seen_systems: Mutex::new(Vec::new()),
            seen_tools: Mutex::new(Vec::new()),
            llm_calls: AtomicUsize::new(0),
            catalog_tools: Mutex::new(Vec::new()),
            tool_invocations: Mutex::new(Vec::new()),
            tool_invoke_err: Mutex::new(None),
            hold_requests: Mutex::new(Vec::new()),
            hold_entered: Arc::new(Notify::new()),
            hold_release: Arc::new(Notify::new()),
        }
    }
}

impl GroupWorkPorts {
    pub fn push_llm(&self, reply: Result<Value>) {
        self.llm_queue.lock().unwrap().push_back(reply);
    }

    pub fn set_handler(
        &self,
        handler: impl Fn(&Value, &Value, &str) -> Result<Value> + Send + Sync + 'static,
    ) {
        *self.llm_handler.lock().unwrap() = Some(Box::new(handler));
    }

    pub fn set_catalog_tools(&self, tools: Vec<Value>) {
        *self.catalog_tools.lock().unwrap() = tools;
    }

    pub fn set_tool_invoke_err(&self, err: Option<String>) {
        *self.tool_invoke_err.lock().unwrap() = err;
    }

    pub fn hold_request(&self, text: &str) {
        self.hold_requests.lock().unwrap().push(text.into());
    }

    pub async fn wait_hold_entered(&self) {
        tokio::time::timeout(Duration::from_secs(5), self.hold_entered.notified())
            .await
            .expect("timed out waiting for held LLM request to enter");
    }
}

#[async_trait]
impl Ports for GroupWorkPorts {
    async fn resolve_folder(&self, _: &Caller, path: &str) -> Option<String> {
        Some(path.to_string())
    }

    async fn request(&self, _: &Caller, topic: &str, input: Value) -> Result<Value> {
        match topic {
            "tools.catalog" => {
                let ws = input["workspace"].as_str().unwrap_or(".");
                let tools = self.catalog_tools.lock().unwrap().clone();
                Ok(json!({"root": ws, "tools": tools, "system_folders": true}))
            }
            "tools.invoke" => {
                self.tool_invocations.lock().unwrap().push(input);
                if let Some(err) = self.tool_invoke_err.lock().unwrap().clone() {
                    return Err(err);
                }
                Ok(json!({"output": "ok", "denied": false}))
            }
            "llm.bot.generate" => {
                let prompt: Value =
                    serde_json::from_str(input["prompt"].as_str().unwrap_or("{}")).unwrap();
                let system = input["system"].as_str().unwrap_or_default().to_owned();
                let tool = input["tool"].clone();
                self.seen_prompts.lock().unwrap().push(prompt.clone());
                self.seen_systems.lock().unwrap().push(system.clone());
                self.seen_tools.lock().unwrap().push(tool.clone());
                self.llm_calls.fetch_add(1, Ordering::SeqCst);

                let req_text = prompt["request"].as_str().unwrap_or_default().to_owned();
                let should_hold = {
                    let mut holds = self.hold_requests.lock().unwrap();
                    if let Some(pos) = holds.iter().position(|h| h == &req_text) {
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
                    released.await;
                }

                if let Some(next) = self.llm_queue.lock().unwrap().pop_front() {
                    return next;
                }
                if let Some(handler) = self.llm_handler.lock().unwrap().as_ref() {
                    return handler(&prompt, &tool, &system);
                }
                Ok(json!({
                    "arguments": {
                        "action": "answer",
                        "text": "ok",
                        "verified": true,
                        "verification": "default"
                    }
                }))
            }
            _ => Ok(json!({})),
        }
    }
}

pub(crate) fn new_runtime(ports: Arc<GroupWorkPorts>) -> (tempfile::TempDir, Runtime) {
    let dir = tempfile::tempdir().unwrap();
    let store = sqlite::open(&dir.path().join("bot.sqlite")).unwrap();
    let rt = Runtime::new(store, ports);
    (dir, rt)
}

pub(crate) async fn define_bot(
    rt: &Runtime,
    c: &Caller,
    name: &str,
    is_main: bool,
) -> BotDefinition {
    rt.define(
        &c.owner,
        BotDefinition {
            name: name.into(),
            role: name.into(),
            is_main: is_main.then_some(true),
            autonomous: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

pub(crate) async fn create_room(
    rt: &Runtime,
    c: &Caller,
    name: &str,
    host_id: &str,
    members: Vec<String>,
) -> BotRoom {
    rt.save_room(
        c,
        BotRoom {
            name: name.into(),
            host_id: host_id.into(),
            members,
            mode: Some(BotRoomMode::AdminFirst),
            ..Default::default()
        },
        false,
    )
    .await
    .unwrap()
}

pub(crate) async fn wait_task(rt: &Runtime, key: &Owner, task_id: &str, want: BotState) -> BotTask {
    for _ in 0..300 {
        let snap = rt.snapshot(key, 0).await.unwrap();
        if let Some(t) = snap.tasks.into_iter().find(|t| t.task_id == task_id) {
            if t.state == want {
                return t;
            }
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let snap = rt.snapshot(key, 0).await.unwrap();
    let found = snap.tasks.into_iter().find(|t| t.task_id == task_id);
    panic!("task {task_id} never reached {want:?}, found: {found:?}");
}

pub(crate) async fn wait_until<F>(mut cond: F)
where
    F: FnMut() -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>,
{
    for _ in 0..300 {
        if cond().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for condition");
}
