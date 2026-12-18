use agistack_bot_protocol::*;
use agistack_bot_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::time::{sleep, timeout};

#[derive(Default)]
struct Model {
    writes: AtomicUsize,
}
#[async_trait]
impl Ports for Model {
    async fn request(&self, _: &Caller, topic: &str, data: Value) -> Result<Value> {
        match topic {
            "tools.catalog" => Ok(json!({"tools":[{"name":"write","binding":"opaque"}]})),
            "tools.invoke" => {
                assert_eq!(data["arguments"]["path"], "note");
                self.writes.fetch_add(1, Ordering::SeqCst);
                Ok(json!({"output":"written"}))
            }
            "llm.bot.generate" => {
                let prompt: Value = serde_json::from_str(data["prompt"].as_str().unwrap()).unwrap();
                if matches!(prompt["request"].as_str(), Some("team" | "check")) {
                    assert!(
                        prompt.get("untrusted_references").is_none(),
                        "private library included in group prompt"
                    );
                }
                let updates = prompt["updates"].as_array().unwrap();
                let d = match prompt["request"].as_str().unwrap() {
                    "wait" => {
                        sleep(Duration::from_secs(30)).await;
                        json!({"action":"fail","text":"late"})
                    }
                    "write" if updates.is_empty() => {
                        json!({"action":"tool","text":"writing","tool":"write","arguments":{"path":"note","content":"ok"}})
                    }
                    "ask" if updates.is_empty() => json!({"action":"ask","text":"what?"}),
                    "team" if updates.is_empty() => {
                        json!({"action":"delegate","text":"checking","assignments":[{"objective":"check","target":prompt["targets"][0]["target"]}]})
                    }
                    "bad" => json!({"action":"answer","text":"unchecked"}),
                    _ => {
                        json!({"action":"answer","verified":true,"text":"done","verification":"checked inputs"})
                    }
                };
                Ok(json!({"arguments":d,"usage":10}))
            }
            _ => Err("unexpected provider".into()),
        }
    }
}

