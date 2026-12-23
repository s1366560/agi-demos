use agistack_bot_protocol::*;
use agistack_bot_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[path = "common/sqlite.rs"]
mod sqlite;

#[derive(Default)]
struct Capture(Mutex<Vec<Value>>);

#[async_trait]
impl Ports for Capture {
    async fn request(&self, _: &Caller, topic: &str, input: Value) -> Result<Value> {
        if topic == "tools.catalog" {
            return Ok(json!({"tools":[]}));
        }
        assert_eq!(topic, "llm.bot.generate");
        let context: Value = serde_json::from_str(input["prompt"].as_str().unwrap()).unwrap();
        let planned = match context["request"].as_str().unwrap() {
            "research: check independently" if context["reviews"].is_null() => {
                json!({"action":"delegate","text":"","assignments":[{
                    "target":context["targets"][0]["target"],"objective":"check independently",
                    "excerpts":["check independently"]}]})
            }
            "check independently" => {
                json!({"action":"answer","verified":true,"verification":"independent calculation",
                    "text":"Independent observation 83/500 = 16.6%"})
            }
            "research: check independently" => {
                json!({"action":"answer","verified":true,"verification":"compared",
                    "text":"Research verified."})
            }
            "lookup" => {
                let rows = context["history"].as_array().unwrap();
                if rows
                    .iter()
                    .any(|h| h["source"] == "selected_history" && h.to_string().contains(":731"))
                {
                    json!({"action":"answer","text":"found","verified":true,"verification":"seen"})
                } else if let Some(chunk) = rows.iter().rev().find(|h| h["next_offset"].is_number())
                {
                    json!({"action":"read_history","text":"","task_id":chunk["task_id"],"history_offset":chunk["next_offset"]})
                } else if let Some(row) = rows
                    .iter()
                    .find(|h| h["source"] == "index" && h.to_string().contains("archived counts"))
                {
                    json!({"action":"read_history","text":"","request_id":row["request_id"]})
                } else if let Some(cursor) = rows.iter().find(|h| {
                    h["task_id"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("older:"))
                }) {
                    json!({"action":"read_history","text":"","task_id":cursor["task_id"]})
                } else {
                    json!({"action":"answer","text":"missing","verified":true,"verification":"nothing found"})
                }
            }
            "origin" => {
                json!({"action":"answer","text":"first report, summary of origin","verified":true,
                "verification":"reported","task_summary":"summary of origin"})
            }
            "consult"
                if context["untrusted_references"]
                    .as_str()
                    .is_some_and(|s| !s.contains("selected passage")) =>
            {
                let id = context["untrusted_references"].as_str().unwrap();
                let docs: Value = serde_json::from_str(&id[id.find('[').unwrap()..]).unwrap();
                json!({"action":"read_material","text":"","material_id":docs[0]["id"],
                   "material_version":docs[0]["version"],"offset":1800})
            }
            _ => json!({"action":"answer","text":"reply","verified":true,"verification":"checked"}),
        };
        self.0.lock().unwrap().push(context);
        Ok(json!({"arguments":planned}))
    }
}

