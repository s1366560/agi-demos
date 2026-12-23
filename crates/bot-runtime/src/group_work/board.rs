//! Group Task Board engine (`open | update | complete | cancel | show | note`).
use super::*;

pub(super) const MAX_BOARD_OBJECTIVE: usize = 200;
pub(super) const MAX_BOARD_PROGRESS: usize = 300;
pub(super) const MAX_BOARD_RESULT: usize = 2000;
pub(super) const MAX_BOARD_USER_NOTE: usize = 500;
pub(super) const MAX_BOARD_CANCEL_REASON: usize = 500;

fn parse_board_status(val: &Value) -> Result<Option<BotBoardTaskStatus>> {
    match val {
        Value::Null => Ok(None),
        Value::String(s) => match s.trim() {
            "active" => Ok(Some(BotBoardTaskStatus::Active)),
            "review" => Ok(Some(BotBoardTaskStatus::Review)),
            "blocked" => Ok(Some(BotBoardTaskStatus::Blocked)),
            "done" => Ok(Some(BotBoardTaskStatus::Done)),
            "cancelled" => Ok(Some(BotBoardTaskStatus::Cancelled)),
            _ => Err("invalid board task status".into()),
        },
        _ => Err("invalid board task status: expected string".into()),
    }
}

pub(super) fn parse_board_action(
    ra: &Value,
    room_id: String,
    op: &str,
) -> Result<BotBoardTaskCommand> {
    if !matches!(op, "open" | "update" | "complete" | "cancel" | "show") {
        return Err("unsupported board task action".into());
    }
    let status = match ra.get("status") {
        None => None,
        Some(v) => parse_board_status(v)?,
    };
    Ok(BotBoardTaskCommand {
        room_id,
        action: op.to_owned(),
        task_id: opt_str_field(ra, "task_id")?,
        member_id: opt_str_field(ra, "member_id")?,
        objective: opt_str_field(ra, "objective")?,
        status,
        progress: opt_str_field(ra, "progress")?,
        result: opt_str_field(ra, "result")?,
        note: opt_str_field(ra, "note")?,
        reason: opt_str_field(ra, "reason")?,
    })
}

fn is_terminal_board_status(status: BotBoardTaskStatus) -> bool {
    matches!(
        status,
        BotBoardTaskStatus::Done | BotBoardTaskStatus::Cancelled
    )
}

impl Account {
    pub(super) fn apply_room_board_task(
        &mut self,
        actor: &RoomActor,
        caller: Option<&Caller>,
        cmd: &BotBoardTaskCommand,
    ) -> Result<Vec<BotBoardTask>> {
        let room_id = normalize_room_id(&cmd.room_id)?;
        let action = cmd.action.trim();
        if !matches!(
            action,
            "open" | "update" | "complete" | "cancel" | "show" | "note"
        ) {
            return Err("unsupported board task action".into());
        }
        let room = self
            .rooms
            .get(&room_id)
            .filter(|r| !r.archived)
            .ok_or("unknown room")?
            .clone();

        if action == "show" {
            if !actor.is_user() && !actor.is_main() && !actor.is_room_member(&room) {
                return Err(
                    "Only members of this group or a Main Bot can view group board tasks.".into(),
                );
            }
            let tasks = room.board_tasks.unwrap_or_default();
            if let Some(tid) = cmd
                .task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let item = tasks
                    .into_iter()
                    .find(|t| t.id == tid)
                    .ok_or("unknown board task")?;
                return Ok(vec![item]);
            }
            return Ok(tasks);
        }

        let mut tasks = room.board_tasks.clone().unwrap_or_default();
        let mut note_mention: Option<(String, String)> = None;

