use agistack_bot_protocol::*;
use agistack_bot_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;
struct NoTools;
#[async_trait]
impl Ports for NoTools {
    async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
        panic!("unexpected network I/O")
    }
}
async fn verify(db: Store) {
    let key = Owner {
        tenant: "test".into(),
        user: uuid::Uuid::new_v4().to_string(),
    };
    let other = Owner {
        tenant: "other".into(),
        ..key.clone()
    };
    let rt = Runtime::new(db.clone(), Arc::new(NoTools));
    let b = rt
        .define(
            &key,
            BotDefinition {
                name: "Editor".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let c = Caller {
        owner: key.clone(),
        auth: json!({}),
    };
    let channel = format!("bot:{}", b.id);
    let doc = rt
        .save_material(
            &c,
            BotMaterialInput {
                conversation_id: channel.clone(),
                kind: "file".into(),
                title: "report.txt".into(),
                content: "report".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(doc.version, 1);
    assert_eq!(doc.digest.len(), 64);
    assert!(rt.material(&other, &channel, &doc.id, 1).await.is_err());
    assert!(rt.material(&key, "bot:other", &doc.id, 1).await.is_err());
    assert!(rt
        .save_material(
            &c,
            BotMaterialInput {
                conversation_id: channel.clone(),
                kind: "link".into(),
                source: "https://127.0.0.1/".into(),
                ..Default::default()
            }
        )
        .await
        .is_err());
    for i in 0..72 {
        rt.send(
            &c,
            BotMessage {
                conversation_id: channel.clone(),
                text: i.to_string(),
                message_id: format!("m{i}"),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let rt = Runtime::new(db, Arc::new(NoTools));
    assert_eq!(rt.snapshot(&key, 0).await.unwrap().messages.len(), 96);
    let replay = rt.changes(&key, 0).await.unwrap();
    assert_eq!(replay.messages.len(), 144);
    assert_eq!(replay.messages[0].message_id, "m0");
    let page = rt.history(&key, &channel, "", 0).await.unwrap();
    assert_eq!(page.len(), 50);
    let page2 = rt.history(&key, &channel, "", page[0].seq).await.unwrap();
    assert_eq!(page2.len(), 50);
    assert!(page2.last().unwrap().seq < page[0].seq);
    let page3 = rt.history(&key, &channel, "", page2[0].seq).await.unwrap();
    assert_eq!(page3.len(), 44);
    assert_eq!(page3[0].message_id, "m0");
    assert!(rt
        .history(&other, &channel, "", 0)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        rt.material(&key, &channel, &doc.id, 1)
            .await
            .unwrap()
            .content,
        "report"
    );
    assert_eq!(
        rt.materials(&key, &channel, 0).await.unwrap()[0].title,
        "report.txt"
    );
}
#[tokio::test]
async fn paged_sqlite_history() {
    verify(sqlite::open(std::path::Path::new(":memory:")).unwrap()).await
}
#[tokio::test]
#[ignore = "requires BOT_TEST_PG"]
async fn paged_pg_history() {
    verify(
        postgres::open(&std::env::var("BOT_TEST_PG").unwrap())
            .await
            .unwrap(),
    )
    .await
}

#[tokio::test]
async fn archived_replies_are_idempotent_and_can_still_be_quoted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.sqlite");
    let c = Caller {
        owner: Owner {
            tenant: "t".into(),
            user: "u".into(),
        },
        auth: Value::Null,
    };
    let rt = Runtime::new(sqlite::open(&path).unwrap(), Arc::new(NoTools));
    let b = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "history".into(),
                instructions: "a".repeat(2000),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let msg = |n| BotMessage {
        conversation_id: format!("bot:{}", b.id),
        message_id: format!("msg-{n}"),
        text: "hello".into(),
        ..Default::default()
    };
    let first = rt.send(&c, msg(0)).await.unwrap();
    for n in 0..100 {
        let receipt = rt.send(&c, msg(n)).await.unwrap();
        rt.control(
            &c,
            BotControl {
                task_id: receipt.task_id.clone(),
                action: "cancel".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let db = rusqlite::Connection::open(&path).unwrap();
    let body: String = db
        .query_row("select body from plugin_journal_state", [], |r| r.get(0))
        .unwrap();
    let record: Value = serde_json::from_str(&body).unwrap();
    assert!(record["jobs"].as_object().unwrap().len() <= 64);
    assert!(record["receipts"].as_object().unwrap().is_empty());
    assert_eq!(rt.send(&c, msg(0)).await.unwrap(), first);
    let changed = BotMessage {
        text: "different".into(),
        ..msg(0)
    };
    assert!(rt.send(&c, changed).await.unwrap_err().contains("conflict"));
    let reply = BotMessage {
        reply_to: Some(first.task_id.clone()),
        ..msg(101)
    };
    assert_ne!(rt.send(&c, reply).await.unwrap().task_id, first.task_id);
    let mut cursor = 0;
    let mut entries = vec![];
    loop {
        let next = rt.changes(&c.owner, cursor).await.unwrap();
        if next.revision == cursor {
            break;
        }
        assert!(next.revision > cursor);
        cursor = next.revision;
        entries.extend(next.messages);
    }
    assert_eq!(
        entries
            .iter()
            .filter(|e| e.kind == BotKind::Cancelled)
            .count(),
        100
    );
    assert!(entries.windows(2).all(|w| w[0].seq < w[1].seq));
    let read_through = entries
        .iter()
        .filter(|e| e.kind == BotKind::Cancelled)
        .nth(90)
        .unwrap()
        .seq;
    rt.control(
        &c,
        BotControl {
            action: "read".into(),
            text: Some(msg(0).conversation_id),
            through_seq: Some(read_through),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let remaining = entries
        .iter()
        .filter(|e| e.in_chat() && e.from != "user" && e.seq > read_through)
        .count();
    assert_eq!(
        rt.status(&c.owner).await.unwrap().unread as usize,
        remaining
    );
}

struct ReferenceModel(std::sync::atomic::AtomicUsize);
#[async_trait]
impl Ports for ReferenceModel {
    async fn request(&self, _: &Caller, topic: &str, value: Value) -> Result<Value> {
        match topic {
            "tools.invoke.bot_reference" => {
                assert_eq!(value["url"], "https://example.org/stats");
                let i = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(json!({"body":format!("untrusted data {i}")}))
            }
            "llm.bot.generate" => {
                let prompt: Value =
                    serde_json::from_str(value["prompt"].as_str().unwrap()).unwrap();
                let references = prompt["untrusted_references"].as_str().unwrap();
                assert!(references.contains("untrusted data 1"));
                assert!(!references.contains("untrusted data 0"));
                Ok(json!({"arguments":{"action":"answer","text":"checked",
                    "verified":true,"verification":"checked against the supplied counts",
                    "artifact":{"kind":"page","title":"Conversion","content":"84 / 600 = 14%"}}}))
            }
            "tools.catalog" => Ok(json!({"tools":[]})),
            _ => panic!("unexpected tool call"),
        }
    }
}

#[tokio::test]
async fn public_snapshots_are_immutable_and_artifact_commits_with_the_result() {
    let db = sqlite::open(std::path::Path::new(":memory:")).unwrap();
    let c = Caller {
        owner: Owner {
            tenant: "t".into(),
            user: "u".into(),
        },
        auth: Value::Null,
    };
    let rt = Runtime::new(db, Arc::new(ReferenceModel(Default::default())));
    let mut b = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Summary".into(),
                allow_public_links: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let channel = format!("bot:{}", b.id);
    let old = rt
        .save_material(
            &c,
            BotMaterialInput {
                conversation_id: channel.clone(),
                kind: "link".into(),
                source: "https://example.org/stats#detail".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let refresh = BotMaterialInput {
        conversation_id: channel.clone(),
        refresh_id: Some(old.id.clone()),
        ..Default::default()
    };
    let new = rt.save_material(&c, refresh.clone()).await.unwrap();
    assert_ne!(new.digest, old.digest);
    assert_eq!(new.version, 2);
    assert_eq!(
        rt.material(&c.owner, &channel, &old.id, old.version)
            .await
            .unwrap(),
        old
    );
    assert_eq!(
        rt.material(&c.owner, &channel, &old.id, 0).await.unwrap(),
        new
    );
    b.allow_public_links = Some(false);
    rt.define(&c.owner, b).await.unwrap();
    assert!(rt.save_material(&c, refresh).await.is_err());
    let runner = rt.clone();
    let w = tokio::spawn(async move { runner.serve().await });
    rt.send(
        &c,
        BotMessage {
            message_id: "page".into(),
            conversation_id: channel.clone(),
            text: "Create a page".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let snap = rt.snapshot(&c.owner, 0).await.unwrap();
            if snap.tasks[0].state.terminal() {
                assert_eq!(snap.tasks[0].state, BotState::Completed);
                assert_eq!(rt.deliveries(&c.owner, &channel, 0).await.unwrap().len(), 1);
                let page = rt.materials(&c.owner, &channel, 0).await.unwrap().remove(0);
                assert_eq!(page.kind, "page");
                assert_eq!(page.excerpt, "84 / 600 = 14%");
                assert_eq!(page.source, format!("task:{}", snap.tasks[0].task_id));
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await
        }
    })
    .await
    .unwrap();
    w.abort();
}

#[path = "common/sqlite.rs"]
mod sqlite;

#[path = "common/postgres.rs"]
mod postgres;
