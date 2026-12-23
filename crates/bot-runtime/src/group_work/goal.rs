//! Staged Group Goal state machine, strict validation, evidence gates, and past_goals archiving.
use super::*;

pub(super) const MAX_GOAL_TITLE: usize = 120;
pub(super) const MAX_GOAL_OBJECTIVE: usize = 2000;
pub(super) const MAX_GOAL_ACCEPTANCE: usize = 2000;
pub(super) const MAX_GOAL_CONSTRAINT: usize = 500;
pub(super) const MAX_GOAL_CONSTRAINTS: usize = 32;
pub(super) const MAX_GOAL_STAGES: usize = 20;
pub(super) const MAX_GOAL_STAGE_TITLE: usize = 120;
pub(super) const MAX_GOAL_STAGE_TASKS: usize = 32;
pub(super) const MAX_GOAL_TASK_TITLE: usize = 200;
pub(super) const MAX_GOAL_SUMMARY: usize = 2000;
pub(super) const MAX_GOAL_EVIDENCE: usize = 2000;
pub(super) const MAX_GOAL_NOTE: usize = 500;
pub(super) const MAX_PAST_GOALS: usize = 5;

fn parse_constraints(val: &Value) -> Result<Option<Vec<String>>> {
    match val {
        Value::Null => Ok(None),
        Value::Array(arr) => {
            if arr.len() > MAX_GOAL_CONSTRAINTS {
                return Err(format!("constraints exceeds {MAX_GOAL_CONSTRAINTS} items"));
            }
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or("invalid constraints: expected array of strings")?;
                out.push(validate_text(s, "constraint", MAX_GOAL_CONSTRAINT, true)?);
            }
            Ok(Some(out))
        }
        _ => Err("invalid constraints: expected array".into()),
    }
}

fn parse_goal_task_status(val: &Value) -> Result<BotGoalTaskStatus> {
    match val.as_str() {
        Some("pending") => Ok(BotGoalTaskStatus::Pending),
        Some("working") => Ok(BotGoalTaskStatus::Working),
        Some("reported") => Ok(BotGoalTaskStatus::Reported),
        Some("done") => Ok(BotGoalTaskStatus::Done),
        _ => Err("invalid goal task status".into()),
    }
}

fn parse_stages_value(val: &Value) -> Result<Option<Vec<BotGoalStage>>> {
    match val {
        Value::Null => Ok(None),
        Value::Array(arr) => {
            if arr.len() > MAX_GOAL_STAGES {
                return Err(format!("stages exceeds {MAX_GOAL_STAGES} items"));
            }
            let mut stages = Vec::with_capacity(arr.len());
            for item in arr {
                let obj = item.as_object().ok_or("invalid stage: expected object")?;
                let title = obj
                    .get("title")
                    .and_then(Value::as_str)
                    .ok_or("missing or invalid stage title")?;
                let acceptance = match obj.get("acceptance") {
                    None | Some(Value::Null) => "",
                    Some(Value::String(s)) => s.as_str(),
                    Some(_) => return Err("invalid stage acceptance: expected string".into()),
                };
                let tasks = match obj.get("tasks") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(task_arr)) => {
                        if task_arr.len() > MAX_GOAL_STAGE_TASKS {
                            return Err(format!(
                                "stage tasks exceeds {MAX_GOAL_STAGE_TASKS} items"
                            ));
                        }
                        let mut parsed = Vec::with_capacity(task_arr.len());
                        for t in task_arr {
                            let tobj = t.as_object().ok_or("invalid goal task: expected object")?;
                            let tid = match tobj.get("id") {
                                None | Some(Value::Null) => String::new(),
                                Some(Value::String(s)) => s.clone(),
                                Some(_) => return Err("invalid goal task id".into()),
                            };
                            let member_id = tobj
                                .get("member_id")
                                .and_then(Value::as_str)
                                .ok_or("missing or invalid goal task member_id")?;
                            let task_title = tobj
                                .get("title")
                                .and_then(Value::as_str)
                                .ok_or("missing or invalid goal task title")?;
                            let status = match tobj.get("status") {
                                None | Some(Value::Null) => BotGoalTaskStatus::Pending,
                                Some(v) => parse_goal_task_status(v)?,
                            };
                            let report = match tobj.get("report") {
                                None | Some(Value::Null) => None,
                                Some(Value::String(s)) => Some(s.clone()),
                                Some(_) => return Err("invalid goal task report".into()),
                            };
                            parsed.push(BotGoalTask {
                                id: tid,
                                member_id: member_id.to_owned(),
                                title: task_title.to_owned(),
                                status,
                                report,
                            });
                        }
                        parsed
                    }
                    Some(_) => return Err("invalid stage tasks: expected array".into()),
                };
                let evidence = opt_str_field(item, "evidence")?;
                let rework_note = opt_str_field(item, "rework_note")?;
                stages.push(BotGoalStage {
                    title: title.to_owned(),
                    acceptance: acceptance.to_owned(),
                    status: BotGoalStageStatus::Pending,
                    evidence,
                    rework_note,
                    tasks,
                });
            }
            Ok(Some(stages))
        }
        _ => Err("invalid stages: expected array".into()),
    }
}

