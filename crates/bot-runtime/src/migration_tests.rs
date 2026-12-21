use super::*;
use crate::{BotDefinition, BotEnvelope, BotKind, BotState, Job, Phase};
use serde_json::{json, Value};

fn legacy_body() -> String {
    let mut a = Account::default();
    let b = BotDefinition {
        id: "guide".into(),
        name: "Guide".into(),
        ..Default::default()
    };
    a.bots.insert(b.id.clone(), b.clone());
    for i in 0..102 {
        let mut job = Job::new(b.clone(), Value::Null, "bot:guide".into(), "test".into());
        job.set(BotState::Completed, Phase::Idle);
        if i != 0 {
            job.audit.push(json!({"action":"status","related":"first"}));
        }
        a.emit(
            &mut job,
            BotKind::Result,
            if i == 0 { "delivered" } else { "control" },
        );
        a.save(job);
    }
    let mut body = serde_json::to_value(a).unwrap();
    for field in ["journal_seq", "routines", "material_versions"] {
        body.as_object_mut().unwrap().remove(field);
    }
    for event in body["events"].as_array_mut().unwrap() {
        for field in ["visible", "audience"] {
            event.as_object_mut().unwrap().remove(field);
        }
    }
    for job in body["jobs"].as_object_mut().unwrap().values_mut() {
        for field in [
            "answer",
            "last_observed_at",
            "peer_accepted",
            "last_message_id",
        ] {
            job.as_object_mut().unwrap().remove(field);
        }
        job["task"].as_object_mut().unwrap().remove("control");
    }
    body.to_string()
}

async fn verify_legacy(store: Store) {
    let key = Owner {
        tenant: "migration".into(),
        user: uuid::Uuid::new_v4().to_string(),
    };
    let body = legacy_body();
    assert!(store
        .0
        .compare_and_append(
            &key.tenant,
            &key.user,
            JournalBatch {
                body,
                ..Default::default()
            }
        )
        .await
        .unwrap());
    let (a, b) = tokio::join!(store.read(&key), store.read(&key));
    for migrated in [a.unwrap(), b.unwrap(), store.read(&key).await.unwrap()] {
        assert_eq!(migrated.seq, migrated.journal_seq);
        assert_eq!(migrated.bots["guide"].autonomous, Some(true));
        assert!(migrated
            .jobs
            .values()
            .all(|j| j.config.autonomous.is_none()));
        assert_eq!(migrated.events.len(), 96);
        assert_eq!(migrated.jobs.len(), 64);
        assert!(migrated.jobs.values().all(|j| j.task.control == Some(true)));
    }
    assert_eq!(
        store
            .page(&key, "event", "bot:guide", "", 0, 200)
            .await
            .unwrap()
            .len(),
        102
    );
    let rows = store
        .page(&key, "delivery", "bot:guide", "", 0, 20)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let delivery: BotEnvelope = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(delivery.payload.text, "delivered");
    assert!(delivery.in_chat());
}

#[tokio::test]
async fn sqlite_concurrent_v1_migration() {
    verify_legacy(sqlite::open(std::path::Path::new(":memory:")).unwrap()).await;
}

#[tokio::test]
#[ignore = "requires BOT_TEST_PG"]
async fn postgres_concurrent_v1_migration() {
    verify_legacy(
        postgres::open(&std::env::var("BOT_TEST_PG").unwrap())
            .await
            .unwrap(),
    )
    .await;
}

async fn verify_current_upgrade(store: Store) {
    let key = Owner {
        tenant: "current".into(),
        user: crate::id(),
    };
    let mut old = Account {
        seq: 44,
        journal_seq: 44,
        unread: Some(Unread::default()),
        ..Default::default()
    };
    let cfg = BotDefinition {
        id: "one".into(),
        version: 12,
        name: "Existing".into(),
        role: "reviewer".into(),
        tools: vec!["list".into()],
        workspace: "docs".into(),
        max_depth: 3,
        ..Default::default()
    };
    old.bots.insert(cfg.id.clone(), cfg.clone());
    for id in ["empty", "paused", "retired"] {
        old.bots.insert(
            id.into(),
            BotDefinition {
                id: id.into(),
                disabled: id == "paused",
                archived: id == "retired",
                ..Default::default()
            },
        );
    }
    let mut waiting = Job::new(
        cfg,
        Value::Null,
        "bot:one".into(),
        "original request".into(),
    );
    waiting.set(BotState::WaitingInput, Phase::Idle);
    let id = waiting.task.task_id.clone();
    old.jobs.insert(id.clone(), waiting);
    let mut raw = json!(old);
    raw.as_object_mut().unwrap().remove("policy_version");
    assert!(store
        .0
        .compare_and_append(
            &key.tenant,
            &key.user,
            JournalBatch {
                body: raw.to_string(),
                ..Default::default()
            }
        )
        .await
        .unwrap());
    // An interrupted write cannot advance the policy version or delete any state.
    assert!(store
        .update::<()>(&key, |a| {
            assert_eq!(a.bots["empty"].autonomous, Some(true));
            Err("interrupted".into())
        })
        .await
        .is_err());
    assert_eq!(
        store.load(&key).await.unwrap().1.bots["one"].autonomous,
        None
    );
    let (read, write) = tokio::join!(
        store.read(&key),
        store.update(&key, |a| {
            assert_eq!(a.bots["one"].autonomous, Some(true));
            a.bots.get_mut("empty").unwrap().autonomous = Some(false);
            Ok(())
        })
    );
    read.unwrap();
    write.unwrap();
    for _ in 0..2 {
        let a = store.read(&key).await.unwrap();
        assert_eq!(a.policy_version, crate::autonomy::VERSION);
        assert_eq!(a.seq, 45);
        assert_eq!(a.bots["one"].version, 12);
        assert_eq!(a.bots["one"].role, "reviewer");
        assert_eq!(a.bots["one"].workspace, "docs");
        assert_eq!(a.bots["one"].autonomous, Some(true));
        assert_eq!(a.bots["empty"].autonomous, Some(false));
        assert!(a.bots["paused"].disabled && a.bots["retired"].archived);
        assert_eq!(a.bots["paused"].autonomous, Some(true));
        let old = &a.jobs[&id];
        assert_eq!(old.task.state, BotState::WaitingInput);
        assert!(!old.autonomous());
        assert!(!old.permits_tool(&a.bots["one"], "write"));
        let fresh = a.new_job(
            a.bots["one"].clone(),
            Value::Null,
            "bot:one".into(),
            "next".into(),
        );
        assert_eq!(a.targets(&fresh), ["bot:empty"]);
        assert!(a.events.is_empty());
    }
}

#[tokio::test]
async fn sqlite_policy_upgrade_without_history_changes_or_expanding_running_jobs() {
    verify_current_upgrade(sqlite::open(std::path::Path::new(":memory:")).unwrap()).await;
}

#[tokio::test]
#[ignore = "requires BOT_TEST_PG"]
async fn postgres_policy_upgrade_without_history_changes_or_expanding_running_jobs() {
    verify_current_upgrade(
        postgres::open(&std::env::var("BOT_TEST_PG").unwrap())
            .await
            .unwrap(),
    )
    .await;
}
