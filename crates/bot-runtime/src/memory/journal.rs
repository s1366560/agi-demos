//! Scoped `"memory_journal"` audit trail and CAS-safe single-entry undo.
use super::*;

pub(super) const MEMORY_JOURNAL_CATEGORY: &str = "memory_journal";

pub(super) fn journal_channel(scope: BotMemoryScope, scope_id: &str) -> String {
    match scope {
        BotMemoryScope::Bot => format!("bot:{scope_id}"),
        BotMemoryScope::Group => format!("group:{scope_id}"),
        BotMemoryScope::Team => format!("team:{TEAM_SCOPE_ID}"),
    }
}

fn mutation_key(scope: BotMemoryScope, scope_id: &str, memory_id: &str) -> String {
    format!("{}:{memory_id}", journal_channel(scope, scope_id))
}

const STALE_UNDO_ERR: &str = "stale memory undo: entry changed by a newer update";

pub(super) struct MemoryJournalRecord<'a> {
    pub scope: BotMemoryScope,
    pub scope_id: &'a str,
    pub op: BotMemoryJournalOp,
    pub memory_id: &'a str,
    pub before: Option<String>,
    pub after: Option<String>,
    pub before_topic: Option<String>,
    pub after_topic: Option<String>,
    pub before_version: Option<u32>,
    pub actor: &'a str,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct StoredMemoryJournalRow {
    #[serde(flatten)]
    pub(super) entry: BotMemoryJournalEntry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) before_topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) after_topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) before_version: Option<u32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) topic_tracked: bool,
}

impl Account {
    pub(super) fn record_memory_journal(
        &mut self,
        rec: MemoryJournalRecord<'_>,
    ) -> Result<BotMemoryJournalEntry> {
        let seq = self.tick();
        let entry = BotMemoryJournalEntry {
            id: id(),
            seq,
            scope: rec.scope,
            scope_id: rec.scope_id.to_owned(),
            op: rec.op,
            memory_id: rec.memory_id.to_owned(),
            before: rec.before,
            after: rec.after,
            actor: rec.actor.to_owned(),
            created_at: now(),
            undone: false,
        };
        let stored = StoredMemoryJournalRow {
            entry: entry.clone(),
            before_topic: rec.before_topic,
            after_topic: rec.after_topic,
            before_version: rec.before_version,
            topic_tracked: true,
        };
        let body = serde_json::to_string(&stored).map_err(|_| "storage unavailable".to_owned())?;
        self.memory_mutation_seq
            .insert(mutation_key(rec.scope, rec.scope_id, rec.memory_id), seq);
        self.additions.push(store::Entry {
            category: MEMORY_JOURNAL_CATEGORY,
            seq,
            channel: journal_channel(rec.scope, rec.scope_id),
            item: entry.id.clone(),
            body,
        });
        Ok(entry)
    }

