//! Real worker + SQLite. Only the model and file provider are simulated.
use agistack_bot_protocol::*;
use agistack_bot_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
#[path = "common/sqlite.rs"]
mod sqlite;

#[derive(Default)]
struct Probe {
    files: AtomicU32,
    rebound: AtomicBool,
    provider_changed: AtomicBool,
    turns: Mutex<Vec<Value>>,
}
#[async_trait]
impl Ports for Probe {
    async fn metering_model(&self, _: &Caller, _: &str, _: &str) -> Option<String> {
        Some(
            if self.rebound.load(Ordering::SeqCst) {
                "another-model"
            } else {
                "deepseek-flash"
            }
            .to_owned(),
        )
    }
    async fn metering_binding(
        &self,
        c: &Caller,
        provider: &str,
        model: &str,
    ) -> Result<MeteringBinding> {
        Ok(MeteringBinding {
            provider: if self.provider_changed.load(Ordering::SeqCst) {
                "alternate"
            } else {
                "deepseek"
            }
            .into(),
            model: self.metering_model(c, provider, model).await.unwrap(),
            ..Default::default()
        })
    }
    async fn request(&self, _: &Caller, topic: &str, data: Value) -> Result<Value> {
        match topic {
            "tools.catalog" => Ok(json!({"tools":[{"name":"read","binding":"approved"}]})),
            "tools.invoke" => {
                let n = self.files.fetch_add(1, Ordering::SeqCst);
                if data["arguments"]["path"]
                    .as_str()
                    .is_some_and(|v| v.starts_with("check/"))
                {
                    return Ok(json!({
                        "output":json!({"content":format!("1: code-{n}")}).to_string(),
                        "read_receipt":{"offset_line":1,"returned_lines":1,"delivered_lines":1,"path":data["arguments"]["path"],"version":"V","workspace":"W"}
                    }));
                }
                let text = (1..=400)
                    .map(|i| {
                        format!("{i}: source-{n}-第{i}行-只用于复核验证读取范围，按行保留代码。")
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(json!({
                    "output":json!({"content":text,"resolved":"/private/hidden","offset_line":1,"returned_lines":400}).to_string(),
                    "read_receipt":{"offset_line":1,"returned_lines":400,"delivered_lines":400,"path":data["arguments"]["path"],"version":"V","workspace":"W"}
                }))
            }
            "llm.bot.generate" => {
                let p: Value = serde_json::from_str(data["prompt"].as_str().unwrap()).unwrap();
                let mut turns = self.turns.lock().unwrap();
                turns.push(data.clone());
                let next = turns.len();
                let a = match p["request"].as_str().unwrap() {
                    "compare receipts" if next <= 4 => {
                        json!({"action":"tool","text":"reading","tool":"read","arguments":{"path":format!("check/{next}.txt")}})
                    }
                    "long review" if next == 1 => json!({"action":"tool","text":"not dispatched"}),
                    "long review" if next <= 34 => {
                        json!({"action":"tool","tool":"read","arguments":{"path":format!("src/{next}.rs")},"text":format!("read {next}"),"announce":next==3})
                    }
                    "long review" if next == 35 => return Err("MULTIPLE_DECISION_CALLS".into()),
                    "two files" | "save" | "large tool"
                        if next == 1 || next == 2 && p["request"] == "two files" =>
                    {
                        json!({"action":"tool","text":"reading","tool":"read","arguments":{"path":format!("src/{next}.rs")}})
                    }
                    "two files" if next == 3 => {
                        let row = &p["updates"][1];
                        json!({"action":"read_evidence","text":"","evidence_id":row["evidence_id"],"evidence_offset":row["next_offset"]})
                    }
                    _ => {
                        json!({"action":"answer","text":"done","verified":true,"verification":"checked"})
                    }
                };
                let usage = match (next, p["request"].as_str()) {
                    (_, Some("long review")) => 9000,
                    (1, Some("save")) => 15500,
                    (1, Some("large answer" | "large tool")) => 16100,
                    _ => 100,
                };
                Ok(json!({"arguments":a,"usage":usage}))
            }
            _ => Err("unexpected request".into()),
        }
    }
}

fn caller() -> Caller {
    Caller {
        owner: Owner {
            user: "reviewer".into(),
            tenant: "tenant".into(),
        },
        auth: Value::Null,
    }
}
async fn start(runtime: &Runtime, text: &str, budget: u32) -> BotDefinition {
    let c = caller();
    let b = runtime
        .define(
            &c.owner,
            BotDefinition {
                name: "probe".into(),
                workspace: ".".into(),
                tools: vec!["read".into()],
                context_tokens: 16000,
                token_budget: budget,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    runtime
        .send(
            &c,
            BotMessage {
                conversation_id: format!("bot:{}", b.id),
                message_id: "request".into(),
                text: text.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    b
}
async fn settle(runtime: &Runtime) -> BotTask {
    settle_with_limit(runtime, Duration::from_secs(10)).await
}
async fn settle_with_limit(runtime: &Runtime, limit: Duration) -> BotTask {
    let handle = tokio::spawn({
        let rt = runtime.clone();
        async move { rt.serve().await }
    });
    let t = tokio::time::timeout(limit, async {
        loop {
            let s = runtime.snapshot(&caller().owner, 0).await.unwrap();
            if let Some(t) = s
                .tasks
                .into_iter()
                .find(|t| t.state.terminal() || t.state == BotState::WaitingInput)
            {
                break t;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    handle.abort();
    let _ = handle.await;
    t
}
#[tokio::test]
async fn short_receipts_remain_visible_together_for_verification() {
    let probe = Arc::new(Probe::default());
    let rt = Runtime::new(sqlite::open(":memory:".as_ref()).unwrap(), probe.clone());
    start(&rt, "compare receipts", 16000).await;
    let task = settle(&rt).await;
    assert_eq!(task.state, BotState::Completed);
    let log = probe.turns.lock().unwrap();
    assert_eq!(log.len(), 5);
    let prompt: Value = serde_json::from_str(log[4]["prompt"].as_str().unwrap()).unwrap();
    assert!(
        !log[4]["tool"]["parameters"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "read_evidence")
    );
    for n in 0..4 {
        let row = &prompt["updates"][n];
        assert_eq!(row["text"], format!("1: code-{n}"));
        assert!(row.get("next_offset").is_none());
    }
    assert_eq!(probe.files.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn two_reads_page_complete_lines_without_invoking_filesystem_again() {
    let probe = Arc::new(Probe::default());
    let rt = Runtime::new(sqlite::open(":memory:".as_ref()).unwrap(), probe.clone());
    start(&rt, "two files", 64000).await;
    let t = settle(&rt).await;
    assert_eq!(t.state, BotState::Completed, "{}", t.result);
    assert_eq!(probe.files.load(Ordering::SeqCst), 2);
    let log = probe.turns.lock().unwrap();
    assert_eq!(log.len(), 4);
    for req in log.iter() {
        assert_eq!(req["model"], "");
        assert_eq!(req["metered_model"], "deepseek-flash");
        assert_eq!(req["metered_provider"], "deepseek");
        assert_eq!(req["provider"], "");
        assert!(!req.to_string().contains("/private/hidden"));
    }
    let receipts = t.read_receipts.unwrap();
    assert_eq!(receipts.len(), 2);
    for r in &receipts {
        assert!(r.model_lines > 0 && r.model_lines <= 400, "{r:?}");
        assert_eq!(r.delivered_lines, 400);
    }
    let prompt = |index: usize| {
        serde_json::from_str::<Value>(log[index]["prompt"].as_str().unwrap()).unwrap()
    };
    let first = prompt(2);
    let second = prompt(3);
    let original = &first["updates"][1];
    let selected = &second["updates"][1];
    assert_eq!(original["next_offset"], selected["offset"]);
    assert!(selected["offset"].as_u64().unwrap() > 0);
    let first_lines = original["text"].as_str().unwrap().lines().count();
    assert!(receipts[1].model_lines as usize > first_lines);
    assert!(selected["text"]
        .as_str()
        .unwrap()
        .starts_with(&format!("{}: ", first_lines + 1)));
}
#[tokio::test]
async fn oversized_requirements_stop_before_requesting_inference() {
    let probe = Arc::new(Probe::default());
    let rt = Runtime::new(sqlite::open(":memory:".as_ref()).unwrap(), probe.clone());
    start(&rt, &"核心要求不能截断。".repeat(1700), 64000).await;
    let t = settle(&rt).await;
    assert_eq!(t.state, BotState::WaitingInput);
    let block = t.budget_block.unwrap();
    assert_eq!(block.reason, "window");
    assert!(block.limit < block.input_estimate + block.reserve);
    assert!(probe.turns.lock().unwrap().is_empty());
}

fn resume_command(t: &BotTask, operation_id: &str) -> BotControl {
    BotControl {
        action: "resume_budget".into(),
        task_id: t.task_id.clone(),
        operation_id: Some(operation_id.into()),
        expected_revision: t.revision,
        ..Default::default()
    }
}

#[tokio::test]
async fn a_scope_update_allows_one_fresh_window_check_before_requiring_a_change() {
    let probe = Arc::new(Probe::default());
    let rt = Runtime::new(sqlite::open(":memory:".as_ref()).unwrap(), probe.clone());
    let mut cfg = start(&rt, &"核心要求不能截断。".repeat(1700), 64000).await;
    let paused = settle(&rt).await;
    // Raising only the task allowance cannot enlarge the model window.
    cfg.token_budget = 128000;
    cfg = rt.define(&caller().owner, cfg).await.unwrap();
    let err = rt
        .control(&caller(), resume_command(&paused, "window"))
        .await
        .unwrap_err();
    assert!(err.contains("context window"), "{err}");
    assert_eq!(
        rt.snapshot(&caller().owner, 0).await.unwrap().tasks,
        std::slice::from_ref(&paused)
    );
    rt.send(
        &caller(),
        BotMessage {
            conversation_id: paused.conversation_id.clone(),
            message_id: "scope".into(),
            text: "Limit the review to the first item.".into(),
            reply_to: Some(paused.task_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let updated = rt
        .snapshot(&caller().owner, 0)
        .await
        .unwrap()
        .tasks
        .remove(0);
    assert_eq!(updated.state, BotState::WaitingInput);
    rt.control(&caller(), resume_command(&updated, "check-scope"))
        .await
        .unwrap();
    let still_blocked = settle(&rt).await;
    assert_eq!(still_blocked.state, BotState::WaitingInput);
    let command = resume_command(&still_blocked, "larger-window");
    let err = rt.control(&caller(), command.clone()).await.unwrap_err();
    assert!(err.contains("context window"), "{err}");
    assert!(probe.turns.lock().unwrap().is_empty());
    cfg.context_tokens = 64000;
    rt.define(&caller().owner, cfg).await.unwrap();
    rt.control(&caller(), command).await.unwrap();
    let done = settle(&rt).await;
    assert_eq!(done.task_id, paused.task_id);
    assert_eq!(done.state, BotState::Completed);
    assert_eq!(probe.turns.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn accumulated_usage_is_audited_without_pausing_tools_or_delivery() {
    for (request, files, tokens) in [
        ("save", 1, 15600),
        ("large answer", 0, 16100),
        ("large tool", 1, 16200),
    ] {
        let probe = Arc::new(Probe::default());
        let rt = Runtime::new(sqlite::open(":memory:".as_ref()).unwrap(), probe.clone());
        start(&rt, request, 16000).await;
        let task = settle(&rt).await;
        assert_eq!(task.state, BotState::Completed);
        assert!(task.budget_block.is_none());
        assert_eq!(task.tokens, tokens);
        assert_eq!(probe.files.load(Ordering::SeqCst), files);
        assert_eq!(probe.turns.lock().unwrap().len(), files as usize + 1);
    }
}

// Seed only a disposable SQLite file with the exact pre-upgrade fields.
// These records can no longer be produced by a new task.
async fn legacy(
    path: &std::path::Path,
    probe: Arc<Probe>,
    kind: &str,
) -> (Runtime, BotDefinition, BotTask) {
    let open = || Runtime::new(sqlite::open(path).unwrap(), probe.clone());
    let rt = open();
    let cfg = start(&rt, "legacy", 16000).await;
    let task = rt
        .snapshot(&caller().owner, 0)
        .await
        .unwrap()
        .tasks
        .remove(0);
    drop(rt);
    let db = rusqlite::Connection::open(path).unwrap();
    let raw: String = db
        .query_row("SELECT body FROM plugin_journal_state", [], |r| r.get(0))
        .unwrap();
    let mut state: Value = serde_json::from_str(&raw).unwrap();
    state["bots"][&cfg.id]["token_budget"] = json!(16000);
    let job = &mut state["jobs"][&task.task_id];
    job["config"]["token_budget"] = json!(16000);
    job["phase"] = json!("Idle");
    job["task"]["state"] = json!("waiting_input");
    job["task"]["tokens"] = json!(16100);
    job["task"]["budget_block"] = json!({
        "reason":if kind=="task" {"task"} else {"billed"},"limit":16000,
        "used":16100,"input_estimate":2048,"reserve":0
    });
    job["context"]["metered_provider"] = json!("deepseek");
    job["context"]["metered_model"] = json!("deepseek-flash");
    if matches!(kind, "tool" | "answer") {
        let arguments = if kind == "tool" {
            json!({"action":"tool","text":"reading","tool":"read","arguments":{"path":"src/legacy.rs"}})
        } else {
            json!({"action":"answer","text":"saved answer","verified":true,"verification":"saved basis"})
        };
        job["context"]["billed"] = json!({"arguments":arguments,"revision":0,"confirmed":false,
            "tool_binding":if kind=="tool" {Some("approved")} else {None}});
    }
    assert_eq!(
        db.execute(
            "UPDATE plugin_journal_state SET body=?1",
            [state.to_string()]
        )
        .unwrap(),
        1
    );
    drop(db);
    let rt = open();
    let t = rt
        .snapshot(&caller().owner, 0)
        .await
        .unwrap()
        .tasks
        .remove(0);
    assert_eq!(t.state, BotState::WaitingInput);
    (rt, cfg, t)
}

#[tokio::test]
async fn stored_checkpoints_resume_in_place_without_another_charge_or_limit_change() {
    for (kind, turns, files) in [("answer", 0, 0), ("tool", 1, 1), ("task", 1, 0)] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("review.db");
        let probe = Arc::new(Probe::default());
        let (rt, _, t) = legacy(&db, probe.clone(), kind).await;
        let cmd = resume_command(&t, "continue");
        rt.control(&caller(), cmd.clone()).await.unwrap();
        drop(rt);
        let rt = Runtime::new(sqlite::open(&db).unwrap(), probe.clone());
        rt.control(&caller(), cmd).await.unwrap();
        let done = settle(&rt).await;
        assert_eq!(done.state, BotState::Completed, "{}", done.result);
        assert_eq!(done.task_id, t.task_id);
        assert!(done.budget_block.is_none());
        assert_eq!(done.tokens, t.tokens + turns * 100);
        assert_eq!(
            done.result,
            if kind == "answer" {
                "saved answer"
            } else {
                "done"
            }
        );
        assert_eq!(probe.files.load(Ordering::SeqCst), files);
        assert_eq!(probe.turns.lock().unwrap().len(), turns as usize);
        if kind == "tool" {
            assert_eq!(done.read_receipts.unwrap()[0].path, "src/legacy.rs");
        }
    }
}

#[tokio::test]
async fn a_missing_saved_decision_or_revoked_workspace_cannot_be_replayed() {
    for kind in ["missing", "tool"] {
        let dir = tempfile::tempdir().unwrap();
        let probe = Arc::new(Probe::default());
        let (rt, mut cfg, t) = legacy(&dir.path().join("review.db"), probe.clone(), kind).await;
        if kind == "tool" {
            cfg.workspace.clear();
            cfg.tools.clear();
            rt.define(&caller().owner, cfg).await.unwrap();
        }
        assert!(rt
            .control(&caller(), resume_command(&t, "resume"))
            .await
            .is_err());
        assert_eq!(probe.files.load(Ordering::SeqCst), 0);
        assert!(probe.turns.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn restoring_a_checkpoint_cannot_silently_switch_the_model() {
    for kind in ["task", "tool"] {
        for same_name in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let probe = Arc::new(Probe::default());
            let (rt, _, t) = legacy(&dir.path().join("review.db"), probe.clone(), kind).await;
            probe.provider_changed.store(same_name, Ordering::SeqCst);
            probe.rebound.store(!same_name, Ordering::SeqCst);
            rt.control(&caller(), resume_command(&t, "resume"))
                .await
                .unwrap();
            let done = settle(&rt).await;
            assert_eq!(done.state, BotState::Failed);
            assert_eq!(probe.files.load(Ordering::SeqCst), 0);
            assert!(probe.turns.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn long_review_corrects_bad_proposals_and_delivers_once_without_controls() {
    let probe = Arc::new(Probe::default());
    let rt = Runtime::new(sqlite::open(":memory:".as_ref()).unwrap(), probe.clone());
    start(&rt, "long review", 64000).await;
    // This fixture processes 33 large files across 36 model calls in a
    // debug build. Bound the whole scenario separately from single turns.
    let task = settle_with_limit(&rt, Duration::from_secs(60)).await;
    assert_eq!(task.state, BotState::Completed);
    assert!(task.budget_block.is_none() && task.retry_of.is_none());
    assert_eq!(task.tokens, 35 * 9000);
    assert_eq!(probe.files.load(Ordering::SeqCst), 33);
    let snap = rt.snapshot(&caller().owner, 0).await.unwrap();
    assert_eq!(snap.tasks.len(), 1);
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
        .any(|e| e.kind == BotKind::Progress && e.visible == Some(true)));
    let log = probe.turns.lock().unwrap();
    assert_eq!(log.len(), 36);
    let prompt: Value =
        serde_json::from_str(log.last().unwrap()["prompt"].as_str().unwrap()).unwrap();
    assert!(
        prompt["updates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["file"].is_object() && v["text"].is_string())
            .count()
            >= 2
    );
}

struct DelayedCatalogPorts {
    armed: AtomicBool,
    in_catalog: tokio::sync::Notify,
    release_catalog: tokio::sync::Notify,
}

impl DelayedCatalogPorts {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            armed: AtomicBool::new(false),
            in_catalog: tokio::sync::Notify::new(),
            release_catalog: tokio::sync::Notify::new(),
        })
    }
}

#[async_trait]
impl Ports for DelayedCatalogPorts {
    async fn request(&self, _: &Caller, topic: &str, _: Value) -> Result<Value> {
        match topic {
            "tools.catalog" => {
                if self.armed.swap(false, Ordering::SeqCst) {
                    self.in_catalog.notify_one();
                    self.release_catalog.notified().await;
                }
                Ok(json!({"tools":[{"name":"read","binding":"approved"}]}))
            }
            "llm.bot.generate" => Ok(json!({
                "arguments":{"action":"answer","text":"ok","verified":true,"verification":"v"},
                "usage":10
            })),
            _ => Err("unexpected request".into()),
        }
    }
}

#[tokio::test]
async fn wal_sqlite_write_gate_does_not_deadlock_between_dispatch_and_lease_renewal() {
    use agistack_runtime::ScopedJournalPort;
    use agistack_storage_sqlite::SqliteStore;

    let dir = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("wal.db")).unwrap();
    let store = Store::new(agistack_runtime::journal::ScopedJournal::owned(
        "agistack.bot",
        Arc::new(sqlite.journal()),
    ));
    let ports = DelayedCatalogPorts::new();
    let rt = Runtime::new(store, ports.clone());
    start(&rt, "wal write gate regression", 16000).await;
    ports.armed.store(true, Ordering::SeqCst);

    let serve_handle = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    tokio::time::timeout(Duration::from_secs(5), ports.in_catalog.notified())
        .await
        .expect("dispatch should reach tools.catalog");

    // Wait until just before the first lease-renewal window (t >= 2s, 300ms tick at ~2.1s).
    tokio::time::sleep(Duration::from_millis(1850)).await;

    // Hold the WAL write_gate across the renewal tick while releasing tools.catalog so
    // dispatch's inference_started write and execute's lease renewal contend on write_gate.
    let blocker_journal = sqlite.journal();
    let blocker = tokio::spawn(async move {
        let _ = blocker_journal
            .compare_and_append(
                agistack_runtime::journal::JournalScope {
                    plugin: "other.plugin".into(),
                    tenant: "t".into(),
                    user: "u".into(),
                    check: Arc::new(|| {
                        std::thread::sleep(Duration::from_millis(500));
                        true
                    }),
                },
                agistack_runtime::journal::JournalBatch {
                    expected_revision: 0,
                    body: "{}".into(),
                    ..Default::default()
                },
            )
            .await;
    });
    tokio::time::sleep(Duration::from_millis(40)).await;
    ports.release_catalog.notify_one();
    blocker.await.unwrap();

    // Unrelated writers sharing the same WAL SqliteStore must remain unblocked.
    let unrelated = tokio::time::timeout(
        Duration::from_secs(3),
        sqlite.journal().compare_and_append(
            agistack_runtime::journal::JournalScope {
                plugin: "unrelated.plugin".into(),
                tenant: "t2".into(),
                user: "u2".into(),
                check: Arc::new(|| true),
            },
            agistack_runtime::journal::JournalBatch {
                expected_revision: 0,
                body: "{}".into(),
                ..Default::default()
            },
        ),
    )
    .await
    .expect("WAL SQLite write_gate must not deadlock for unrelated writers");
    assert!(unrelated.unwrap());

    // The Bot task itself must complete cleanly without stale-lease failure or hang.
    let task = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let s = rt.snapshot(&caller().owner, 0).await.unwrap();
            if let Some(t) = s.tasks.into_iter().find(|t| t.state.terminal()) {
                break t;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("Bot task should complete after concurrent write_gate contention");

    serve_handle.abort();
    let _ = serve_handle.await;
    assert_eq!(task.state, BotState::Completed, "{}", task.result);
    assert_eq!(task.result, "ok");
}

#[tokio::test]
async fn in_memory_sqlite_read_gate_does_not_deadlock_between_dispatch_and_liveness_check() {
    use agistack_runtime::ScopedJournalPort;
    use agistack_storage_sqlite::SqliteStore;

    let sqlite = SqliteStore::open_in_memory().unwrap();
    let store = Store::new(agistack_runtime::journal::ScopedJournal::owned(
        "agistack.bot",
        Arc::new(sqlite.journal()),
    ));
    let ports = DelayedCatalogPorts::new();
    let rt = Runtime::new(store, ports.clone());
    start(&rt, "memory read gate regression", 16000).await;
    ports.armed.store(true, Ordering::SeqCst);

    let serve_handle = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    tokio::time::timeout(Duration::from_secs(5), ports.in_catalog.notified())
        .await
        .expect("dispatch should reach tools.catalog");

    // Wait until just before the first 300ms liveness tick, then hold the single
    // in-memory read_gate permit across the tick while releasing tools.catalog so
    // dispatch's next read and execute's 300ms liveness read contend on read_gate.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let blocker_journal = sqlite.journal();
    let blocker = tokio::spawn(async move {
        let _ = blocker_journal
            .load(agistack_runtime::journal::JournalScope {
                plugin: "agistack.bot".into(),
                tenant: "tenant".into(),
                user: "reviewer".into(),
                check: Arc::new(|| {
                    std::thread::sleep(Duration::from_millis(350));
                    true
                }),
            })
            .await;
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    ports.release_catalog.notify_one();
    blocker.await.unwrap();

    // Unrelated snapshot reads and the Bot task itself must complete without wedging read_gate.
    let task = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let s = rt.snapshot(&caller().owner, 0).await.unwrap();
            if let Some(t) = s.tasks.into_iter().find(|t| t.state.terminal()) {
                break t;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect(
        "in-memory SQLite read_gate must not deadlock between dispatch and 300ms liveness check",
    );

    serve_handle.abort();
    let _ = serve_handle.await;
    assert_eq!(task.state, BotState::Completed, "{}", task.result);
    assert_eq!(task.result, "ok");
}
