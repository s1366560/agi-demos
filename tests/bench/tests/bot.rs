//! Durable inbox latency with all execution slots already occupied.
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agistack_bot_protocol::{BotDefinition, BotMessage, BotState};
use agistack_bot_runtime::{Caller, Owner, Ports, Publication, Result, Runtime, Store};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tokio::time::timeout;

const SAMPLES: usize = 48;
const MAX_P95: Duration = Duration::from_millis(250);
const WATCHDOG: Duration = Duration::from_secs(5);

struct BusyModel(Semaphore);

#[async_trait]
impl Ports for BusyModel {
    async fn request(&self, _: &Caller, topic: &str, data: Value) -> Result<Value> {
        assert_eq!(topic, "llm.bot.generate");
        let prompt: Value = serde_json::from_str(data["prompt"].as_str().unwrap()).unwrap();
        if prompt["request"] == "Progress?" {
            return Ok(
                json!({"arguments":{"action":"status","text":"Still working",
                "task_id":prompt["active_tasks"][0]["task_id"]}}),
            );
        }
        self.0.add_permits(1);
        std::future::pending().await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn durable_inbox_ack_under_concurrent_execution() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("bot.sqlite");
    let caller = Caller {
        owner: Owner {
            tenant: "bench".into(),
            user: "owner".into(),
        },
        auth: Value::Null,
    };
    let model = Arc::new(BusyModel(Semaphore::new(0)));
    let releases = Publication::default();
    let mut rt = Runtime::new(sqlite::open(&db).unwrap(), model.clone())
        .with_publication(&releases, "bench-v1");
    let bot = rt
        .define(
            &caller.owner,
            BotDefinition {
                name: "Inbox benchmark".into(),
                concurrency: 2,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let message = |n: usize| BotMessage {
        message_id: format!("sample-{n}"),
        conversation_id: format!("bot:{}", bot.id),
        text: format!("Analyze report {n}"),
        ..Default::default()
    };
    let runner = rt.clone();
    let worker = tokio::spawn(async move { runner.serve().await });
    for n in 0..2 {
        rt.send(&caller, message(n)).await.unwrap();
    }
    timeout(WATCHDOG, model.0.acquire_many(2))
        .await
        .expect("Both model calls must be in flight")
        .unwrap()
        .forget();

    let status = rt
        .send(
            &caller,
            BotMessage {
                text: "Progress?".into(),
                ..message(2)
            },
        )
        .await
        .unwrap();
    timeout(WATCHDOG, async {
        loop {
            let snap = rt.snapshot(&caller.owner, 0).await.unwrap();
            let reply = snap
                .tasks
                .iter()
                .find(|t| t.task_id == status.task_id)
                .unwrap();
            if reply.state.terminal() {
                assert_eq!(reply.result, "Still working");
                assert_eq!(reply.control, Some(true));
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("Reserved capacity must serve a status query");
    rt.send(&caller, message(3)).await.unwrap();
    timeout(WATCHDOG, model.0.acquire())
        .await
        .expect("The reserved reply slot must be occupied")
        .unwrap()
        .forget();

    let mut durations = Vec::with_capacity(SAMPLES);
    let mut expected = BTreeSet::new();
    let mut successor = None;
    for n in 4..(4 + SAMPLES) {
        if n == 4 + SAMPLES / 2 {
            rt = Runtime::new(sqlite::open(&db).unwrap(), model.clone())
                .with_publication(&releases, "bench-v2");
            rt.publish().await.unwrap();
            let next = rt.clone();
            successor = Some(tokio::spawn(async move { next.serve().await }));
        }
        let input = message(n);
        let start = Instant::now();
        let receipt = timeout(WATCHDOG, rt.send(&caller, input))
            .await
            .expect("Inbox blocked on execution")
            .unwrap();
        durations.push(start.elapsed());
        assert_eq!(receipt.message_id, format!("sample-{n}"));
        assert!(expected.insert(receipt.task_id));
    }

    // Read the committed tasks through an independent connection before any
    // model call can return. An in-memory acknowledgement would fail here.
    let observer = Runtime::new(sqlite::open(&db).unwrap(), model);
    let snapshot = observer.snapshot(&caller.owner, 0).await.unwrap();
    let actual = snapshot
        .tasks
        .into_iter()
        .filter(|t| t.state == BotState::Accepted)
        .map(|t| t.task_id)
        .collect::<BTreeSet<_>>();
    assert_eq!(actual, expected);
    let next = successor.unwrap();
    next.abort();
    assert!(next.await.unwrap_err().is_cancelled());
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());

    durations.sort_unstable();
    let p95 = durations[(SAMPLES * 95).div_ceil(100) - 1];
    println!("Bot inbox ACK ({SAMPLES} SQLite commits across two versions, 3 blocked model calls) p50={:?} p95={:?} max={:?}",
        durations[SAMPLES/2], p95, durations.last().unwrap());
    assert!(p95 < MAX_P95, "Bot ACK p95 {p95:?} exceeded {MAX_P95:?}");
}

#[path = "../../../crates/bot-runtime/tests/common/sqlite.rs"]
mod sqlite;