    pub(super) fn apply_undo_memory(
        &mut self,
        row: &StoredMemoryJournalRow,
        newer_entry_ids: &[String],
        scanned_through: i64,
    ) -> Result<(BotMemoryJournalEntry, i64)> {
        let entry = &row.entry;
        if self.undone_memory_journal.contains(&entry.id) {
            return Err("memory journal entry already undone".into());
        }
        let mkey = mutation_key(entry.scope, &entry.scope_id, &entry.memory_id);
        if self.memory_mutation_seq.get(&mkey).copied().unwrap_or(0) > scanned_through
            || newer_entry_ids
                .iter()
                .any(|newer_id| !self.undone_memory_journal.contains(newer_id))
        {
            return Err(STALE_UNDO_ERR.into());
        }
        let manual_len = match entry.scope {
            BotMemoryScope::Bot => {
                let def = self.bots.get(&entry.scope_id).ok_or("unknown bot")?;
                def.memory.chars().count()
            }
            BotMemoryScope::Group => {
                if !self.rooms.contains_key(&entry.scope_id) {
                    return Err("unknown room".into());
                }
                0
            }
            BotMemoryScope::Team => {
                if entry.scope_id != TEAM_SCOPE_ID {
                    return Err("invalid team scope_id".into());
                }
                0
            }
        };
        let hard_limit = scope_hard_chars(entry.scope);
        let conv_id = scope_conversation_id(entry.scope, &entry.scope_id);

        let revoked_version = {
            let book = self.book_mut(entry.scope, &entry.scope_id);
            match entry.op {
                BotMemoryJournalOp::Add => {
                    let expected_after =
                        entry.after.as_deref().ok_or("missing added memory text")?;
                    let pos = book
                        .entries
                        .iter()
                        .position(|e| e.id == entry.memory_id)
                        .ok_or("memory entry no longer exists")?;
                    let live = &book.entries[pos];
                    if live.state != BotMemoryStatus::Saved
                        || live.text != expected_after
                        || (row.topic_tracked && live.topic != row.after_topic)
                    {
                        return Err(STALE_UNDO_ERR.into());
                    }
                    let version = live.version;
                    book.entries.remove(pos);
                    Some(version)
                }
                BotMemoryJournalOp::Edit => {
                    let before = entry
                        .before
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or("missing previous memory text")?;
                    let expected_after = entry
                        .after
                        .as_deref()
                        .ok_or("missing updated memory text")?;
                    secret_filter::check_no_secret(before)?;
                    if let Some(ref bt) = row.before_topic {
                        secret_filter::check_no_secret(bt)?;
                    }
                    let pos = book
                        .entries
                        .iter()
                        .position(|e| e.id == entry.memory_id)
                        .ok_or("memory entry no longer exists")?;
                    let live = &book.entries[pos];
                    if live.state != BotMemoryStatus::Saved
                        || live.text != expected_after
                        || (row.topic_tracked && live.topic != row.after_topic)
                    {
                        return Err(STALE_UNDO_ERR.into());
                    }
                    let version = live.version;
                    let other_used: usize = book
                        .entries
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != pos)
                        .map(|(_, e)| e.text.chars().count())
                        .sum();
                    if manual_len + other_used + before.chars().count() > hard_limit {
                        return Err("memory full".into());
                    }
                    let target = &mut book.entries[pos];
                    target.version = target
                        .version
                        .checked_add(1)
                        .ok_or("memory version conflict")?;
                    target.text = before.to_owned();
                    if row.topic_tracked {
                        target.topic = row.before_topic.clone();
                    }
                    target.state = BotMemoryStatus::Saved;
                    target.updated_at = now();
                    Some(version)
                }
                BotMemoryJournalOp::Delete => {
                    let before = entry
                        .before
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or("missing deleted memory text")?;
                    secret_filter::check_no_secret(before)?;
                    if let Some(ref bt) = row.before_topic {
                        secret_filter::check_no_secret(bt)?;
                    }
                    if book.entries.iter().any(|e| e.id == entry.memory_id) {
                        return Err("memory entry already exists".into());
                    }
                    let used: usize = book.entries.iter().map(|e| e.text.chars().count()).sum();
                    if book.entries.len() >= MAX_ROWS
                        || manual_len + used + before.chars().count() > hard_limit
                    {
                        return Err("memory full".into());
                    }
                    let restored_version = row
                        .before_version
                        .unwrap_or(1)
                        .checked_add(1)
                        .ok_or("memory version conflict")?;
                    book.entries.push(BotMemory {
                        id: entry.memory_id.clone(),
                        version: restored_version,
                        conversation_id: conv_id,
                        source: BotMemorySource::Setting,
                        state: BotMemoryStatus::Saved,
                        text: before.to_owned(),
                        updated_at: now(),
                        scope: Some(entry.scope),
                        scope_id: Some(entry.scope_id.clone()),
                        topic: row.before_topic.clone(),
                        author: Some(entry.actor.clone()),
                        ..Default::default()
                    });
                    None
                }
            }
        };

        self.undone_memory_journal.insert(entry.id.clone());
        // Group & Team undos take effect on subsequent turns only; personal Bot Add/Edit
        // undos revoke any in-flight DM turns that consumed the reverted memory.
        if entry.scope == BotMemoryScope::Bot {
            if let Some(prev_version) = revoked_version {
                self.revoke_memory(&entry.scope_id, &entry.memory_id, prev_version);
            }
        }
        let rev = self.tick();

