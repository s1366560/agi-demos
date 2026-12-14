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

#[path = "../tests/common/postgres.rs"]
mod postgres;
