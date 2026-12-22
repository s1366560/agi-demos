//! Each principal owns a revisioned queue and a separately paged journal. A conditional write commits the
//! inbox, event log, work queue, lease fence and receipts together, without an
//! open database transaction during inference or external calls.
use crate::{Account, Owner, Result};
use agistack_runtime::journal::{
    DueCursor, JournalBatch, JournalEntry, JournalPublication, JournalQuery, ScopedJournal,
};

#[path = "unread.rs"]
mod unread;
#[path = "wakeups.rs"]
mod wakeups;
pub(super) use unread::Unread;

pub(super) struct Entry {
    pub category: &'static str,
    pub seq: i64,
    pub channel: String,
    pub item: String,
    pub body: String,
}

impl Account {
    // Old documents migrate on their first write. Only the bounded recent
    // context is kept in the hot scheduling record after the same commit.
    fn collect_entries(&mut self) -> Result<Vec<Entry>> {
        let mut rows = std::mem::take(&mut self.additions);
        if self.journal_seq == 0 {
            for job in self.jobs.values_mut() {
                if let Some(old) = job
                    .audit
                    .iter()
                    .find(|d| matches!(d["action"].as_str(), Some("status" | "append" | "cancel")))
                {
                    job.task.control = Some(true);
                    job.task.related_task_id = old["related"].as_str().map(String::from);
                }
            }
        }
        for event in self.events.iter().filter(|e| e.seq > self.journal_seq) {
            let body = serde_json::to_string(event).map_err(sql)?;
            let row = |category| Entry {
                category,
                seq: event.seq,
                channel: event.conversation_id.clone(),
                item: event.task_id.clone(),
                body: body.clone(),
            };
            rows.push(row("event"));
            let mut receipt = row("receipt");
            receipt.item = event.message_id.clone();
            receipt.body =
                serde_json::to_string(&self.receipts.remove(&event.message_id)).map_err(sql)?;
            rows.push(receipt);
            if event.from != "user" && event.in_chat() {
                let mut notice = row("notice");
                notice.body = self
                    .jobs
                    .get(&event.root_task_id)
                    .map(|j| j.task.bot_id.clone())
                    .unwrap_or_default();
                rows.push(notice);
            }
            if event.kind == crate::BotKind::Result
                && event.parent_task_id.is_none()
                && self
                    .jobs
                    .get(&event.task_id)
                    .is_some_and(|j| j.task.control != Some(true))
            {
                rows.push(row("delivery"));
            }
        }
        // Keep active trees intact, including the terminal peers that count
        // towards their delegation limits. Index each immutable finished job
        // before evicting it, so an old reply/retry can rehydrate it by ID.
        let mut finished = Vec::new();
        for j in self.jobs.values() {
            if !j.task.state.terminal() || j.phase != crate::Phase::Idle {
                continue;
            }
            if j.seq > self.journal_seq {
                if let Some(routine) = j
                    .task
                    .routine_id
                    .as_ref()
                    .filter(|_| j.task.successor_id.is_none())
                {
                    rows.push(Entry {
                        category: "run",
                        seq: j.seq,
                        channel: j.task.conversation_id.clone(),
                        item: routine.clone(),
                        body: serde_json::to_string(&crate::BotRun {
                            seq: j.seq,
                            task: j.task.clone(),
                        })
                        .map_err(sql)?,
                    });
                }
                for (category, body) in [
                    ("closed", serde_json::to_string(j)),
                    ("summary", serde_json::to_string(&j.task)),
                ] {
                    rows.push(Entry {
                        category,
                        seq: j.seq,
                        channel: j.task.conversation_id.clone(),
                        item: j.task.task_id.clone(),
                        body: body.map_err(sql)?,
                    });
                }
            }
            if self
                .jobs
                .get(&j.task.root_task_id)
                .is_none_or(|root| root.task.state.terminal())
            {
                finished.push((j.seq, j.task.task_id.clone()));
            }
        }
        finished.sort_unstable();
        for (_, task) in finished.iter().take(finished.len().saturating_sub(64)) {
            self.jobs.remove(task);
        }
        self.journal_seq = self.seq;
        self.events.drain(..self.events.len().saturating_sub(96));
        Ok(rows)
    }
}

#[derive(Clone)]
pub struct Store(ScopedJournal, wakeups::Wakeups, Option<Admission>);

use std::sync::Arc;
#[derive(Clone)]
struct Admission {
    ticket: JournalPublication,
    ports: Arc<dyn crate::Ports>,
}

