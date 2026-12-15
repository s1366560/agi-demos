//! Scheduled requests use the ordinary inbox, host authority and fenced worker loop.
use agistack_bot_protocol::*;
use agistack_bot_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::time::{sleep, timeout, Duration};

#[derive(Default)]
struct Model(AtomicUsize);

#[async_trait]
impl Ports for Model {
    async fn request(&self, c: &Caller, topic: &str, data: Value) -> Result<Value> {
        assert_eq!(c.auth["user"], c.owner.user);
        match topic {
            "llm.bot.generate" => {
                let prompt: Value = serde_json::from_str(data["prompt"].as_str().unwrap()).unwrap();
                if prompt["request"] == "update" && prompt["updates"] == json!([]) {
                    return Ok(
                        json!({"arguments":{"action":"tool","text":"write","tool":"write","arguments":{"path":"note"}}}),
                    );
                }
                assert!(prompt["updates"].to_string().contains("waiting_approval"));
                assert_eq!(prompt["tools"], json!([]));
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(
                    json!({"arguments":{"action":"answer","text":"One pending approval","verified":true,"verification":"inspected tasks"}}),
                )
            }
            "tools.catalog" => Ok(json!({"tools":[{"name":"write","binding":"current"}]})),
            _ => Err(format!("unexpected call {topic}")),
        }
    }
}

fn user() -> Caller {
    let user = uuid::Uuid::new_v4().to_string();
    Caller {
        auth: json!({"user":user}),
        owner: Owner {
            tenant: "routines".into(),
            user,
        },
    }
}

fn command(r: &BotRoutine, action: BotRoutineAction) -> BotRoutineControl {
    BotRoutineControl {
        id: r.id.clone(),
        version: r.version,
        action,
    }
}

fn serve(rt: &Runtime) -> tokio::task::JoinHandle<()> {
    let rt = rt.clone();
    tokio::spawn(async move { rt.serve().await })
}

