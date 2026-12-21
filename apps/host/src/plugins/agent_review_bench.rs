//! Run in isolation with the host test binary and --ignored --nocapture.
//! Count actual SQLite port reads, including session headers and observations.
use super::*;
use agistack_core::{
    agent::session::{SessionEventEnvelope, SessionHeader},
    ports::CoreResult,
};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

struct Measured {
    db: SqliteStore,
    journal: AtomicUsize,
    headers: AtomicUsize,
    ranges: AtomicUsize,
}

#[async_trait::async_trait]
impl SessionPersistencePort for Measured {
    async fn append_events(&self, _: &str, _: &[SessionEventEnvelope]) -> CoreResult<()> {
        panic!("discovery appended a session event")
    }
    async fn load_events(&self, _: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        panic!("discovery loaded a full session")
    }
    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        panic!("discovery enumerated all sessions")
    }
    async fn load_events_range(
        &self,
        sid: &str,
        start: u64,
        end: Option<u64>,
    ) -> CoreResult<Vec<SessionEventEnvelope>> {
        assert!(end.is_some_and(|n| n > start && n - start <= 256));
        self.ranges.fetch_add(1, Ordering::Relaxed);
        self.db.sessions().load_events_range(sid, start, end).await
    }
    async fn read_header(&self, sid: &str) -> CoreResult<Option<SessionHeader>> {
        self.headers.fetch_add(1, Ordering::Relaxed);
        SessionPersistencePort::read_header(&self.db.sessions(), sid).await
    }
}

#[async_trait::async_trait]
impl ScopedJournalPort for Measured {
    async fn load(&self, scope: JournalScope) -> RuntimeResult<Option<(i64, String)>> {
        self.journal.fetch_add(1, Ordering::Relaxed);
        self.db.journal().load(scope).await
    }
    async fn page(
        &self,
        scope: JournalScope,
        query: JournalQuery,
    ) -> RuntimeResult<Vec<JournalEntry>> {
        self.journal.fetch_add(1, Ordering::Relaxed);
        self.db.journal().page(scope, query).await
    }
    async fn due(&self, _: &str, _: i64, _: Option<DueKey>) -> RuntimeResult<Vec<DueKey>> {
        panic!("discovery attempted scheduling")
    }
    async fn compare_and_append(&self, _: JournalScope, _: JournalBatch) -> RuntimeResult<bool> {
        panic!("discovery modified a journal")
    }
}

fn rss_mib() -> Option<f64> {
    let kb = if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/self/status")
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))?
            .split_whitespace()
            .next()?
            .parse::<f64>()
            .ok()?
    } else if cfg!(target_os = "macos") {
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .ok()?;
        std::str::from_utf8(&out.stdout)
            .ok()?
            .trim()
            .parse::<f64>()
            .ok()?
    } else {
        return None;
    };
    Some(kb / 1024.)
}

async fn seed(dir: &Path, p: &PrincipalContext, count: usize) -> SqliteStore {
    let (kernel, _pm, _, db) = boot_cloud_agent_stack(dir, &dir.join("bench.db")).await;
    kernel.attach_identity_port(Arc::new(Members));
    kernel.attach_journal_port(Arc::new(LostAck {
        inner: db.journal(),
        before_dispatch: true,
    }));
    let mut log = SessionLog::new("demo");
    for index in 0..count {
        let id = format!("op-{index}");
        let (status, _) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/sessions/demo/messages",
            BTreeMap::new(),
            p.clone(),
            Some(json!({"operation_id":id,"message":"original"})),
        )
        .await;
        assert_eq!(status, 503);
        let start = log.events().len();
        attempts(&mut log, index as u32 + 1, &id, &["unconfirmed"]);
        db.sessions()
            .append_events("demo", &log.events()[start..])
            .await
            .unwrap();
    }
    kernel.dispose().await;
    db
}

#[tokio::test]
#[ignore = "compiled SQLite discovery benchmark, run separately for RSS"]
async fn bench_pending_tool_review_pages() {
    let p = make_principal("tenant-a", "member");
    for count in [0, 8, 100] {
        let dir = tempfile::tempdir().unwrap();
        let db = seed(dir.path(), &p, count).await;
        let reads = Arc::new(Measured {
            db,
            journal: AtomicUsize::new(0),
            headers: AtomicUsize::new(0),
            ranges: AtomicUsize::new(0),
        });
        let home = tempfile::tempdir().unwrap();
        let (kernel, _pm) = operation_host(home.path(), reads.clone(), reads.clone()).await;
        let mut samples = Vec::new();
        let mut first = Vec::new();
        let mut peak = rss_mib();
        for _ in 0..5 {
            let start = Instant::now();
            let mut cursor = None;
            let mut seen = BTreeSet::new();
            loop {
                let (status, page) = pending(&kernel, &p, cursor.as_deref(), 32).await;
                assert_eq!(status, 200);
                if cursor.is_none() {
                    first.push(start.elapsed());
                }
                for item in page["items"].as_array().unwrap() {
                    assert!(seen.insert(item["operation_id"].as_str().unwrap().to_owned()));
                }
                cursor = page["next_cursor"].as_str().map(str::to_owned);
                if cursor.is_none() {
                    break;
                }
            }
            samples.push(start.elapsed());
            assert_eq!(seen.len(), count);
            if let Some(rss) = rss_mib() {
                peak = Some(peak.map_or(rss, |old| old.max(rss)));
            }
        }
        first.sort_unstable();
        samples.sort_unstable();
        let journal = reads.journal.load(Ordering::Relaxed) / 5;
        let headers = reads.headers.load(Ordering::Relaxed) / 5;
        let ranges = reads.ranges.load(Ordering::Relaxed) / 5;
        eprintln!("receipts={count} first_p50={:?} total_p50={:?} RSS_MiB={peak:?} journal={journal} headers={headers} event_ranges={ranges}",first[2],samples[2]);
        // Reuse the repository's 600-event SQLite replay and Linux RSS budgets.
        assert!(samples[2].as_millis() < 250);
        if cfg!(target_os = "linux") {
            assert!(peak.unwrap() < 256.);
        }
        // Read through the end for linked upgrade turns. The fixture stores
        // six events per operation and returns receipts newest first.
        let expected: usize = (1..=count.div_ceil(32))
            .map(|page| (page * 32).min(count) * 6 / 256 + 1)
            .sum();
        assert_eq!(ranges, expected);
        assert!(headers <= 2 * count.div_ceil(32));
        kernel.dispose().await;
    }
}
