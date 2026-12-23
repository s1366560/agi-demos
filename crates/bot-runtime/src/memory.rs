//! The scoped journal transaction owns private facts, user confirmations and
//! delivery receipts. Jobs pin references only, never another copy of a fact.
use super::*;
mod actions;
mod journal;
mod proposals;
pub mod secret_filter;

pub(super) const MANUAL: &str = "definition";
pub(super) const TEAM_SCOPE_ID: &str = "team";
const MAX_CHARS: usize = 16_000;
const BOT_SOFT_CHARS: usize = 8_000;
const GROUP_MAX_CHARS: usize = 12_000;
const TEAM_MAX_CHARS: usize = 4_000;
pub(super) const MAX_ROWS: usize = 128;

pub(super) fn scope_hard_chars(scope: BotMemoryScope) -> usize {
    match scope {
        BotMemoryScope::Bot => MAX_CHARS,
        BotMemoryScope::Group => GROUP_MAX_CHARS,
        BotMemoryScope::Team => TEAM_MAX_CHARS,
    }
}

pub(super) fn scope_model_chars(scope: BotMemoryScope) -> usize {
    match scope {
        BotMemoryScope::Bot => BOT_SOFT_CHARS,
        BotMemoryScope::Group => GROUP_MAX_CHARS,
        BotMemoryScope::Team => TEAM_MAX_CHARS,
    }
}

pub(super) fn scope_conversation_id(scope: BotMemoryScope, scope_id: &str) -> String {
    match scope {
        BotMemoryScope::Bot => bot(scope_id),
        BotMemoryScope::Group => format!("room:{scope_id}"),
        BotMemoryScope::Team => TEAM_SCOPE_ID.to_owned(),
    }
}

