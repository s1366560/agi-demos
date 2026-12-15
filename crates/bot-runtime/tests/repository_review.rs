//! Real SQLite inbox, worker, and journal. Only model and workspace ports are fixtures.
use agistack_bot_protocol::{BotDefinition, BotKind, BotMessage, BotState};
use agistack_bot_runtime::{Caller, MeteringBinding, Owner, Ports, Result, Runtime, Store};
use async_trait::async_trait;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

#[path = "common/sqlite.rs"]
mod sqlite;

const SOURCES: [(&str, &str); 2] = [
    ("a.rs", "fn alpha() -> u8 { 12 }"),
    ("b.rs", "fn beta() -> u8 { 34 }"),
];

#[derive(Default)]
struct ReviewPorts {
    failures: Mutex<Vec<String>>,
    reads: Mutex<Vec<String>>,
    requests: Mutex<Vec<(String, String)>>,
    accepting: Notify,
    release: Notify,
}

impl ReviewPorts {
    fn read(&self, input: &Value) -> Result<Value> {
        let args = &input["arguments"];
        let (path, line) = SOURCES
            .into_iter()
            .find(|(name, _)| args["path"] == *name)
            .ok_or("unexpected source path")?;
        if input["tool"] != "read" || input["binding"] != "rr" || args["offset_line"] != 1 {
            return Err("unexpected tool or page".into());
        }
        self.reads.lock().unwrap().push(path.into());
        let version = format!("{:x}", Sha256::digest(line.as_bytes()));
        Ok(json!({
            "denied":false,
            "observation":{"version":version},
            "read_receipt":{
                "path":path,"call_id":input["call_id"],"version":version,
                "workspace":format!("{:x}", Sha256::digest(b"rr")),
                "requested_offset":1,"requested_limit":args["limit_lines"],"offset_line":1,
                "returned_lines":1,"delivered_lines":1,"failed":false,"truncated":false
            },
            "output":json!({
                "path":path,"fs_version":version,"offset_line":1,"returned_lines":1,
                "total_lines":1,"truncated_bytes":false,"truncated":false,"content":format!("1: {line}")
            }).to_string()
        }))
    }
}

#[async_trait]
impl Ports for ReviewPorts {
    async fn metering_binding(&self, _: &Caller, _: &str, _: &str) -> Result<MeteringBinding> {
        Ok(MeteringBinding {
            provider: "test".into(),
            model: "test-model".into(),
            ..Default::default()
        })
    }

    async fn request(&self, _: &Caller, topic: &str, data: Value) -> Result<Value> {
        match topic {
            "tools.catalog" => Ok(json!({"tools":[
                {"name":"read","binding":"rr"},{"name":"list","binding":"ll"}
            ]})),
            "tools.inventory" => Ok(json!({
                "paths":SOURCES.map(|(name,_)| name),"sizes":SOURCES.map(|(_,text)| text.len()+1),
                "fingerprint":"a".repeat(64),"read_binding":"rr","list_binding":"ll","excluded":0
            })),
            "tools.invoke" => self.read(&data),
            "llm.bot.generate" => {
                let name = data["tool"]["name"].as_str().ok_or("missing contract")?;
                if matches!(
                    name,
                    "review_sources" | "review_digest" | "check_finding" | "select_findings"
                ) {
                    assert_eq!(
                        data["tool"]["parameters"]["required"],
                        json!(["complete_review"])
                    );
                }
                let prompt = data["prompt"].as_str().ok_or("missing prompt")?;
                self.requests
                    .lock()
                    .unwrap()
                    .push((name.into(), prompt.into()));
                if name == "review_sources" {
                    if let Some(error) = self.failures.lock().unwrap().pop() {
                        return Err(error);
                    }
                }
                let arguments = match name {
                    "bot_decide" => json!({
                        "action":"repository_review","work_scope":"repository",
                        "text":"Review all modules","locale":"en"
                    }),
                    "review_sources"
                        if self
                            .requests
                            .lock()
                            .unwrap()
                            .iter()
                            .filter(|(n, _)| n == "review_sources")
                            .count()
                            == 3 =>
                    {
                        json!({
                            "complete_review":"review",
                        })
                    }
                    "review_sources"
                        if prompt.contains("fn alpha") && prompt.contains("fn beta") =>
                    {
                        return Err("OUTPUT_LIMIT".into())
                    }
                    "review_sources" | "review_digest" => json!({
                        "complete_review":"Verified the constant return values at a.rs:1 and b.rs:1.",

                    }),
                    "select_findings" => {
                        json!({"complete_review":"a.rs: alleged missing return type, UNVERIFIED_DRAFT"})
                    }
                    "check_finding" => {
                        assert!(prompt.contains("fn alpha() -> u8"));
                        assert!(prompt.contains("UNVERIFIED_DRAFT"));
                        json!({"complete_review":"a.rs:1 does return u8. No missing type."})
                    }
                    "accept_review" => {
                        assert!(prompt.contains("does return u8"));
                        assert!(!prompt.contains("UNVERIFIED_DRAFT"));
                        self.accepting.notify_one();
                        self.release.notified().await;
                        json!({"verified":true,"verification":"both files reviewed","text":"Final audit of a.rs and b.rs for constant return values."})
                    }
                    _ => return Err("unexpected model contract".into()),
                };
                Ok(json!({"arguments":arguments,"usage":100}))
            }
            _ => Err("unexpected port".into()),
        }
    }
}

