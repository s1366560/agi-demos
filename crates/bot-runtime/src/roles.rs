//! 4-tier role authority (User, Main Bot, Group Admin, Regular Bot), Main Bot
//! bootstrap guardrails, reserved name checks, and `team_action` execution.
use super::*;

pub(super) const VALID_COLORS: &[&str] = &[
    "blue", "cyan", "green", "orange", "red", "violet", "magenta", "yellow", "brown", "gray",
    "black", "aurora",
];

const FORBIDDEN_MODEL_FIELDS: &[&str] = &[
    "workspace",
    "approval_mode",
    "autonomous",
    "preapproved",
    "allow_network",
    "acp_grants",
    "is_main",
    "private",
    "tools",
    "targets",
    "archived",
    "disabled",
];

pub(super) fn valid_color(color: &str) -> bool {
    VALID_COLORS.contains(&color)
}

pub(super) fn is_reserved_bot_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("all")
        || trimmed.eq_ignore_ascii_case("everyone")
        || matches!(trimmed, "所有人" | "全体")
}

fn check_no_forbidden_fields(ta: &Value) -> Result<()> {
    for &field in FORBIDDEN_MODEL_FIELDS {
        if ta.get(field).is_some_and(|v| !v.is_null()) {
            return Err(
                "Models cannot modify workspace, approval_mode, autonomous, preapproved, allow_network, acp_grants, tools, is_main, or private settings. Ask the user to configure these in Bot or Group settings."
                    .into(),
            );
        }
    }
    Ok(())
}

fn opt_text(ta: &Value, key: &str, max_chars: usize) -> Result<Option<String>> {
    let Some(val) = ta.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let s = val
        .as_str()
        .ok_or_else(|| format!("invalid {key}"))?
        .trim()
        .to_owned();
    if s.chars().count() > max_chars {
        return Err(format!("{key} exceeds {max_chars} characters"));
    }
    Ok(Some(s))
}

fn opt_members(ta: &Value) -> Result<Option<Vec<String>>> {
    let Some(val) = ta.get("members") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let arr = val.as_array().ok_or("invalid members")?;
    let mut members = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or("invalid members")?.trim();
        if s.is_empty() {
            return Err("invalid members".into());
        }
        members.push(s.to_owned());
    }
    Ok(Some(members))
}

