//! The scoped journal transaction owns private facts, user confirmations and
//! delivery receipts. Jobs pin references only, never another copy of a fact.
use super::*;
mod proposals;

const MANUAL: &str = "definition";
const MAX_CHARS: usize = 16_000;
const MAX_ROWS: usize = 128;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct MemoryBook {
    entries: Vec<BotMemory>,
    // Avoid resurrecting a removed preference from old history or a summary.
    cutoff: i64,
    #[serde(default)]
    manual_version: u32,
}

impl MemoryBook {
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
        if !check_size(note) || !j.task.objective.contains(note) {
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

    fn revise_memory(&mut self, cmd: &BotMemoryControl) -> Result<BotMemoryReceipt> {
        let live = self.bots.get(&cmd.bot_id).ok_or("unknown bot")?;
        if cmd.id == MANUAL {
            return Err("edit the manual note in Bot settings".into());
        }
        let book = self
            .memories
            .get_mut(&cmd.bot_id)
            .ok_or("memory version conflict")?;
        let pos = book
            .entries
            .iter()
            .position(|r| r.id == cmd.id && r.version == cmd.version)
            .ok_or("memory version conflict")?;
        let mut entry = book.entries[pos].clone();
        let was_saved = entry.state == BotMemoryStatus::Saved;
        entry.version = entry
            .version
            .checked_add(1)
            .ok_or("memory version conflict")?;
        entry.updated_at = now();
        match cmd.action {
            BotMemoryAction::Delete => {
                book.entries.remove(pos);
                entry.state = BotMemoryStatus::Deleted;
            }
            BotMemoryAction::Confirm if !was_saved && cmd.text.is_none() => {
                entry.state = BotMemoryStatus::Saved;
                book.entries[pos] = entry.clone();
            }
            BotMemoryAction::Edit if was_saved => {
                let text = cmd
                    .text
                    .as_ref()
                    .filter(|s| check_size(s))
                    .ok_or("invalid private memory")?;
                let used = live.memory.chars().count()
                    + book
                        .entries
                        .iter()
                        .filter(|r| r.id != cmd.id)
                        .map(|r| r.text.chars().count())
                        .sum::<usize>();
                if used + text.chars().count() > MAX_CHARS {
                    return Err("memory full".into());
                }
                entry.text.clone_from(text);
                entry.source = BotMemorySource::Setting;
                entry.message_id = None;
                entry.task_id = None;
                book.entries[pos] = entry.clone();
            }
            _ => return Err("memory version conflict".into()),
        }
        if was_saved {
            self.revoke_memory(&cmd.bot_id, &cmd.id, cmd.version);
        }
        let outcome = receipt(&entry);
        if !was_saved {
            self.settle_preferences(&cmd.bot_id, &outcome);
        }
        self.tick();
        Ok(outcome)
    }
}

impl Runtime {
    pub async fn memories(&self, owner: &Owner, bot_id: &str) -> Result<Vec<BotMemory>> {
        let account = self.store.read(owner).await?;
        Ok(account.memory_rows(account.bots.get(bot_id).ok_or("unknown bot")?))
    }

    pub async fn control_memory(
        &self,
        c: &Caller,
        cmd: BotMemoryControl,
    ) -> Result<BotMemoryReceipt> {
        let result = self
            .store
            .update(&c.owner, |a| a.revise_memory(&cmd))
            .await?;
        self.notify.notify_one();
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