pub(super) fn parse_goal_action(
    ra: &Value,
    room_id: String,
    op: &str,
) -> Result<BotGroupGoalCommand> {
    if !matches!(
        op,
        "draft"
            | "start"
            | "pass"
            | "complete"
            | "rework"
            | "revise"
            | "pause"
            | "resume"
            | "stop"
            | "cancel"
            | "clear"
            | "show"
    ) {
        return Err("unsupported goal action".into());
    }
    let constraints = match ra.get("constraints") {
        None => None,
        Some(v) => parse_constraints(v)?,
    };
    let stages = match ra.get("stages") {
        None => None,
        Some(v) => parse_stages_value(v)?,
    };
    Ok(BotGroupGoalCommand {
        room_id,
        action: op.to_owned(),
        title: opt_str_field(ra, "title")?,
        objective: opt_str_field(ra, "objective")?,
        acceptance: opt_str_field(ra, "acceptance")?,
        constraints,
        stages,
        summary: opt_str_field(ra, "summary")?,
        evidence: opt_str_field(ra, "evidence")?,
        rework_note: opt_str_field(ra, "rework_note")?,
        reason: opt_str_field(ra, "reason")?,
    })
}

fn validate_constraints_vec(items: &[String]) -> Result<Vec<String>> {
    if items.len() > MAX_GOAL_CONSTRAINTS {
        return Err(format!("constraints exceeds {MAX_GOAL_CONSTRAINTS} items"));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(validate_text(
            item,
            "constraint",
            MAX_GOAL_CONSTRAINT,
            true,
        )?);
    }
    Ok(out)
}

fn validate_stages(
    room: &BotRoom,
    stages: &[BotGoalStage],
    require_acceptance: bool,
) -> Result<Vec<BotGoalStage>> {
    if stages.len() > MAX_GOAL_STAGES {
        return Err(format!("stages exceeds {MAX_GOAL_STAGES} items"));
    }
    let mut out = Vec::with_capacity(stages.len());
    for st in stages {
        let title = validate_text(&st.title, "stage title", MAX_GOAL_STAGE_TITLE, true)?;
        let acceptance = validate_text(
            &st.acceptance,
            "stage acceptance",
            MAX_GOAL_ACCEPTANCE,
            require_acceptance,
        )?;
        if st.tasks.len() > MAX_GOAL_STAGE_TASKS {
            return Err(format!("stage tasks exceeds {MAX_GOAL_STAGE_TASKS} items"));
        }
        let mut tasks = Vec::with_capacity(st.tasks.len());
        for t in &st.tasks {
            let member_id = normalize_bot_id(&t.member_id)?;
            if !room.members.iter().any(|m| m == &member_id) {
                return Err("goal task member_id must belong to this group".into());
            }
            let tid = if t.id.trim().is_empty() {
                id()
            } else {
                validate_text(&t.id, "goal task id", 128, true)?
            };
            let task_title = validate_text(&t.title, "goal task title", MAX_GOAL_TASK_TITLE, true)?;
            let report = match t.report.as_deref() {
                Some(raw) => {
                    let s = validate_text(raw, "goal task report", MAX_GOAL_SUMMARY, false)?;
                    (!s.is_empty()).then_some(s)
                }
                None => None,
            };
            tasks.push(BotGoalTask {
                id: tid,
                member_id,
                title: task_title,
                status: t.status,
                report,
            });
        }
        let evidence = match st.evidence.as_deref() {
            Some(raw) => Some(validate_text(
                raw,
                "stage evidence",
                MAX_GOAL_EVIDENCE,
                true,
            )?),
            None => None,
        };
        let rework_note = match st.rework_note.as_deref() {
            Some(raw) => {
                let cleaned = validate_text(raw, "rework_note", MAX_GOAL_NOTE, false)?;
                (!cleaned.is_empty()).then_some(cleaned)
            }
            None => None,
        };
        out.push(BotGoalStage {
            title,
            acceptance,
            status: st.status,
            evidence,
            rework_note,
            tasks,
        });
    }
    Ok(out)
}

