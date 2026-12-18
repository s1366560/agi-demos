//! Independently opened queues must agree on admission, even when an old
//! process's local view still says it is current.
use agistack_bot_protocol::{BotDefinition, BotMessage, BotState};
use agistack_bot_runtime::{Caller, Owner, Ports, Publication, Result, Runtime, Store};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use tokio::{
    sync::Semaphore,
    time::{sleep, timeout, Duration},
};
#[path = "common/sqlite.rs"]
mod sqlite;

fn owner() -> Caller {
    Caller {
        owner: Owner {
            tenant: "org".into(),
            user: uuid::Uuid::new_v4().to_string(),
        },
        auth: Value::Null,
    }
}
fn message(id: &str, room: &str) -> BotMessage {
    BotMessage {
        message_id: id.into(),
        conversation_id: room.into(),
        text: id.into(),
        ..Default::default()
    }
}
async fn room(rt: &Runtime, c: &Caller) -> String {
    let b = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "rollout".into(),
                concurrency: 8,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    format!("bot:{}", b.id)
}
struct Model {
    version: &'static str,
    current: AtomicBool,
    grant: AtomicBool,
    entered: Semaphore,
    resume: Semaphore,
    calls: AtomicUsize,
    route: AtomicBool,
}
impl Model {
    fn new(version: &'static str) -> Arc<Self> {
        Arc::new(Self {
            version,
            current: AtomicBool::new(true),
            grant: AtomicBool::new(true),
            entered: Semaphore::new(0),
            resume: Semaphore::new(0),
            calls: AtomicUsize::new(0),
            route: AtomicBool::new(true),
        })
    }
}
#[async_trait]
impl Ports for Model {
    fn is_current(&self) -> bool {
        self.current.load(Ordering::SeqCst)
    }
    fn authorized(&self, _: &Caller, _: &str) -> bool {
        self.grant.load(Ordering::SeqCst)
    }
    async fn route(&self, _: &Caller, conversation_id: &str) -> Result<(String, String)> {
        if !self.route.load(Ordering::SeqCst) {
            return Err("route disabled".into());
        }
        Ok((
            "bot".into(),
            conversation_id.strip_prefix("bot:").unwrap().into(),
        ))
    }
    async fn request(&self, _: &Caller, topic: &str, data: Value) -> Result<Value> {
        assert_eq!(topic, "llm.bot.generate");
        let p: Value = serde_json::from_str(data["prompt"].as_str().unwrap()).unwrap();
        self.calls.fetch_add(1, Ordering::SeqCst);
        if p["request"] == "held" {
            self.entered.add_permits(1);
            self.resume.acquire().await.unwrap().forget();
        }
        Ok(
            json!({"arguments":{"action":"answer","verified":true,"verification":"checked","text":self.version}}),
        )
    }
}
async fn done(rt: &Runtime, c: &Caller, id: &str, expected: &str) {
    timeout(Duration::from_secs(15), async {
        loop {
            let snapshot = rt.snapshot(&c.owner, 0).await.unwrap();
            let task = snapshot.tasks.iter().find(|t| t.task_id == id).unwrap();
            if task.state.terminal() {
                assert_eq!(task.state, BotState::Completed);
                assert_eq!(task.result, expected);
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn sqlite_competing_workers_overlapping_rpc_rollback_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("bot.db");
    let releases = Publication::default();
    let model1 = Model::new("v1");
    let model2 = Model::new("v2");
    let rt = |model: Arc<Model>, releases: &Publication| {
        let code = model.version;
        Runtime::new(sqlite::open(&db).unwrap(), model).with_publication(releases, code)
    };
    let x = rt(model1.clone(), &releases);
    assert!(!x.published());
    x.publish().await.unwrap();
    assert!(x.published());
    let c = owner();
    let room = room(&x, &c).await;
    let receipt = x.send(&c, message("held", &room)).await.unwrap();
    let run = x.clone();
    let old = tokio::spawn(async move { run.serve().await });
    timeout(Duration::from_secs(10), model1.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let state = || {
        let row:String = rusqlite::Connection::open(&db).unwrap().query_row(
            "SELECT body FROM plugin_journal_state WHERE plugin_id='agistack.bot' AND tenant='org' AND owner=?1",
            [&c.owner.user], |row| row.get(0)).unwrap();
        serde_json::from_str::<Value>(&row).unwrap()["jobs"][&receipt.task_id].clone()
    };
    let held = state();
    let y = rt(model2.clone(), &releases);
    model2.current.store(false, Ordering::SeqCst);
    assert!(y.publish().await.is_err());
    assert!(!y.published());
    model2.current.store(true, Ordering::SeqCst);
    y.publish().await.unwrap();
    let stale = rt(Model::new("v1"), &Publication::default());
    assert!(stale.publish().await.is_err());
    assert!(!stale.published());
    let r = y.send(&c, message("next", &room)).await.unwrap();
    x.wake();
    sleep(Duration::from_millis(350)).await;
    assert_eq!(model1.calls.load(Ordering::SeqCst), 1);
    let run = y.clone();
    let new = tokio::spawn(async move { run.serve().await });
    done(&y, &c, &r.task_id, "v2").await;
    model2.route.store(false, Ordering::SeqCst);
    assert_eq!(
        y.send(&c, message("held", &room)).await.unwrap().request_id,
        receipt.request_id
    );
    assert!(y.send(&c, message("blocked", &room)).await.is_err());
    model1.current.store(false, Ordering::SeqCst);
    timeout(Duration::from_secs(4), async {
        while state()["due"].as_i64() <= held["due"].as_i64() {
            sleep(Duration::from_millis(60)).await;
        }
    })
    .await
    .expect("a retired worker must renew its in-flight job");
    assert_eq!(state()["fence"], held["fence"]);
    model1.resume.add_permits(1);
    done(&y, &c, &receipt.task_id, "v1").await;
    let restored = rt(Model::new("v1"), &releases);
    restored.publish().await.unwrap();
    let followup = restored.send(&c, message("restored", &room)).await.unwrap();
    let run = restored.clone();
    let back = tokio::spawn(async move { run.serve().await });
    done(&restored, &c, &followup.task_id, "v1").await;
    assert_eq!(model2.calls.load(Ordering::SeqCst), 1);
    old.abort();
    new.abort();
    back.abort();
}

#[path = "publication/postgres.rs"]
mod postgres;
#[path = "publication/recovery.rs"]
mod recovery;
#[path = "publication/uncertain.rs"]
mod uncertain;
