//! Group Todos, Group Task Board, and Staged Group Goal Engine (`room_action` + HTTP mutations).
use super::*;

mod board;
mod goal;
mod goal_advance;
mod goal_verdict;
mod todos;

pub(crate) use goal_verdict::{GoalReviewClaim, RoomGoalReview};

#[derive(Clone, Debug)]
pub(crate) enum RoomActor {
    User,
    Bot { id: String, is_main: bool },
}

impl RoomActor {
    pub(crate) fn is_user(&self) -> bool {
        matches!(self, Self::User)
    }

    pub(crate) fn is_main(&self) -> bool {
        matches!(self, Self::Bot { is_main: true, .. })
    }

    pub(crate) fn bot_id(&self) -> Option<&str> {
        match self {
            Self::User => None,
            Self::Bot { id, .. } => Some(id.as_str()),
        }
    }

    pub(crate) fn actor_id(&self) -> &str {
        match self {
            Self::User => "user",
            Self::Bot { id, .. } => id.as_str(),
        }
    }

    pub(crate) fn is_room_member(&self, room: &BotRoom) -> bool {
        match self {
            Self::User => true,
            Self::Bot { id, .. } => room.members.iter().any(|m| m == id),
        }
    }

    pub(crate) fn is_room_admin(&self, room: &BotRoom) -> bool {
        match self {
            Self::User => true,
            Self::Bot { id, .. } => room.host_id == *id && room.members.iter().any(|m| m == id),
        }
    }
}

pub(crate) fn normalize_room_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("room:").unwrap_or(trimmed).trim();
    if stripped.is_empty() {
        return Err("missing room_id".into());
    }
    Ok(stripped.to_owned())
}

pub(crate) fn normalize_bot_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("bot:").unwrap_or(trimmed).trim();
    if stripped.is_empty() {
        return Err("missing member_id".into());
    }
    Ok(stripped.to_owned())
}

pub(crate) fn validate_text(
    raw: &str,
    field: &str,
    max_chars: usize,
    required: bool,
) -> Result<String> {
    let trimmed = raw.trim();
    if required && trimmed.is_empty() {
        return Err(format!("missing {field}"));
    }
    if trimmed.chars().count() > max_chars {
        return Err(format!("{field} exceeds {max_chars} characters"));
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn opt_str_field(obj: &Value, key: &str) -> Result<Option<String>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("invalid {key}: expected string")),
    }
}

pub(crate) fn opt_bool_field(obj: &Value, key: &str) -> Result<Option<bool>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("invalid {key}: expected boolean")),
    }
}

impl Account {
    pub(crate) fn room_has_active_admin(&self, room: &BotRoom) -> bool {
        room.members.iter().any(|m| m == &room.host_id)
            && self
                .active(&room.host_id)
                .is_ok_and(|b| b.private != Some(true))
    }

    pub(crate) fn restrict_room_action(
        &self,
        j: &Job,
        ctx: &mut Value,
        system: &mut String,
        tool: &mut Value,
        direct: bool,
    ) {
        let phase_ok = matches!(j.phase, Phase::Decide | Phase::Review)
            && j.task.memory_receipt.is_none()
            && j.acp_selection.is_none()
            && !j.check_prior_work()
            && j.task.control != Some(true)
            && j.task.routine_id.is_none()
            && !j.context.report;

        let in_room_conversation = j.task.conversation_id.starts_with("room:");
        let active_room = j
            .task
            .conversation_id
            .strip_prefix("room:")
            .and_then(|rid| self.rooms.get(rid))
            .filter(|r| !r.archived);

        if let Some(room) = active_room {
            self.inject_room_goal_context(j, room, ctx, system);
        }

        let live_actor = phase_ok.then(|| self.active(&j.task.bot_id).ok()).flatten();
        let has_active_rooms = self.rooms.values().any(|r| !r.archived);
        let authorized_room_action = match (active_room, live_actor) {
            (Some(room), Some(actor)) => {
                actor.is_main == Some(true) || room.members.iter().any(|m| m == &actor.id)
            }
            (None, Some(actor)) => {
                !in_room_conversation && actor.is_main == Some(true) && has_active_rooms
            }
            _ => false,
        };

        let props = &mut tool["parameters"]["properties"];
        if !authorized_room_action {
            if let Some(actions) = props["action"]["enum"].as_array_mut() {
                actions.retain(|v| v != "room_action");
            }
            if let Some(fields) = props.as_object_mut() {
                fields.remove("room_action");
            }
            return;
        }

        if let Some(actions) = props["action"]["enum"].as_array_mut() {
            if !actions.iter().any(|v| v == "room_action") {
                actions.push(json!("room_action"));
            }
        }
        if direct {
            system.push_str(
                "\nUse room_action in groups for todo, board_task, or goal ops (pass/complete require real evidence).",
            );
        }
        if props.get("room_action").is_none() {
            let schema = reasoning::contract(false, false)["parameters"]["properties"]
                ["room_action"]
                .clone();
            if let Some(fields) = props.as_object_mut() {
                fields.insert("room_action".into(), schema);
            }
        }
        if j.room_goal_check {
            system.push_str(
                "\nThis is an automated Group Goal check turn. Review active goal progress, advance or rework with evidence, delegate work, or answer [PASS] if waiting for user input.",
            );
        }
    }

