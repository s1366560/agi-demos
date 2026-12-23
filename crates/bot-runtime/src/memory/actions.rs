//! Model-facing `memory_action` (`remember` | `forget` | `recall`), role/scope
//! access control, and prompt context injection for `Group` and `Team` scopes.
use super::journal::MemoryJournalRecord;
use super::*;

pub(super) const MODEL_ENTRY_MAX_CHARS: usize = 300;
const TOPIC_MAX_CHARS: usize = 64;
const QUERY_MAX_CHARS: usize = 256;
const ID_MAX_CHARS: usize = 128;

struct RememberInput<'a> {
    scope: BotMemoryScope,
    scope_id: &'a str,
    memory_id: Option<String>,
    text: String,
    topic: Option<String>,
}

struct ForgetInput<'a> {
    scope: BotMemoryScope,
    scope_id: &'a str,
    memory_id: Option<String>,
    text: Option<String>,
    query: Option<String>,
}

fn opt_str_field(obj: &Value, key: &str, max_chars: usize) -> Result<Option<String>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.chars().count() > max_chars {
                return Err(format!("{key} exceeds {max_chars} characters"));
            }
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Some(_) => Err(format!("invalid {key}: expected string")),
    }
}

fn parse_scope_str(raw: &str) -> Result<BotMemoryScope> {
    match raw {
        "bot" => Ok(BotMemoryScope::Bot),
        "group" => Ok(BotMemoryScope::Group),
        "team" => Ok(BotMemoryScope::Team),
        _ => Err("invalid memory scope".into()),
    }
}

fn scope_label(scope: BotMemoryScope) -> &'static str {
    match scope {
        BotMemoryScope::Bot => "bot",
        BotMemoryScope::Group => "group",
        BotMemoryScope::Team => "team",
    }
}

fn compact_memory_json(m: &BotMemory) -> Value {
    let mut obj = json!({
        "id": m.id,
        "text": m.text,
        "updated_at": m.updated_at,
    });
    if let Some(ref topic) = m.topic {
        obj["topic"] = json!(topic);
    }
    if let Some(ref author) = m.author {
        obj["author"] = json!(author);
    }
    obj
}

impl Account {
    fn is_active_group_admin(&self, bot_id: &str, current_room_id: Option<&str>) -> bool {
        if let Some(rid) = current_room_id {
            self.rooms.get(rid).is_some_and(|r| {
                !r.archived && r.host_id == bot_id && r.members.iter().any(|m| m == bot_id)
            })
        } else {
            self.rooms.values().any(|r| {
                !r.archived && r.host_id == bot_id && r.members.iter().any(|m| m == bot_id)
            })
        }
    }

    fn check_memory_action_access(
        &self,
        actor: &BotDefinition,
        current_room_id: Option<&str>,
        scope: BotMemoryScope,
        scope_id: &str,
        write: bool,
    ) -> Result<()> {
        let is_main = actor.is_main == Some(true);
        let is_private = actor.private == Some(true);
        match scope {
            BotMemoryScope::Bot => {
                let target = self
                    .bots
                    .get(scope_id)
                    .filter(|b| !b.archived)
                    .ok_or("unknown bot")?;
                if target.private == Some(true) && target.id != actor.id {
                    return Err("Private Bot memory is inaccessible to other Bots.".into());
                }
                if write && target.id != actor.id && !is_main {
                    return Err("Only a Main Bot can modify another Bot's memory.".into());
                }
                Ok(())
            }
            BotMemoryScope::Group => {
                if is_private {
                    return Err(
                        "Group memory is accessible only to current members of this group.".into(),
                    );
                }
                let room = self
                    .rooms
                    .get(scope_id)
                    .filter(|r| !r.archived)
                    .ok_or("unknown room")?;
                if !room.members.iter().any(|m| m == &actor.id) {
                    return Err(
                        "Group memory is accessible only to current members of this group.".into(),
                    );
                }
                Ok(())
            }
            BotMemoryScope::Team => {
                if scope_id != TEAM_SCOPE_ID {
                    return Err("invalid team scope_id".into());
                }
                if write && !is_main && !self.is_active_group_admin(&actor.id, current_room_id) {
                    return Err("Only a Main Bot or Group Admin can modify Team memory.".into());
                }
                Ok(())
            }
        }
    }

