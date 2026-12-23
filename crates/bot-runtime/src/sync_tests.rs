use super::*;
use crate::{BotControl, BotDefinition, BotKind, Caller, Job, Ports, Runtime};
use agistack_runtime::{
    journal::{DueKey, JournalScope},
    RuntimeResult, ScopedJournalPort,
};
use agistack_storage_sqlite::{journal::SqliteJournal, SqliteStore};
use async_trait::async_trait;
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::time::timeout;

struct CountNotices {
    journal: SqliteJournal,
    pages: AtomicUsize,
}

#[async_trait]
impl ScopedJournalPort for CountNotices {
    async fn load(&self, scope: JournalScope) -> RuntimeResult<Option<(i64, String)>> {
        self.journal.load(scope).await
    }
    async fn page(
        &self,
        scope: JournalScope,
        query: JournalQuery,
    ) -> RuntimeResult<Vec<JournalEntry>> {
        if query.category == "notice" {
            self.pages.fetch_add(1, Ordering::SeqCst);
        }
        self.journal.page(scope, query).await
    }
    async fn due(
        &self,
        plugin: &str,
        now: i64,
        after: Option<DueKey>,
    ) -> RuntimeResult<Vec<DueKey>> {
        self.journal.due(plugin, now, after).await
    }
    async fn compare_and_append(
        &self,
        scope: JournalScope,
        batch: JournalBatch,
    ) -> RuntimeResult<bool> {
        self.journal.compare_and_append(scope, batch).await
    }
}

struct Offline;
#[async_trait]
impl Ports for Offline {
    async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
        Err("unexpected request".into())
    }
}

fn owner() -> Owner {
    Owner {
        tenant: "team".into(),
        user: "reader".into(),
    }
}