fn parse_room_mode(val: &Value) -> Result<BotRoomMode> {
    match val.as_str() {
        Some("admin_first") => Ok(BotRoomMode::AdminFirst),
        Some("everyone") => Ok(BotRoomMode::Everyone),
        _ => Err("invalid room mode".into()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TeamActionRole {
    Main,
    GroupAdmin,
    Regular,
}

impl Account {
    pub(super) fn primary_main_bot_id(&self) -> Option<&str> {
        self.bots
            .values()
            .filter(|b| !b.archived && b.is_main == Some(true))
            .map(|b| b.id.as_str())
            .next()
    }

    fn main_bot_hint(&self) -> String {
        if let Some(main) = self
            .bots
            .values()
            .find(|b| !b.archived && b.is_main == Some(true))
        {
            format!("Main Bot ({})", main.name)
        } else {
            "a Main Bot".into()
        }
    }

    pub(super) fn team_action_role(&self, j: &Job) -> Option<TeamActionRole> {
        if !matches!(j.phase, Phase::Decide | Phase::Review)
            || j.task.memory_receipt.is_some()
            || j.acp_selection.is_some()
            || j.check_prior_work()
            || j.depth != 0
            || j.task.control == Some(true)
            || j.task.routine_id.is_some()
            || j.context.report
        {
            return None;
        }
        let live = self.active(&j.task.bot_id).ok()?;
        if live.is_main == Some(true) {
            Some(TeamActionRole::Main)
        } else if self
            .rooms
            .values()
            .any(|r| !r.archived && r.host_id == live.id)
        {
            Some(TeamActionRole::GroupAdmin)
        } else {
            Some(TeamActionRole::Regular)
        }
    }

    pub(super) fn restrict_team_action(
        &self,
        j: &Job,
        system: &mut String,
        tool: &mut Value,
        direct: bool,
    ) {
        let props = &mut tool["parameters"]["properties"];
        let Some(role) = self.team_action_role(j) else {
            if let Some(actions) = props["action"]["enum"].as_array_mut() {
                actions.retain(|v| v != "team_action");
            }
            if let Some(fields) = props.as_object_mut() {
                fields.remove("team_action");
            }
            return;
        };
        if let Some(actions) = props["action"]["enum"].as_array_mut() {
            if !actions.iter().any(|v| v == "team_action") {
                actions.push(json!("team_action"));
            }
        }
        if direct {
            system.push_str(
                "\nUse team_action for permitted Bot/group ops; never change workspace or permissions.",
            );
        }
        let schema = match role {
            TeamActionRole::Main => props
                .get("team_action")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| {
                    reasoning::contract(false, false)["parameters"]["properties"]["team_action"]
                        .clone()
                }),
            TeamActionRole::GroupAdmin => json!({
                "type": "object",
                "required": ["op"],
                "properties": {
                    "op": {"type": "string", "enum": ["update_bot", "update_group", "list_bots"]},
                    "room_id": {"type": "string"},
                    "name": {"type": "string"},
                    "role": {"type": "string"},
                    "description": {"type": "string"},
                    "instructions": {"type": "string"},
                    "greeting": {"type": "string"},
                    "color": {"type": "string"},
                    "notice": {"type": "string"},
                    "host_id": {"type": "string"},
                    "mode": {"type": "string", "enum": ["admin_first", "everyone"]},
                    "members": {"type": "array", "items": {"type": "string"}}
                }
            }),
            TeamActionRole::Regular => json!({
                "type": "object",
                "required": ["op"],
                "properties": {
                    "op": {"type": "string", "enum": ["update_bot", "list_bots"]},
                    "name": {"type": "string"},
                    "role": {"type": "string"},
                    "description": {"type": "string"},
                    "instructions": {"type": "string"},
                    "greeting": {"type": "string"},
                    "color": {"type": "string"}
                }
            }),
        };
        if let Some(fields) = props.as_object_mut() {
            fields.insert("team_action".into(), schema);
        }
    }

    pub(super) fn validate_bot_identity(
        &self,
        b: &mut BotDefinition,
        old: Option<&BotDefinition>,
    ) -> Result<()> {
        if is_reserved_bot_name(&b.name) {
            return Err("Bot name is reserved".into());
        }
        if let Some(color) = b.color.as_deref() {
            let trimmed = color.trim();
            if trimmed.is_empty() {
                b.color = None;
            } else if !valid_color(trimmed) {
                return Err("invalid color".into());
            } else {
                b.color = Some(trimmed.to_owned());
            }
        }
        if let Some(sec) = b.section_id.as_deref() {
            if sec.trim().is_empty() {
                b.section_id = None;
            }
        }
        // Unversioned clients omitting is_main keep the existing flag.
        b.is_main = b.is_main.or_else(|| old.and_then(|prev| prev.is_main));
        if (b.is_main == Some(true) || old.is_some_and(|prev| prev.is_main == Some(true)))
            && b.archived
        {
            return Err("Demote Main Bot (is_main = false) before archiving".into());
        }
        Ok(())
    }

    pub(super) fn team_action(&mut self, j: &mut Job, d: &Value) -> Result<()> {
        if !matches!(j.phase, Phase::Decide | Phase::Review)
            || j.task.memory_receipt.is_some()
            || j.acp_selection.is_some()
            || j.depth != 0
            || j.task.control == Some(true)
            || j.task.routine_id.is_some()
            || j.context.report
        {
            return Err("team_action is not available in this phase".into());
        }
        let ta = d
            .get("team_action")
            .filter(|v| v.is_object())
            .ok_or("missing team_action payload")?;
        let op = ta["op"].as_str().ok_or("missing team_action op")?;
        let actor = self.active(&j.task.bot_id)?.clone();
        let is_main = actor.is_main == Some(true);

        let result = match op {
            "create_bot" => self.ta_create_bot(&actor, is_main, ta)?,
            "update_bot" => self.ta_update_bot(&actor, is_main, ta)?,
            "create_group" => self.ta_create_group(&actor, is_main, ta)?,
            "update_group" => self.ta_update_group(&actor, is_main, ta)?,
            "delete_group" => self.ta_delete_group(is_main, ta)?,
            "stop_bot" => self.ta_stop_bot(&actor, is_main, j, ta)?,
            "list_bots" => self.ta_list_bots(&actor),
            _ => return Err("unsupported team_action op".into()),
        };

        j.audit
            .push(json!({"action": "team_action", "op": op, "at": now()}));
        j.record(
            context::Kind::Tool,
            None,
            format!("team_action({op}) succeeded: {result}"),
        );
        self.announce_step(j, d);
        j.set(BotState::Reviewing, Phase::Review);
        Ok(())
    }

    fn ta_create_bot(
        &mut self,
        _actor: &BotDefinition,
        is_main: bool,
        ta: &Value,
    ) -> Result<Value> {
        if !is_main {
            let hint = self.main_bot_hint();
            return Err(format!(
                "Only {hint} can create Bots. Ask {hint} or the user to create a new Bot."
            ));
        }
        check_no_forbidden_fields(ta)?;
        let name = opt_text(ta, "name", 256)?
            .filter(|s| !s.is_empty())
            .ok_or("missing bot name")?;
        if is_reserved_bot_name(&name) {
            return Err("Bot name is reserved".into());
        }
        let color = match opt_text(ta, "color", 32)? {
            Some(c) if !c.is_empty() => {
                if !valid_color(&c) {
                    return Err("invalid color".into());
                }
                Some(c)
            }
            _ => None,
        };
        let section_id = match opt_text(ta, "section_id", 64)? {
            Some(sid) if !sid.is_empty() => {
                if !self.sections.iter().any(|s| s.id == sid) {
                    return Err("unknown section".into());
                }
                Some(sid)
            }
            _ => None,
        };
        let created = BotDefinition {
            id: id(),
            version: 1,
            name,
            role: opt_text(ta, "role", 1024)?.unwrap_or_default(),
            description: opt_text(ta, "description", 4096)?.unwrap_or_default(),
            instructions: opt_text(ta, "instructions", 16384)?.unwrap_or_default(),
            greeting: opt_text(ta, "greeting", 4096)?.unwrap_or_default(),
            autonomous: Some(false),
            approval_mode: Some(BotApprovalMode::AskBeforeAction),
            workspace: String::new(),
            concurrency: 3,
            max_depth: 3,
            context_tokens: 16000,
            color,
            section_id,
            ..Default::default()
        };
        let out = json!({"op": "create_bot", "bot_id": created.id, "name": created.name});
        self.bots.insert(created.id.clone(), created);
        self.clean_sections();
        self.tick();
        Ok(out)
    }

    fn ta_update_bot(&mut self, actor: &BotDefinition, is_main: bool, ta: &Value) -> Result<Value> {
        check_no_forbidden_fields(ta)?;
        let target_id = opt_text(ta, "bot_id", 128)?
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| actor.id.clone());
        let existing = self
            .bots
            .get(&target_id)
            .filter(|b| !b.archived)
            .ok_or("unknown bot")?
            .clone();
        if existing.private == Some(true) && existing.id != actor.id {
            return Err("Cannot modify a Private Bot.".into());
        }
        if existing.id != actor.id && !is_main {
            let hint = self.main_bot_hint();
            return Err(format!(
                "Only {hint} can update another Bot. Ask {hint} or the user."
            ));
        }
        let mut updated = existing;
        if let Some(name) = opt_text(ta, "name", 256)? {
            if name.is_empty() {
                return Err("invalid name".into());
            }
            if is_reserved_bot_name(&name) {
                return Err("Bot name is reserved".into());
            }
            updated.name = name;
        }
        if let Some(role) = opt_text(ta, "role", 1024)? {
            updated.role = role;
        }
        if let Some(description) = opt_text(ta, "description", 4096)? {
            updated.description = description;
        }
        if let Some(instructions) = opt_text(ta, "instructions", 16384)? {
            updated.instructions = instructions;
        }
        if let Some(greeting) = opt_text(ta, "greeting", 4096)? {
            updated.greeting = greeting;
        }
        if let Some(color) = opt_text(ta, "color", 32)? {
            if color.is_empty() {
                updated.color = None;
            } else if !valid_color(&color) {
                return Err("invalid color".into());
            } else {
                updated.color = Some(color);
            }
        }
        if ta.get("section_id").is_some() {
            if !is_main {
                let hint = self.main_bot_hint();
                return Err(format!("Only {hint} or the user can change Bot sections."));
            }
            match opt_text(ta, "section_id", 64)? {
                Some(sid) if !sid.is_empty() => {
                    if !self.sections.iter().any(|s| s.id == sid) {
                        return Err("unknown section".into());
                    }
                    updated.section_id = Some(sid);
                }
                _ => updated.section_id = None,
            }
        }
        updated.version += 1;
        let out = json!({"op": "update_bot", "bot_id": updated.id, "name": updated.name});
        self.bots.insert(updated.id.clone(), updated);
        self.clean_sections();
        self.tick();
        Ok(out)
    }

    fn ta_create_group(
        &mut self,
        actor: &BotDefinition,
        is_main: bool,
        ta: &Value,
    ) -> Result<Value> {
        if !is_main {
            let hint = self.main_bot_hint();
            return Err(format!(
                "Only {hint} can create groups. Ask {hint} or the user to create a group."
            ));
        }
        check_no_forbidden_fields(ta)?;
        let name = opt_text(ta, "name", 256)?
            .filter(|s| !s.is_empty())
            .ok_or("missing group name")?;
        let host_id = opt_text(ta, "host_id", 128)?
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| actor.id.clone());
        let mut members = opt_members(ta)?.unwrap_or_default();
        if !members.contains(&host_id) {
            members.push(host_id.clone());
        }
        members.sort();
        members.dedup();
        if members.len() > 32 {
            return Err("invalid room".into());
        }
        for member in &members {
            let bot_def = self.active(member)?;
            if bot_def.private == Some(true) {
                return Err("Private Bot cannot be added to a group".into());
            }
        }
        let notice = opt_text(ta, "notice", 2000)?.filter(|s| !s.is_empty());
        let mode = ta
            .get("mode")
            .filter(|v| !v.is_null())
            .map(parse_room_mode)
            .transpose()?;
        let section_id = match opt_text(ta, "section_id", 64)? {
            Some(sid) if !sid.is_empty() => {
                if !self.sections.iter().any(|s| s.id == sid) {
                    return Err("unknown section".into());
                }
                Some(sid)
            }
            _ => None,
        };
        let room = BotRoom {
            id: id(),
            name,
            host_id,
            members,
            version: 1,
            archived: false,
            notice,
            mode,
            section_id,
            ..Default::default()
        };
        let out = json!({"op": "create_group", "room_id": room.id, "name": room.name});
        self.rooms.insert(room.id.clone(), room);
        self.clean_sections();
        self.tick();
        Ok(out)
    }

    fn ta_update_group(
        &mut self,
        actor: &BotDefinition,
        is_main: bool,
        ta: &Value,
    ) -> Result<Value> {
        check_no_forbidden_fields(ta)?;
        let room_id = match opt_text(ta, "room_id", 128)? {
            Some(id) if !id.is_empty() => id,
            _ => opt_text(ta, "group_id", 128)?
                .filter(|s| !s.is_empty())
                .ok_or("missing room_id")?,
        };
        let existing = self
            .rooms
            .get(&room_id)
            .filter(|r| !r.archived)
            .ok_or("unknown room")?
            .clone();
        let is_group_admin = existing.host_id == actor.id;
        if !is_main && !is_group_admin {
            let hint = self.main_bot_hint();
            return Err(format!(
                "Only {hint} or this group's Admin can update this group."
            ));
        }
        let mut updated = existing.clone();
        if let Some(name) = opt_text(ta, "name", 256)? {
            if name.is_empty() {
                return Err("invalid room name".into());
            }
            updated.name = name;
        }
        if ta.get("notice").is_some() {
            updated.notice = opt_text(ta, "notice", 2000)?.filter(|s| !s.is_empty());
        }
        if let Some(mode_val) = ta.get("mode").filter(|v| !v.is_null()) {
            updated.mode = Some(parse_room_mode(mode_val)?);
        }
        if ta.get("section_id").is_some() {
            if !is_main {
                let hint = self.main_bot_hint();
                return Err(format!(
                    "Only {hint} or the user can change group sections."
                ));
            }
            match opt_text(ta, "section_id", 64)? {
                Some(sid) if !sid.is_empty() => {
                    if !self.sections.iter().any(|s| s.id == sid) {
                        return Err("unknown section".into());
                    }
                    updated.section_id = Some(sid);
                }
                _ => updated.section_id = None,
            }
        }
        if let Some(new_host) = opt_text(ta, "host_id", 128)?.filter(|s| !s.is_empty()) {
            updated.host_id = new_host;
        }
        if let Some(mut members) = opt_members(ta)? {
            members.sort();
            members.dedup();
            let has_unified = existing
                .workspace
                .as_deref()
                .is_some_and(|w| !w.trim().is_empty())
                || existing.approval_mode.is_some();
            let adding_new = members.iter().any(|m| !existing.members.contains(m));
            if has_unified && adding_new {
                return Err(
                    "This group has unified workspace permissions. Ask the user to add members in Group settings."
                        .into(),
                );
            }
            if members.len() > 32 || members.is_empty() {
                return Err("invalid room".into());
            }
            updated.members = members;
        }
        if !updated.members.contains(&updated.host_id) {
            return Err(
                "Group Admin cannot leave without transferring host_id to another member.".into(),
            );
        }
        for member in &updated.members {
            let bot_def = self.active(member)?;
            if bot_def.private == Some(true) {
                return Err("Private Bot cannot be added to a group".into());
            }
        }
        updated.version += 1;
        let out = json!({"op": "update_group", "room_id": updated.id, "name": updated.name});
        let new_members = updated.members.clone();
        self.rooms.insert(updated.id.clone(), updated);
        self.clean_sections();
        self.tick();
        self.cancel_removed_room_members(&existing.id, &existing.members, &new_members);
        self.cancel_revoked();
        Ok(out)
    }

    fn ta_delete_group(&mut self, is_main: bool, ta: &Value) -> Result<Value> {
        if !is_main {
            let hint = self.main_bot_hint();
            return Err(format!("Only {hint} or the user can archive a group."));
        }
        let room_id = match opt_text(ta, "room_id", 128)? {
            Some(id) if !id.is_empty() => id,
            _ => opt_text(ta, "group_id", 128)?
                .filter(|s| !s.is_empty())
                .ok_or("missing room_id")?,
        };
        let room = self
            .rooms
            .get_mut(&room_id)
            .filter(|r| !r.archived)
            .ok_or("unknown room")?;
        room.archived = true;
        room.version += 1;
        let out = json!({"op": "delete_group", "room_id": room.id});
        self.tick();
        self.cancel_revoked();
        Ok(out)
    }

    fn ta_stop_bot(
        &mut self,
        actor: &BotDefinition,
        is_main: bool,
        j: &Job,
        ta: &Value,
    ) -> Result<Value> {
        if !is_main {
            let hint = self.main_bot_hint();
            return Err(format!("Only {hint} or the user can stop another Bot."));
        }
        let target_id = opt_text(ta, "bot_id", 128)?
            .filter(|s| !s.is_empty())
            .ok_or("missing bot_id")?;
        let target = self
            .bots
            .get(&target_id)
            .filter(|b| !b.archived)
            .ok_or("unknown bot")?;
        if target.private == Some(true) && target.id != actor.id {
            return Err("Cannot stop a Private Bot.".into());
        }
        let task_ids: Vec<String> = self
            .jobs
            .iter()
            .filter(|(tid, job)| {
                job.task.bot_id == target_id
                    && !job.task.state.terminal()
                    && tid.as_str() != j.task.task_id.as_str()
            })
            .map(|(tid, _)| tid.clone())
            .collect();
        let stopped = task_ids.len();
        for tid in task_ids {
            self.cancel(&tid);
        }
        Ok(json!({"op": "stop_bot", "bot_id": target_id, "stopped_tasks": stopped}))
    }

    fn ta_list_bots(&self, actor: &BotDefinition) -> Value {
        let bots: Vec<Value> = self
            .bots
            .values()
            .filter(|b| !b.archived)
            .map(|b| {
                if b.private == Some(true) && b.id != actor.id {
                    // Inbound blindness: expose minimal identity only.
                    json!({
                        "id": b.id,
                        "name": b.name,
                        "role": b.role,
                        "private": true
                    })
                } else {
                    let active_tasks = self
                        .jobs
                        .values()
                        .filter(|job| job.task.bot_id == b.id && !job.task.state.terminal())
                        .count();
                    json!({
                        "id": b.id,
                        "name": b.name,
                        "role": b.role,
                        "description": b.description,
                        "is_main": b.is_main == Some(true),
                        "disabled": b.disabled,
                        "color": b.color,
                        "section_id": b.section_id,
                        "active_tasks": active_tasks
                    })
                }
            })
            .collect();
        json!({"op": "list_bots", "bots": bots})
    }
}

