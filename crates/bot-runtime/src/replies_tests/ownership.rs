use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

fn take(a: &mut Account, host: &str) -> Result<Option<Job>> {
    a.claim_on(Some(host), false, false, |_, _| true)
}

#[test]
fn capacity_wait_does_not_claim_an_unlaunched_bridge() {
    let (mut a, root, child) = delegate("agent:peer");
    let busy = a.jobs.get_mut(&root).unwrap();
    busy.phase = Phase::Review;
    busy.fence = id();
    busy.due = now() + 10_000;
    assert!(take(&mut a, "A").unwrap().is_none());
    let queued = a.jobs.get_mut(&child).unwrap();
    assert!(queued.bridge_owner.is_none());
    queued.due = 0;
    a.jobs.remove(&root);
    let start = take(&mut a, "B").unwrap().unwrap();
    assert_eq!(start.phase, Phase::Bridge("start".into()));
    assert_eq!(start.bridge_owner.unwrap().instance, "B");
}

#[test]
fn takeover_only_reconciles_and_fences_late_results() {
    for phase in ["start", "approve", "deny", "steer", "cancel"] {
        let (mut a, _, child) = delegate("agent:peer");
        let old = take(&mut a, "A").unwrap().unwrap();
        let j = a.jobs.get_mut(&child).unwrap();
        j.due = 0;
        j.phase = Phase::Bridge(phase.into());
        j.bridge_owner.as_mut().unwrap().heartbeat = 0;
        let check = take(&mut a, "B").unwrap().unwrap();
        assert_eq!(check.phase, Phase::Bridge("poll".into()));
        assert_eq!(check.bridge_owner.as_ref().unwrap().generation, 2);
        let mut stale: Account = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
        assert!(stale
            .complete(
                &old,
                &Ok((json!({"status":"completed","text":"late"}), vec![]))
            )
            .is_err());
        a.complete(&check, &Ok((json!({"status":"unknown"}), vec![])))
            .unwrap();
        assert_eq!(a.jobs[&child].task.state, BotState::Unknown);
    }
}

struct Bridge {
    key: Owner,
    live: AtomicBool,
    online: AtomicBool,
    calls: std::sync::Mutex<Vec<String>>,
}
impl Bridge {
    fn new(key: &Owner) -> Arc<Self> {
        Arc::new(Self {
            key: key.clone(),
            live: AtomicBool::new(true),
            online: AtomicBool::new(true),
            calls: Default::default(),
        })
    }
}

#[async_trait]
impl Ports for Bridge {
    fn ready(&self, _: &Caller, _: &str) -> bool {
        self.online.load(Ordering::SeqCst)
    }

    fn authorized(&self, c: &Caller, _: &str) -> bool {
        c.owner == self.key && self.live.load(Ordering::SeqCst)
    }
    async fn request(&self, _: &Caller, topic: &str, input: Value) -> Result<Value> {
        if topic == "llm.bot.generate" {
            return Ok(json!({"arguments":{"action":"wait","text":""}}));
        }
        let action = input["action"].as_str().unwrap();
        let mut history = self.calls.lock().unwrap();
        history.push(action.into());
        Ok(match action {
            "poll" if history[0] != "start" => json!({"status":"unknown"}),
            "start" | "poll" => json!({"status":"running","accepted":true}),
            "cancel" => json!({"status":"cancelled"}),
            _ => panic!("unexpected bridge call"),
        })
    }
}

#[tokio::test]
async fn approval_requires_supported_operation_and_nonempty_answer() {
    let key = Owner {
        tenant: "approval".into(),
        user: id(),
    };
    let c = Caller {
        owner: key.clone(),
        auth: Value::Null,
    };
    let bridge = Bridge::new(&key);
    let rt = Runtime::new(
        store::sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        bridge.clone(),
    );
    for kind in ["question", "unrecognized", "peer"] {
        let (child, revision) = rt
            .store
            .update(&key, |account| {
                let (mut a, _, child) = delegate("agent:peer");
                let start = a.claim()?.unwrap();
                a.complete(
                    &start,
                    &Ok((
                        json!({"status":"waiting_approval","approval_kind":kind,
                "approval_id":"approval","text":"Review"}),
                        vec![],
                    )),
                )?;
                let job = a.jobs.remove(&child).unwrap();
                account.bots = a.bots;
                account.save(job);
                let revision = account.jobs[&child].task.revision;
                Ok((child, revision))
            })
            .await
            .unwrap();
        let mut cmd = BotControl {
            action: "approve".into(),
            task_id: child.clone(),
            expected_revision: revision,
            approval_id: Some("approval".into()),
            text: Some(if kind == "peer" { "Answer" } else { "  " }.into()),
            ..Default::default()
        };
        assert!(rt.control(&c, cmd.clone()).await.is_err());
        let current = rt.store.read(&key).await.unwrap();
        assert_eq!(current.jobs[&child].task.revision, revision);
        cmd.text = (kind != "peer").then(|| "Use project A".into());
        if kind == "unrecognized" {
            assert!(rt.control(&c, cmd.clone()).await.is_err());
            cmd.action = "deny".into();
        }
        cmd.operation_id = Some(id());
        for flag in [&bridge.online, &bridge.live] {
            flag.store(false, Ordering::SeqCst);
            assert!(rt.control(&c, cmd.clone()).await.is_err());
            assert_eq!(
                rt.store.read(&key).await.unwrap().jobs[&child]
                    .task
                    .revision,
                revision
            );
            flag.store(true, Ordering::SeqCst);
        }
        let saved = rt.submit_control(&c, cmd.clone()).await.unwrap();
        bridge.online.store(false, Ordering::SeqCst);
        assert_eq!(rt.submit_control(&c, cmd.clone()).await.unwrap(), saved);
        bridge.online.store(true, Ordering::SeqCst);
        cmd.operation_id = None;
        assert!(rt.control(&c, cmd).await.is_err());
    }
}