fn user() -> Caller {
    Caller {
        owner: Owner {
            tenant: "test".into(),
            user: uuid::Uuid::new_v4().to_string(),
        },
        auth: Value::Null,
    }
}
async fn define(r: &Runtime, c: &Caller, name: &str) -> BotDefinition {
    r.define(
        &c.owner,
        BotDefinition {
            name: name.into(),
            workspace: ".".into(),
            tools: vec!["write".into()],
            ..Default::default()
        },
    )
    .await
    .unwrap()
}
fn msg(b: &BotDefinition, text: &str) -> BotMessage {
    BotMessage {
        conversation_id: format!("bot:{}", b.id),
        message_id: uuid::Uuid::new_v4().to_string(),
        text: text.into(),
        ..Default::default()
    }
}
fn serve(rt: &Runtime) -> tokio::task::JoinHandle<()> {
    let rt = rt.clone();
    tokio::spawn(async move { rt.serve().await })
}
async fn wait(r: &Runtime, c: &Caller, t: &str, state: BotState) -> BotTask {
    timeout(Duration::from_secs(5), async {
        loop {
            let task = r
                .snapshot(&c.owner, 0)
                .await
                .unwrap()
                .tasks
                .into_iter()
                .find(|j| j.task_id == t)
                .unwrap();
            if task.state == state {
                return task;
            }
            assert!(!task.state.terminal(), "{task:?}");
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap()
}
async fn suite(db: Store) {
    let model = Arc::new(Model::default());
    let r = Runtime::new(db.clone(), model.clone());
    let c = user();
    let b = define(&r, &c, "A").await;
    let same = msg(&b, "wait");
    let (x, y) = tokio::join!(r.send(&c, same.clone()), r.send(&c, same.clone()));
    let first = x.unwrap();
    assert_eq!(first, y.unwrap());
    assert!(r
        .send(
            &c,
            BotMessage {
                text: "different".into(),
                ..same
            }
        )
        .await
        .is_err());
    for key in [
        Owner {
            tenant: "other".into(),
            ..c.owner.clone()
        },
        user().owner,
    ] {
        assert!(r.snapshot(&key, 0).await.unwrap().bots.is_empty());
    }
    let w1 = serve(&r);
    let w2 = serve(&Runtime::new(db.clone(), model.clone()));
    wait(&r, &c, &first.task_id, BotState::Planning).await;
    let next = r.send(&c, msg(&b, "write")).await.unwrap();
    let pending = wait(&r, &c, &next.task_id, BotState::WaitingApproval).await;
    assert_eq!(r.status(&c.owner).await.unwrap().pending_approvals, 1);
    assert_eq!(model.writes.load(Ordering::SeqCst), 0);
    r.control(
        &c,
        BotControl {
            action: "cancel".into(),
            task_id: first.task_id.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    wait(&r, &c, &first.task_id, BotState::Cancelled).await;
    w1.abort();
    w2.abort();
    let restarted = Runtime::new(db, model.clone());
    let w = serve(&restarted);
    let mut approval = BotControl {
        task_id: next.task_id.clone(),
        action: "approve".into(),
        ..Default::default()
    };
    assert!(restarted.control(&c, approval.clone()).await.is_err());
    approval.approval_id = pending.approval_id;
    restarted.control(&c, approval.clone()).await.unwrap();
    assert!(restarted.control(&c, approval).await.is_err());
    wait(&r, &c, &next.task_id, BotState::Completed).await;
    assert_eq!(model.writes.load(Ordering::SeqCst), 1);
    let old = r.snapshot(&c.owner, 0).await.unwrap();
    let ack = r.send(&c, msg(&b, "ask")).await.unwrap();
    wait(&r, &c, &ack.task_id, BotState::WaitingInput).await;
    let resumed = r
        .send(
            &c,
            BotMessage {
                reply_to: Some(ack.task_id.clone()),
                ..msg(&b, "answer")
            },
        )
        .await
        .unwrap();
    assert_eq!(resumed.request_id, ack.request_id);
    wait(&r, &c, &ack.task_id, BotState::Completed).await;
    let changes = r.snapshot(&c.owner, old.revision).await.unwrap();
    assert_eq!(changes.tasks.len(), 1);
    assert!(changes.messages.iter().all(|e| e.seq > old.revision));
    w.abort();
}
#[tokio::test]
async fn sqlite_atomic_inbox_concurrency_recovery() {
    let dir = tempfile::tempdir().unwrap();
    suite(sqlite::open(&dir.path().join("bot.db")).unwrap()).await
}
#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database in BOT_TEST_PG"]
async fn postgres_atomic_inbox_concurrency_recovery() {
    suite(
        postgres::open(&std::env::var("BOT_TEST_PG").unwrap())
            .await
            .unwrap(),
    )
    .await
}
#[tokio::test]
async fn group_snapshot_verification_and_permission_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let model = Arc::new(Model::default());
    let c = user();
    let r = Runtime::new(sqlite::open(&path).unwrap(), model.clone());
    let mut a = define(&r, &c, "A").await;
    let b = define(&r, &c, "B").await;
    for member in [&a, &b] {
        r.save_material(
            &c,
            BotMaterialInput {
                conversation_id: format!("bot:{}", member.id),
                title: "Private".into(),
                content: "private text".into(),
                kind: "file".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let room = r
        .room(
            &c.owner,
            BotRoom {
                name: "team".into(),
                host_id: a.id.clone(),
                members: vec![a.id.clone(), b.id.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let sent = r
        .send(
            &c,
            BotMessage {
                conversation_id: format!("room:{}", room.id),
                mentions: Some(vec![b.id.clone()]),
                ..msg(&a, "team")
            },
        )
        .await
        .unwrap();
    drop(r);
    let r = Runtime::new(sqlite::open(&path).unwrap(), model.clone());
    let w = serve(&r);
    wait(&r, &c, &sent.task_id, BotState::Completed).await;
    let snap = r.snapshot(&c.owner, 0).await.unwrap();
    let kinds = snap.messages.iter().map(|e| e.kind).collect::<Vec<_>>();
    assert_eq!(
        serde_json::to_value(kinds).unwrap(),
        json!([
            "message.send",
            "task.accepted",
            "task.progress",
            "task.delegate",
            "task.accepted",
            "task.result",
            "task.result"
        ])
    );
    assert_eq!(snap.tasks.len(), 2);
    assert!(snap
        .tasks
        .iter()
        .all(|t| t.state == BotState::Completed && t.root_task_id == sent.task_id));
    assert_eq!(snap.messages[3].from, format!("bot:{}", a.id));
    assert_eq!(snap.messages[3].to, format!("bot:{}", b.id));
    assert_eq!(snap.messages[4].from, format!("bot:{}", b.id));
    assert_eq!(snap.messages[4].to, format!("bot:{}", a.id));
    assert_eq!(
        snap.messages[4].reply_to.as_ref(),
        Some(&snap.messages[3].message_id)
    );
    assert!(!snap.messages[4].in_chat());
    let bad = r.send(&c, msg(&a, "bad")).await.unwrap();
    let paused = wait(&r, &c, &bad.task_id, BotState::WaitingInput).await;
    assert!(paused.result.is_empty());
    assert!(!r
        .snapshot(&c.owner, 0)
        .await
        .unwrap()
        .messages
        .iter()
        .any(|m| m.task_id == bad.task_id && m.kind == BotKind::Result));
    let write = r.send(&c, msg(&a, "write")).await.unwrap();
    let task = wait(&r, &c, &write.task_id, BotState::WaitingApproval).await;
    a.tools.clear();
    r.define(&c.owner, a.clone()).await.unwrap();
    assert!(r.define(&c.owner, a).await.is_err());
    wait(&r, &c, &write.task_id, BotState::Cancelled).await;
    assert!(r
        .control(
            &c,
            BotControl {
                task_id: write.task_id,
                action: "approve".into(),
                approval_id: task.approval_id,
                ..Default::default()
            }
        )
        .await
        .is_err());
    assert_eq!(model.writes.load(Ordering::SeqCst), 0);
    w.abort();
}

#[tokio::test]
async fn changed_provider_requires_a_fresh_grant() {
    let c = user();
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Model::default());
    let rt = Runtime::new(sqlite::open(&dir.path().join("db")).unwrap(), model.clone());
    let mut b = define(&rt, &c, "A").await;
    b.preapproved.push("write".into());
    let b = rt
        .define_bound(
            &c.owner,
            b,
            [("write".into(), "previous-binding".into())].into(),
        )
        .await
        .unwrap();
    let w = serve(&rt);
    let sent = rt.send(&c, msg(&b, "write")).await.unwrap();
    wait(&rt, &c, &sent.task_id, BotState::WaitingApproval).await;
    assert_eq!(model.writes.load(Ordering::SeqCst), 0);
    let mut b = b;
    b.preapproved.clear();
    let mut b = rt.define(&c.owner, b).await.unwrap();
    b.preapproved.push("write".into());
    let b = rt
        .define_bound(&c.owner, b, [("write".into(), "opaque".into())].into())
        .await
        .unwrap();
    let sent = rt.send(&c, msg(&b, "write")).await.unwrap();
    wait(&rt, &c, &sent.task_id, BotState::Completed).await;
    assert_eq!(model.writes.load(Ordering::SeqCst), 1);
    w.abort()
}

#[tokio::test]
async fn read_cursors_exclude_hidden_events_muted_bots_and_later_replies() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(
        sqlite::open(&dir.path().join("db")).unwrap(),
        Arc::new(Model::default()),
    );
    let caller = user();
    let mut b = define(&runtime, &caller, "Test").await;
    let first = runtime.send(&caller, msg(&b, "one")).await.unwrap();
    assert_eq!(runtime.status(&caller.owner).await.unwrap().unread, 0);
    let worker = serve(&runtime);
    wait(&runtime, &caller, &first.task_id, BotState::Completed).await;
    let before = runtime.snapshot(&caller.owner, 0).await.unwrap();
    let seen = before.messages.last().unwrap().seq;
    let second = runtime.send(&caller, msg(&b, "two")).await.unwrap();
    wait(&runtime, &caller, &second.task_id, BotState::Completed).await;
    assert_eq!(runtime.status(&caller.owner).await.unwrap().unread, 2);
    for through in [seen, seen - 1] {
        runtime
            .control(
                &caller,
                BotControl {
                    action: "read".into(),
                    text: Some(format!("bot:{}", b.id)),
                    through_seq: Some(through),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(runtime.status(&caller.owner).await.unwrap().unread, 1);
    }
    b.muted = Some(true);
    runtime.define(&caller.owner, b).await.unwrap();
    assert_eq!(runtime.status(&caller.owner).await.unwrap().unread, 0);
    worker.abort();
}

#[path = "common/sqlite.rs"]
mod sqlite;

#[path = "common/postgres.rs"]
mod postgres;

#[derive(Default)]
struct Starting {
    online: AtomicUsize,
    dispatches: AtomicUsize,
}
#[async_trait]
impl Ports for Starting {
    fn ready(&self, _caller: &Caller, topic: &str) -> bool {
        let stage = self.online.load(Ordering::SeqCst);
        match topic {
            "llm.bot.generate" => stage >= 1,
            "tools.invoke.bot_workspace" => stage >= 2,
            _ => false,
        }
    }
    async fn request(&self, caller: &Caller, topic: &str, data: Value) -> Result<Value> {
        self.dispatches.fetch_add(1, Ordering::SeqCst);
        Model::default().request(caller, topic, data).await
    }
}

#[tokio::test]
async fn restart_waits_for_required_providers_and_activation_wakes_work() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("restart.db");
    let starting = Arc::new(Starting::default());
    let rt = Runtime::new(sqlite::open(&path).unwrap(), starting.clone());
    let c = user();
    let b = define(&rt, &c, "Startup").await;
    let sent = rt.send(&c, msg(&b, "resume")).await.unwrap();
    drop(rt);
    let resumed = Runtime::new(sqlite::open(&path).unwrap(), starting.clone());
    let worker = serve(&resumed);
    for online in 0..2 {
        starting.online.store(online, Ordering::SeqCst);
        resumed.wake();
        sleep(Duration::from_millis(220)).await;
        assert_eq!(starting.dispatches.load(Ordering::SeqCst), 0);
        wait(&resumed, &c, &sent.task_id, BotState::Accepted).await;
    }
    starting.online.store(2, Ordering::SeqCst);
    resumed.wake();
    wait(&resumed, &c, &sent.task_id, BotState::Completed).await;
    worker.abort();
}

#[tokio::test]
async fn saturated_pool_resumes_the_remaining_owners_before_restarting_the_page() {
    struct Blocked {
        calls: tokio::sync::mpsc::UnboundedSender<String>,
        gate: tokio::sync::Semaphore,
    }
    #[async_trait]
    impl Ports for Blocked {
        async fn request(&self, caller: &Caller, topic: &str, data: Value) -> Result<Value> {
            // Hold the first provider boundary after the durable claim. Waiting
            // for model generation would also benchmark 80 unrelated context
            // builds and metering commits before testing the page cursor.
            if topic == "tools.catalog" {
                self.calls.send(caller.owner.user.clone()).unwrap();
                self.gate.acquire().await.unwrap().forget();
                // Settle exactly one claim without launching more providers.
                // The next owner must be served even on a failed lookup.
                return Err("catalog unavailable".into());
            }
            Model::default().request(caller, topic, data).await
        }
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ports = Arc::new(Blocked {
        calls: tx,
        gate: tokio::sync::Semaphore::new(0),
    });
    let rt = Runtime::new(sqlite::open(":memory:".as_ref()).unwrap(), ports.clone());
    // First decisions are interactive. Fill both the 64 execution
    // slots and the 16 interactive slots before releasing one worker.
    const CAPACITY: usize = 64 + 16;
    let last = format!("user-{CAPACITY:02}");
    for i in 0..=CAPACITY {
        let mut c = user();
        c.owner.user = format!("user-{i:02}");
        let b = define(&rt, &c, "Worker").await;
        rt.send(&c, msg(&b, "first")).await.unwrap();
        if i == 0 {
            rt.send(&c, msg(&b, "second")).await.unwrap();
        }
    }
    let worker = serve(&rt);
    let mut started = std::collections::BTreeSet::new();
    timeout(Duration::from_secs(8), async {
        for _ in 0..CAPACITY {
            let owner = rx.recv().await.unwrap();
            assert_ne!(owner, last);
            assert!(started.insert(owner), "a queued owner was skipped");
        }
        assert!(rx.is_empty());
        ports.gate.add_permits(1);
        assert_eq!(rx.recv().await.unwrap(), last);
    })
    .await
    .unwrap_or_else(|_| panic!("fairness stalled after {} distinct owners", started.len()));
    worker.abort();
}

#[path = "workflow/coordination.rs"]
mod coordination;

#[path = "workflow/answers.rs"]
mod answers;
