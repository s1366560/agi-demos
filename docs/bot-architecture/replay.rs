//! Measurement for the Bot architecture proposal. Run as a temporary integration
//! target in crates/bot-runtime/tests/<unique-name>/main.rs, per the guide.
use agistack_bot_protocol::{BotDefinition, BotKind, BotMessage, BotState};
use agistack_bot_runtime::{Caller, Owner, Ports, Result, Runtime, Store};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};

#[path = "../common/sqlite.rs"]
mod sqlite;

struct DirectAnswer;

#[async_trait]
impl Ports for DirectAnswer {
    async fn request(&self, _: &Caller, topic: &str, _: Value) -> Result<Value> {
        assert_eq!(topic, "llm.bot.generate");
        Ok(json!({
            "arguments":{"action":"answer","verified":true,"verification":"checked","text":"done"},
            "usage":10
        }))
    }
}

async fn measure(n: usize) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("replay.sqlite");
    let caller = Caller {
        owner: Owner {
            tenant: "local".into(),
            user: "reader".into(),
        },
        auth: Value::Null,
    };
    let key = &caller.owner;
    let open = || Runtime::new(sqlite::open(&path).unwrap(), Arc::new(DirectAnswer));
    let rt = open();
    let bot = rt
        .define(
            key,
            BotDefinition {
                name: "probe".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    for i in 0..n {
        rt.send(
            &caller,
            BotMessage {
                conversation_id: format!("bot:{}", bot.id),
                message_id: format!("m-{i}"),
                text: format!("question {i}"),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let before = rt.snapshot(key, 0).await.unwrap();
    assert_eq!(before.tasks.len(), n);
    assert!(before.tasks.iter().all(|t| t.state == BotState::Accepted));
    let expected: BTreeSet<_> = before.tasks.into_iter().map(|t| t.task_id).collect();
    let runner = rt.clone();
    let worker = tokio::spawn(async move { runner.serve().await });
    timeout(Duration::from_secs(90), async {
        loop {
            let tasks = rt.snapshot(key, 0).await.unwrap().tasks;
            if tasks.iter().all(|t| t.state == BotState::Completed) {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    worker.abort();
    let _ = worker.await;
    drop(rt);
    let db = rusqlite::Connection::open(&path).unwrap();
    let saved: usize = db
        .query_row(
            "SELECT count(DISTINCT item) FROM plugin_journal_entries WHERE category='summary'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(saved, n);
    drop(db);

    let rt = open();
    let began = Instant::now();
    let latest = rt.snapshot(key, 0).await.unwrap();
    let snapshot_bytes = serde_json::to_vec(&latest).unwrap().len();
    let snapshot_time = began.elapsed();
    let legacy = rt.changes(key, latest.revision).await.unwrap();
    let idle = rt.event_page(key, latest.revision, 0).await.unwrap();
    let legacy_bytes = serde_json::to_vec(&legacy).unwrap().len();
    let idle_bytes = serde_json::to_vec(&idle).unwrap().len();
    assert_eq!(idle.has_more, Some(false));
    assert!(idle_bytes < legacy_bytes);
    println!("n={n} snapshot_bytes={snapshot_bytes} snapshot_time={snapshot_time:?} legacy_idle_bytes={legacy_bytes} compact_idle_bytes={idle_bytes}");
    for start in [before.revision, 0] {
        let mut cursor = start;
        let mut bytes = 0;
        let began = Instant::now();
        let mut completed = BTreeSet::new();
        let mut results = BTreeSet::new();
        let mut pages = Vec::new();
        loop {
            let page = rt.changes(key, cursor).await.unwrap();
            if page.revision == cursor {
                break;
            }
            assert!(page.revision > cursor);
            bytes += serde_json::to_vec(&page).unwrap().len();
            cursor = page.revision;
            for event in page.messages {
                if event.kind == BotKind::Result {
                    results.insert(event.task_id);
                }
            }
            for task in page.tasks {
                if task.state == BotState::Completed {
                    completed.insert(task.task_id);
                } else {
                    completed.remove(&task.task_id);
                }
            }
            pages.push((cursor, results.len(), completed.len()));
        }
        assert_eq!(results, expected);
        let missing = expected.difference(&completed).count();
        println!("n={n} saved={saved} after={start} pages={pages:?} missing={missing} bytes={bytes} elapsed={:?}", began.elapsed());
        assert_eq!(completed, expected);
    }
}

#[tokio::test]
async fn measure_replay_coverage() {
    for n in [64, 65, 95, 96, 97, 200] {
        measure(n).await;
    }
}
