use agistack_bot_protocol::*;
use agistack_bot_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::Notify;

#[path = "common/sqlite.rs"]
mod sqlite;

#[path = "group_collaboration/post_and_permissions.rs"]
mod post_and_permissions;
#[path = "group_collaboration/review_fixes.rs"]
mod review_fixes;
#[path = "group_collaboration/stagnation_and_stop.rs"]
mod stagnation_and_stop;

pub(crate) fn owner() -> Owner {
    Owner {
        tenant: "test".into(),
        user: uuid::Uuid::new_v4().to_string(),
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

type LlmHandler = Box<dyn Fn(&Value, &Value) -> Result<Value> + Send + Sync>;

pub(crate) struct GroupPorts {
    pub llm_queue: Mutex<VecDeque<Result<Value>>>,
    pub llm_handler: Mutex<Option<LlmHandler>>,
    pub seen_prompts: Mutex<Vec<Value>>,
    pub seen_tools: Mutex<Vec<Value>>,
    pub llm_calls: AtomicUsize,
    pub tool_invocations: Mutex<Vec<Value>>,
    pub catalog_tools: Mutex<Vec<Value>>,
    pub resolve_map: Mutex<BTreeMap<String, String>>,
    pub checkouts: Mutex<Vec<Value>>,
    pub hold_requests: Mutex<Vec<String>>,
    pub hold_entered: Arc<Notify>,
    pub hold_release: Arc<Notify>,
}

impl Default for GroupPorts {
    fn default() -> Self {
        Self {
            llm_queue: Mutex::new(VecDeque::new()),
            llm_handler: Mutex::new(None),
            seen_prompts: Mutex::new(Vec::new()),
            seen_tools: Mutex::new(Vec::new()),
            llm_calls: AtomicUsize::new(0),
            tool_invocations: Mutex::new(Vec::new()),
            catalog_tools: Mutex::new(Vec::new()),
            resolve_map: Mutex::new(BTreeMap::new()),
            checkouts: Mutex::new(Vec::new()),
            hold_requests: Mutex::new(Vec::new()),
            hold_entered: Arc::new(Notify::new()),
            hold_release: Arc::new(Notify::new()),
        }
    }
}

impl GroupPorts {
    pub fn push_llm(&self, reply: Result<Value>) {
        self.llm_queue.lock().unwrap().push_back(reply);
    }

    pub fn set_handler(
        &self,
        handler: impl Fn(&Value, &Value) -> Result<Value> + Send + Sync + 'static,
    ) {
        *self.llm_handler.lock().unwrap() = Some(Box::new(handler));
    }

    pub fn set_catalog_tools(&self, tools: Vec<Value>) {
        *self.catalog_tools.lock().unwrap() = tools;
    }

    pub fn set_resolve(&self, from: &str, to: &str) {
        self.resolve_map
            .lock()
            .unwrap()
            .insert(from.into(), to.into());
    }

    pub fn set_checkouts(&self, list: Vec<Value>) {
        *self.checkouts.lock().unwrap() = list;
    }

    pub fn hold_request(&self, text: &str) {
        self.hold_requests.lock().unwrap().push(text.into());
    }
}

#[async_trait]
impl Ports for GroupPorts {
    async fn resolve_folder(&self, _: &Caller, path: &str) -> Option<String> {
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
            "tools.invoke" => {
                self.tool_invocations.lock().unwrap().push(input);
                Ok(json!({"output": "written", "denied": false}))
            }
            "llm.bot.generate" => {
                let prompt: Value =
                    serde_json::from_str(input["prompt"].as_str().unwrap_or("{}")).unwrap();
                let tool = input["tool"].clone();
                self.seen_prompts.lock().unwrap().push(prompt.clone());
                self.seen_tools.lock().unwrap().push(tool.clone());
                self.llm_calls.fetch_add(1, Ordering::SeqCst);

                let req_text = prompt["request"].as_str().unwrap_or_default().to_owned();
                if self
                    .hold_requests
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|h| h == &req_text)
                {
                    let released = self.hold_release.notified();
                    tokio::pin!(released);
                    released.as_mut().enable();
                    self.hold_entered.notify_one();
                    released.await;
                }

                if let Some(reply) = self.llm_queue.lock().unwrap().pop_front() {
                    return reply;
                }
                if let Some(ref handler) = *self.llm_handler.lock().unwrap() {
                    return handler(&prompt, &tool);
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
            "bot.agent.v1" => match input["action"].as_str().unwrap_or_default() {
                "list" => Ok(json!({"targets": ["agent:default"]})),
                "start" | "poll" | "cancel" => Ok(json!({"status": "running", "accepted": true})),
                _ => Ok(json!({"status": "running"})),
            },
            _ => Err(format!("unsupported topic {topic}")),
        }
    }
}

pub(crate) fn serve(rt: &Runtime) -> tokio::task::JoinHandle<()> {
    let worker = rt.clone();
    tokio::spawn(async move { worker.serve().await })
}

pub(crate) async fn wait_until<F>(rt: &Runtime, key: &Owner, mut pred: F) -> BotSnapshot
where
    F: FnMut(&BotSnapshot) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snap = rt.snapshot(key, 0).await.unwrap();
        if pred(&snap) {
            return snap;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for condition; tasks={:?}, rooms={:?}",
            snap.tasks
                .iter()
                .map(|t| (&t.task_id, &t.conversation_id, &t.bot_id, t.state))
                .collect::<Vec<_>>(),
            snap.rooms
                .iter()
                .map(|r| (&r.id, r.idle_paused))
                .collect::<Vec<_>>(),
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub(crate) fn checkout_candidate(hex_byte: &str, name: &str, path: &str) -> Value {
    json!({
        "id": hex_byte.repeat(32),
        "name": name,
        "current": true,
        "binding": {
            "workspace_id": format!("ws-{name}"),
            "revision": 1,
            "folders": [{
                "source_root": path,
                "path": path,
                "branch": "main",
                "head": "abc1234"
            }]
        }
    })
}

pub(crate) fn workspace_catalog() -> Vec<Value> {
    vec![
        json!({"name": "read", "binding": "b-read", "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}}),
        json!({"name": "list", "binding": "b-list", "parameters": {"type": "object", "properties": {}}}),
        json!({"name": "glob", "binding": "b-glob", "parameters": {"type": "object", "properties": {}}}),
        json!({"name": "grep", "binding": "b-grep", "parameters": {"type": "object", "properties": {}}}),
        json!({"name": "write", "binding": "b-write", "parameters": {"type": "object", "required": ["path", "content"], "properties": {"path": {"type": "string"}, "content": {"type": "string"}}}}),
        json!({"name": "edit", "binding": "b-edit", "parameters": {"type": "object", "properties": {}}}),
        json!({"name": "patch", "binding": "b-patch", "parameters": {"type": "object", "properties": {}}}),
        json!({"name": "bash", "binding": "b-bash", "parameters": {"type": "object", "properties": {}}}),
    ]
}

pub(crate) fn pause_verdict(reason: &str) -> Result<Value> {
    Ok(json!({
        "tool": "bot_stagnation_verdict",
        "arguments": {"verdict": "pause_room", "reason": reason}
    }))
}

pub(crate) async fn new_bot(rt: &Runtime, c: &Caller, name: &str) -> BotDefinition {
    rt.define(
        &c.owner,
        BotDefinition {
            name: name.into(),
            autonomous: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn bot_authored_at_mentions_in_group_replies_are_visible_only_and_trigger_zero_wakes() {
    let ports = Arc::new(GroupPorts::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();
    let alpha = new_bot(&rt, &c, "Alpha").await;
    let beta = new_bot(&rt, &c, "Beta").await;
    let room = rt
        .save_room(
            &c,
            BotRoom {
                name: "Dev".into(),
                host_id: alpha.id.clone(),
                members: vec![alpha.id.clone(), beta.id.clone()],
                mode: Some(BotRoomMode::AdminFirst),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();

    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Summary ready! @Beta and @all please note this visually only.",
            "verified": true,
            "verification": "checked"
        }
    })));

    let runner = serve(&rt);
    let sent = rt
        .send(&c, msg(&format!("room:{}", room.id), "Give a summary"))
        .await
        .unwrap();
    let snap = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == sent.task_id && t.state == BotState::Completed)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let snap2 = rt.snapshot(&c.owner, 0).await.unwrap();
    runner.abort();

    assert_eq!(
        snap2.tasks.len(),
        1,
        "Beta must NOT be woken by Bot @mention"
    );
    assert_eq!(ports.llm_calls.load(Ordering::SeqCst), 1);

    let user_msg = snap
        .messages
        .iter()
        .find(|e| e.from == "user" && e.kind == BotKind::Message)
        .unwrap();
    assert_eq!(user_msg.room_mode, Some(BotRoomMessageKind::Invite));

    let bot_reply = snap
        .messages
        .iter()
        .find(|e| e.from == format!("bot:{}", alpha.id) && e.kind == BotKind::Result)
        .unwrap();
    assert_eq!(bot_reply.room_mode, Some(BotRoomMessageKind::Visible));
    assert!(bot_reply.in_chat());
    assert!(bot_reply.payload.text.contains("@Beta"));
}

#[tokio::test]
async fn room_modes_route_admin_first_vs_sequential_everyone_and_parallel_user_mentions() {
    let ports = Arc::new(GroupPorts::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();
    let admin = new_bot(&rt, &c, "Admin").await;
    let bob = new_bot(&rt, &c, "Bob").await;
    let carol = new_bot(&rt, &c, "Carol").await;
    let mut room = rt
        .save_room(
            &c,
            BotRoom {
                name: "Squad".into(),
                host_id: admin.id.clone(),
                members: vec![admin.id.clone(), bob.id.clone(), carol.id.clone()],
                mode: Some(BotRoomMode::AdminFirst),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let conv = format!("room:{}", room.id);

    let bob_target = format!("bot:{}", bob.id);
    let carol_target = format!("bot:{}", carol.id);
    ports.set_handler(move |prompt, _| {
        let name = prompt["identity"]["name"].as_str().unwrap_or_default();
        let req = prompt["request"].as_str().unwrap_or_default();
        let has_reviews = prompt
            .get("reviews")
            .and_then(Value::as_array)
            .is_some_and(|r| !r.is_empty());
        if req == "Plan release" && name == "Admin" && !has_reviews {
            return Ok(json!({
                "arguments": {
                    "action": "delegate",
                    "text": "",
                    "announce": false,
                    "report_first": "off",
                    "assignments": [
                        {"target": bob_target, "objective": "Check API"},
                        {"target": carol_target, "objective": "Check UI"}
                    ]
                }
            }));
        }
        if req == "Round check" {
            return match name {
                "Admin" => Ok(json!({
                    "arguments": {
                        "action": "answer",
                        "text": "Admin notes: API looks ready.",
                        "verified": true,
                        "verification": "admin check"
                    }
                })),
                "Bob" => Ok(json!({
                    "arguments": {
                        "action": "answer",
                        "text": "[PASS]",
                        "verified": true,
                        "verification": "nothing to add"
                    }
                })),
                _ => Ok(json!({
                    "arguments": {
                        "action": "answer",
                        "text": "Carol notes: UI matches API.",
                        "verified": true,
                        "verification": "carol check"
                    }
                })),
            };
        }
        Ok(json!({
            "arguments": {
                "action": "answer",
                "text": format!("{name} handled: {req}"),
                "verified": true,
                "verification": "done"
            }
        }))
    });

    let runner = serve(&rt);
    let r1 = rt.send(&c, msg(&conv, "Plan release")).await.unwrap();
    let snap = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == r1.task_id && t.state == BotState::Completed)
    })
    .await;
    assert_eq!(snap.tasks.len(), 3, "Admin + parallel Bob & Carol children");
    let delegate_msgs: Vec<_> = snap
        .messages
        .iter()
        .filter(|e| e.kind == BotKind::Delegate)
        .collect();
    assert_eq!(delegate_msgs.len(), 2);
    assert!(delegate_msgs
        .iter()
        .all(|e| e.room_mode == Some(BotRoomMessageKind::Call)));

    // Sequential Everyone mode: Admin -> Bob ([PASS], suppressed) -> Carol (sees Admin's reply).
    room.mode = Some(BotRoomMode::Everyone);
    room = rt.save_room(&c, room, false).await.unwrap();
    let before_round = rt.snapshot(&c.owner, 0).await.unwrap().tasks.len();
    let _r2 = rt.send(&c, msg(&conv, "Round check")).await.unwrap();
    let snap_round = wait_until(&rt, &c.owner, |s| {
        let round_tasks: Vec<_> = s
            .tasks
            .iter()
            .filter(|t| t.objective == "Round check")
            .collect();
        round_tasks.len() == 3 && round_tasks.iter().all(|t| t.state == BotState::Completed)
    })
    .await;
    assert_eq!(snap_round.tasks.len(), before_round + 3);

    let round_visible: Vec<_> = snap_round
        .messages
        .iter()
        .filter(|e| e.kind == BotKind::Result && e.in_chat())
        .filter(|e| {
            e.payload.text.contains("Admin notes:")
                || e.payload.text.contains("[PASS]")
                || e.payload.text.contains("Carol notes:")
        })
        .collect();
    assert!(round_visible
        .iter()
        .any(|e| e.payload.text.contains("Admin notes:")));
    assert!(round_visible
        .iter()
        .any(|e| e.payload.text.contains("Carol notes:")));
    assert!(!round_visible
        .iter()
        .any(|e| e.payload.text.contains("[PASS]")));

    let carol_prompt = ports
        .seen_prompts
        .lock()
        .unwrap()
        .iter()
        .find(|p| p["identity"]["name"] == "Carol" && p["request"] == "Round check")
        .cloned()
        .expect("Carol must have been prompted for Round check");
    let carol_hist = carol_prompt["history"].to_string();
    assert!(
        carol_hist.contains("Admin notes: API looks ready."),
        "Sequential member must see prior visible replies in history: {carol_hist}"
    );
    assert!(
        !carol_hist.contains("[PASS]"),
        "Suppressed [PASS] must not appear in history: {carol_hist}"
    );

    // Explicit user @mentions in AdminFirst room: @Bob @Carol spawns ONLY Bob & Carol in parallel!
    room.mode = Some(BotRoomMode::AdminFirst);
    let _room = rt.save_room(&c, room, false).await.unwrap();
    let _r3 = rt
        .send(&c, msg(&conv, "@Bob @Carol review this PR"))
        .await
        .unwrap();
    let snap_mentions = wait_until(&rt, &c.owner, |s| {
        let tasks: Vec<_> = s
            .tasks
            .iter()
            .filter(|t| t.objective == "@Bob @Carol review this PR")
            .collect();
        tasks.len() == 2 && tasks.iter().all(|t| t.state == BotState::Completed)
    })
    .await;
    let mentioned_bots: std::collections::BTreeSet<_> = snap_mentions
        .tasks
        .iter()
        .filter(|t| t.objective == "@Bob @Carol review this PR")
        .map(|t| t.bot_id.as_str())
        .collect();
    assert!(mentioned_bots.contains(bob.id.as_str()));
    assert!(mentioned_bots.contains(carol.id.as_str()));
    assert!(!mentioned_bots.contains(admin.id.as_str()));

    // Broadcast mentions: @all, @everyone, @所有人, @全体 spawn all 3 active members in parallel!
    for broadcast in [
        "@all ping1",
        "@everyone ping2",
        "@所有人 ping3",
        "@全体 ping4",
    ] {
        rt.send(&c, msg(&conv, broadcast)).await.unwrap();
        let snap_b = wait_until(&rt, &c.owner, |s| {
            let tasks: Vec<_> = s
                .tasks
                .iter()
                .filter(|t| t.objective == broadcast)
                .collect();
            tasks.len() == 3 && tasks.iter().all(|t| t.state == BotState::Completed)
        })
        .await;
        let user_msgs = snap_b
            .messages
            .iter()
            .filter(|e| e.from == "user" && e.payload.text == broadcast)
            .count();
        assert_eq!(
            user_msgs, 1,
            "Broadcast {broadcast} must emit exactly 1 user envelope"
        );
    }

    // 5) Missing/disabled admin in AdminFirst mode falls back to sequential Everyone across active members.
    let mut disabled_admin = admin.clone();
    disabled_admin.disabled = true;
    rt.define(&c.owner, disabled_admin).await.unwrap();
    rt.send(&c, msg(&conv, "Admin disabled fallback"))
        .await
        .unwrap();
    let snap_fb = wait_until(&rt, &c.owner, |s| {
        let tasks: Vec<_> = s
            .tasks
            .iter()
            .filter(|t| t.objective == "Admin disabled fallback")
            .collect();
        tasks.len() == 2 && tasks.iter().all(|t| t.state == BotState::Completed)
    })
    .await;
    let fb_bots: std::collections::BTreeSet<_> = snap_fb
        .tasks
        .iter()
        .filter(|t| t.objective == "Admin disabled fallback")
        .map(|t| t.bot_id.as_str())
        .collect();
    assert!(fb_bots.contains(bob.id.as_str()));
    assert!(fb_bots.contains(carol.id.as_str()));
    assert!(!fb_bots.contains(admin.id.as_str()));

    runner.abort();
}