        Ok((
            BotMemoryJournalEntry {
                undone: true,
                ..entry.clone()
            },
            rev,
        ))
    }
}

impl Runtime {
    pub async fn memory_journal(
        &self,
        owner: &Owner,
        scope: BotMemoryScope,
        scope_id: &str,
        before: i64,
    ) -> Result<Vec<BotMemoryJournalEntry>> {
        if before < 0 {
            return Err("invalid cursor".into());
        }
        let account = self.store.read(owner).await?;
        let normalized_id = account.validate_user_scope(scope, scope_id)?;
        let channel = journal_channel(scope, &normalized_id);
        let rows = self
            .store
            .page(owner, MEMORY_JOURNAL_CATEGORY, &channel, "", before, 50)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for raw in rows {
            let mut stored: StoredMemoryJournalRow =
                serde_json::from_str(&raw).map_err(|_| "corrupt journal record".to_owned())?;
            if account.undone_memory_journal.contains(&stored.entry.id) {
                stored.entry.undone = true;
            }
            out.push(stored.entry);
        }
        Ok(out)
    }

    async fn newer_journal_ids_for_memory(
        &self,
        owner: &Owner,
        entry: &BotMemoryJournalEntry,
        through: i64,
    ) -> Result<Vec<String>> {
        let channel = journal_channel(entry.scope, &entry.scope_id);
        let mut newer_ids = Vec::new();
        let mut after = entry.seq;
        while after < through {
            let rows = self
                .store
                .journal_rows(
                    owner,
                    agistack_runtime::journal::JournalQuery {
                        category: MEMORY_JOURNAL_CATEGORY.into(),
                        channel: channel.clone(),
                        item: String::new(),
                        after,
                        through,
                        reverse: false,
                        limit: 128,
                        ..Default::default()
                    },
                )
                .await?;
            if rows.is_empty() {
                break;
            }
            let mut max_seq = after;
            for row in &rows {
                max_seq = max_seq.max(row.seq);
                let parsed: StoredMemoryJournalRow = serde_json::from_str(&row.body)
                    .map_err(|_| "corrupt journal record".to_owned())?;
                if parsed.entry.memory_id == entry.memory_id && parsed.entry.seq > entry.seq {
                    newer_ids.push(parsed.entry.id);
                }
            }
            if max_seq <= after || rows.len() < 128 {
                break;
            }
            after = max_seq;
        }
        Ok(newer_ids)
    }

    pub async fn undo_memory(
        &self,
        caller: &Caller,
        cmd: BotMemoryUndoCommand,
    ) -> Result<BotMemoryJournalEntry> {
        let entry_id = cmd.entry_id.trim();
        if entry_id.is_empty() {
            return Err("missing entry_id".into());
        }
        let account_before = self.store.read(&caller.owner).await?;
        let scanned_through = account_before.seq;
        let raw = self
            .store
            .page(&caller.owner, MEMORY_JOURNAL_CATEGORY, "", entry_id, 0, 1)
            .await?
            .pop()
            .ok_or("unknown memory journal entry")?;
        let stored: StoredMemoryJournalRow =
            serde_json::from_str(&raw).map_err(|_| "corrupt journal record".to_owned())?;
        let entry = &stored.entry;
        if let Some(expected_scope) = cmd.scope {
            if expected_scope != entry.scope {
                return Err("memory journal scope mismatch".into());
            }
        }
        if let Some(ref raw_scope_id) = cmd.scope_id {
            let expected_id = normalize_scope_id(entry.scope, raw_scope_id)?;
            if expected_id != entry.scope_id {
                return Err("memory journal scope mismatch".into());
            }
        }
        let newer_entry_ids = self
            .newer_journal_ids_for_memory(&caller.owner, entry, scanned_through)
            .await?;
        let (undone, rev) = self
            .store
            .update(&caller.owner, |a| {
                a.apply_undo_memory(&stored, &newer_entry_ids, scanned_through)
            })
            .await?;
        self.notify.notify_one();
        self.ports.changed(caller, rev).await;
        Ok(undone)
    }
}