    pub(crate) fn room_action(&mut self, j: &mut Job, d: &Value) -> Result<()> {
        if !matches!(j.phase, Phase::Decide | Phase::Review)
            || j.task.memory_receipt.is_some()
            || j.acp_selection.is_some()
            || j.check_prior_work()
            || j.task.control == Some(true)
            || j.task.routine_id.is_some()
            || j.context.report
        {
            return Err("room_action is not available in this phase".into());
        }
        let ra = d
            .get("room_action")
            .filter(|v| v.is_object())
            .ok_or("missing or invalid room_action payload")?;
        let kind = match ra.get("kind").and_then(Value::as_str) {
            Some(k @ ("todo" | "board_task" | "goal")) => k,
            _ => return Err("invalid room_action kind".into()),
        };
        let op = ra
            .get("op")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("missing or invalid room_action op")?;

        let actor_def = self.active(&j.task.bot_id)?.clone();
        let current_room = j
            .task
            .conversation_id
            .strip_prefix("room:")
            .map(str::to_owned);
        let explicit_room = match opt_str_field(ra, "room_id")? {
            Some(raw) => Some(normalize_room_id(&raw)?),
            None => None,
        };
        let room_id = match (explicit_room, current_room) {
            (Some(target), Some(cur)) if target != cur => {
                if actor_def.is_main != Some(true) {
                    return Err(
                        "Cannot target a different group from this room unless Main Bot.".into(),
                    );
                }
                target
            }
            (Some(target), Some(_)) => target,
            (Some(target), None) => {
                if actor_def.is_main != Some(true) {
                    return Err("Only a Main Bot can use room_action outside a group.".into());
                }
                target
            }
            (None, Some(cur)) => cur,
            (None, None) => return Err("missing room_id".into()),
        };

        let actor = RoomActor::Bot {
            id: actor_def.id,
            is_main: actor_def.is_main == Some(true),
        };
        let (result_json, mutated) = match kind {
            "todo" => {
                let cmd = todos::parse_todo_action(ra, room_id.clone(), op)?;
                let mutated = cmd.action != "list";
                let list = self.apply_room_todo(&actor, &cmd)?;
                let summary = match cmd.action.as_str() {
                    "list" => {
                        let compact: Vec<Value> = list
                            .iter()
                            .take(50)
                            .map(|t| json!({"id": t.id, "text": t.text, "done": t.done}))
                            .collect();
                        json!({"total": list.len(), "items": compact})
                    }
                    "add" => json!({"total": list.len(), "added": list.last()}),
                    "check" => {
                        let item = cmd
                            .todo_id
                            .as_deref()
                            .and_then(|tid| list.iter().find(|t| t.id == tid));
                        json!({"total": list.len(), "todo": item})
                    }
                    _ => json!({"total": list.len()}),
                };
                (summary, mutated)
            }
            "board_task" => {
                let cmd = board::parse_board_action(ra, room_id.clone(), op)?;
                let mutated = cmd.action != "show";
                let tasks = self.apply_room_board_task(&actor, None, &cmd)?;
                let summary = match cmd.action.as_str() {
                    "show" => {
                        let compact: Vec<Value> = tasks
                            .iter()
                            .take(30)
                            .map(|t| {
                                json!({
                                    "id": t.id,
                                    "member_id": t.member_id,
                                    "objective": t.objective,
                                    "status": t.status,
                                    "progress": t.progress,
                                })
                            })
                            .collect();
                        json!({"total": tasks.len(), "board_tasks": compact})
                    }
                    "open" => json!({"total": tasks.len(), "task": tasks.last()}),
                    _ => {
                        let item = cmd
                            .task_id
                            .as_deref()
                            .and_then(|tid| tasks.iter().find(|t| t.id == tid));
                        json!({"total": tasks.len(), "task": item})
                    }
                };
                (summary, mutated)
            }
            "goal" => {
                let cmd = goal::parse_goal_action(ra, room_id.clone(), op)?;
                let mutated = cmd.action != "show";
                let current_goal = self.apply_room_goal(&actor, Some(j), None, &cmd)?;
                if matches!(
                    cmd.action.as_str(),
                    "draft" | "start" | "resume" | "revise" | "pass" | "rework"
                ) && j.task.conversation_id != format!("room:{room_id}")
                    && !j.cross_room_goal_rooms.contains(&room_id)
                {
                    j.cross_room_goal_rooms.push(room_id.clone());
                }
                (json!({"goal": current_goal}), mutated)
            }
            _ => return Err("invalid room_action kind".into()),
        };

        j.audit.push(json!({
            "action": "room_action",
            "kind": kind,
            "op": op,
            "room_id": room_id,
            "mutated": mutated,
            "at": now(),
        }));
        let recorded = clip(
            &format!("room_action({kind}.{op}) succeeded: {result_json}"),
            4096,
        );
        j.record(context::Kind::Tool, None, recorded);
        self.announce_step(j, d);
        j.set(BotState::Reviewing, Phase::Review);
        Ok(())
    }
}

