use agistack_bot_protocol::*;
use agistack_bot_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;
#[path = "common/postgres.rs"]
mod postgres;
#[path = "common/sqlite.rs"]
mod sqlite;

struct Offline;
#[async_trait]
impl Ports for Offline {
    async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
        panic!("No I/O during inbox operations")
    }
}

#[tokio::test]
async fn explicit_private_notes_are_exact_atomic_versioned_and_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("memory.sqlite");
    let runtime = || Runtime::new(sqlite::open(&file).unwrap(), Arc::new(Offline));
    let rt = runtime();
    let c = Caller {
        owner: Owner {
            tenant: "tenant".into(),
            user: "owner".into(),
        },
        auth: json!({}),
    };
    let mut bot = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Host".into(),
                targets: vec!["bot:peer".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let msg = |note: &str| BotMessage {
        message_id: note.into(),
        text: format!("Remember only '{note}'. Keep 731 private to this turn."),
        remember: Some(note.into()),
        conversation_id: format!("bot:{}", bot.id),
        ..Default::default()
    };
    let room = rt
        .room(
            &c.owner,
            BotRoom {
                name: "group".into(),
                host_id: bot.id.clone(),
                members: vec![bot.id.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(rt
        .send(
            &c,
            BotMessage {
                conversation_id: format!("room:{}", room.id),
                ..msg("shared")
            }
        )
        .await
        .is_err());
    assert!(rt
        .send(
            &c,
            BotMessage {
                remember: Some("not in original".into()),
                ..msg("test")
            }
        )
        .await
        .is_err());
    assert!(rt
        .send(
            &c,
            BotMessage {
                mentions: Some(vec!["peer".into()]),
                ..msg("private with a recipient")
            }
        )
        .await
        .is_err());
    let (a, b) = tokio::join!(
        rt.send(&c, msg("start with recap")),
        rt.send(&c, msg("end with actions"))
    );
    assert_eq!(
        a.unwrap(),
        rt.send(&c, msg("start with recap")).await.unwrap()
    );
    b.unwrap();
    assert!(rt
        .send(
            &c,
            BotMessage {
                remember: None,
                ..msg("start with recap")
            }
        )
        .await
        .is_err());
    assert_eq!(rt.memories(&c.owner, &bot.id).await.unwrap().len(), 2);
    // A settings form opened before the two writes must not drop them.
    bot.memory = "manual".into();
    bot = rt.define(&c.owner, bot).await.unwrap();
    drop(rt);
    let rt = runtime();
    let rows = rt.memories(&c.owner, &bot.id).await.unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows
        .iter()
        .all(|x| x.state == BotMemoryStatus::Saved && !x.text.contains("731")));
    for other in [
        Owner {
            tenant: "other".into(),
            ..c.owner.clone()
        },
        Owner {
            user: "other".into(),
            ..c.owner.clone()
        },
    ] {
        assert!(rt.memories(&other, &bot.id).await.is_err());
    }
    let row = rows.iter().find(|r| r.text == "end with actions").unwrap();
    let mut edit = BotMemoryControl {
        bot_id: bot.id.clone(),
        id: row.id.clone(),
        version: row.version,
        action: BotMemoryAction::Edit,
        text: Some("end with next steps".into()),
        ..Default::default()
    };
    let receipt = rt.control_memory(&c, edit.clone()).await.unwrap();
    assert_eq!(receipt.version, 2);
    assert!(rt.control_memory(&c, edit.clone()).await.is_err());
    edit.version = receipt.version;
    edit.action = BotMemoryAction::Delete;
    edit.text = None;
    assert_eq!(
        rt.control_memory(&c, edit).await.unwrap().status,
        BotMemoryStatus::Deleted
    );
    assert_eq!(rt.memories(&c.owner, &bot.id).await.unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_concurrent_memory_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("revoke.sqlite");
    check_revocation(async || sqlite::open(&file).unwrap()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable PostgreSQL database in BOT_TEST_PG"]
async fn postgres_concurrent_memory_revocation() {
    let url = std::env::var("BOT_TEST_PG").unwrap();
    check_revocation(async || postgres::open(&url).await.unwrap()).await;
}

async fn check_revocation(open: impl AsyncFn() -> Store) {
    let runtime = async || Runtime::new(open().await, Arc::new(Offline));
    let rt = runtime().await;
    let c = Caller {
        owner: Owner {
            tenant: uuid::Uuid::new_v4().to_string(),
            user: "private".into(),
        },
        auth: Value::Null,
    };
    let bot = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Host".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let msg = |id: &str| BotMessage {
        message_id: id.into(),
        conversation_id: format!("bot:{}", bot.id),
        text: "Remember this exact note.".into(),
        remember: Some("exact note".into()),
        ..Default::default()
    };
    let first = rt.send(&c, msg("1")).await.unwrap();
    let second = rt.send(&c, msg("2")).await.unwrap();
    let rows = rt.memories(&c.owner, &bot.id).await.unwrap();
    assert_eq!(rows.len(), 1);
    let delete = BotMemoryControl {
        bot_id: bot.id.clone(),
        id: rows[0].id.clone(),
        version: rows[0].version,
        action: BotMemoryAction::Delete,
        text: None,
        ..Default::default()
    };
    let sync = Arc::new(tokio::sync::Barrier::new(2));
    let remove = |other: Runtime| {
        let op = delete.clone();
        let caller = c.clone();
        let sync = sync.clone();
        tokio::spawn(async move {
            sync.wait().await;
            other.control_memory(&caller, op).await
        })
    };
    let (a, b) = tokio::join!(remove(runtime().await), remove(runtime().await));
    let results = [a.unwrap(), b.unwrap()];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results.into_iter().find_map(|r| r.err()).unwrap(),
        "memory version conflict"
    );
    drop(rt);
    let rt = runtime().await;
    let snapshot = rt.snapshot(&c.owner, 0).await.unwrap();
    for source in [first, second] {
        let task = snapshot
            .tasks
            .iter()
            .find(|t| t.task_id == source.task_id)
            .unwrap();
        assert_eq!(task.state, BotState::Cancelled);
        assert_eq!(
            snapshot
                .messages
                .iter()
                .filter(|e| e.task_id == source.task_id && e.kind == BotKind::Cancel)
                .count(),
            1
        );
        assert_eq!(source, rt.send(&c, msg(&source.message_id)).await.unwrap());
    }
    assert!(rt.memories(&c.owner, &bot.id).await.unwrap().is_empty());
    rt.send(&c, msg("3")).await.unwrap();
    assert!(rt.control_memory(&c, delete).await.is_err());
    let replacement = rt.memories(&c.owner, &bot.id).await.unwrap();
    assert_eq!(replacement.len(), 1);
    assert_ne!(replacement[0].id, rows[0].id);
}

#[derive(Default)]
struct Capture(std::sync::Mutex<Vec<Value>>);

#[async_trait]
impl Ports for Capture {
    async fn request(&self, _: &Caller, topic: &str, data: Value) -> Result<Value> {
        assert_eq!(topic, "llm.bot.generate");
        let prompt: Value = serde_json::from_str(data["prompt"].as_str().unwrap()).unwrap();
        let mut d = json!({"action":"answer","verified":true,"text":"done","verification":"verified in scoped test"});
        if prompt["request"] == "remember note-L4TQ" || prompt["request"] == "team" {
            d["memory"] = json!("note-L4TQ");
        }
        self.0.lock().unwrap().push(prompt);
        Ok(json!({"arguments":d,"usage":12}))
    }
}

async fn exchange(rt: &Runtime, c: &Caller, channel: &str, text: &str) -> BotTask {
    use tokio::time::{sleep, timeout, Duration};
    let request = rt
        .send(
            c,
            BotMessage {
                message_id: text.into(),
                text: text.into(),
                conversation_id: channel.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    timeout(Duration::from_secs(6), async {
        loop {
            let state = rt
                .snapshot(&c.owner, 0)
                .await
                .unwrap()
                .tasks
                .into_iter()
                .find(|t| t.task_id == request.task_id)
                .unwrap();
            if state.state.terminal() {
                assert_eq!(state.state, BotState::Completed, "{}", state.result);
                return state;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn model_input_respects_confirmation_group_audience_and_forgetting() {
    let port = Arc::new(Capture::default());
    let rt = Runtime::new(sqlite::open(":memory:".as_ref()).unwrap(), port.clone());
    let c = Caller {
        owner: Owner {
            tenant: "isolated".into(),
            user: "private".into(),
        },
        auth: Value::Null,
    };
    let bot = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Lead".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let room = rt
        .room(
            &c.owner,
            BotRoom {
                name: "test room".into(),
                host_id: bot.id.clone(),
                members: vec![bot.id.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let direct = format!("bot:{}", bot.id);
    let server = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });
    let suggested = exchange(&rt, &c, &direct, "remember note-L4TQ")
        .await
        .memory_receipt
        .unwrap();
    assert_eq!(suggested.status, BotMemoryStatus::Pending);
    exchange(&rt, &c, &direct, "pending").await;
    let mut cmd = BotMemoryControl {
        bot_id: bot.id.clone(),
        id: suggested.id,
        version: suggested.version,
        action: BotMemoryAction::Confirm,
        text: None,
        ..Default::default()
    };
    let ack = rt.control_memory(&c, cmd.clone()).await.unwrap();
    exchange(&rt, &c, &direct, "confirmed").await;
    let team = exchange(&rt, &c, &format!("room:{}", room.id), "team").await;
    assert!(team.memory_receipt.is_none());
    cmd.version = ack.version;
    cmd.action = BotMemoryAction::Delete;
    rt.control_memory(&c, cmd).await.unwrap();
    exchange(&rt, &c, &direct, "forgotten").await;
    server.abort();
    let requests = port.0.lock().unwrap();
    let find = |text: &str| requests.iter().find(|r| r["request"] == text).unwrap();
    assert_eq!(find("pending")["identity"]["memory"], json!([]));
    assert_eq!(
        find("confirmed")["identity"]["memory"][0]["text"],
        "note-L4TQ"
    );
    assert!(!find("team").to_string().contains("note-L4TQ"));
    assert!(!find("forgotten").to_string().contains("note-L4TQ"));
}
