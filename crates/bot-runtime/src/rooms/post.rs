//! `post_to_group` decision action, Private Bot outbound approval gate, and
//! strict in-room `delegate` target checks.
use super::super::*;

impl Account {
    fn accessible_rooms(&self, actor: &BotDefinition) -> Vec<&BotRoom> {
        let is_main = actor.is_main == Some(true);
        let is_private = actor.private == Some(true);
        self.rooms
            .values()
            .filter(|r| !r.archived && (is_main || is_private || r.members.contains(&actor.id)))
            .collect()
    }

    pub(crate) fn restrict_post_to_group(
        &self,
        j: &Job,
        ctx: &mut Value,
        system: &mut String,
        tool: &mut Value,
        direct: bool,
    ) {
        let eligible = matches!(j.phase, Phase::Decide | Phase::Review)
            && j.task.memory_receipt.is_none()
            && j.acp_selection.is_none()
            && !j.check_prior_work()
            && j.depth == 0
            && j.task.control != Some(true)
            && j.task.routine_id.is_none()
            && !j.context.report;
        let rooms = if eligible {
            self.active(&j.task.bot_id)
                .ok()
                .map(|actor| self.accessible_rooms(actor))
                .unwrap_or_default()
        } else {
            vec![]
        };
        let props = &mut tool["parameters"]["properties"];
        if rooms.is_empty() {
            if let Some(actions) = props["action"]["enum"].as_array_mut() {
                actions.retain(|v| v != "post_to_group");
            }
            if let Some(fields) = props.as_object_mut() {
                fields.remove("post_to_group");
            }
            return;
        }
        if let Some(actions) = props["action"]["enum"].as_array_mut() {
            if !actions.iter().any(|v| v == "post_to_group") {
                actions.push(json!("post_to_group"));
            }
        }
        if direct {
            system.push_str(
                "\nUse post_to_group to post a visible notice (0 wakes) or request to a group.",
            );
        }
        if props.get("post_to_group").is_none() {
            let schema = reasoning::contract(false, false)["parameters"]["properties"]
                ["post_to_group"]
                .clone();
            if let Some(fields) = props.as_object_mut() {
                fields.insert("post_to_group".into(), schema);
            }
        }
        ctx["groups"] = json!(rooms
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "name": r.name,
                    "host_id": r.host_id,
                    "members": r.members,
                })
            })
            .collect::<Vec<_>>());
    }

    pub(crate) fn check_room_delegate_target(&self, j: &Job, target: &str) -> Result<()> {
        let Some(room_id) = j.task.conversation_id.strip_prefix("room:") else {
            return Ok(());
        };
        self.ensure_room_not_paused(room_id)?;
        let Some(bot_id) = target.strip_prefix("bot:") else {
            return Ok(());
        };
        let room = self
            .rooms
            .get(room_id)
            .filter(|r| !r.archived)
            .ok_or("unknown room")?;
        if !room.members.iter().any(|m| m == bot_id) {
            return Err(
                "Cannot delegate to a Bot outside this group. Add them to the group first before delegating."
                    .into(),
            );
        }
        Ok(())
    }

    pub(crate) fn post_to_group(&mut self, j: &mut Job, d: &Value) -> Result<()> {
        if !matches!(j.phase, Phase::Decide | Phase::Review)
            || j.task.memory_receipt.is_some()
            || j.acp_selection.is_some()
            || j.depth != 0
            || j.task.control == Some(true)
            || j.task.routine_id.is_some()
            || j.context.report
        {
            return Err("post_to_group is not available in this phase".into());
        }
        let src = match d.get("post_to_group") {
            Some(v) if !v.is_null() => {
                if !v.is_object() {
                    return Err("invalid post_to_group payload".into());
                }
                v
            }
            _ => d,
        };
        let raw_group_id = src
            .get("group_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("missing group_id")?;
        let group_id = raw_group_id
            .strip_prefix("room:")
            .unwrap_or(raw_group_id)
            .trim();
        if group_id.is_empty() {
            return Err("missing group_id".into());
        }
        let group_id = group_id.to_owned();
        let intent = match src["intent"].as_str() {
            Some(i @ ("notice" | "request")) => i.to_owned(),
            _ => return Err("post_to_group requires intent 'notice' or 'request'".into()),
        };
        let src_text = match src.get("text") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.as_str()),
            Some(_) => return Err("invalid post_to_group text".into()),
        };
        let text = src_text
            .or_else(|| d["text"].as_str().filter(|s| !s.trim().is_empty()))
            .ok_or("missing post_to_group text")?
            .to_owned();
        if text.len() > 65536 {
            return Err("post_to_group text too large".into());
        }
        let report_back = match src.get("report_back") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("post_to_group report_back must be a boolean".into()),
        };
        if intent == "notice" && report_back {
            return Err("report_back is only supported for intent 'request'".into());
        }
        let raw_targets: Option<Vec<String>> = match src.get("targets") {
            None | Some(Value::Null) => None,
            Some(Value::Array(arr)) => {
                if intent == "notice" {
                    return Err("targets is only supported for intent 'request'".into());
                }
                if arr.is_empty() {
                    return Err("post_to_group targets must not be empty".into());
                }
                let mut parsed = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item
                        .as_str()
                        .ok_or("post_to_group targets must contain non-empty strings")?;
                    let trimmed = s.trim();
                    let stripped = trimmed.strip_prefix("bot:").unwrap_or(trimmed).trim();
                    if stripped.is_empty() {
                        return Err("post_to_group targets must contain non-empty strings".into());
                    }
                    parsed.push(stripped.to_owned());
                }
                Some(parsed)
            }
            Some(_) => return Err("post_to_group targets must be an array of Bot IDs".into()),
        };

        let actor = self.active(&j.task.bot_id)?.clone();
        let room = self
            .rooms
            .get(&group_id)
            .filter(|r| !r.archived)
            .ok_or("unknown room")?
            .clone();
        let is_main = actor.is_main == Some(true);
        let is_private = actor.private == Some(true);
        if !is_main && !is_private && !room.members.contains(&actor.id) {
            return Err("Only members of this group or a Main Bot can post to it.".into());
        }
        if intent == "request" {
            self.ensure_room_not_paused(&group_id)?;
        }
        let resolved_targets = if intent == "request" {
            self.resolve_post_targets(j, &room, &actor, raw_targets.as_deref())?
        } else {
            vec![]
        };

        let proposal = json!({
            "phase": "post_to_group",
            "group_id": group_id,
            "intent": intent,
            "text": text,
            "targets": resolved_targets,
            "report_back": report_back,
        });
        if j.is_private() {
            let target_label = format!("room:{group_id}");
            let summary = json!({
                "kind": "peer",
                "action": "post_to_group",
                "target": target_label,
                "group_id": group_id,
                "intent": intent,
                "text": text,
                "targets": proposal["targets"],
                "report_back": report_back,
            })
            .to_string();
            j.task.approval_id = Some(id());
            j.task.approval_text = summary.clone();
            j.set(BotState::WaitingApproval, Phase::Idle);
            j.pending_peer = Some(proposal);
            j.task.approval = Some(BotApproval {
                kind: BotApprovalKind::Peer,
                target: target_label,
                tool: Some("post_to_group".into()),
                workspace: None,
                network: None,
                arguments: Some(summary.clone()),
            });
            self.emit(j, BotKind::Approval, &summary);
            self.wake_owner(j, &summary);
            return Ok(());
        }

        self.dispatch_post_to_group(j, &proposal)
    }

    fn resolve_post_targets(
        &self,
        j: &Job,
        room: &BotRoom,
        actor: &BotDefinition,
        raw_targets: Option<&[String]>,
    ) -> Result<Vec<String>> {
        let mut out = Vec::new();
        if let Some(targets) = raw_targets {
            for target_id in targets {
                if !room.members.contains(target_id) {
                    return Err(
                        "Cannot target a Bot outside this group. Add them to the group first."
                            .into(),
                    );
                }
                let member = self.active(target_id)?;
                if member.private == Some(true) {
                    return Err("target unavailable".into());
                }
                if target_id == &actor.id || j.trail.contains(&bot(target_id)) {
                    return Err("target not granted or cycle".into());
                }
                if !out.contains(target_id) {
                    out.push(target_id.clone());
                }
            }
            return Ok(out);
        }
        if room.host_id != actor.id
            && self
                .active(&room.host_id)
                .is_ok_and(|b| b.private != Some(true))
            && !j.trail.contains(&bot(&room.host_id))
        {
            out.push(room.host_id.clone());
            return Ok(out);
        }
        for member_id in self.ordered_active_room_members(room) {
            if member_id != actor.id && !j.trail.contains(&bot(&member_id)) {
                out.push(member_id);
            }
        }
        if out.is_empty() {
            return Err("no eligible group target available".into());
        }
        Ok(out)
    }

    pub(crate) fn dispatch_post_to_group(&mut self, j: &mut Job, proposal: &Value) -> Result<()> {
        let group_id = proposal["group_id"].as_str().ok_or("missing group_id")?;
        let intent = proposal["intent"].as_str().ok_or("missing intent")?;
        let text = proposal["text"].as_str().ok_or("missing text")?;
        let report_back = proposal["report_back"].as_bool().unwrap_or(false);
        let targets: Vec<String> = proposal["targets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let room = self
            .rooms
            .get(group_id)
            .filter(|r| !r.archived)
            .ok_or("unknown room")?
            .clone();
        let conv = format!("room:{group_id}");

        if intent == "notice" {
            let msg_id = id();
            let seq = self.tick();
            self.events.push(BotEnvelope {
                version: VERSION.into(),
                message_id: msg_id.clone(),
                kind: BotKind::Message,
                from: j.task.target.clone(),
                to: "user".into(),
                conversation_id: conv.clone(),
                request_id: j.task.request_id.clone(),
                task_id: msg_id.clone(),
                parent_task_id: None,
                root_task_id: msg_id,
                delegation_id: None,
                reply_to: None,
                payload: BotPayload {
                    text: text.to_owned(),
                    ..Default::default()
                },
                visible: Some(true),
                audience: Some(BotAudience::User),
                room_mode: Some(BotRoomMessageKind::Visible),
                seq,
                created_at: now(),
                ..Default::default()
            });
            j.audit.push(json!({
                "action": "post_to_group",
                "group_id": group_id,
                "intent": "notice",
                "at": now(),
            }));
            j.record(
                context::Kind::Tool,
                None,
                format!("post_to_group(notice) posted to {conv}"),
            );
            j.set(BotState::Reviewing, Phase::Review);
            return Ok(());
        }

        self.ensure_room_not_paused(group_id)?;
        let mut children = Vec::with_capacity(targets.len());
        for member_id in &targets {
            if !room.members.contains(member_id) {
                return Err("target unavailable".into());
            }
            let cfg = self.active(member_id)?.clone();
            let mut child = self.new_job(cfg, j.auth.clone(), conv.clone(), text.to_owned());
            child.room_post_request = true;
            if report_back {
                child.depth = j.depth + 1;
                child.config.max_depth = child.config.max_depth.min(j.config.max_depth);
                child.trail = j.trail.clone();
                child.trail.push(bot(member_id));
                child.task.parent_task_id = Some(j.task.task_id.clone());
                child.task.root_task_id = j.task.root_task_id.clone();
                child.task.request_id = j.task.request_id.clone();
                child.parent_revision = Some(j.context.revision);
            }
            children.push(child);
        }

        for mut child in children {
            let target = child.task.target.clone();
            if report_back {
                let revision = j.context.revision;
                j.reviews.insert(
                    child.task.task_id.clone(),
                    review::Review::new(&child, true, revision),
                );
            }
            self.event(&mut child, BotKind::Delegate, text, &j.task.target, &target);
            if let Some(e) = self.events.last_mut() {
                e.visible = Some(true);
                e.room_mode = Some(BotRoomMessageKind::Call);
            }
            self.save(child);
        }

        j.audit.push(json!({
            "action": "post_to_group",
            "group_id": group_id,
            "intent": "request",
            "report_back": report_back,
            "targets": targets,
            "at": now(),
        }));
        if report_back {
            j.set(BotState::WaitingChildren, Phase::Idle);
        } else {
            j.record(
                context::Kind::Tool,
                None,
                format!("post_to_group(request) dispatched to {conv}"),
            );
            j.set(BotState::Reviewing, Phase::Review);
        }
        Ok(())
    }
}
