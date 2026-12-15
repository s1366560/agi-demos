use agistack_bot_protocol::*;
use agistack_bot_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::time::{sleep, timeout, Duration};

struct Model;
#[async_trait]
impl Ports for Model {
    async fn request(&self, _: &Caller, topic: &str, data: Value) -> Result<Value> {
        assert_eq!(topic, "llm.bot.generate");
        let prompt: Value = serde_json::from_str(data["prompt"].as_str().unwrap()).unwrap();
        if data["tool"]["name"] == "bot_suggest" {
            assert_eq!(data["max_tokens"], 2048);
            assert_eq!(prompt["purpose"], "verify tables");
            assert!(!prompt.to_string().contains("private"));
            return Ok(json!({"arguments":{
                "name":"Verifier","instructions":"Verify table data","role":"analyst",
                "skills":["cross-check totals"],"greeting":"Send a table",
                "targets":["agent:default","acp:forged"],"tools":["list","write","list"],
                "preapproved":["list"],"allow_network":true, "workspace":"private"
            }}));
        }
        assert_eq!(data["tool"]["name"], "bot_decide");
        assert_eq!(data["max_tokens"], 1024);
        assert_eq!(prompt["introduction"], true);
        assert_eq!(prompt["granted_tools"], json!(["list"]));
        assert_eq!(prompt["granted_targets"], json!(["agent:default"]));
        assert!(!prompt.to_string().contains("private"));
        if prompt["name"] == "Bad" {
            return Ok(
                json!({"arguments":{"action":"tool","tool":"list","arguments":{},"text":"bad suggestion"}}),
            );
        }
        Ok(
            json!({"arguments":{"action":"answer","text":"I can verify the totals. Please share a table.","verified":true,"verification":"configuration only"}}),
        )
    }
}

#[tokio::test]
async fn drafts_are_unprivileged_and_introductions_are_one_time_control_messages() {
    let dir = tempfile::tempdir().unwrap();
    let caller = Caller {
        owner: Owner {
            user: "u".into(),
            tenant: "t".into(),
        },
        auth: Value::Null,
    };
    let rt = Runtime::new(
        sqlite::open(&dir.path().join("db")).unwrap(),
        Arc::new(Model),
    );
    let draft = BotDefinition {
        description: "verify tables".into(),
        memory: "private text".into(),
        token_budget: 1, // A retired field must not constrain a new model turn.
        ..Default::default()
    };
    let caps = BotCapabilities {
        system_folders: None,
        endpoints: None,
        models: None,
        tools: vec!["list".into()],
        targets: vec!["agent:default".into()],
        root: "private dir".into(),
    };
    let mut proposed = rt.suggest(&caller, draft, caps).await.unwrap();
    assert_eq!(proposed.tools, vec!["list"]);
    assert_eq!(proposed.targets, vec!["agent:default"]);
    assert!(!proposed.allow_network);
    assert!(proposed.preapproved.is_empty());
    assert!(proposed.workspace.is_empty());
    assert!(rt.snapshot(&caller.owner, 0).await.unwrap().bots.is_empty());
    proposed.introduce = Some(true);
    let bot = rt
        .define_for(&caller, proposed.clone(), Default::default())
        .await
        .unwrap();
    let fresh = rt.snapshot(&caller.owner, 0).await.unwrap();
    assert_eq!(fresh.bots.len(), 1);
    assert_eq!(fresh.tasks.len(), 1);
    assert_eq!(fresh.messages[0].kind, BotKind::Accepted);
    // A later edit must not restart the initial introduction.
    rt.define_for(&caller, bot, Default::default())
        .await
        .unwrap();
    proposed.name = "Bad".into();
    let bad = rt
        .define_for(&caller, proposed, Default::default())
        .await
        .unwrap();
    let worker = rt.clone();
    let service = tokio::spawn(async move { worker.serve().await });
    let snap = timeout(Duration::from_secs(3), async {
        loop {
            let s = rt.snapshot(&caller.owner, 0).await.unwrap();
            if s.tasks.len() == 2 && s.tasks.iter().all(|t| t.state.terminal()) {
                break s;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(snap.tasks.iter().all(|t| t.control == Some(true)));
    assert_eq!(
        snap.tasks
            .iter()
            .find(|t| t.bot_id == bad.id)
            .unwrap()
            .state,
        BotState::Failed
    );
    assert_eq!(
        snap.messages
            .iter()
            .filter(|e| e.kind == BotKind::Result)
            .count(),
        1
    );
    assert!(snap
        .messages
        .iter()
        .all(|e| e.from != "user" && e.payload.deliverables.is_empty()));
    service.abort();
}

#[path = "common/sqlite.rs"]
mod sqlite;