    fn memory_action_eligible(&self, j: &Job) -> bool {
        if !matches!(j.phase, Phase::Decide | Phase::Review)
            || j.depth != 0
            || j.task.memory_receipt.is_some()
            || j.acp_selection.is_some()
            || j.check_prior_work()
            || j.task.control == Some(true)
            || j.task.routine_id.is_some()
            || j.context.report
        {
            return false;
        }
        let Ok(actor) = self.active(&j.task.bot_id) else {
            return false;
        };
        if let Some(rid) = j.task.conversation_id.strip_prefix("room:") {
            return self
                .rooms
                .get(rid)
                .is_some_and(|r| !r.archived && r.members.iter().any(|m| m == &actor.id));
        }
        true
    }

    pub(crate) fn restrict_memory_action(
        &self,
        j: &Job,
        system: &mut String,
        tool: &mut Value,
        direct: bool,
    ) {
        let props = &mut tool["parameters"]["properties"];
        if !self.memory_action_eligible(j) {
            if let Some(actions) = props["action"]["enum"].as_array_mut() {
                actions.retain(|v| v != "memory_action");
            }
            if let Some(fields) = props.as_object_mut() {
                fields.remove("memory_action");
            }
            return;
        }
        if let Some(actions) = props["action"]["enum"].as_array_mut() {
            if !actions.iter().any(|v| v == "memory_action") {
                actions.push(json!("memory_action"));
            }
        }
        if direct {
            system.push_str(
                "\nUse memory_action (remember|forget|recall) to manage Bot/Group/Team facts (<=300 chars; never secrets).",
            );
        }
        if props.get("memory_action").is_none() {
            let schema = reasoning::contract(false, false)["parameters"]["properties"]
                ["memory_action"]
                .clone();
            if let Some(fields) = props.as_object_mut() {
                fields.insert("memory_action".into(), schema);
            }
        }
    }