fn source(name: &str) -> BotDefinition {
    BotDefinition {
        id: name.into(),
        name: name.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn legacy_unread_projection_survives_restart_partial_reads_and_mute() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notice.sqlite");
    let counted = Arc::new(CountNotices {
        journal: SqliteStore::open(&path).unwrap().journal(),
        pages: AtomicUsize::new(0),
    });
    let store = Store::new(ScopedJournal::owned("agistack.bot", counted.clone()));
    let key = owner();
    let mut a = Account {
        seq: 10000,
        journal_seq: 10000,
        ..Default::default()
    };
    for bot in ["one", "two"] {
        a.bots.insert(bot.into(), source(bot));
    }
    let mut body = serde_json::to_value(a).unwrap();
    body.as_object_mut().unwrap().remove("unread");
    let notices = (1..=10000)
        .map(|seq| JournalEntry {
            seq,
            category: "notice".into(),
            channel: format!("room:{}", seq % 3),
            item: seq.to_string(),
            body: if seq % 2 == 0 { "one" } else { "two" }.into(),
        })
        .collect();
    assert!(store
        .0
        .compare_and_append(
            &key.tenant,
            &key.user,
            JournalBatch {
                body: body.to_string(),
                append: notices,
                ..Default::default()
            }
        )
        .await
        .unwrap());
    let rt = Runtime::new(store.clone(), Arc::new(Offline));
    assert_eq!(rt.status(&key).await.unwrap().unread, 10000);
    assert_eq!(counted.pages.swap(0, Ordering::SeqCst), 40);
    for _ in 0..3 {
        assert_eq!(rt.status(&key).await.unwrap().unread, 10000);
    }
    assert_eq!(counted.pages.load(Ordering::SeqCst), 0);
    let c = Caller {
        owner: key.clone(),
        auth: Value::Null,
    };
    let mut seen = [0; 3];
    for (room, through, muted, pages) in [
        (1, 1513, true, 2),
        (2, 8911, false, 12),
        (1, 100, true, 0),
        (0, 10000, false, 0),
    ] {
        rt.control(
            &c,
            BotControl {
                action: "read".into(),
                text: Some(format!("room:{room}")),
                through_seq: Some(through),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(counted.pages.swap(0, Ordering::SeqCst), pages);
        seen[room] = seen[room].max(through);
        store
            .update(&key, |account| {
                account.bots.get_mut("one").unwrap().muted = Some(muted);
                account.tick();
                Ok(())
            })
            .await
            .unwrap();
        let expected = (1..=10000i64)
            .filter(|n| *n > seen[(*n % 3) as usize] && (!muted || *n % 2 == 1))
            .count() as u32;
        let reopened = Runtime::new(sqlite::open(&path).unwrap(), Arc::new(Offline));
        assert_eq!(reopened.status(&key).await.unwrap().unread, expected);
    }
    let initial = rt.status(&key).await.unwrap().unread;
    store
        .update(&key, |account| {
            let mut job = Job::new(
                source("two"),
                Value::Null,
                "room:0".into(),
                "question".into(),
            );
            account.emit(&mut job, BotKind::Result, "answer");
            account.save(job);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(rt.status(&key).await.unwrap().unread, initial + 1);
}

#[tokio::test]
async fn event_pages_keep_legacy_snapshots_and_wait_for_the_right_owner() {
    let store = sqlite::open(Path::new(":memory:")).unwrap();
    let key = owner();
    let rt = Runtime::new(store.clone(), Arc::new(Offline));
    store
        .update(&key, |a| {
            a.bots.insert("one".into(), source("one"));
            let mut j = Job::new(
                source("one"),
                Value::Null,
                "bot:one".into(),
                "long request".into(),
            );
            for _ in 0..300 {
                a.emit(&mut j, BotKind::Progress, "step");
            }
            a.save(j);
            Ok(())
        })
        .await
        .unwrap();
    let first = rt.event_page(&key, 0, 0).await.unwrap();
    assert_eq!(first.has_more, Some(true));
    assert_eq!(first.messages.len(), 256);
    let last = rt.event_page(&key, first.revision, 0).await.unwrap();
    assert_eq!(last.has_more, Some(false));
    assert_eq!(last.messages.len(), 44);
    let idle = rt.event_page(&key, last.revision, 0).await.unwrap();
    assert_eq!(idle.revision, last.revision);
    assert!(idle.bots.is_empty());
    let old = rt.changes(&key, last.revision).await.unwrap();
    assert_eq!(old.bots.len(), 1);
    assert!(serde_json::to_value(old).unwrap().get("has_more").is_none());
    let pending = rt.event_page(&key, last.revision, 5000);
    tokio::pin!(pending);
    assert!(timeout(Duration::from_millis(25), &mut pending)
        .await
        .is_err());
    for other in [
        Owner {
            user: "neighbor".into(),
            ..key.clone()
        },
        Owner {
            tenant: "other".into(),
            ..key.clone()
        },
    ] {
        store.update(&other, |a| Ok(a.tick())).await.unwrap();
        assert!(timeout(Duration::from_millis(25), &mut pending)
            .await
            .is_err());
    }
    let changed = rt
        .with_store(Store::new(store.0.clone()))
        .store
        .update(&key, |a| Ok(a.tick()))
        .await
        .unwrap();
    let page = timeout(Duration::from_secs(1), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page.revision, changed);
    let pending = rt.event_page(&key, changed, 100);
    tokio::pin!(pending);
    assert!(timeout(Duration::from_millis(20), &mut pending)
        .await
        .is_err());
    // Another Host cannot reach the in-process notifier.
    let missed = Store::new(store.0.clone())
        .update(&key, |a| Ok(a.tick()))
        .await
        .unwrap();
    assert_eq!(pending.await.unwrap().revision, missed);
}

#[tokio::test]
async fn archived_task_pages_are_scoped_and_recover_evicted_results() {
    use crate::{BotState, Phase};
    let store = sqlite::open(Path::new(":memory:")).unwrap();
    let key = owner();
    store
        .update(&key, |a| {
            for i in 0..100 {
                let mut job = Job::new(
                    source("one"),
                    Value::Null,
                    if i == 10 { "room:B" } else { "room:A" }.into(),
                    i.to_string(),
                );
                job.set(BotState::Completed, Phase::Idle);
                a.emit(&mut job, BotKind::Result, "answer");
                a.save(job);
            }
            Ok(())
        })
        .await
        .unwrap();
    let rt = Runtime::new(store, Arc::new(Offline));
    let mut cursor = 0;
    let mut history = Vec::new();
    loop {
        let rows = rt.task_history(&key, "room:A", cursor).await.unwrap();
        assert!(rows.len() <= 20);
        if rows.is_empty() {
            break;
        }
        assert!(rows
            .iter()
            .all(|r| r.task.conversation_id == "room:A" && (cursor == 0 || r.seq < cursor)));
        cursor = rows.last().unwrap().seq;
        history.extend(rows);
    }
    assert_eq!(history.len(), 99);
    assert_eq!(history.last().unwrap().task.objective, "0");
    assert!(rt.task_history(&key, "", 0).await.is_err());
    let mut before = 0;
    let mut all = Vec::new();
    loop {
        let page = rt.all_task_history(&key, before).await.unwrap();
        let Some(last) = page.last() else { break };
        assert!(before == 0 || last.seq < before);
        before = last.seq;
        all.extend(page);
    }
    assert_eq!(all.len(), 100);
    assert_eq!(all[89].task.conversation_id, "room:B");
    // A renderer can retain the last 256 completed tasks while the scheduler
    // has already evicted all but the most recent 64.
    let old = &all[89].task;
    let previous = rt.snapshot(&key, 0).await.unwrap();
    assert!(previous.tasks.iter().all(|t| t.task_id != old.task_id));
    let revision = old.revision.unwrap();
    rt.read_activity(&key, &old.task_id, revision)
        .await
        .unwrap();
    let updated = rt.snapshot(&key, 0).await.unwrap();
    assert_eq!(updated.activity_reads.unwrap()[&old.task_id], revision);
    assert_eq!(updated.tasks.len(), previous.tasks.len());
    assert_eq!(rt.task_history(&key, "room:B", 0).await.unwrap().len(), 1);
    assert!(rt
        .all_task_history(
            &Owner {
                user: "another".into(),
                ..key.clone()
            },
            0
        )
        .await
        .unwrap()
        .is_empty());
    assert!(rt
        .task_history(
            &Owner {
                user: "another".into(),
                ..key
            },
            "room:A",
            0
        )
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn activity_read_is_owner_and_revision_scoped_and_never_consumes_chat() {
    use crate::{BotState, Phase};
    let store = sqlite::open(Path::new(":memory:")).unwrap();
    let key = owner();
    let (id, revision) = store
        .update(&key, |a| {
            let mut job = Job::new(source("one"), Value::Null, "bot:one".into(), "write".into());
            job.set(BotState::Failed, Phase::Idle);
            a.emit(&mut job, BotKind::Result, "failed");
            let id = job.task.task_id.clone();
            a.save(job);
            Ok((id, a.seq))
        })
        .await
        .unwrap();
    let rt = Runtime::new(store.clone(), Arc::new(Offline));
    let unread = rt.status(&key).await.unwrap().unread;
    assert!(unread > 0);
    assert!(rt.read_activity(&key, &id, revision + 1).await.is_err());
    let other = Owner {
        user: "other".into(),
        ..key.clone()
    };
    assert!(rt.read_activity(&other, &id, revision).await.is_err());
    rt.read_activity(&key, &id, revision).await.unwrap();
    rt.read_activity(&key, &id, revision).await.unwrap();
    let rt = Runtime::new(store.clone(), Arc::new(Offline));
    let delta = rt.changes(&key, revision).await.unwrap();
    assert_eq!(delta.activity_reads.unwrap()[&id], revision);
    assert_eq!(delta.revision, revision + 1);
    assert!(delta.tasks.is_empty());
    assert_eq!(rt.status(&key).await.unwrap().unread, unread);
    assert_eq!(
        rt.snapshot(&key, 0).await.unwrap().tasks[0].revision,
        Some(revision)
    );
    assert_eq!(rt.all_task_history(&key, 0).await.unwrap().len(), 1);
    store
        .update(&key, |a| {
            let job = a.jobs.remove(&id).unwrap();
            a.save(job);
            Ok(())
        })
        .await
        .unwrap();
    assert!(rt
        .changes(&key, revision + 1)
        .await
        .unwrap()
        .activity_reads
        .unwrap()
        .is_empty());
    assert!(rt.read_activity(&key, &id, revision).await.is_err());
}

#[tokio::test]
async fn stream_event_page_allows_15s_wait_and_wakes_immediately_while_event_page_clamps_at_5s() {
    assert_eq!(wakeups::EVENT_PAGE_MAX_WAIT_MS, 5_000);
    assert_eq!(wakeups::STREAM_EVENT_PAGE_MAX_WAIT_MS, 15_000);

    let store = sqlite::open(Path::new(":memory:")).unwrap();
    let key = owner();
    let rt = Runtime::new(store.clone(), Arc::new(Offline));
    let rev = store.update(&key, |a| Ok(a.tick())).await.unwrap();

    // Spawn stream_event_page first so its timer is actively polled before event_page starts.
    let long_rt = rt.clone();
    let long_key = key.clone();
    let started = tokio::time::Instant::now();
    let mut long =
        tokio::spawn(async move { long_rt.stream_event_page(&long_key, rev, 15_000).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!long.is_finished(), "stream_event_page should be waiting");

    // event_page clamps a 15_000ms wait at 5_000ms while the already-running
    // stream_event_page must remain pending past 5_000ms of real elapsed wait.
    let short_start = tokio::time::Instant::now();
    let short_page = timeout(
        Duration::from_millis(5_800),
        rt.event_page(&key, rev, 15_000),
    )
    .await
    .expect("event_page should clamp at 5000ms")
    .unwrap();
    assert_eq!(short_page.revision, rev);
    assert!(
        short_start.elapsed() >= Duration::from_millis(4_900),
        "event_page should wait ~5000ms when idle"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(5_150),
        "stream_event_page should have run concurrently for over 5000ms"
    );
    assert!(
        timeout(Duration::from_millis(150), &mut long)
            .await
            .is_err(),
        "stream_event_page should remain pending past 5000ms"
    );
    assert!(!long.is_finished());

    // Updating the owner wakes stream_event_page immediately.
    let next_rev = store.update(&key, |a| Ok(a.tick())).await.unwrap();
    let woke = timeout(Duration::from_secs(1), long)
        .await
        .expect("stream_event_page should wake on update")
        .unwrap()
        .unwrap();
    assert_eq!(woke.revision, next_rev);

    // Zero wait returns immediately, and oversized wait_ms is clamped by max_wait_ms.
    let immediate = timeout(
        Duration::from_millis(500),
        rt.stream_event_page(&key, next_rev, 0),
    )
    .await
    .expect("zero wait should return immediately")
    .unwrap();
    assert_eq!(immediate.revision, next_rev);

    let clamped = timeout(
        Duration::from_secs(1),
        rt.event_page_bounded(&key, next_rev, 60_000, 150),
    )
    .await
    .expect("oversized wait_ms should be clamped by max_wait_ms")
    .unwrap();
    assert_eq!(clamped.revision, next_rev);
}