        match action {
            "open" => {
                let member_id = match actor {
                    RoomActor::Bot { id: actor_id, .. } => {
                        if !room.members.iter().any(|m| m == actor_id) {
                            return Err(
                                "Only live members of this group can open board tasks.".into()
                            );
                        }
                        if let Some(raw_mid) = cmd.member_id.as_deref() {
                            let mid = normalize_bot_id(raw_mid)?;
                            if mid != *actor_id {
                                return Err(
                                    "Bots can only open board tasks assigned to themselves.".into(),
                                );
                            }
                        }
                        actor_id.clone()
                    }
                    RoomActor::User => {
                        let raw_mid = cmd.member_id.as_deref().ok_or("missing member_id")?;
                        let mid = normalize_bot_id(raw_mid)?;
                        if !room.members.iter().any(|m| m == &mid) || self.active(&mid).is_err() {
                            return Err("unknown room member".into());
                        }
                        mid
                    }
                };
                let raw_obj = cmd.objective.as_deref().ok_or("missing task objective")?;
                let objective = validate_text(raw_obj, "objective", MAX_BOARD_OBJECTIVE, true)?;
                let progress = match cmd.progress.as_deref() {
                    Some(raw) => validate_text(raw, "progress", MAX_BOARD_PROGRESS, false)?,
                    None => String::new(),
                };
                let status = cmd.status.unwrap_or(BotBoardTaskStatus::Active);
                if is_terminal_board_status(status) {
                    return Err("cannot open a board task in a terminal status".into());
                }
                let ts = now();
                tasks.push(BotBoardTask {
                    id: id(),
                    member_id,
                    objective,
                    status,
                    progress,
                    result: String::new(),
                    user_note: None,
                    cancel_reason: None,
                    created_at: ts,
                    updated_at: ts,
                });
            }
            "update" => {
                let task_id = cmd
                    .task_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("missing task_id")?;
                let task = tasks
                    .iter_mut()
                    .find(|t| t.id == task_id)
                    .ok_or("unknown board task")?;
                if let RoomActor::Bot { id: actor_id, .. } = actor {
                    if !room.members.iter().any(|m| m == actor_id) || task.member_id != *actor_id {
                        return Err("Only the task owner can update this board task.".into());
                    }
                }
                if is_terminal_board_status(task.status) {
                    return Err("cannot update a completed or cancelled board task".into());
                }
                if let Some(st) = cmd.status {
                    if is_terminal_board_status(st) {
                        return Err("use complete or cancel to finish a board task".into());
                    }
                }
                let next_objective = match cmd.objective.as_deref() {
                    Some(raw) => Some(validate_text(raw, "objective", MAX_BOARD_OBJECTIVE, true)?),
                    None => None,
                };
                let next_progress = match cmd.progress.as_deref() {
                    Some(raw) => Some(validate_text(raw, "progress", MAX_BOARD_PROGRESS, false)?),
                    None => None,
                };
                let next_result = match cmd.result.as_deref() {
                    Some(raw) => Some(validate_text(raw, "result", MAX_BOARD_RESULT, false)?),
                    None => None,
                };
                if next_objective.is_none()
                    && next_progress.is_none()
                    && next_result.is_none()
                    && cmd.status.is_none()
                {
                    return Err("nothing to update on board task".into());
                }
                if let Some(obj) = next_objective {
                    task.objective = obj;
                }
                if let Some(prog) = next_progress {
                    task.progress = prog;
                }
                if let Some(res) = next_result {
                    task.result = res;
                }
                if let Some(st) = cmd.status {
                    task.status = st;
                }
                task.updated_at = now();
            }
            "complete" => {
                let task_id = cmd
                    .task_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("missing task_id")?;
                let task = tasks
                    .iter_mut()
                    .find(|t| t.id == task_id)
                    .ok_or("unknown board task")?;
                if let RoomActor::Bot { id: actor_id, .. } = actor {
                    if !room.members.iter().any(|m| m == actor_id) || task.member_id != *actor_id {
                        return Err("Only the task owner can complete this board task.".into());
                    }
                }
                if is_terminal_board_status(task.status) {
                    return Err("board task is already finished".into());
                }
                let next_result = match cmd.result.as_deref() {
                    Some(raw) => Some(validate_text(raw, "result", MAX_BOARD_RESULT, true)?),
                    None => None,
                };
                let next_progress = match cmd.progress.as_deref() {
                    Some(raw) => Some(validate_text(raw, "progress", MAX_BOARD_PROGRESS, false)?),
                    None => None,
                };
                if let Some(res) = next_result {
                    task.result = res;
                }
                if let Some(prog) = next_progress {
                    task.progress = prog;
                }
                task.status = BotBoardTaskStatus::Done;
                task.updated_at = now();
            }
            "cancel" => {
                let task_id = cmd
                    .task_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("missing task_id")?;
                let task = tasks
                    .iter_mut()
                    .find(|t| t.id == task_id)
                    .ok_or("unknown board task")?;
                if let RoomActor::Bot { id: actor_id, .. } = actor {
                    let is_owner =
                        room.members.iter().any(|m| m == actor_id) && task.member_id == *actor_id;
                    let can_cancel = is_owner || actor.is_room_admin(&room) || actor.is_main();
                    if !can_cancel {
                        return Err(
                            "Only the task owner, Group Admin, or Main Bot can cancel this board task."
                                .into(),
                        );
                    }
                }
                if is_terminal_board_status(task.status) {
                    return Err("board task is already finished".into());
                }
                let reason = match cmd.reason.as_deref() {
                    Some(raw) => {
                        let cleaned =
                            validate_text(raw, "cancel_reason", MAX_BOARD_CANCEL_REASON, false)?;
                        (!cleaned.is_empty()).then_some(cleaned)
                    }
                    None => None,
                };
                task.status = BotBoardTaskStatus::Cancelled;
                task.cancel_reason = reason;
                task.updated_at = now();
            }
            "note" => {
                if !actor.is_user() {
                    return Err("Only the user can add a user note to a board task.".into());
                }
                let caller = caller.ok_or("missing caller context for user note")?;
                let task_id = cmd
                    .task_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("missing task_id")?;
                let raw_note = cmd.note.as_deref().ok_or("missing note")?;
                let note = validate_text(raw_note, "user_note", MAX_BOARD_USER_NOTE, true)?;
                let task = tasks
                    .iter_mut()
                    .find(|t| t.id == task_id)
                    .ok_or("unknown board task")?;
                let member_id = task.member_id.clone();
                if !room.members.iter().any(|m| m == &member_id)
                    || !self
                        .active(&member_id)
                        .is_ok_and(|b| b.private != Some(true))
                {
                    return Err("task owner is not an active member of this group".into());
                }
                task.user_note = Some(note.clone());
                task.updated_at = now();
                let member_name = self
                    .bots
                    .get(&member_id)
                    .map(|b| b.name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(member_id.as_str());
                let prefix = format!("@{member_name}");
                let mention_text = if note.starts_with(&prefix) {
                    note
                } else {
                    format!("{prefix} {note}")
                };
                note_mention = Some((member_id, mention_text));
                // Ensure the room message is enqueued cleanly with the same caller below.
                let _ = caller;
            }
            _ => return Err("unsupported board task action".into()),
        }

        if let Some(r) = self.rooms.get_mut(&room_id) {
            r.board_tasks = Some(tasks.clone());
            r.version += 1;
        }
        self.tick();

        if let (Some(c), Some((member_id, mention_text))) = (caller, note_mention) {
            let msg = BotMessage {
                message_id: id(),
                conversation_id: format!("room:{room_id}"),
                text: mention_text,
                mentions: Some(vec![member_id.clone()]),
                ..Default::default()
            };
            self.enqueue_room_message(c, &msg, &room_id, &[member_id])?;
        }

        Ok(tasks)
    }
}