#[tokio::test]
async fn followup_includes_peer_return_without_promoting_it_to_a_current_review() {
    let c = caller();
    let port = Arc::new(Capture::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        port.clone(),
    );
    let peer = define(&rt, &c, "Reviewer").await;
    let host = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Coordinator".into(),
                targets: vec![peer.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let channel = format!("bot:{}", host.id);
    let runner = serve(&rt);
    let root = run(&rt, &c, &channel, "research: check independently", None).await;
    run(&rt, &c, &channel, "which numbers were used?", None).await;
    runner.abort();
    let calls = port.0.lock().unwrap();
    let last = calls.last().unwrap();
    assert!(last["reviews"].is_null());
    assert!(last["restricted_sharing"].is_null());
    let answer = last["history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["task_id"] == root && m["text"] == "Research verified.")
        .unwrap();
    assert_eq!(answer["source"], "chat");
    assert_eq!(answer["review_count"], 1);
    assert_eq!(answer["reviews"][0]["target"], peer);
    assert_eq!(
        answer["reviews"][0]["evidence"],
        "Independent observation 83/500 = 16.6%"
    );
    assert_eq!(answer["reviews"][0]["truncated"], false);
    assert_eq!(
        calls
            .iter()
            .filter(|p| p["request"] == "check independently")
            .count(),
        1
    );
}

#[tokio::test]
async fn handoff_index_allows_a_request_lookup_even_without_a_model_summary() {
    let c = caller();
    let port = Arc::new(Capture::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        port.clone(),
    );
    let channel = define(&rt, &c, "Host").await;
    let runner = serve(&rt);
    let prior = run(
        &rt,
        &c,
        &channel,
        &format!("archived counts {}:731", "甲".repeat(1700)),
        None,
    )
    .await;
    for _ in 0..16 {
        run(&rt, &c, &channel, "later", None).await;
    }
    run(&rt, &c, &channel, "lookup", None).await;
    runner.abort();
    let requests = port.0.lock().unwrap();
    let lookup: Vec<_> = requests
        .iter()
        .filter(|r| r["request"] == "lookup")
        .collect();
    assert_eq!(lookup.len(), 4);
    assert!(!lookup[0]["history"].to_string().contains(":731"));
    assert!(lookup[2]["history"].to_string().contains("next_offset"));
    assert!(!lookup[2]["history"].to_string().contains(":731"));
    assert!(lookup[3]["history"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["source"] == "selected_history"
            && h["task_id"] == prior
            && h.to_string().contains(":731")));
}

fn caller() -> Caller {
    Caller {
        owner: Owner {
            tenant: "test".into(),
            user: uuid::Uuid::new_v4().to_string(),
        },
        auth: Value::Null,
    }
}
async fn define(rt: &Runtime, c: &Caller, name: &str) -> String {
    let b = rt
        .define(
            &c.owner,
            BotDefinition {
                name: name.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    format!("bot:{}", b.id)
}

async fn run(
    rt: &Runtime,
    c: &Caller,
    channel: &str,
    text: &str,
    reply_to: Option<String>,
) -> String {
    let id = rt
        .send(
            c,
            BotMessage {
                message_id: uuid::Uuid::new_v4().to_string(),
                conversation_id: channel.into(),
                text: text.into(),
                reply_to,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .task_id;
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let snap = rt.snapshot(&c.owner, 0).await.unwrap();
            if let Some(done) = snap
                .tasks
                .iter()
                .find(|j| j.task_id == id && j.state.terminal())
            {
                assert_eq!(done.state, BotState::Completed, "{}", done.result);
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    id
}

fn serve(rt: &Runtime) -> tokio::task::JoinHandle<()> {
    let runner = rt.clone();
    tokio::spawn(async move { runner.serve().await })
}

#[tokio::test]
async fn scoped_history_and_selected_earlier_turn_survive_hot_eviction_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("context.sqlite");
    let c = caller();
    let port = Arc::new(Capture::default());
    let rt = Runtime::new(sqlite::open(&path).unwrap(), port.clone());
    let a = define(&rt, &c, "A").await;
    let b = define(&rt, &c, "B").await;
    let runner = serve(&rt);
    let first = run(&rt, &c, &a, "origin", None).await;
    runner.abort();
    let _ = runner.await;
    for _ in 0..66 {
        let receipt = rt
            .send(
                &c,
                BotMessage {
                    message_id: uuid::Uuid::new_v4().to_string(),
                    conversation_id: b.clone(),
                    text: "private B".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        rt.control(
            &c,
            BotControl {
                task_id: receipt.task_id,
                action: "cancel".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    assert!(rt
        .snapshot(&c.owner, 0)
        .await
        .unwrap()
        .messages
        .iter()
        .all(|m| m.task_id != first));
    drop(rt);
    let rt = Runtime::new(sqlite::open(&path).unwrap(), port.clone());
    let runner = serve(&rt);
    run(&rt, &c, &a, "related", None).await;
    {
        let requests = port.0.lock().unwrap();
        let history = &requests.last().unwrap()["history"];
        assert!(history.to_string().contains("first report"));
        assert!(!history.to_string().contains("private B"));
    }
    for _ in 0..7 {
        run(&rt, &c, &a, "later", None).await;
    }
    run(&rt, &c, &a, "summarized", None).await;
    run(&rt, &c, &a, "explicit", Some(first.clone())).await;
    runner.abort();
    let requests = port.0.lock().unwrap();
    let summary = requests
        .iter()
        .find(|r| r["request"] == "summarized")
        .unwrap();
    assert!(summary["history"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["source"] == "summary"
            && row["task_id"] == first
            && row["text"] == "summary of origin"
            && row["message_id"].is_string()));
    let last = requests.last().unwrap();
    assert!(last["history"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["source"] == "related"
            && row["task_id"] == first
            && row["text"] == "origin"));
}

#[tokio::test]
async fn material_selection_uses_the_requested_version_and_unicode_offsets() {
    let c = caller();
    let port = Arc::new(Capture::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        port.clone(),
    );
    let channel = define(&rt, &c, "private").await;
    let doc = rt
        .save_material(
            &c,
            BotMaterialInput {
                conversation_id: channel.clone(),
                kind: "page".into(),
                title: "研究".into(),
                content: format!("{}selected passage", "甲".repeat(1800)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let runner = serve(&rt);
    run(&rt, &c, &channel, "consult", None).await;
    runner.abort();
    let requests = port.0.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(!requests[0]["untrusted_references"]
        .as_str()
        .unwrap()
        .contains("selected passage"));
    let excerpts = requests[1]["untrusted_references"].as_str().unwrap();
    let docs: Value = serde_json::from_str(&excerpts[excerpts.find('[').unwrap()..]).unwrap();
    assert_eq!(docs[0]["excerpt"], "selected passage");
    assert_eq!(docs[0]["id"], doc.id);
    assert_eq!(docs[0]["snapshot"], doc.digest);
    assert_eq!(docs[0]["offset"], 1800);
}

#[tokio::test]
async fn corrupt_chat_digest_falls_back_to_immutable_source_without_injecting_other_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.sqlite");
    let c = caller();
    let port = Arc::new(Capture::default());
    let rt = Runtime::new(sqlite::open(&path).unwrap(), port.clone());
    let a = define(&rt, &c, "Host").await;
    let runner = serve(&rt);
    let record = run(&rt, &c, &a, "origin", None).await;
    for _ in 0..7 {
        run(&rt, &c, &a, "later", None).await;
    }
    runner.abort();
    let _ = runner.await;
    drop(rt);
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        let count=db.execute("UPDATE plugin_journal_entries SET body=json_set(body,'$.text','stale synthetic receipt') WHERE category='chat_digest' AND item=?1",[&record]).unwrap();
        assert_eq!(count, 1);
    }
    let rt = Runtime::new(sqlite::open(&path).unwrap(), port.clone());
    let runner = serve(&rt);
    run(&rt, &c, &a, "fallback", None).await;
    runner.abort();
    let requests = port.0.lock().unwrap();
    let context = &requests.last().unwrap()["history"];
    assert!(!context.to_string().contains("stale synthetic receipt"));
    assert!(context
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["task_id"] == record
            && e["source"] == "chat"
            && e["text"].as_str().unwrap().contains("first report")));
}

#[tokio::test]
async fn forgetting_a_private_fact_also_invalidates_recalled_text_and_materialized_summaries() {
    let c = caller();
    let port = Arc::new(Capture::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        port.clone(),
    );
    let mut b = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Host".into(),
                memory: "summary of origin".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let channel = format!("bot:{}", b.id);
    let runner = serve(&rt);
    let old = run(&rt, &c, &channel, "origin", None).await;
    b.memory.clear();
    rt.define(&c.owner, b).await.unwrap();
    run(&rt, &c, &channel, "explicit", Some(old)).await;
    for _ in 0..7 {
        run(&rt, &c, &channel, "later", None).await;
    }
    runner.abort();
    let requests = port.0.lock().unwrap();
    assert!(requests[0].to_string().contains("summary of origin"));
    assert!(requests[1..]
        .iter()
        .all(|v| !v.to_string().contains("summary of origin")));
}

#[tokio::test]
async fn history_frozen_at_intake_excludes_later_messages() {
    let c = caller();
    let port = Arc::new(Capture::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        port.clone(),
    );
    let channel = define(&rt, &c, "Host").await;
    for id in ["first", "later-private"] {
        rt.send(
            &c,
            BotMessage {
                message_id: id.into(),
                conversation_id: channel.clone(),
                text: id.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let runner = serve(&rt);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if port.0.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    runner.abort();
    let requests = port.0.lock().unwrap();
    let first = requests.iter().find(|v| v["request"] == "first").unwrap();
    assert_eq!(first["history"], json!([]));
}