    pub(super) fn scoped_memories_for(&self, j: &Job) -> (Vec<BotMemory>, Vec<BotMemory>) {
        if !matches!(j.phase, Phase::Decide | Phase::Review)
            || j.task.memory_receipt.is_some()
            || j.acp_selection.is_some()
            || j.check_prior_work()
            || j.task.control == Some(true)
            || j.task.routine_id.is_some()
        {
            return (Vec::new(), Vec::new());
        }
        if self.active(&j.task.bot_id).is_err() {
            return (Vec::new(), Vec::new());
        }
        let group_memories = if let Some(rid) = j.task.conversation_id.strip_prefix("room:") {
            let is_member = self
                .rooms
                .get(rid)
                .is_some_and(|r| !r.archived && r.members.iter().any(|m| m == &j.task.bot_id));
            if is_member {
                let mut rows: Vec<BotMemory> = self
                    .group_memories
                    .get(rid)
                    .into_iter()
                    .flat_map(|b| b.entries.iter())
                    .filter(|m| m.state == BotMemoryStatus::Saved)
                    .cloned()
                    .collect();
                rows.sort_by_key(|m| m.updated_at);
                rows
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let mut team_memories: Vec<BotMemory> = self
            .team_memory
            .entries
            .iter()
            .filter(|m| m.state == BotMemoryStatus::Saved)
            .cloned()
            .collect();
        team_memories.sort_by_key(|m| m.updated_at);
        (group_memories, team_memories)
    }

    pub(crate) fn pack_scoped_memories(
        &self,
        j: &Job,
        ctx: &mut Value,
        meter: &metering::Meter,
        measured: &mut usize,
        optional_limit: usize,
    ) {
        let (group_memories, team_memories) = self.scoped_memories_for(j);
        for (key, entries) in [
            ("group_memory", group_memories),
            ("team_memory", team_memories),
        ] {
            if entries.is_empty() {
                continue;
            }
            let wrapper_cost = meter.count(&format!(",\"{key}\":[]"));
            let mut packed = Vec::new();
            for entry in entries.into_iter().rev() {
                let item = compact_memory_json(&entry);
                let extra = if packed.is_empty() { wrapper_cost } else { 0 };
                let delta = meter.total(1, &item.to_string()).saturating_add(extra);
                if measured.saturating_add(delta) > optional_limit {
                    break;
                }
                *measured += delta;
                packed.insert(0, item);
            }
            if !packed.is_empty() {
                ctx[key] = Value::Array(packed);
            }
        }
    }

    fn emit_memory_updated(&mut self, j: &mut Job) {
        let prev_code = j.task.progress_code.replace("memory_updated".into());
        self.emit(j, BotKind::Progress, "Memory updated");
        if let Some(ev) = self.events.last_mut() {
            ev.visible = Some(false);
            ev.audience = Some(BotAudience::Activity);
        }
        j.task.progress_code = prev_code;
    }

    pub(crate) fn memory_action(&mut self, j: &mut Job, d: &Value) -> Result<()> {
        if !self.memory_action_eligible(j) {
            return Err("memory_action is not available in this phase".into());
        }
        let ma = d
            .get("memory_action")
            .filter(|v| v.is_object())
            .ok_or("missing or invalid memory_action payload")?;
        let op = match ma.get("op").and_then(Value::as_str) {
            Some(op @ ("remember" | "forget" | "recall")) => op,
            _ => return Err("invalid memory_action op".into()),
        };

        let actor = self.active(&j.task.bot_id)?.clone();
        let current_room = j
            .task
            .conversation_id
            .strip_prefix("room:")
            .map(str::to_owned);

        let scope = match ma.get("scope") {
            None | Some(Value::Null) => {
                if current_room.is_some() {
                    BotMemoryScope::Group
                } else {
                    BotMemoryScope::Bot
                }
            }
            Some(Value::String(raw)) => parse_scope_str(raw.trim())?,
            Some(_) => return Err("invalid memory scope".into()),
        };

        let raw_scope_id = opt_str_field(ma, "scope_id", ID_MAX_CHARS)?;
        let scope_id = match scope {
            BotMemoryScope::Bot => match raw_scope_id {
                Some(raw) => normalize_scope_id(BotMemoryScope::Bot, &raw)?,
                None => actor.id.clone(),
            },
            BotMemoryScope::Group => match raw_scope_id {
                Some(raw) => normalize_scope_id(BotMemoryScope::Group, &raw)?,
                None => current_room
                    .clone()
                    .ok_or("missing scope_id for group memory")?,
            },
            BotMemoryScope::Team => match raw_scope_id {
                Some(raw) => normalize_scope_id(BotMemoryScope::Team, &raw)?,
                None => TEAM_SCOPE_ID.to_owned(),
            },
        };

        let memory_id = opt_str_field(ma, "memory_id", ID_MAX_CHARS)?;
        let topic = opt_str_field(ma, "topic", TOPIC_MAX_CHARS)?;
        let query = opt_str_field(ma, "query", QUERY_MAX_CHARS)?;

        let (summary, mutated) = match op {
            "remember" => {
                let text = match ma.get("text") {
                    Some(Value::String(s)) => s.trim().to_owned(),
                    _ => return Err("missing or invalid memory text".into()),
                };
                if text.is_empty() {
                    return Err("missing or invalid memory text".into());
                }
                if text.chars().count() > MODEL_ENTRY_MAX_CHARS {
                    return Err(format!(
                        "Memory entry exceeds {MODEL_ENTRY_MAX_CHARS} characters"
                    ));
                }
                secret_filter::check_no_secret(&text)?;
                if let Some(ref t) = topic {
                    secret_filter::check_no_secret(t)?;
                }
                self.check_memory_action_access(
                    &actor,
                    current_room.as_deref(),
                    scope,
                    &scope_id,
                    true,
                )?;
                self.ma_remember(
                    j,
                    &actor,
                    RememberInput {
                        scope,
                        scope_id: &scope_id,
                        memory_id,
                        text,
                        topic,
                    },
                )?
            }
            "forget" => {
                let text = opt_str_field(ma, "text", 1024)?;
                self.check_memory_action_access(
                    &actor,
                    current_room.as_deref(),
                    scope,
                    &scope_id,
                    true,
                )?;
                self.ma_forget(
                    j,
                    &actor,
                    ForgetInput {
                        scope,
                        scope_id: &scope_id,
                        memory_id,
                        text,
                        query,
                    },
                )?
            }
            "recall" => {
                self.check_memory_action_access(
                    &actor,
                    current_room.as_deref(),
                    scope,
                    &scope_id,
                    false,
                )?;
                (
                    self.ma_recall(j, scope, &scope_id, query.as_deref(), topic.as_deref())?,
                    false,
                )
            }
            _ => return Err("invalid memory_action op".into()),
        };

        if mutated {
            self.emit_memory_updated(j);
        }
        j.audit.push(json!({
            "action": "memory_action",
            "op": op,
            "scope": scope_label(scope),
            "scope_id": scope_id,
            "mutated": mutated,
            "at": now(),
        }));
        let recorded = clip(&format!("memory_action({op}) succeeded: {summary}"), 4096);
        j.record(context::Kind::Tool, None, recorded);
        self.announce_step(j, d);
        j.set(BotState::Reviewing, Phase::Review);
        Ok(())
    }

    fn pin_personal_memory_ref(
        j: &mut Job,
        scope: BotMemoryScope,
        scope_id: &str,
        id: &str,
        ver: u32,
    ) {
        if scope == BotMemoryScope::Bot
            && j.task.bot_id == scope_id
            && j.task.conversation_id == bot(scope_id)
        {
            j.memory_pins
                .get_or_insert_with(BTreeMap::new)
                .insert(id.to_owned(), ver);
        }
    }

    fn ma_remember(
        &mut self,
        j: &mut Job,
        actor: &BotDefinition,
        input: RememberInput<'_>,
    ) -> Result<(Value, bool)> {
        let RememberInput {
            scope,
            scope_id,
            memory_id,
            text,
            topic,
        } = input;
        let manual_len = if scope == BotMemoryScope::Bot {
            self.bots
                .get(scope_id)
                .map_or(0, |b| b.memory.chars().count())
        } else {
            0
        };
        let limit = scope_model_chars(scope);
        let conv_id = scope_conversation_id(scope, scope_id);
        let actor_ref = bot(&actor.id);

        if let Some(target_id) = memory_id {
            if target_id == MANUAL {
                return Err("edit the manual note in Bot settings".into());
            }
            let (before_text, old_topic, new_topic, updated_id, prev_ver, updated_ver) = {
                let book = self.book_mut(scope, scope_id);
                let pos = book
                    .entries
                    .iter()
                    .position(|e| e.id == target_id && e.state == BotMemoryStatus::Saved)
                    .ok_or("unknown memory_id")?;
                let other_used: usize = book
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != pos)
                    .map(|(_, e)| e.text.chars().count())
                    .sum();
                if manual_len + other_used + text.chars().count() > limit {
                    return Err("memory full".into());
                }
                let entry = &mut book.entries[pos];
                let old_text = entry.text.clone();
                let old_topic = entry.topic.clone();
                let prev_ver = entry.version;
                entry.version = entry
                    .version
                    .checked_add(1)
                    .ok_or("memory version conflict")?;
                entry.text = text.clone();
                if topic.is_some() {
                    entry.topic = topic;
                }
                entry.author = Some(actor_ref.clone());
                entry.updated_at = now();
                (
                    old_text,
                    old_topic,
                    entry.topic.clone(),
                    entry.id.clone(),
                    prev_ver,
                    entry.version,
                )
            };
            self.record_memory_journal(MemoryJournalRecord {
                scope,
                scope_id,
                op: BotMemoryJournalOp::Edit,
                memory_id: &updated_id,
                before: Some(before_text),
                after: Some(text),
                before_topic: old_topic,
                after_topic: new_topic,
                before_version: Some(prev_ver),
                actor: &actor_ref,
            })?;
            if scope == BotMemoryScope::Bot {
                self.revoke_memory_excluding(
                    scope_id,
                    &updated_id,
                    prev_ver,
                    Some(&j.task.task_id),
                );
                Self::pin_personal_memory_ref(j, scope, scope_id, &updated_id, updated_ver);
            }
            return Ok((
                json!({"id": updated_id, "version": updated_ver, "scope": scope, "scope_id": scope_id, "op": "edit"}),
                true,
            ));
        }

        let existing_id = {
            let book = self.book_ref(scope, scope_id);
            book.and_then(|b| {
                b.entries
                    .iter()
                    .find(|e| e.state == BotMemoryStatus::Saved && e.text == text)
                    .map(|e| (e.id.clone(), e.version))
            })
        };
        if let Some((eid, ever)) = existing_id {
            Self::pin_personal_memory_ref(j, scope, scope_id, &eid, ever);
            return Ok((
                json!({"id": eid, "version": ever, "scope": scope, "scope_id": scope_id, "already_saved": true}),
                false,
            ));
        }

        let (new_id, saved_topic) = {
            let book = self.book_mut(scope, scope_id);
            let used: usize = book.entries.iter().map(|e| e.text.chars().count()).sum();
            if book.entries.len() >= MAX_ROWS || manual_len + used + text.chars().count() > limit {
                return Err("memory full".into());
            }
            let entry = BotMemory {
                id: id(),
                version: 1,
                conversation_id: conv_id,
                source: BotMemorySource::Message,
                state: BotMemoryStatus::Saved,
                task_id: Some(j.task.task_id.clone()),
                message_id: j.context.origin.clone(),
                text: text.clone(),
                updated_at: now(),
                scope: Some(scope),
                scope_id: Some(scope_id.to_owned()),
                topic,
                author: Some(actor_ref.clone()),
            };
            let eid = entry.id.clone();
            let saved_topic = entry.topic.clone();
            book.entries.push(entry);
            (eid, saved_topic)
        };
        self.record_memory_journal(MemoryJournalRecord {
            scope,
            scope_id,
            op: BotMemoryJournalOp::Add,
            memory_id: &new_id,
            before: None,
            after: Some(text),
            before_topic: None,
            after_topic: saved_topic,
            before_version: None,
            actor: &actor_ref,
        })?;
        Self::pin_personal_memory_ref(j, scope, scope_id, &new_id, 1);
        Ok((
            json!({"id": new_id, "version": 1, "scope": scope, "scope_id": scope_id, "status": "saved"}),
            true,
        ))
    }

    fn ma_forget(
        &mut self,
        j: &mut Job,
        actor: &BotDefinition,
        input: ForgetInput<'_>,
    ) -> Result<(Value, bool)> {
        let ForgetInput {
            scope,
            scope_id,
            memory_id,
            text,
            query,
        } = input;
        if memory_id.as_deref() == Some(MANUAL) {
            return Err("edit the manual note in Bot settings".into());
        }
        let needle = text.or(query);
        if memory_id.is_none() && needle.is_none() {
            return Err("forget requires memory_id, text, or query".into());
        }
        let removed = {
            let book = self.book_mut(scope, scope_id);
            let pos = if let Some(ref mid) = memory_id {
                book.entries
                    .iter()
                    .position(|e| e.id == *mid && e.state == BotMemoryStatus::Saved)
                    .ok_or("memory entry not found")?
            } else {
                let target = needle.as_deref().unwrap_or_default().trim();
                if let Some(exact) = book
                    .entries
                    .iter()
                    .position(|e| e.state == BotMemoryStatus::Saved && e.text.trim() == target)
                {
                    exact
                } else {
                    let lower = target.to_lowercase();
                    let matches: Vec<usize> = book
                        .entries
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| {
                            e.state == BotMemoryStatus::Saved
                                && e.text.to_lowercase().contains(&lower)
                        })
                        .map(|(i, _)| i)
                        .collect();
                    match matches.as_slice() {
                        [only] => *only,
                        [] => return Err("memory entry not found".into()),
                        _ => {
                            return Err("multiple memory entries matched; specify memory_id".into());
                        }
                    }
                }
            };
            book.entries.remove(pos)
        };

        let actor_ref = bot(&actor.id);
        self.record_memory_journal(MemoryJournalRecord {
            scope,
            scope_id,
            op: BotMemoryJournalOp::Delete,
            memory_id: &removed.id,
            before: Some(removed.text),
            after: None,
            before_topic: removed.topic,
            after_topic: None,
            before_version: Some(removed.version),
            actor: &actor_ref,
        })?;
        // Personal Bot forget revokes other in-flight DM turns that consumed the deleted memory
        // without cancelling the acting job `j`; Group & Team scopes remain non-cancelling.
        if scope == BotMemoryScope::Bot {
            self.revoke_memory_excluding(
                scope_id,
                &removed.id,
                removed.version,
                Some(&j.task.task_id),
            );
            if j.task.bot_id == scope_id && j.task.conversation_id == bot(scope_id) {
                if let Some(pins) = j.memory_pins.as_mut() {
                    pins.remove(&removed.id);
                }
            }
        }
        Ok((
            json!({"id": removed.id, "scope": scope, "scope_id": scope_id, "deleted": true}),
            true,
        ))
    }