impl Runtime {
    pub async fn mutate_room_todos(
        &self,
        caller: &Caller,
        cmd: BotGroupTodoCommand,
    ) -> Result<Vec<BotGroupTodo>> {
        let list = self
            .store
            .update(&caller.owner, |a| a.apply_room_todo(&RoomActor::User, &cmd))
            .await?;
        self.notify.notify_one();
        Ok(list)
    }

    pub async fn mutate_room_board_task(
        &self,
        caller: &Caller,
        cmd: BotBoardTaskCommand,
    ) -> Result<Vec<BotBoardTask>> {
        let tasks = self
            .store
            .update(&caller.owner, |a| {
                a.apply_room_board_task(&RoomActor::User, Some(caller), &cmd)
            })
            .await?;
        self.notify.notify_one();
        Ok(tasks)
    }

    pub async fn mutate_room_goal(
        &self,
        caller: &Caller,
        cmd: BotGroupGoalCommand,
    ) -> Result<Option<BotGroupGoal>> {
        let (goal, rev) = self
            .store
            .update(&caller.owner, |a| {
                let g = a.apply_room_goal(&RoomActor::User, None, Some(caller), &cmd)?;
                Ok((g, a.seq))
            })
            .await?;
        self.notify.notify_one();
        let _ =
            tokio::time::timeout(Duration::from_millis(200), self.ports.changed(caller, rev)).await;
        Ok(goal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_action_enforces_is_main_in_direct_messages_and_strips_archived_rooms() {
        let mut a = Account::default();
        let main = BotDefinition {
            id: "chief".into(),
            name: "Chief".into(),
            is_main: Some(true),
            ..Default::default()
        };
        let member = BotDefinition {
            id: "coder".into(),
            name: "Coder".into(),
            is_main: Some(false),
            ..Default::default()
        };
        a.bots.insert(main.id.clone(), main.clone());
        a.bots.insert(member.id.clone(), member.clone());
        a.rooms.insert(
            "eng".into(),
            BotRoom {
                id: "eng".into(),
                name: "Engineering".into(),
                host_id: "coder".into(),
                members: vec!["chief".into(), "coder".into()],
                ..Default::default()
            },
        );
        a.rooms.insert(
            "old".into(),
            BotRoom {
                id: "old".into(),
                name: "Archived".into(),
                host_id: "chief".into(),
                members: vec!["chief".into()],
                archived: true,
                ..Default::default()
            },
        );

        // Non-Main Bot in 1:1 DM (even though it is Group Admin of room:eng) MUST NOT get room_action or mutate room:eng.
        let mut coder_dm = Job::new(member, Value::Null, "bot:coder".into(), "check".into());
        let mut tool = reasoning::contract(false, false);
        let mut sys = String::new();
        let mut ctx = json!({});
        a.restrict_room_action(&coder_dm, &mut ctx, &mut sys, &mut tool, false);
        let actions = tool["parameters"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        assert!(!actions.contains(&json!("room_action")));
        assert!(tool["parameters"]["properties"]
            .get("room_action")
            .is_none());

        let err = a
            .room_action(
                &mut coder_dm,
                &json!({
                    "action": "room_action",
                    "text": "",
                    "room_action": {"kind": "todo", "op": "add", "room_id": "eng", "text": "sneak"}
                }),
            )
            .unwrap_err();
        assert!(err.contains("Main Bot"), "unexpected error: {err}");
        assert!(a.rooms["eng"].todos.as_ref().is_none_or(Vec::is_empty));

        // Main Bot inside an archived room conversation MUST NOT get room_action in schema.
        let chief_archived = Job::new(main.clone(), Value::Null, "room:old".into(), "check".into());
        let mut archived_tool = reasoning::contract(false, false);
        a.restrict_room_action(
            &chief_archived,
            &mut ctx,
            &mut sys,
            &mut archived_tool,
            false,
        );
        assert!(!archived_tool["parameters"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("room_action")));

        // Main Bot in 1:1 DM with active rooms keeps room_action and can mutate room:eng.
        let mut chief_dm = Job::new(main, Value::Null, "bot:chief".into(), "add todo".into());
        let mut chief_tool = reasoning::contract(false, false);
        a.restrict_room_action(&chief_dm, &mut ctx, &mut sys, &mut chief_tool, false);
        assert!(chief_tool["parameters"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("room_action")));
        a.room_action(
            &mut chief_dm,
            &json!({
                "action": "room_action",
                "text": "",
                "room_action": {"kind": "todo", "op": "add", "room_id": "eng", "text": "planned"}
            }),
        )
        .unwrap();
        assert_eq!(a.rooms["eng"].todos.as_ref().unwrap().len(), 1);
    }
}