async fn await_state(rt: &Runtime, c: &Caller, id: &str, state: BotState) -> BotSnapshot {
    timeout(Duration::from_secs(5), async {
        loop {
            let snap = rt.snapshot(&c.owner, 0).await.unwrap();
            if let Some(t) = snap
                .tasks
                .iter()
                .find(|t| t.routine_id.as_deref() == Some(id))
            {
                if t.state == state {
                    return snap;
                }
                assert!(!t.state.terminal(), "{t:?}");
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

async fn suite(store: Store) {
    let model = Arc::new(Model::default());
    let rt = Runtime::new(store.clone(), model.clone());
    let c = user();
    let b = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Assistant".into(),
                tools: vec!["write".into()],
                workspace: ".".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let room = rt
        .room(
            &c.owner,
            BotRoom {
                name: "Board".into(),
                host_id: b.id.clone(),
                members: vec![b.id],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let conversation_id = format!("room:{}", room.id);
    let r = rt
        .save_routine(
            &c,
            BotRoutine {
                conversation_id: conversation_id.clone(),
                name: "Sync".into(),
                objective: "update".into(),
                schedule: BotSchedule::Interval { minutes: 5 },
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!r.enabled);
    assert_eq!(r.next_run_at, None);
    assert!(rt.routines(&user().owner).await.unwrap().is_empty());
    assert!(rt
        .control_routine(&user(), command(&r, BotRoutineAction::Run))
        .await
        .is_err());
    let r = rt
        .control_routine(&c, command(&r, BotRoutineAction::Resume))
        .await
        .unwrap();
    assert!(r.next_run_at.is_some());
    let r = rt
        .control_routine(&c, command(&r, BotRoutineAction::Pause))
        .await
        .unwrap();
    assert!(r.next_run_at.is_none());
    let (a, b) = tokio::join!(
        rt.control_routine(&c, command(&r, BotRoutineAction::Run)),
        rt.control_routine(&c, command(&r, BotRoutineAction::Run))
    );
    assert_ne!(a.is_ok(), b.is_ok());
    drop(rt);
    let rt = Runtime::new(store.clone(), model.clone());
    let w = serve(&rt);
    let v = serve(&Runtime::new(store, model.clone()));
    await_state(&rt, &c, &r.id, BotState::WaitingApproval).await;
    let report = rt
        .save_routine(
            &c,
            BotRoutine {
                conversation_id: conversation_id.clone(),
                name: "Daily".into(),
                report: true,
                schedule: BotSchedule::Daily {
                    time: "09:00".into(),
                    time_zone: "Asia/Shanghai".into(),
                },
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let report = rt
        .control_routine(&c, command(&report, BotRoutineAction::Run))
        .await
        .unwrap();
    let snap = await_state(&rt, &c, &report.id, BotState::Completed).await;
    assert_eq!(snap.tasks.len(), 2);
    assert_eq!(model.0.load(Ordering::SeqCst), 1);
    assert!(snap
        .messages
        .iter()
        .any(|e| e.conversation_id == conversation_id
            && e.kind == BotKind::Result
            && e.to == "user"
            && e.payload.text == "One pending approval"));
    assert!(rt
        .save_routine(
            &c,
            BotRoutine {
                conversation_id: "bot:missing".into(),
                ..report.clone()
            }
        )
        .await
        .is_err());
    rt.control_routine(&c, command(&report, BotRoutineAction::Remove))
        .await
        .unwrap();
    assert_eq!(rt.routines(&c.owner).await.unwrap().len(), 1);
    w.abort();
    v.abort();
}

#[tokio::test]
async fn sqlite_routine_history_permissions_and_reports() {
    let d = tempfile::tempdir().unwrap();
    suite(sqlite::open(&d.path().join("db")).unwrap()).await;
}

#[tokio::test]
#[ignore = "requires BOT_TEST_PG pointing at a disposable database"]
async fn postgres_routine_history_permissions_and_reports() {
    suite(
        postgres::open(&std::env::var("BOT_TEST_PG").unwrap())
            .await
            .unwrap(),
    )
    .await;
}

#[tokio::test]
async fn overdue_one_shot_runs_once_after_database_reopen_without_a_client() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("routine.sqlite");
    let c = user();
    let model = Arc::new(Model::default());
    let rt = Runtime::new(sqlite::open(&path).unwrap(), model.clone());
    let bot = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Assistant".into(),
                workspace: ".".into(),
                tools: vec!["write".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let when: chrono::DateTime<chrono::Utc> =
        (std::time::SystemTime::now() + Duration::from_secs(1)).into();
    let item = rt
        .save_routine(
            &c,
            BotRoutine {
                enabled: true,
                name: "After restart".into(),
                conversation_id: format!("bot:{}", bot.id),
                objective: "update".into(),
                schedule: BotSchedule::Once {
                    time_zone: "UTC".into(),
                    date: when.format("%Y-%m-%d").to_string(),
                    time: when.format("%H:%M:%S%.3f").to_string(),
                },
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(item.next_run_at, Some(when.timestamp_millis()));
    drop(rt);
    sleep(Duration::from_millis(1050)).await;
    let first = Runtime::new(sqlite::open(&path).unwrap(), model.clone());
    let second = Runtime::new(sqlite::open(&path).unwrap(), model);
    let workers = [serve(&first), serve(&second)];
    let snapshot = await_state(&first, &c, &item.id, BotState::WaitingApproval).await;
    assert_eq!(snapshot.tasks.len(), 1);
    let after = &second.routines(&c.owner).await.unwrap()[0];
    assert!(!after.enabled);
    assert_eq!(after.next_run_at, None);
    assert_eq!(after.version, item.version + 1);
    for worker in workers {
        worker.abort();
    }
}

#[path = "common/sqlite.rs"]
mod sqlite;

#[path = "common/postgres.rs"]
mod postgres;