impl Runtime {
    /// Idempotently creates the default Main Bot ("Chief") when the account has no Bots.
    pub async fn bootstrap_chief(&self, caller: &Caller) -> Result<BotDefinition> {
        let chief = self
            .store
            .update(&caller.owner, |a| {
                if let Some(existing) = a
                    .bots
                    .values()
                    .find(|b| !b.archived && b.is_main == Some(true))
                {
                    return Ok(existing.clone());
                }
                if !a.bots.is_empty() {
                    return Err("Account already has Bots".into());
                }
                let chief = BotDefinition {
                    id: id(),
                    version: 1,
                    name: "Chief".into(),
                    role: "Chief of Staff".into(),
                    description:
                        "Coordinates your Bot team, creates specialists and groups, and synthesizes results."
                            .into(),
                    instructions:
                        "Coordinate work across your public Bot team, create specialist Bots and groups when requested, and report verified outcomes clearly."
                            .into(),
                    greeting:
                        "I am Chief, your Main Bot. Tell me what you want to accomplish or which specialist Bots to set up."
                            .into(),
                    is_main: Some(true),
                    color: Some("blue".into()),
                    introduce: Some(true),
                    autonomous: Some(true),
                    concurrency: 3,
                    max_depth: 3,
                    context_tokens: 16000,
                    ..Default::default()
                };
                a.bots.insert(chief.id.clone(), chief.clone());
                a.clean_sections();
                a.tick();
                a.queue_introduction(&chief, caller);
                Ok(chief)
            })
            .await?;
        self.notify.notify_one();
        Ok(chief)
    }
}

#[cfg(test)]
#[path = "roles_tests.rs"]
mod tests;
