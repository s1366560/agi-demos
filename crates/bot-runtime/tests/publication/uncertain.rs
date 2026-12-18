//! The tool can succeed after the user lost permission. Dropping the late
//! result must never turn that uncertain write back into a runnable command.
use super::*;
use agistack_bot_protocol::{BotControl, BotTask};
use agistack_runtime::journal::{JournalBatch, ScopedJournal};
use agistack_storage_sqlite::SqliteStore;

struct Tool {
    writes: Arc<AtomicUsize>,
    state: Arc<Model>,
}
#[async_trait]
impl Ports for Tool {
    fn is_current(&self) -> bool {
        self.state.is_current()
    }
    fn authorized(&self, c: &Caller, topic: &str) -> bool {
        self.state.authorized(c, topic)
    }
    async fn request(&self, _: &Caller, topic: &str, data: Value) -> Result<Value> {
        match topic {
            "tools.catalog" => Ok(json!({"tools":[{"name":"write","binding":"opaque"}]})),
            "llm.bot.generate" => Ok(
                json!({"arguments":{"action":"tool","text":"writing","tool":"write","arguments":{"path":"note","content":"ok"}}}),
            ),
            "tools.invoke" => {
                assert_eq!(data["arguments"]["path"], "note");
                self.writes.fetch_add(1, Ordering::SeqCst);
                self.state.entered.add_permits(1);
                self.state.resume.acquire().await.unwrap().forget();
                Ok(json!({"output":"written"}))
            }
            _ => panic!("unexpected provider {topic}"),
        }
    }
}
async fn wait(rt: &Runtime, c: &Caller, task: &str, state: BotState) -> BotTask {
    timeout(Duration::from_secs(10), async {
        loop {
            let current = rt
                .snapshot(&c.owner, 0)
                .await
                .unwrap()
                .tasks
                .into_iter()
                .find(|t| t.task_id == task)
                .unwrap();
            if current.state == state {
                return current;
            }
            assert!(!current.state.terminal(), "{:?}", current.state);
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoked_write_is_not_committed_or_replayed_after_handoff() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("uncertain.sqlite");
    let journal = ScopedJournal::owned(
        "agistack.bot",
        Arc::new(SqliteStore::open(&db).unwrap().journal()),
    );
    let releases = Publication::default();
    let writes = Arc::new(AtomicUsize::new(0));
    let runtime = |state: &Arc<Model>| {
        Runtime::new(
            sqlite::open(&db).unwrap(),
            Arc::new(Tool {
                writes: writes.clone(),
                state: state.clone(),
            }),
        )
        .with_publication(&releases, state.version)
    };
    let model = Model::new("v1");
    let old = runtime(&model);
    old.publish().await.unwrap();
    let c = owner();
    let bot = old
        .define(
            &c.owner,
            BotDefinition {
                name: "writer".into(),
                workspace: ".".into(),
                tools: vec!["write".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let input = message("write", &format!("bot:{}", bot.id));
    let receipt = old.send(&c, input.clone()).await.unwrap();
    let task = &receipt.task_id;
    let next = old.clone();
    let active = tokio::spawn(async move { next.serve().await });
    let pending = wait(&old, &c, task, BotState::WaitingApproval).await;
    let approval = BotControl {
        task_id: task.clone(),
        action: "approve".into(),
        approval_id: pending.approval_id,
        ..Default::default()
    };
    old.control(&c, approval.clone()).await.unwrap();
    timeout(Duration::from_secs(8), model.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let new = runtime(&Model::new("v2"));
    new.publish().await.unwrap();
    model.current.store(false, Ordering::SeqCst);
    model.grant.store(false, Ordering::SeqCst);
    model.resume.add_permits(1);
    timeout(Duration::from_secs(5), active)
        .await
        .unwrap()
        .unwrap();

    // Advance this one lease to simulate expiry. The separate PG test waits
    // for real storage time after killing one of the worker processes.
    let (revision, body) = journal
        .load(&c.owner.tenant, &c.owner.user)
        .await
        .unwrap()
        .unwrap();
    let mut account: Value = serde_json::from_str(&body).unwrap();
    assert!(!account["jobs"][task]["fence"].as_str().unwrap().is_empty());
    account["jobs"][task]["due"] = json!(0);
    let batch = JournalBatch {
        expected_revision: revision,
        body: account.to_string(),
        due: Some(0),
        ..Default::default()
    };
    assert!(journal
        .compare_and_append(&c.owner.tenant, &c.owner.user, batch)
        .await
        .unwrap());
    let run = new.clone();
    let active = tokio::spawn(async move { run.serve().await });
    let uncertain = wait(&new, &c, task, BotState::Unknown).await;
    assert_eq!(uncertain.request_id, receipt.request_id);
    assert!(new.control(&c, approval).await.is_err());
    assert_eq!(new.send(&c, input).await.unwrap(), receipt);
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    active.abort();
}