#[tokio::test]
async fn repository_review_checks_every_source_before_single_verified_delivery() {
    let folder = tempfile::tempdir().unwrap();
    let db = folder.path().join("review.db");
    let ports = Arc::new(ReviewPorts::default());
    *ports.failures.lock().unwrap() =
        vec!["PROVIDER_UNAVAILABLE".into(), "DNS_LOOKUP_FAILED".into()];
    let rt = Runtime::new(sqlite::open(&db).unwrap(), ports.clone());
    let caller = Caller {
        owner: Owner {
            user: "reviewer".into(),
            tenant: "tenant".into(),
        },
        auth: Value::Null,
    };
    let owner = &caller.owner;
    let bot = rt
        .define(
            owner,
            BotDefinition {
                name: "reviewer".into(),
                workspace: ".".into(),
                tools: vec!["read".into(), "list".into()],
                context_tokens: 16000,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let channel = format!("bot:{}", bot.id);
    let receipt = rt
        .send(
            &caller,
            BotMessage {
                conversation_id: channel.clone(),
                message_id: "audit-request".into(),
                text: "Review the entire repository".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let worker = tokio::spawn({
        let runtime = rt.clone();
        async move { runtime.serve().await }
    });
    tokio::time::timeout(Duration::from_secs(10), ports.accepting.notified())
        .await
        .expect("worker did not reach acceptance");

    let in_progress = rt.snapshot(owner, 0).await.unwrap();
    assert_eq!(in_progress.tasks.len(), 1);
    assert!(!in_progress.tasks[0].state.terminal());
    assert!(rt.deliveries(owner, &channel, 0).await.unwrap().is_empty());
    {
        let requests = ports.requests.lock().unwrap();
        assert_eq!(
            requests.iter().filter(|(n, _)| n == "bot_decide").count(),
            1
        );
        assert_eq!(requests.last().unwrap().0, "accept_review");
        let requests_for_sources = requests
            .iter()
            .filter(|(n, _)| n == "review_sources")
            .collect::<Vec<_>>();
        assert_eq!(requests_for_sources.len(), 6);
        assert!(requests_for_sources[4].1.contains("fn alpha"));
        assert!(!requests_for_sources[4].1.contains("fn beta"));
        assert!(requests_for_sources[5].1.contains("fn beta"));
        assert!(!requests_for_sources[5].1.contains("fn alpha"));
        assert_eq!(requests_for_sources[0], requests_for_sources[2]);
        assert_eq!(requests_for_sources[0], requests_for_sources[1]);
        let reads = ports.reads.lock().unwrap();
        assert_eq!(reads.len(), SOURCES.len() + 1);
        assert_eq!(reads.last().unwrap(), "a.rs");
        for (path, line) in SOURCES {
            assert!(reads.iter().any(|r| r == path));
            assert!(requests.iter().any(|(name, prompt)| {
                name == "review_sources" && prompt.contains(path) && prompt.contains(line)
            }));
        }
    }
    ports.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let s = rt.snapshot(owner, 0).await.unwrap();
            if s.tasks[0].state.terminal() {
                assert_eq!(
                    s.tasks[0].state,
                    BotState::Completed,
                    "{}",
                    s.tasks[0].result
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    worker.abort();
    let _ = worker.await;
    drop(rt);

    let restored = Runtime::new(sqlite::open(&db).unwrap(), ports.clone());
    let snapshot = restored.snapshot(owner, 0).await.unwrap();
    let deliveries = restored.deliveries(owner, &channel, 0).await.unwrap();
    let results: Vec<_> = snapshot
        .messages
        .iter()
        .filter(|m| m.kind == BotKind::Result)
        .collect();
    assert_eq!(results.len(), 1);
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].task_id, receipt.task_id);
    assert_eq!(deliveries[0].request_id, receipt.request_id);
    assert_eq!(results[0].message_id, deliveries[0].message_id);
    assert_eq!(snapshot.tasks[0].result, deliveries[0].payload.text);
    assert!(snapshot.tasks[0].result.contains("Final audit"));
    assert_eq!(
        ports
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(n, _)| n == "accept_review")
            .count(),
        1
    );
}