fn sql<E>(_error: E) -> String {
    tracing::warn!(code = "STORAGE_UNAVAILABLE", "Bot storage failure");
    "storage unavailable".into()
}
impl Store {
    pub(super) async fn publish(
        &self,
        code: &str,
        previous: Option<&JournalPublication>,
        current: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<JournalPublication> {
        self.0
            .publish_worker(code, previous, current)
            .await
            .map_err(|_| "worker publication unavailable".into())
    }
    pub(super) fn claiming(
        &self,
        ticket: JournalPublication,
        ports: Arc<dyn crate::Ports>,
    ) -> Self {
        Self(
            self.0.clone(),
            self.1.clone(),
            Some(Admission { ticket, ports }),
        )
    }

    pub(super) fn shared_scheduling(&self) -> bool {
        self.0.shared_scheduling()
    }

    pub fn new(journal: ScopedJournal) -> Self {
        Self(journal, wakeups::Wakeups::default(), None)
    }

    pub(super) fn with_journal(&self, store: Self) -> Self {
        Self(store.0, self.1.clone(), None)
    }

    pub(crate) async fn due(
        &self,
        now: i64,
        after: Option<DueCursor>,
    ) -> Result<(Vec<(Owner, Self)>, Option<DueCursor>)> {
        let (batch, cursor) = self.0.due(now, after).await.map_err(sql)?;
        Ok((
            batch
                .into_iter()
                .map(|(k, j)| {
                    (
                        Owner {
                            tenant: k.tenant,
                            user: k.user,
                        },
                        Self(j, self.1.clone(), None),
                    )
                })
                .collect(),
            cursor,
        ))
    }

    async fn load(&self, key: &Owner) -> Result<(i64, Account)> {
        let row = self.0.load(&key.tenant, &key.user).await.map_err(sql)?;
        match row {
            None => Ok((
                0,
                Account {
                    policy_version: crate::autonomy::VERSION,
                    unread: Some(Unread::default()),
                    ..Default::default()
                },
            )),
            Some((rev, body)) => {
                let mut account: Account = serde_json::from_str(&body).map_err(sql)?;
                account.clean_sections();
                Ok((rev, account))
            }
        }
    }
    pub(crate) async fn read(&self, key: &Owner) -> Result<Account> {
        let (_, a) = self.load(key).await?;
        if (a.journal_seq == 0 && !a.events.is_empty())
            || a.unread.is_none()
            || a.needs_policy_upgrade()
        {
            self.update(key, |_| Ok(())).await?;
            return Ok(self.load(key).await?.1);
        }
        Ok(a)
    }
    pub(super) async fn page(
        &self,
        key: &Owner,
        category: &str,
        channel: &str,
        item: &str,
        before: i64,
        limit: i64,
    ) -> Result<Vec<String>> {
        let query = JournalQuery {
            category: category.into(),
            channel: channel.into(),
            item: item.into(),
            through: if before > 0 { before - 1 } else { i64::MAX },
            after: i64::MIN,
            reverse: true,
            limit,
            ..Default::default()
        };
        Ok(self
            .journal_rows(key, query)
            .await?
            .into_iter()
            .map(|e| e.body)
            .collect())
    }

    pub(super) async fn journal_rows(
        &self,
        key: &Owner,
        query: JournalQuery,
    ) -> Result<Vec<JournalEntry>> {
        self.0
            .page(&key.tenant, &key.user, query)
            .await
            .map_err(sql)
    }
    // Page both streams on the same sequence. A cursor must never jump
    // beyond a terminal task when a large backlog fills a page.
    pub(super) async fn catch_up(
        &self,
        key: &Owner,
        after: i64,
        snapshot: &mut crate::BotSnapshot,
    ) -> Result<()> {
        let query = JournalQuery {
            category: "event".into(),
            second_category: Some("summary".into()),
            after,
            through: snapshot.revision,
            limit: 256,
            ..Default::default()
        };
        let rows = self
            .0
            .page(&key.tenant, &key.user, query)
            .await
            .map_err(sql)?;
        if rows.len() == 256 {
            snapshot.revision = rows[255].seq;
        }
        for JournalEntry { category, body, .. } in rows {
            match category.as_str() {
                "event" => snapshot
                    .messages
                    .push(serde_json::from_str(&body).map_err(sql)?),
                "summary" => snapshot
                    .tasks
                    .push(serde_json::from_str(&body).map_err(sql)?),
                _ => return Err("unexpected journal category".into()),
            }
        }
        Ok(())
    }
    pub(crate) async fn update<T>(
        &self,
        key: &Owner,
        mutate: impl FnMut(&mut Account) -> Result<T>,
    ) -> Result<T> {
        self.update_for(key, None, None, mutate).await
    }
    pub(super) async fn update_for<T>(
        &self,
        key: &Owner,
        message: Option<&str>,
        task: Option<&str>,
        mutate: impl FnMut(&mut Account) -> Result<T>,
    ) -> Result<T> {
        self.update_guarded(key, message, task, None, mutate).await
    }

    pub(crate) async fn update_guarded<T>(
        &self,
        key: &Owner,
        message: Option<&str>,
        task: Option<&str>,
        expires_at: Option<i64>,
        mut mutate: impl FnMut(&mut Account) -> Result<T>,
    ) -> Result<T> {
        for _ in 0..32 {
            let (rev, mut a) = self.load(key).await?;
            // The read upper bound and conditional account revision together
            // prevent a retry from observing a different generation mid-write.
            let before = a.seq.saturating_add(1);
            let mut replay = false;
            if let Some(id) = message.filter(|id| !id.is_empty()) {
                if let Some(row) = self.page(key, "receipt", "", id, before, 1).await?.pop() {
                    let saved = serde_json::from_str::<Option<_>>(&row)
                        .map_err(sql)?
                        .ok_or("message id conflict")?;
                    a.receipts.insert(id.to_owned(), saved);
                    replay = true;
                }
            }
            if let Some(id) = task.filter(|id| !id.is_empty() && !a.jobs.contains_key(*id)) {
                if let Some(row) = self.page(key, "closed", "", id, before, 1).await?.pop() {
                    a.jobs
                        .insert(id.to_owned(), serde_json::from_str(&row).map_err(sql)?);
                }
            }
            let upgrading = a.needs_policy_upgrade();
            if upgrading {
                a.upgrade_policy();
            }
            let previous_read = a.read.clone();
            let result = mutate(&mut a)?;
            if replay {
                if !upgrading {
                    return Ok(result);
                }
                // A replay is read-only, including when a closed task was loaded
                // for conflict checking. Persist only the migration.
                a = self.load(key).await?.1;
                a.upgrade_policy();
            }
            let seen: Vec<_> = a
                .read
                .iter()
                .filter(|(k, v)| previous_read.get(*k) != Some(*v))
                .map(|(k, v)| (k.clone(), *v))
                .collect();
            let mut unread = if let Some(mut index) = a.unread.take() {
                for (channel, through) in &seen {
                    let after = previous_read.get(channel).copied().unwrap_or_default();
                    index.advance(self, key, channel, after, *through).await?;
                }
                index
            } else {
                // Rebuild already observes this mutation's read cursors.
                Unread::rebuild(self, key, &a).await?
            };
            let entries = a.collect_entries()?;
            for entry in &entries {
                if entry.category == "notice"
                    && entry.seq > a.read.get(&entry.channel).copied().unwrap_or_default()
                {
                    unread.add(&entry.channel, &entry.body, entry.seq);
                }
            }
            a.unread = Some(unread);
            let batch = JournalBatch {
                expected_revision: rev,
                publication: None,
                policy_admission: None,
                expires_at,
                trim: seen
                    .into_iter()
                    .map(|(channel, seq)| ("notice".into(), channel, seq))
                    .collect(),
                due: a.next_due(),
                append: entries
                    .into_iter()
                    .map(|e| JournalEntry {
                        category: e.category.into(),
                        seq: e.seq,
                        channel: e.channel,
                        item: e.item,
                        body: e.body,
                    })
                    .collect(),
                body: serde_json::to_string(&a).map_err(sql)?,
            };
            let committed = if let Some(admission) = &self.2 {
                let ports = admission.ports.clone();
                self.0
                    .commit_claim(
                        &key.tenant,
                        &key.user,
                        batch,
                        &admission.ticket,
                        Arc::new(move || ports.is_current()),
                    )
                    .await
                    .map_err(|_| "claim unavailable")?
            } else {
                self.0
                    .compare_and_append(&key.tenant, &key.user, batch)
                    .await
                    .map_err(sql)?
            };
            if committed {
                if a.seq >= before {
                    self.1.publish(key);
                }
                return Ok(result);
            }
            if expires_at.is_some_and(|expiry| expiry <= crate::now()) {
                return Err("stale lease".into());
            }
            tokio::task::yield_now().await;
        }
        Err("concurrent update, retry".into())
    }
}

#[cfg(test)]
#[path = "migration_tests.rs"]
mod migration_tests;

#[cfg(test)]
#[path = "../tests/common/postgres.rs"]
pub(crate) mod postgres;
#[cfg(test)]
#[path = "../tests/common/sqlite.rs"]
pub(crate) mod sqlite;

#[cfg(test)]
#[path = "sync_tests.rs"]
mod sync_tests;