fn archive_past_goal(room: &mut BotRoom, goal: BotGroupGoal) {
    let past = room.past_goals.get_or_insert_with(Vec::new);
    if let Some(existing) = past.iter_mut().find(|g| g.id == goal.id) {
        *existing = goal;
    } else {
        past.push(goal);
    }
    if past.len() > MAX_PAST_GOALS {
        let drop_count = past.len() - MAX_PAST_GOALS;
        past.drain(..drop_count);
    }
}

impl Account {
    pub(super) fn apply_room_goal(
        &mut self,
        actor: &RoomActor,
        current_job: Option<&Job>,
        caller: Option<&Caller>,
        cmd: &BotGroupGoalCommand,
    ) -> Result<Option<BotGroupGoal>> {
        let room_id = normalize_room_id(&cmd.room_id)?;
        let action = cmd.action.trim();
        if !matches!(
            action,
            "draft"
                | "start"
                | "pass"
                | "complete"
                | "rework"
                | "revise"
                | "pause"
                | "resume"
                | "stop"
                | "cancel"
                | "clear"
                | "show"
        ) {
            return Err("unsupported goal action".into());
        }
        let room = self
            .rooms
            .get(&room_id)
            .filter(|r| !r.archived)
            .ok_or("unknown room")?
            .clone();

        if action == "show" {
            if !actor.is_user() && !actor.is_main() && !actor.is_room_member(&room) {
                return Err("Only members of this group or a Main Bot can view the goal.".into());
            }
            return Ok(room.goal);
        }

        // Mutation role & active-admin enforcement.
        if !actor.is_user() && !actor.is_main() && !actor.is_room_admin(&room) {
            return Err("Only the Group Admin or a Main Bot can modify the group goal.".into());
        }
        let requires_active_admin =
            !actor.is_user() || !matches!(action, "stop" | "cancel" | "pause" | "clear");
        if requires_active_admin && !self.room_has_active_admin(&room) {
            return Err("Group goal requires an active Group Admin.".into());
        }

        let mut updated_room = room;
        let mut notify_finished: Option<BotGroupGoal> = None;
        let ts = now();

        match action {
            "draft" => {
                if let Some(prev) = updated_room.goal.as_ref() {
                    if matches!(prev.status, BotGoalStatus::Active | BotGoalStatus::Paused) {
                        return Err(
                            "A group goal is already active or paused. Stop and clear it before drafting a new goal."
                                .into(),
                        );
                    }
                }
                let editing_draft = updated_room
                    .goal
                    .as_ref()
                    .filter(|g| g.status == BotGoalStatus::Drafting)
                    .cloned();
                let mut goal = if let Some(prev) = editing_draft {
                    prev
                } else {
                    if let Some(prev_term) = updated_room.goal.take().filter(|g| {
                        matches!(g.status, BotGoalStatus::Complete | BotGoalStatus::Stopped)
                    }) {
                        archive_past_goal(&mut updated_room, prev_term);
                    }
                    let raw_title = cmd.title.as_deref().ok_or("missing goal title")?;
                    let title = validate_text(raw_title, "title", MAX_GOAL_TITLE, true)?;
                    BotGroupGoal {
                        id: id(),
                        title,
                        objective: String::new(),
                        acceptance: String::new(),
                        constraints: Vec::new(),
                        status: BotGoalStatus::Drafting,
                        waiting_user: false,
                        current_stage: 0,
                        stages: Vec::new(),
                        summary: None,
                        evidence: None,
                        origin_bot_id: actor.bot_id().map(str::to_owned),
                        created_at: ts,
                        updated_at: ts,
                    }
                };
                if let Some(raw_title) = cmd.title.as_deref() {
                    goal.title = validate_text(raw_title, "title", MAX_GOAL_TITLE, true)?;
                }
                if let Some(raw_obj) = cmd.objective.as_deref() {
                    goal.objective =
                        validate_text(raw_obj, "objective", MAX_GOAL_OBJECTIVE, false)?;
                }
                if let Some(raw_acc) = cmd.acceptance.as_deref() {
                    goal.acceptance =
                        validate_text(raw_acc, "acceptance", MAX_GOAL_ACCEPTANCE, false)?;
                }
                if let Some(ref items) = cmd.constraints {
                    goal.constraints = validate_constraints_vec(items)?;
                }
                if let Some(ref st) = cmd.stages {
                    let mut validated = validate_stages(&updated_room, st, false)?;
                    for stage in &mut validated {
                        stage.status = BotGoalStageStatus::Pending;
                        stage.evidence = None;
                        stage.rework_note = None;
                    }
                    goal.stages = validated;
                }
                goal.status = BotGoalStatus::Drafting;
                goal.waiting_user = false;
                goal.current_stage = 0;
                goal.updated_at = ts;
                updated_room.goal = Some(goal);
            }
            "start" => {
                let mut goal = updated_room
                    .goal
                    .clone()
                    .filter(|g| g.status == BotGoalStatus::Drafting)
                    .ok_or("Draft a group goal before starting it.")?;
                if let Some(raw_title) = cmd.title.as_deref() {
                    goal.title = validate_text(raw_title, "title", MAX_GOAL_TITLE, true)?;
                }
                if let Some(raw_obj) = cmd.objective.as_deref() {
                    goal.objective =
                        validate_text(raw_obj, "objective", MAX_GOAL_OBJECTIVE, false)?;
                }
                if let Some(raw_acc) = cmd.acceptance.as_deref() {
                    goal.acceptance =
                        validate_text(raw_acc, "acceptance", MAX_GOAL_ACCEPTANCE, true)?;
                }
                if goal.acceptance.trim().is_empty() {
                    return Err("missing goal acceptance criteria".into());
                }
                if let Some(ref items) = cmd.constraints {
                    goal.constraints = validate_constraints_vec(items)?;
                }
                if let Some(ref st) = cmd.stages {
                    goal.stages = validate_stages(&updated_room, st, true)?;
                } else {
                    goal.stages = validate_stages(&updated_room, &goal.stages, true)?;
                }
                if goal.stages.is_empty() {
                    return Err("Group goal requires at least one stage to start.".into());
                }
                for (idx, stage) in goal.stages.iter_mut().enumerate() {
                    stage.status = if idx == 0 {
                        BotGoalStageStatus::Active
                    } else {
                        BotGoalStageStatus::Pending
                    };
                    stage.evidence = None;
                    stage.rework_note = None;
                }
                goal.status = BotGoalStatus::Active;
                goal.waiting_user = false;
                goal.current_stage = 0;
                goal.summary = None;
                goal.evidence = None;
                goal.updated_at = ts;
                updated_room.goal = Some(goal);
            }
            "pass" => {
                let mut goal = updated_room
                    .goal
                    .clone()
                    .filter(|g| g.status == BotGoalStatus::Active)
                    .ok_or("No active group goal to pass.")?;
                let raw_ev = cmd
                    .evidence
                    .as_deref()
                    .ok_or("Evidence is required to pass a goal stage.")?;
                let evidence = validate_text(raw_ev, "evidence", MAX_GOAL_EVIDENCE, true)?;
                let idx = goal.current_stage as usize;
                if idx >= goal.stages.len() {
                    return Err("invalid current stage".into());
                }
                if goal.stages[idx].status == BotGoalStageStatus::Passed {
                    return Err(
                        "Current stage is already passed. Call complete with summary and evidence to finish the goal."
                            .into(),
                    );
                }
                goal.stages[idx].status = BotGoalStageStatus::Passed;
                goal.stages[idx].evidence = Some(evidence);
                goal.stages[idx].rework_note = None;
                if idx + 1 < goal.stages.len() {
                    goal.current_stage = (idx + 1) as u32;
                    goal.stages[idx + 1].status = BotGoalStageStatus::Active;
                }
                goal.waiting_user = false;
                goal.updated_at = ts;
                updated_room.goal = Some(goal);
            }
            "complete" => {
                let mut goal = updated_room
                    .goal
                    .clone()
                    .filter(|g| g.status == BotGoalStatus::Active)
                    .ok_or("No active group goal to complete.")?;
                let raw_ev = cmd
                    .evidence
                    .as_deref()
                    .ok_or("Evidence is required to complete a group goal.")?;
                let evidence = validate_text(raw_ev, "evidence", MAX_GOAL_EVIDENCE, true)?;
                let summary = match cmd.summary.as_deref() {
                    Some(raw) => validate_text(raw, "summary", MAX_GOAL_SUMMARY, true)?,
                    None => evidence.clone(),
                };
                if goal.stages.is_empty() {
                    return Err("invalid goal stages".into());
                }
                let last = goal.stages.len() - 1;
                let cur = goal.current_stage as usize;
                if cur < last
                    || goal.stages[..last]
                        .iter()
                        .any(|st| st.status != BotGoalStageStatus::Passed)
                {
                    return Err("Complete all preceding stages before completing the goal.".into());
                }
                if goal.stages[last].status != BotGoalStageStatus::Passed {
                    goal.stages[last].status = BotGoalStageStatus::Passed;
                    goal.stages[last].evidence = Some(evidence.clone());
                    goal.stages[last].rework_note = None;
                }
                goal.current_stage = last as u32;
                goal.status = BotGoalStatus::Complete;
                goal.waiting_user = false;
                goal.summary = Some(summary);
                goal.evidence = Some(evidence);
                goal.updated_at = ts;
                archive_past_goal(&mut updated_room, goal.clone());
                notify_finished = Some(goal.clone());
                updated_room.goal = Some(goal);
            }
            "rework" => {
                let mut goal = updated_room
                    .goal
                    .clone()
                    .filter(|g| g.status == BotGoalStatus::Active)
                    .ok_or("No active group goal to rework.")?;
                let raw_note = cmd.rework_note.as_deref().ok_or("missing rework_note")?;
                let note = validate_text(raw_note, "rework_note", MAX_GOAL_NOTE, true)?;
                let idx = goal.current_stage as usize;
                if idx >= goal.stages.len() {
                    return Err("invalid current stage".into());
                }
                goal.stages[idx].status = BotGoalStageStatus::Active;
                goal.stages[idx].rework_note = Some(note);
                goal.stages[idx].evidence = None;
                goal.waiting_user = false;
                goal.updated_at = ts;
                updated_room.goal = Some(goal);
            }
            "revise" => {
                let mut goal = updated_room
                    .goal
                    .clone()
                    .filter(|g| {
                        matches!(
                            g.status,
                            BotGoalStatus::Drafting | BotGoalStatus::Active | BotGoalStatus::Paused
                        )
                    })
                    .ok_or("No editable group goal to revise.")?;
                let mut changed = false;
                if let Some(raw_title) = cmd.title.as_deref() {
                    goal.title = validate_text(raw_title, "title", MAX_GOAL_TITLE, true)?;
                    changed = true;
                }
                if let Some(raw_obj) = cmd.objective.as_deref() {
                    goal.objective =
                        validate_text(raw_obj, "objective", MAX_GOAL_OBJECTIVE, false)?;
                    changed = true;
                }
                if let Some(raw_acc) = cmd.acceptance.as_deref() {
                    goal.acceptance = validate_text(
                        raw_acc,
                        "acceptance",
                        MAX_GOAL_ACCEPTANCE,
                        goal.status != BotGoalStatus::Drafting,
                    )?;
                    changed = true;
                }
                if let Some(ref items) = cmd.constraints {
                    goal.constraints = validate_constraints_vec(items)?;
                    changed = true;
                }
                if let Some(ref st) = cmd.stages {
                    let require_acc = goal.status != BotGoalStatus::Drafting;
                    let mut validated = validate_stages(&updated_room, st, require_acc)?;
                    if require_acc {
                        let cur = goal.current_stage as usize;
                        if validated.len() <= cur {
                            return Err(
                                "revised stages cannot drop already-active or passed stages".into(),
                            );
                        }
                        for (idx, stage) in validated.iter_mut().enumerate() {
                            if idx < cur {
                                stage.status = BotGoalStageStatus::Passed;
                                if stage.evidence.is_none() {
                                    stage.evidence =
                                        goal.stages.get(idx).and_then(|old| old.evidence.clone());
                                }
                                stage.rework_note = None;
                            } else if idx == cur {
                                stage.status = BotGoalStageStatus::Active;
                                stage.evidence = None;
                                if st[idx].rework_note.is_none() {
                                    stage.rework_note = goal
                                        .stages
                                        .get(idx)
                                        .and_then(|old| old.rework_note.clone());
                                }
                            } else {
                                stage.status = BotGoalStageStatus::Pending;
                                stage.evidence = None;
                                stage.rework_note = None;
                            }
                        }
                    } else {
                        for stage in &mut validated {
                            stage.status = BotGoalStageStatus::Pending;
                            stage.evidence = None;
                            stage.rework_note = None;
                        }
                    }
                    goal.stages = validated;
                    changed = true;
                }
                if !changed {
                    return Err("nothing to revise on group goal".into());
                }
                goal.waiting_user = false;
                goal.updated_at = ts;
                updated_room.goal = Some(goal);
            }
            "pause" => {
                let mut goal = updated_room
                    .goal
                    .clone()
                    .filter(|g| g.status == BotGoalStatus::Active)
                    .ok_or("Only an active group goal can be paused.")?;
                goal.status = BotGoalStatus::Paused;
                goal.waiting_user = false;
                goal.updated_at = ts;
                updated_room.goal = Some(goal);
            }
            "resume" => {
                let mut goal = updated_room
                    .goal
                    .clone()
                    .filter(|g| g.status == BotGoalStatus::Paused)
                    .ok_or("Only a paused group goal can be resumed.")?;
                goal.status = BotGoalStatus::Active;
                goal.waiting_user = false;
                goal.updated_at = ts;
                updated_room.goal = Some(goal);
            }
            "stop" | "cancel" => {
                let allowed_draft_only = action == "cancel";
                let mut goal = updated_room
                    .goal
                    .clone()
                    .filter(|g| {
                        if allowed_draft_only {
                            g.status == BotGoalStatus::Drafting
                        } else {
                            matches!(
                                g.status,
                                BotGoalStatus::Drafting
                                    | BotGoalStatus::Active
                                    | BotGoalStatus::Paused
                            )
                        }
                    })
                    .ok_or("No active, paused, or drafting group goal to stop.")?;
                if let Some(raw_reason) = cmd.reason.as_deref() {
                    let cleaned = validate_text(raw_reason, "reason", MAX_GOAL_NOTE, false)?;
                    if !cleaned.is_empty() {
                        goal.summary = Some(cleaned);
                    }
                }
                goal.status = BotGoalStatus::Stopped;
                goal.waiting_user = false;
                goal.updated_at = ts;
                archive_past_goal(&mut updated_room, goal.clone());
                notify_finished = Some(goal.clone());
                updated_room.goal = Some(goal);
            }
            "clear" => {
                let prev = updated_room
                    .goal
                    .clone()
                    .filter(|g| {
                        matches!(g.status, BotGoalStatus::Complete | BotGoalStatus::Stopped)
                    })
                    .ok_or("Only a completed or stopped group goal can be cleared.")?;
                archive_past_goal(&mut updated_room, prev);
                updated_room.goal = None;
            }
            _ => return Err("unsupported goal action".into()),
        }

        updated_room.version += 1;
        let result = updated_room.goal.clone();
        self.rooms.insert(room_id.clone(), updated_room);
        self.room_goal_stagnant.remove(&room_id);
        self.room_goal_review.remove(&room_id);
        self.tick();

        if matches!(action, "start" | "pause" | "stop" | "cancel" | "clear") {
            let conv = format!("room:{room_id}");
            let current_id = current_job.map(|j| j.task.task_id.as_str());
            let stale_checks: Vec<String> = self
                .jobs
                .values()
                .filter(|other| {
                    other.room_goal_check
                        && other.task.conversation_id == conv
                        && Some(other.task.task_id.as_str()) != current_id
                        && !other.task.state.terminal()
                })
                .map(|other| other.task.task_id.clone())
                .collect();
            for tid in stale_checks {
                self.cancel(&tid);
            }
        } else if actor.is_user() && action == "draft" {
            if let Some(c) = caller {
                self.enqueue_room_goal_draft_plan(&room_id, c.auth.clone());
            }
        } else if actor.is_user() && action == "resume" {
            if let Some(c) = caller {
                self.enqueue_room_goal_check(&room_id, c.auth.clone());
            }
        }

        if let Some(finished_goal) = notify_finished {
            self.notify_main_bot_goal_finished(&room_id, &finished_goal, current_job);
        }

        Ok(result)
    }
}
