use super::*;
use std::collections::BTreeSet;

struct NoIo;
#[async_trait]
impl Ports for NoIo {
    async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
        panic!("replaying a journal must not dispatch work")
    }
}

async fn verify(store: Store) {
    // Two transactions preserve the same event/summary sequence as independent
    // direct answers, without requiring hundreds of model/worker round trips.
    for n in [64, 65, 95, 96, 97, 200] {
        let key = Owner {
            tenant: "replay".into(),
            user: id(),
        };
        let cursor = store
            .update(&key, |a| {
                for i in 0..n {
                    let def = BotDefinition {
                        id: format!("bot-{}", i % 2),
                        ..Default::default()
                    };
                    let mut j = Job::new(def.clone(), Value::Null, bot(&def.id), i.to_string());
                    a.event(&mut j, BotKind::Message, "question", "user", &bot(&def.id));
                    a.emit(&mut j, BotKind::Accepted, "");
                    a.save(j);
                }
                Ok(a.seq)
            })
            .await
            .unwrap();
        let expected = store
            .update(&key, |a| {
                let jobs = std::mem::take(&mut a.jobs);
                let ids = jobs.keys().cloned().collect::<BTreeSet<_>>();
                for mut job in jobs.into_values() {
                    job.set(BotState::Completed, Phase::Idle);
                    a.emit(&mut job, BotKind::Result, "answer");
                    a.save(job);
                }
                Ok(ids)
            })
            .await
            .unwrap();
        let rt = Runtime::new(store.clone(), Arc::new(NoIo));
        for start in [cursor, 0, cursor - 2] {
            let mut after = start;
            let mut results = BTreeSet::new();
            let mut completed = BTreeSet::new();
            loop {
                let page = rt.changes(&key, after).await.unwrap();
                if page.revision == after {
                    break;
                }
                assert!(page.revision > after);
                after = page.revision;
                for event in page
                    .messages
                    .into_iter()
                    .filter(|e| e.kind == BotKind::Result)
                {
                    assert!(results.insert(event.task_id));
                }
                for task in page.tasks {
                    assert!(task.revision.unwrap() <= after);
                    assert_eq!(task.state, BotState::Completed);
                    completed.insert(task.task_id);
                }
            }
            assert_eq!(results, expected);
            assert_eq!(completed.len(), n, "lost terminal states after {start}");
            assert_eq!(completed, expected);
        }
    }
}

#[tokio::test]
async fn wait_reason_is_projected_from_the_current_phase_only() {
    let rt = Runtime::new(
        store::sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        Arc::new(NoIo),
    );
    let key = Owner {
        tenant: "activity".into(),
        user: id(),
    };
    for (state, phase, expected) in [
        (
            BotState::Running,
            Phase::Tool(json!({})),
            Some(BotActivity::Tool),
        ),
        (
            BotState::Running,
            Phase::Bridge("poll".into()),
            Some(BotActivity::Peer),
        ),
        (BotState::Planning, Phase::Decide, Some(BotActivity::Model)),
        (BotState::WaitingApproval, Phase::Tool(json!({})), None),
        (BotState::Completed, Phase::Idle, None),
    ] {
        let cursor = rt
            .store
            .update(&key, |a| {
                let cursor = a.seq;
                let mut j = Job::new(
                    BotDefinition::default(),
                    Value::Null,
                    "bot:a".into(),
                    "test".into(),
                );
                j.set(state, phase.clone());
                a.save(j);
                Ok(cursor)
            })
            .await
            .unwrap();
        let tasks = rt.changes(&key, cursor).await.unwrap().tasks;
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].activity, expected);
    }
}

#[tokio::test]
async fn sqlite_event_and_terminal_windows_replay_together() {
    verify(store::sqlite::open(std::path::Path::new(":memory:")).unwrap()).await;
}

#[tokio::test]
#[ignore = "requires BOT_TEST_PG"]
async fn postgres_event_and_terminal_windows_replay_together() {
    verify(
        store::postgres::open(&std::env::var("BOT_TEST_PG").unwrap())
            .await
            .unwrap(),
    )
    .await;
}