#[tokio::test]
#[ignore = "requires BOT_TEST_PG"]
async fn lost_host_reconciles_the_original_key_once_without_relaunch() {
    let url = std::env::var("BOT_TEST_PG").unwrap();
    let key = Owner {
        tenant: "lost-host".into(),
        user: id(),
    };
    let one = Bridge::new(&key);
    let two = Bridge::new(&key);
    let a = Runtime::new(store::postgres::open(&url).await.unwrap(), one.clone());
    let b = Runtime::new(store::postgres::open(&url).await.unwrap(), two.clone());
    let child = a
        .store
        .update(&key, |account| {
            let (jobs, _, child) = delegate("acp:peer");
            *account = jobs;
            Ok(child)
        })
        .await
        .unwrap();
    let first = tokio::spawn(async move { a.serve().await });
    wait_for(&b, &key, &child, |job| job.peer_accepted).await;
    first.abort();
    let _ = first.await;
    // Advance the owner timeout without sleeping or changing the wall clock.
    b.store
        .update(&key, |account| {
            let j = account.jobs.get_mut(&child).unwrap();
            j.due = 0;
            j.bridge_owner.as_mut().unwrap().heartbeat = 0;
            Ok(())
        })
        .await
        .unwrap();
    let other = b.clone();
    let second = tokio::spawn(async move { other.serve().await });
    wait_for(&b, &key, &child, |job| job.task.state == BotState::Unknown).await;
    second.abort();
    assert_eq!(*one.calls.lock().unwrap(), ["start"]);
    assert_eq!(*two.calls.lock().unwrap(), ["poll"]);
}

async fn wait_for(rt: &Runtime, key: &Owner, child: &str, ready: impl Fn(&Job) -> bool) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if ready(&rt.store.read(key).await.unwrap().jobs[child]) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires BOT_TEST_PG"]
async fn postgres_two_hosts_cancel_on_the_executing_bridge() {
    let url = std::env::var("BOT_TEST_PG").unwrap();
    let key = Owner {
        tenant: "ownership".into(),
        user: id(),
    };
    let one = Bridge::new(&key);
    let two = Bridge::new(&key);
    let a = Runtime::new(store::postgres::open(&url).await.unwrap(), one.clone());
    let b = Runtime::new(store::postgres::open(&url).await.unwrap(), two.clone());
    let child = a
        .store
        .update(&key, |account| {
            let (jobs, _, child) = delegate("acp:peer");
            *account = jobs;
            Ok(child)
        })
        .await
        .unwrap();
    let runner = |rt: Runtime| tokio::spawn(async move { rt.serve().await });
    let first = runner(a.clone());
    wait_for(&b, &key, &child, |job| job.peer_accepted).await;
    one.live.store(false, Ordering::SeqCst);
    let second = runner(b.clone());
    let caller = Caller {
        owner: key.clone(),
        auth: Value::Null,
    };
    b.control(
        &caller,
        BotControl {
            action: "cancel".into(),
            task_id: child.clone(),
            operation_id: Some(id()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert_eq!(
        b.store.read(&key).await.unwrap().jobs[&child].task.state,
        BotState::Cancelling
    );
    one.live.store(true, Ordering::SeqCst);
    a.wake();
    wait_for(&b, &key, &child, |job| {
        job.task.state == BotState::Cancelled
    })
    .await;
    first.abort();
    second.abort();
    assert_eq!(*one.calls.lock().unwrap(), ["start", "cancel"]);
    assert!(two.calls.lock().unwrap().is_empty());
}
