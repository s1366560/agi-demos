use super::*;
use crate::store::sqlite;

struct Offline;

#[async_trait]
impl Ports for Offline {
    async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
        panic!("loading prior evidence cannot start a model, tool or delegation")
    }
}

struct Trial {
    key: Owner,
    host: BotDefinition,
    peer: BotDefinition,
    root: String,
    child: String,
    request: String,
    before: i64,
}

fn job(host: BotDefinition) -> Job {
    let conversation = bot(&host.id);
    Job::new(host, Value::Null, conversation, "verify 731".into())
}

async fn seed(rt: &Runtime) -> Trial {
    let key = Owner {
        tenant: "synthetic".into(),
        user: id(),
    };
    let peer = rt
        .define(
            &key,
            BotDefinition {
                name: "Verifier".into(),
                instructions: "peer-only-config".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let host = rt
        .define(
            &key,
            BotDefinition {
                name: "Coordinator".into(),
                targets: vec![bot(&peer.id)],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (root, child, request, before) = rt
        .store
        .update(&key, |a| {
            let mut parent = job(host.clone());
            let owner = bot(&host.id);
            a.event(&mut parent, BotKind::Message, "verify 731", "user", &owner);
            parent.context.revision = 1;
            let plan = json!({"arguments": {
                "action": "delegate", "text": "",
                "assignments": [{"target": bot(&peer.id), "objective": "verify 731"}]
            }});
            a.decide(&mut parent, plan, &[])?;
            let child_id = parent.reviews.keys().next().unwrap().to_owned();
            let root_id = parent.task.task_id.clone();
            let request_id = parent.task.request_id.clone();
            a.save(parent);

            let mut child = a.jobs.remove(&child_id).unwrap();
            child.input.push("peer-only-tool-input".into());
            let result = format!(
                "audit-731 {}middle-of-return{} tail-of-return",
                "甲".repeat(560),
                "乙".repeat(300)
            );
            a.finish(&mut child, BotState::Completed, &result);
            a.save(child);
            let before = a.seq + 1;

            let mut parent = a.jobs.remove(&root_id).unwrap();
            parent.context.revision = 2;
            let done = json!({"arguments": {
                "action": "answer", "text": "confirmed", "verification": "checked",
                "verified": true, "task_summary": "confirmed",
                "review_applicability": [{"task_id": child_id, "applies": true}]
            }});
            a.decide(&mut parent, done, &[])?;
            assert_eq!(parent.task.state, BotState::Completed);
            a.save(parent);
            Ok((root_id, child_id, request_id, before))
        })
        .await
        .unwrap();
    Trial {
        key,
        host,
        peer,
        root,
        child,
        request,
        before,
    }
}

async fn context(rt: &Runtime, t: &Trial, j: &Job) -> Vec<Value> {
    let a = rt.store.read(&t.key).await.unwrap();
    rt.history_context(&t.key, &a, j).await.unwrap()
}

#[tokio::test]
async fn private_followup_has_fenced_review_body_without_peer_private_inputs() {
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        Arc::new(Offline),
    );
    let t = seed(&rt).await;
    let mut j = job(t.host.clone());
    let h = context(&rt, &t, &j).await;
    let record = h.iter().find(|r| r["text"] == "confirmed").unwrap();
    assert_eq!(record["review_count"], 1);
    let review = &record["reviews"][0];
    assert_eq!(review["task_id"], t.child);
    assert_eq!(review["target"], bot(&t.peer.id));
    assert_eq!(review["parent_task_id"], t.root);
    assert_eq!(review["root_task_id"], t.root);
    assert_eq!(review["request_id"], t.request);
    assert_eq!(review["input_revision"], 1);
    assert_eq!(review["reviewed_revision"], 2);
    assert_eq!(review["truncated"], true);
    assert!(review["evidence"]
        .as_str()
        .unwrap()
        .starts_with("audit-731"));
    assert!(review["receipt_revision"].is_number());
    assert_eq!(review["state"], json!(BotState::Completed));
    assert!(!json!(h).to_string().contains("peer-only"));
    j.history_before = t.before;
    assert!(!json!(context(&rt, &t, &j).await)
        .to_string()
        .contains("audit-731"));
    j.history_before = 0;
    j.task.related_task_id = Some(t.root.clone());
    assert!(json!(context(&rt, &t, &j).await)
        .to_string()
        .contains("middle-of-return"));
    let mut changed = t.host.clone();
    changed.targets.clear();
    rt.define(&t.key, changed).await.unwrap();
    assert!(!json!(context(&rt, &t, &j).await)
        .to_string()
        .contains("audit-731"));
}

#[tokio::test]
async fn archived_review_survives_restart_and_selected_history_checks_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prior.sqlite");
    let rt = Runtime::new(sqlite::open(&path).unwrap(), Arc::new(Offline));
    let t = seed(&rt).await;
    rt.store
        .update(&t.key, |a| {
            for n in 0..72 {
                let cfg = if n < 64 { &t.peer } else { &t.host };
                let mut another = job(cfg.clone());
                a.event(
                    &mut another,
                    BotKind::Message,
                    "later",
                    "user",
                    &bot(&cfg.id),
                );
                a.finish(&mut another, BotState::Completed, "other");
                a.save(another);
            }
            Ok(())
        })
        .await
        .unwrap();
    drop(rt);
    let rt = Runtime::new(sqlite::open(&path).unwrap(), Arc::new(Offline));
    let a = rt.store.read(&t.key).await.unwrap();
    assert!(!a.jobs.contains_key(&t.root) && !a.jobs.contains_key(&t.child));
    let mut j = job(t.host.clone());
    let history = context(&rt, &t, &j).await;
    let digest = history
        .iter()
        .find(|row| row["source"] == "summary" && row["task_id"] == t.root)
        .unwrap();
    assert_eq!(digest["review_count"], 1);
    assert_eq!(digest["truncated"], true);
    assert!(digest.to_string().contains("audit-731"));
    assert!(digest.to_string().contains("tail-of-return"));
    assert!(!digest.to_string().contains("middle-of-return"));
    a.select_history(&mut j, &json!({"task_id":t.root}))
        .unwrap();
    let history = context(&rt, &t, &j).await;
    let selected = history
        .iter()
        .find(|row| row["source"] == "selected_history" && row["text"] == "confirmed")
        .unwrap();
    assert_eq!(selected["review_count"], 1);
    assert_eq!(selected["truncated"], false);
    assert!(selected["reviews"][0]["evidence"]
        .as_str()
        .unwrap()
        .ends_with("tail-of-return"));
    assert_eq!(json!(history).to_string().matches("audit-731").count(), 1);

    let db = rusqlite::Connection::open(path).unwrap();
    for (category, item, key) in [
        ("summary", &t.child, "root_task_id"),
        ("summary", &t.child, "parent_task_id"),
        ("summary", &t.child, "request_id"),
        ("summary", &t.child, "conversation_id"),
        ("summary", &t.child, "result"),
        ("summary", &t.child, "bot_id"),
        ("event", &t.child, "from"),
        ("event", &t.child, "to"),
        ("event", &t.child, "delegation_id"),
        ("event", &t.root, "root_task_id"),
        ("closed", &t.root, "task.request_id"),
    ] {
        let (seq, body): (i64, String) = db
            .query_row(
                "SELECT seq,body FROM plugin_journal_entries
             WHERE category=?1 AND item=?2 ORDER BY seq DESC LIMIT 1",
                (category, item),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let changed = db
            .execute(
                "UPDATE plugin_journal_entries SET body=json_set(body,?3,'different')
             WHERE category=?1 AND seq=?2",
                (category, seq, format!("$.{key}")),
            )
            .unwrap();
        assert_eq!(changed, 1);
        let history = context(&rt, &t, &j).await;
        assert!(
            !json!(history).to_string().contains("audit-731"),
            "untrusted {category} {key}"
        );
        db.execute(
            "UPDATE plugin_journal_entries SET body=?3 WHERE category=?1 AND seq=?2",
            (category, seq, body),
        )
        .unwrap();
    }
}

#[tokio::test]
async fn peer_revocation_or_missing_acceptance_excludes_review() {
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        Arc::new(Offline),
    );
    let t = seed(&rt).await;
    let mut j = job(t.host.clone());
    let a = rt.store.read(&t.key).await.unwrap();
    a.select_history(&mut j, &json!({"task_id":t.root}))
        .unwrap();
    let cases: [fn(&mut Account, &Trial); 6] = [
        |a, t| a.bots.get_mut(&t.peer.id).unwrap().disabled = true,
        |a, t| a.jobs.get_mut(&t.root).unwrap().audit.clear(),
        |a, t| {
            a.jobs
                .get_mut(&t.root)
                .unwrap()
                .reviews
                .get_mut(&t.child)
                .unwrap()
                .required = false
        },
        |a, t| a.jobs.get_mut(&t.root).unwrap().config.targets.clear(),
        |a, t| a.jobs.get_mut(&t.child).unwrap().task.state = BotState::Running,
        |a, t| a.jobs.get_mut(&t.root).unwrap().task.state = BotState::WaitingChildren,
    ];
    for mutate in cases {
        let mut a = rt.store.read(&t.key).await.unwrap();
        mutate(&mut a, &t);
        let history = rt.history_context(&t.key, &a, &j).await.unwrap();
        assert!(!json!(history).to_string().contains("audit-731"));
    }
    let mut peer = t.peer.clone();
    peer.memory = "peer-only setting".into();
    let mut peer = rt.define(&t.key, peer).await.unwrap();
    peer.memory.clear();
    rt.define(&t.key, peer).await.unwrap();
    let history = context(&rt, &t, &j).await;
    assert!(json!(history).to_string().contains("confirmed"));
    assert!(!json!(history).to_string().contains("audit-731"));
}
