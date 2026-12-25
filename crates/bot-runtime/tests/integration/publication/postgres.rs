//! Two independent workers with separate connections and no shared memory.
//! Only the fake provider is synchronized by files. All claims, receipts and
//! publications are coordinated through PostgreSQL.
use super::*;
use agistack_runtime::journal::ScopedJournal;
use agistack_storage_pg::PgStore;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command},
};

#[path = "postgres_pending.rs"]
mod pending;

async fn database(namespace: &str) -> ScopedJournal {
    let url = std::env::var("BOT_TEST_PG").unwrap();
    let db = PgStore::connect(&url, 5).await.expect("test pool");
    db.migrate().await.expect("migrate");
    ScopedJournal::owned(namespace, Arc::new(db.journal()))
}

async fn wait(dir: &Path, file: &str) {
    timeout(Duration::from_secs(18), async {
        while !dir.join(file).exists() {
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {file}"));
}
fn mark(dir: &Path, file: &str) {
    fs::File::create_new(dir.join(file)).unwrap();
}

struct Provider {
    dir: PathBuf,
    version: &'static str,
}
#[async_trait]
impl Ports for Provider {
    async fn request(&self, _: &Caller, topic: &str, data: Value) -> Result<Value> {
        assert_eq!(topic, "llm.bot.generate");
        let prompt: Value = serde_json::from_str(data["prompt"].as_str().unwrap()).unwrap();
        let request = prompt["request"].as_str().unwrap();
        // Duplicate calls for the same release and request are test failures.
        let key = format!("{}-{request}", self.version);
        mark(&self.dir, &key);
        if matches!(request, "held" | "crash") {
            wait(&self.dir, &format!("resume-{key}")).await;
        }
        Ok(json!({"arguments":{"action":"answer","verified":true,
            "verification":"checked","text":self.version}}))
    }
}

fn worker(journal: &ScopedJournal, dir: &Path, version: &'static str) -> Runtime {
    let provider = Provider {
        dir: dir.to_path_buf(),
        version,
    };
    Runtime::new(Store::new(journal.clone()), Arc::new(provider))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "child process of pg_workers"]
async fn child() {
    let Ok(role) = std::env::var("BOT_TEST_WORKER") else {
        return;
    };
    let dir = PathBuf::from(std::env::var_os("BOT_TEST_SYNC").unwrap());
    let journal = database(&std::env::var("BOT_TEST_PLUGIN").unwrap()).await;
    let releases = Publication::default();
    if role.starts_with("pending-") {
        pending::child(&role, &dir, &journal, &releases).await;
        return;
    }
    let a = worker(&journal, &dir, "first").with_publication(&releases, "v1");
    a.publish().await.unwrap();
    if role == "a" {
        mark(&dir, "first-ready");
        a.serve().await;
        return;
    }
    let b = worker(&journal, &dir, "second").with_publication(&releases, "v2");
    b.publish().await.unwrap();
    mark(&dir, "second-ready");
    wait(&dir, "serve").await;
    let active = tokio::spawn(async move { b.serve().await });
    wait(&dir, "rollback").await;
    let restored = worker(&journal, &dir, "restored").with_publication(&releases, "v1");
    restored.publish().await.unwrap();
    mark(&dir, "restored-ready");
    restored.serve().await;
    active.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an isolated BOT_TEST_PG"]
async fn pg_workers_preserve_pending_controls_across_release() {
    pending::verify().await;
}

struct Process(Child);
impl Process {
    fn launch(role: &str, dir: &Path, namespace: &str) -> Self {
        Self(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "publication::postgres::child",
                    "--ignored",
                    "--test-threads=1",
                ])
                .env("BOT_TEST_WORKER", role)
                .env("BOT_TEST_SYNC", dir)
                .env("BOT_TEST_PLUGIN", namespace)
                .spawn()
                .unwrap(),
        )
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
async fn job(journal: &ScopedJournal, c: &Caller, task: &str) -> Value {
    let (_, body) = journal
        .load(&c.owner.tenant, &c.owner.user)
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str::<Value>(&body).unwrap()["jobs"][task].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an isolated BOT_TEST_PG"]
async fn pg_workers() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let c = owner();
    let namespace = format!("test.bot.{}", c.owner.user);
    let journal = database(&namespace).await;
    let rt = worker(&journal, dir, "recovered").with_publication(&Publication::default(), "v1");
    let room = room(&rt, &c).await;
    let mut first = Process::launch("a", dir, &namespace);
    wait(dir, "first-ready").await;
    let one = rt.send(&c, message("held", &room)).await.unwrap();
    wait(dir, "first-held").await;
    let before = job(&journal, &c, &one.task_id).await;
    let second = Process::launch("b", dir, &namespace);
    wait(dir, "second-ready").await;
    // During the handoff the first process still thinks it is current.
    // It must not consume the backlog, even before the second starts work.
    let mut backlog = Vec::new();
    for n in 0..10 {
        backlog.push(
            rt.send(&c, message(&format!("work-{n}"), &room))
                .await
                .unwrap(),
        );
    }
    sleep(Duration::from_millis(480)).await;
    assert_eq!(
        rt.snapshot(&c.owner, 0)
            .await
            .unwrap()
            .tasks
            .iter()
            .filter(|t| t.state == BotState::Accepted)
            .count(),
        backlog.len()
    );
    mark(dir, "serve");
    for receipt in &backlog {
        done(&rt, &c, &receipt.task_id, "second").await;
        // Lost acknowledgement followed by a retry hits the original receipt.
        let replay = rt
            .send(&c, message(&receipt.message_id, &room))
            .await
            .unwrap();
        assert_eq!(receipt.request_id, replay.request_id);
        assert_eq!(receipt.task_id, replay.task_id);
    }
    timeout(Duration::from_secs(7), async {
        loop {
            let current = job(&journal, &c, &one.task_id).await;
            assert_eq!(current["fence"], before["fence"]);
            if current["due"].as_i64() > before["due"].as_i64() {
                break;
            }
            sleep(Duration::from_millis(60)).await;
        }
    })
    .await
    .unwrap();
    mark(dir, "resume-first-held");
    done(&rt, &c, &one.task_id, "first").await;
    mark(dir, "rollback");
    wait(dir, "restored-ready").await;
    let restored = rt.send(&c, message("restored", &room)).await.unwrap();
    done(&rt, &c, &restored.task_id, "restored").await;
    let crash = rt.send(&c, message("crash", &room)).await.unwrap();
    wait(dir, "restored-crash").await;
    let lost = job(&journal, &c, &crash.task_id).await;
    drop(second);
    // A stale v1 instance and a fresh v1 worker now compete. Only the
    // fresh one can recover the failed RPC after the real lease expires.
    assert!(first.0.try_wait().unwrap().is_none());
    rt.publish().await.unwrap();
    let next = rt.clone();
    let resumed = tokio::spawn(async move { next.serve().await });
    wait(dir, "recovered-crash").await;
    let recovered = job(&journal, &c, &crash.task_id).await;
    assert_ne!(recovered["fence"], lost["fence"]);
    assert_eq!(recovered["task"]["request_id"], crash.request_id);
    assert_eq!(recovered["task"]["request_id"], lost["task"]["request_id"]);
    assert!(!dir.join("first-crash").exists());
    mark(dir, "resume-recovered-crash");
    done(&rt, &c, &crash.task_id, "recovered").await;
    assert!(first.0.try_wait().unwrap().is_none());
    resumed.abort();
}