pub(super) fn normalize_scope_id(scope: BotMemoryScope, raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    match scope {
        BotMemoryScope::Bot => {
            let stripped = trimmed.strip_prefix("bot:").unwrap_or(trimmed).trim();
            if stripped.is_empty() {
                return Err("missing bot".into());
            }
            Ok(stripped.to_owned())
        }
        BotMemoryScope::Group => {
            let stripped = trimmed.strip_prefix("room:").unwrap_or(trimmed).trim();
            if stripped.is_empty() {
                return Err("missing scope_id".into());
            }
            Ok(stripped.to_owned())
        }
        BotMemoryScope::Team => {
            if trimmed.is_empty() || trimmed == TEAM_SCOPE_ID {
                Ok(TEAM_SCOPE_ID.to_owned())
            } else {
                Err("invalid team scope_id".into())
            }
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct MemoryBook {
    pub(super) entries: Vec<BotMemory>,
    // Avoid resurrecting a removed preference from old history or a summary.
    pub(super) cutoff: i64,
    #[serde(default)]
    pub(super) manual_version: u32,
}

impl MemoryBook {
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.cutoff == 0 && self.manual_version == 0
    }

    pub(super) fn pending_entries(&self) -> impl Iterator<Item = &BotMemory> {
        self.entries
            .iter()
            .filter(|e| e.state == BotMemoryStatus::Pending)
    }
}

fn private_job(j: &Job) -> bool {
    !j.once_workspace
        && j.depth == 0
        && j.task.parent_task_id.is_none()
        && j.task.control != Some(true)
        && j.task.routine_id.is_none()
        && j.task.bot_id == j.config.id
        && j.task.conversation_id == bot(&j.config.id)
        && j.task.target == j.task.conversation_id
        && matches!(j.phase, Phase::Decide | Phase::Review)
}

fn receipt(m: &BotMemory) -> BotMemoryReceipt {
    BotMemoryReceipt {
        id: m.id.clone(),
        version: m.version,
        status: m.state,
    }
}

fn manual(def: &BotDefinition, version: u32) -> Option<BotMemory> {
    (!def.memory.trim().is_empty()).then(|| BotMemory {
        id: MANUAL.into(),
        version,
        source: BotMemorySource::Setting,
        conversation_id: bot(&def.id),
        state: BotMemoryStatus::Saved,
        text: def.memory.clone(),
        ..Default::default()
    })
}

fn check_size(note: &str) -> bool {
    !note.trim().is_empty() && note.chars().count() <= MAX_CHARS
}

impl Account {
    pub(super) fn memory_cutoff(&self, bot_id: &str) -> i64 {
        self.memories.get(bot_id).map_or(0, |b| b.cutoff)
    }

    fn manual_version(&self, bot_id: &str) -> u32 {
        self.memories
            .get(bot_id)
            .map_or(1, |book| book.manual_version.max(1))
    }

    fn memory_rows(&self, def: &BotDefinition) -> Vec<BotMemory> {
        let book = self.memories.get(&def.id);
        book.into_iter()
            .flat_map(|b| b.entries.iter().rev())
            .cloned()
            .chain(manual(def, self.manual_version(&def.id)))
            .collect()
    }

    pub(super) fn pin_memories(&self, j: &mut Job) {
        // Grant only facts already saved at receipt. Re-read live versions
        // when assembling context, including after restarts and approvals.
        j.memory_pins = Some(if private_job(j) {
            self.memory_rows(&j.config)
                .into_iter()
                .filter(|m| m.state == BotMemoryStatus::Saved)
                .map(|m| (m.id, m.version))
                .collect()
        } else {
            BTreeMap::new()
        });
        j.config.memory.clear();
    }

    pub(super) fn memory_for(&self, j: &Job) -> Vec<BotMemory> {
        if !private_job(j) {
            return Vec::new();
        }
        let Ok(live) = self.active(&j.config.id) else {
            return Vec::new();
        };
        let mut rows: Vec<_> = self
            .memory_rows(live)
            .into_iter()
            .filter(|m| {
                m.state == BotMemoryStatus::Saved
                    && m.conversation_id == j.task.conversation_id
                    // The source already carries the selected excerpt in its
                    // objective. Keep its pin for revocation, don't inject it twice.
                    && j.task.memory_receipt.as_ref().is_none_or(|ack| ack.id != m.id)
                    && match &j.memory_pins {
                        Some(pins) => pins.get(&m.id) == Some(&m.version),
                        // Pre-upgrade jobs can only see the unchanged legacy grant.
                        None => {
                            m.id == MANUAL
                                && m.text == j.config.memory
                                && j.config.version == live.version
                        }
                    }
            })
            .collect();
        // The context builder considers the final entry first under pressure.
        rows.reverse();
        rows.sort_by_key(|row| row.updated_at);
        rows
    }

    fn revoke_memory(&mut self, bot_id: &str, memory_id: &str, version: u32) {
        self.revoke_memory_excluding(bot_id, memory_id, version, None);
    }

    pub(super) fn revoke_memory_excluding(
        &mut self,
        bot_id: &str,
        memory_id: &str,
        version: u32,
        exclude_task_id: Option<&str>,
    ) {
        let cutoff = self.tick();
        self.memories.entry(bot_id.into()).or_default().cutoff = cutoff;
        self.missions.remove(&bot(bot_id));
        // Source jobs carry the excerpt even before their first call. This
        // includes repeated saves and historical rows without a source pin.
        // Other queued jobs can simply re-read the current grants.
        let affected: Vec<_> = self
            .jobs
            .values()
            .filter(|j| {
                if exclude_task_id == Some(j.task.task_id.as_str()) {
                    return false;
                }
                let source = j
                    .task
                    .memory_receipt
                    .as_ref()
                    .is_some_and(|r| r.id == memory_id && r.version == version);
                let started = j.steps != 0 || !j.fence.is_empty();
                let pinned = j
                    .memory_pins
                    .as_ref()
                    .map_or(memory_id == MANUAL && !j.config.memory.is_empty(), |pins| {
                        pins.get(memory_id) == Some(&version)
                    });
                j.task.bot_id == bot_id
                    && j.task.conversation_id == bot(bot_id)
                    && j.task.control != Some(true)
                    && j.task.routine_id.is_none()
                    && j.depth == 0
                    && !j.task.state.terminal()
                    && (source || started && pinned)
            })
            .map(|j| j.task.task_id.clone())
            .collect();
        for id in affected {
            self.cancel(&id);
        }
    }

    /// A legacy manual note is one independent row. Saving unrelated fields
    /// never overwrites additions made by concurrent jobs.
    pub(super) fn sync_definition_memory(&mut self, b: &mut BotDefinition) -> Result<()> {
        let old = self.bots.get(&b.id);
        if old.is_some_and(|prev| prev.memory == b.memory) {
            return Ok(());
        }
        let existing: usize = self
            .memories
            .get(&b.id)
            .into_iter()
            .flat_map(|book| &book.entries)
            .map(|entry| entry.text.chars().count())
            .sum();
        if b.memory.chars().count() + existing > MAX_CHARS {
            return Err("memory full".into());
        }
        if old.is_some_and(|prev| !prev.memory.is_empty()) {
            let version = self.manual_version(&b.id);
            let next = version.checked_add(1).ok_or("memory version conflict")?;
            self.revoke_memory(&b.id, MANUAL, version);
            self.memories
                .entry(b.id.clone())
                .or_default()
                .manual_version = next;
        }
        Ok(())
    }

    /// Only the authenticated inbox accepts this explicit selection. Neither
    /// an LLM nor a tool may mint consent by including a field in its reply.
    pub(super) fn authorize_memory(&mut self, j: &mut Job, message: &BotMessage) -> Result<()> {
        let Some(note) = message.remember.as_deref() else {
            return Ok(());
        };
        if !private_job(j)
            || message.reply_to.is_some()
            || j.task.objective != message.text
            || !check_size(note)
            || !message.text.contains(note)
        {
            return Err("invalid private memory excerpt".into());
        }
        secret_filter::check_no_secret(note)?;
        self.add_note(j, note, Some(message.message_id.clone()));
        Ok(())
    }

    /// A model proposal must be literal user text. It is quarantined until a
    /// user approves that exact row and revision. No inference sees pending rows.
    pub(super) fn propose_memory(&mut self, j: &mut Job, decision: &Value) {
        let Some(note) = decision["memory"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        if !private_job(j)
            || j.context.origin.is_none()
            || j.task.memory_receipt.is_some()
            || j.task.retry_of.is_some()
        {
            return;
        }
        if !check_size(note)
            || !j.task.objective.contains(note)
            || secret_filter::looks_like_secret(note)
        {
            j.task.memory_receipt = Some(BotMemoryReceipt {
                status: BotMemoryStatus::Invalid,
                ..Default::default()
            });
            return;
        }
        self.add_note(j, note, None);
    }

    fn add_note(&mut self, j: &mut Job, note: &str, message_id: Option<String>) {
        let explicit = message_id.is_some();
        let Ok(def) = self.active(&j.config.id) else {
            return;
        };
        let manual_size = def.memory.chars().count();
        let book = self.memories.entry(j.config.id.clone()).or_default();
        let used = manual_size
            + book
                .entries
                .iter()
                .map(|x| x.text.chars().count())
                .sum::<usize>();
        let outcome = if let Some(existing) = book.entries.iter_mut().find(|x| x.text == note) {
            if explicit && existing.state == BotMemoryStatus::Pending {
                existing.state = BotMemoryStatus::Saved;
                existing.source = BotMemorySource::Message;
                existing.version += 1;
                existing.updated_at = now();
                existing.message_id = message_id;
                existing.task_id = Some(j.task.task_id.clone());
            }
            receipt(existing)
        } else if book.entries.len() >= MAX_ROWS || used + note.chars().count() > MAX_CHARS {
            BotMemoryReceipt {
                status: BotMemoryStatus::Full,
                ..Default::default()
            }
        } else {
            let entry = BotMemory {
                id: id(),
                version: 1,
                conversation_id: j.task.conversation_id.clone(),
                source: if explicit {
                    BotMemorySource::Message
                } else {
                    BotMemorySource::Proposal
                },
                state: if explicit {
                    BotMemoryStatus::Saved
                } else {
                    BotMemoryStatus::Pending
                },
                text: note.into(),
                task_id: Some(j.task.task_id.clone()),
                message_id: message_id.or_else(|| j.context.origin.clone()),
                updated_at: now(),
                ..Default::default()
            };
            let outcome = receipt(&entry);
            book.entries.push(entry);
            outcome
        };
        if explicit && outcome.status == BotMemoryStatus::Saved {
            self.settle_preferences(&j.config.id, &outcome);
            j.memory_pins
                .get_or_insert_with(BTreeMap::new)
                .insert(outcome.id.clone(), outcome.version);
        }
        j.audit.push(
            json!({"action":"memory", "status":outcome.status, "explicit":explicit, "at":now()}),
        );
        j.task.memory_receipt = Some(outcome);
    }

    pub(super) fn validate_user_scope(
        &self,
        scope: BotMemoryScope,
        raw_scope_id: &str,
    ) -> Result<String> {
        let scope_id = normalize_scope_id(scope, raw_scope_id)?;
        match scope {
            BotMemoryScope::Bot => {
                self.bots.get(&scope_id).ok_or("unknown bot")?;
            }
            BotMemoryScope::Group => {
                self.rooms.get(&scope_id).ok_or("unknown room")?;
            }
            BotMemoryScope::Team => {}
        }
        Ok(scope_id)
    }

    pub(super) fn book_ref(&self, scope: BotMemoryScope, scope_id: &str) -> Option<&MemoryBook> {
        match scope {
            BotMemoryScope::Bot => self.memories.get(scope_id),
            BotMemoryScope::Group => self.group_memories.get(scope_id),
            BotMemoryScope::Team => Some(&self.team_memory),
        }
    }

    pub(super) fn book_mut(&mut self, scope: BotMemoryScope, scope_id: &str) -> &mut MemoryBook {
        match scope {
            BotMemoryScope::Bot => self.memories.entry(scope_id.to_owned()).or_default(),
            BotMemoryScope::Group => self.group_memories.entry(scope_id.to_owned()).or_default(),
            BotMemoryScope::Team => &mut self.team_memory,
        }
    }

    fn clean_user_topic(raw: Option<&String>) -> Result<Option<String>> {
        let Some(t) = raw else {
            return Ok(None);
        };
        let trimmed = t.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if trimmed.chars().count() > 64 {
            return Err("topic exceeds 64 characters".into());
        }
        secret_filter::check_no_secret(trimmed)?;
        Ok(Some(trimmed.to_owned()))
    }

    fn revise_memory(&mut self, cmd: &BotMemoryControl) -> Result<BotMemoryReceipt> {
        let scope = cmd.scope.unwrap_or(BotMemoryScope::Bot);
        let raw_scope_id = match scope {
            BotMemoryScope::Bot => cmd
                .scope_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&cmd.bot_id),
            BotMemoryScope::Group => cmd
                .scope_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or("missing scope_id")?,
            BotMemoryScope::Team => cmd.scope_id.as_deref().unwrap_or(TEAM_SCOPE_ID),
        };
        let scope_id = self.validate_user_scope(scope, raw_scope_id)?;
        let hard_limit = scope_hard_chars(scope);
        let manual_len = if scope == BotMemoryScope::Bot {
            self.bots
                .get(&scope_id)
                .map_or(0, |b| b.memory.chars().count())
        } else {
            0
        };

        if cmd.action == BotMemoryAction::Add {
            let text = cmd
                .text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.chars().count() <= hard_limit)
                .ok_or("invalid memory")?;
            secret_filter::check_no_secret(text)?;
            let topic = Self::clean_user_topic(cmd.topic.as_ref())?;
            let conv_id = scope_conversation_id(scope, &scope_id);
            let entry = {
                let book = self.book_mut(scope, &scope_id);
                let used: usize = book.entries.iter().map(|r| r.text.chars().count()).sum();
                if book.entries.len() >= MAX_ROWS
                    || manual_len + used + text.chars().count() > hard_limit
                {
                    return Err("memory full".into());
                }
                let entry = BotMemory {
                    id: id(),
                    version: 1,
                    conversation_id: conv_id,
                    source: BotMemorySource::Setting,
                    state: BotMemoryStatus::Saved,
                    text: text.to_owned(),
                    updated_at: now(),
                    scope: Some(scope),
                    scope_id: Some(scope_id.clone()),
                    topic,
                    author: Some("user".into()),
                    ..Default::default()
                };
                book.entries.push(entry.clone());
                entry
            };
            self.record_memory_journal(journal::MemoryJournalRecord {
                scope,
                scope_id: &scope_id,
                op: BotMemoryJournalOp::Add,
                memory_id: &entry.id,
                before: None,
                after: Some(entry.text.clone()),
                before_topic: None,
                after_topic: entry.topic.clone(),
                before_version: None,
                actor: "user",
            })?;
            return Ok(receipt(&entry));
        }

        if cmd.id == MANUAL {
            return Err("edit the manual note in Bot settings".into());
        }
        let (mut entry, was_saved, old_text, old_topic) = {
            let book = self
                .book_ref(scope, &scope_id)
                .ok_or("memory version conflict")?;
            let pos = book
                .entries
                .iter()
                .position(|r| r.id == cmd.id && r.version == cmd.version)
                .ok_or("memory version conflict")?;
            let current = book.entries[pos].clone();
            let was_saved = current.state == BotMemoryStatus::Saved;
            let old_text = current.text.clone();
            let old_topic = current.topic.clone();
            (current, was_saved, old_text, old_topic)
        };
        let old_version = entry.version;
        entry.version = entry
            .version
            .checked_add(1)
            .ok_or("memory version conflict")?;
        entry.updated_at = now();

        let journal_op = match cmd.action {
            BotMemoryAction::Delete => {
                let book = self.book_mut(scope, &scope_id);
                let pos = book
                    .entries
                    .iter()
                    .position(|r| r.id == cmd.id && r.version == cmd.version)
                    .ok_or("memory version conflict")?;
                book.entries.remove(pos);
                entry.state = BotMemoryStatus::Deleted;
                was_saved.then_some(BotMemoryJournalOp::Delete)
            }
            BotMemoryAction::Confirm if !was_saved && cmd.text.is_none() => {
                secret_filter::check_no_secret(&entry.text)?;
                entry.state = BotMemoryStatus::Saved;
                entry.scope = Some(scope);
                entry.scope_id = Some(scope_id.clone());
                let book = self.book_mut(scope, &scope_id);
                let pos = book
                    .entries
                    .iter()
                    .position(|r| r.id == cmd.id && r.version == cmd.version)
                    .ok_or("memory version conflict")?;
                book.entries[pos] = entry.clone();
                Some(BotMemoryJournalOp::Add)
            }
            BotMemoryAction::Edit if was_saved => {
                let text = cmd
                    .text
                    .as_ref()
                    .filter(|s| !s.trim().is_empty() && s.chars().count() <= hard_limit)
                    .ok_or("invalid private memory")?;
                secret_filter::check_no_secret(text)?;
                let topic = Self::clean_user_topic(cmd.topic.as_ref())?;
                let book = self.book_mut(scope, &scope_id);
                let pos = book
                    .entries
                    .iter()
                    .position(|r| r.id == cmd.id && r.version == cmd.version)
                    .ok_or("memory version conflict")?;
                let used = manual_len
                    + book
                        .entries
                        .iter()
                        .filter(|r| r.id != cmd.id)
                        .map(|r| r.text.chars().count())
                        .sum::<usize>();
                if used + text.chars().count() > hard_limit {
                    return Err("memory full".into());
                }
                entry.text.clone_from(text);
                entry.source = BotMemorySource::Setting;
                entry.message_id = None;
                entry.task_id = None;
                entry.scope = Some(scope);
                entry.scope_id = Some(scope_id.clone());
                entry.author = Some("user".into());
                if cmd.topic.is_some() {
                    entry.topic = topic;
                }
                book.entries[pos] = entry.clone();
                Some(BotMemoryJournalOp::Edit)
            }
            _ => return Err("memory version conflict".into()),
        };

        // Group & Team mutations take effect on subsequent turns only;
        // personal Bot edit/delete preserves full revoke_memory() isolation.
        if was_saved && scope == BotMemoryScope::Bot {
            self.revoke_memory(&scope_id, &cmd.id, cmd.version);
        }
        let outcome = receipt(&entry);
        if !was_saved && scope == BotMemoryScope::Bot {
            self.settle_preferences(&scope_id, &outcome);
        }
        if let Some(op) = journal_op {
            let (before, after, before_topic, after_topic, before_version) = match op {
                BotMemoryJournalOp::Add => (
                    None,
                    Some(entry.text.clone()),
                    None,
                    entry.topic.clone(),
                    None,
                ),
                BotMemoryJournalOp::Edit => (
                    Some(old_text),
                    Some(entry.text.clone()),
                    old_topic,
                    entry.topic.clone(),
                    Some(old_version),
                ),
                BotMemoryJournalOp::Delete => {
                    (Some(old_text), None, old_topic, None, Some(old_version))
                }
            };
            self.record_memory_journal(journal::MemoryJournalRecord {
                scope,
                scope_id: &scope_id,
                op,
                memory_id: &entry.id,
                before,
                after,
                before_topic,
                after_topic,
                before_version,
                actor: "user",
            })?;
        } else {
            self.tick();
        }
        Ok(outcome)
    }
}

impl Runtime {
    pub async fn memories(&self, owner: &Owner, bot_id: &str) -> Result<Vec<BotMemory>> {
        self.memories_for_scope(owner, BotMemoryScope::Bot, bot_id)
            .await
    }

    pub async fn memories_for_scope(
        &self,
        owner: &Owner,
        scope: BotMemoryScope,
        scope_id: &str,
    ) -> Result<Vec<BotMemory>> {
        let account = self.store.read(owner).await?;
        let normalized_id = account.validate_user_scope(scope, scope_id)?;
        Ok(match scope {
            BotMemoryScope::Bot => {
                let def = account.bots.get(&normalized_id).ok_or("unknown bot")?;
                account.memory_rows(def)
            }
            BotMemoryScope::Group => account
                .group_memories
                .get(&normalized_id)
                .map(|b| b.entries.iter().rev().cloned().collect())
                .unwrap_or_default(),
            BotMemoryScope::Team => account.team_memory.entries.iter().rev().cloned().collect(),
        })
    }

    pub async fn control_memory(
        &self,
        c: &Caller,
        cmd: BotMemoryControl,
    ) -> Result<BotMemoryReceipt> {
        let (result, rev) = self
            .store
            .update(&c.owner, |a| {
                let receipt = a.revise_memory(&cmd)?;
                Ok((receipt, a.seq))
            })
            .await?;
        self.notify.notify_one();
        self.ports.changed(c, rev).await;
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