    fn ma_recall(
        &self,
        j: &mut Job,
        scope: BotMemoryScope,
        scope_id: &str,
        query: Option<&str>,
        topic: Option<&str>,
    ) -> Result<Value> {
        let mut rows: Vec<BotMemory> = match scope {
            BotMemoryScope::Bot => {
                let def = self.bots.get(scope_id).ok_or("unknown bot")?;
                self.memory_rows(def)
            }
            BotMemoryScope::Group => self
                .group_memories
                .get(scope_id)
                .map(|b| b.entries.iter().rev().cloned().collect())
                .unwrap_or_default(),
            BotMemoryScope::Team => self.team_memory.entries.iter().rev().cloned().collect(),
        };
        rows.retain(|m| m.state == BotMemoryStatus::Saved);
        if let Some(t) = topic {
            let t_lower = t.to_lowercase();
            rows.retain(|m| {
                m.topic
                    .as_deref()
                    .is_some_and(|mt| mt.to_lowercase() == t_lower)
            });
        }
        if let Some(q) = query {
            let q_lower = q.to_lowercase();
            rows.retain(|m| {
                m.text.to_lowercase().contains(&q_lower)
                    || m.topic
                        .as_deref()
                        .is_some_and(|mt| mt.to_lowercase().contains(&q_lower))
            });
        }
        let returned: Vec<&BotMemory> = rows.iter().take(50).collect();
        for m in &returned {
            Self::pin_personal_memory_ref(j, scope, scope_id, &m.id, m.version);
        }
        let compact: Vec<Value> = returned.into_iter().map(compact_memory_json).collect();
        Ok(json!({
            "scope": scope,
            "scope_id": scope_id,
            "total": rows.len(),
            "entries": compact,
        }))
    }
}
