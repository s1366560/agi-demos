use super::*;
use sha2::{Digest, Sha256};
use std::path::{Component, Path};

fn check(ok: bool, msg: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(msg.into())
    }
}
fn limit(n: u32, default: u32, min: u32, max: u32) -> u32 {
    if n == 0 {
        default
    } else {
        n.clamp(min, max)
    }
}
impl Runtime {
    pub async fn define(&self, key: &Owner, b: BotDefinition) -> Result<BotDefinition> {
        self.define_bound(key, b, BTreeMap::new()).await
    }

    pub async fn define_bound(
        &self,
        key: &Owner,
        b: BotDefinition,
        bindings: BTreeMap<String, String>,
    ) -> Result<BotDefinition> {
        self.define_for(
            &Caller {
                owner: key.clone(),
                auth: Value::Null,
            },
            b,
            bindings,
        )
        .await
    }

    pub async fn define_for(
        &self,
        caller: &Caller,
        b: BotDefinition,
        bindings: BTreeMap<String, String>,
    ) -> Result<BotDefinition> {
        self.define_checked(caller, b, Some(bindings), false).await
    }

    /// Save a user request with bindings obtained from the live tool provider.
    pub async fn save_definition(
        &self,
        caller: &Caller,
        b: BotDefinition,
        confirm_auto: bool,
    ) -> Result<BotDefinition> {
        self.define_checked(caller, b, None, confirm_auto).await
    }

    async fn define_checked(
        &self,
        caller: &Caller,
        mut b: BotDefinition,
        supplied: Option<BTreeMap<String, String>>,
        confirm_auto: bool,
    ) -> Result<BotDefinition> {
        let key = &caller.owner;
        b.name = b.name.trim().into();
        check(!b.name.is_empty() && b.name.len() <= 256, "invalid name")?;
        let workspace = Path::new(&b.workspace);
        check(
            !b.workspace.contains('\0')
                && workspace.components().all(|part| match part {
                    Component::Normal(_) | Component::CurDir => true,
                    Component::ParentDir => false,
                    Component::RootDir | Component::Prefix(_) => {
                        workspace.is_absolute() && workspace.parent().is_some()
                    }
                }),
            "invalid workspace",
        )?;
        let bindings = self
            .prepare_grants(caller, &mut b, supplied, confirm_auto)
            .await?;
        let mut targets = std::collections::BTreeSet::new();
        for grant in b.acp_grants.iter().flatten() {
            check(
                grant.transport == "docker_stdio"
                    && b.targets.contains(&grant.target)
                    && grant.target.starts_with("acp:")
                    && !grant.binding.is_empty()
                    && targets.insert(&grant.target)
                    && matches!(grant.workspace.as_str(), "none" | "read" | "changes")
                    && (grant.workspace == "none"
                        || !b.workspace.is_empty() && b.tools.iter().any(|n| n == "read"))
                    && (grant.workspace != "changes" || b.tools.iter().any(|n| n == "write")),
                "invalid ACP workspace grant",
            )?;
        }
        b.concurrency = limit(b.concurrency, 3, 1, 8);
        b.max_depth = limit(b.max_depth, 3, 1, 6);
        // Retain the wire fields for old clients. A request can span many
        // model windows and long waits without a cumulative quota.
        b.timeout_seconds = 0;
        b.context_tokens = limit(b.context_tokens, 16000, 1024, 128000);
        b.token_budget = 0;
        let (candidate_canon, resolved_ws) = self
            .resolve_account_workspaces(
                Some(caller),
                key,
                &b.workspace,
                b.private == Some(true),
                b.archived,
                (!b.id.is_empty()).then_some(b.id.as_str()),
            )
            .await?;
        let result = self
            .store
            .update(key, |a| {
                let mut b = b.clone();
                let old = if b.id.is_empty() {
                    b.id = id();
                    b.version = 0;
                    None
                } else {
                    let prev = a.bots.get(&b.id).ok_or("unknown bot")?.clone();
                    check(prev.version == b.version, "version conflict")?;
                    Some(prev)
                };
                a.validate_bot_identity(&mut b, old.as_ref())?;
                a.validate_private_bot(&mut b, old.as_ref())?;
                a.check_bot_workspace_isolation(&b, &candidate_canon, &resolved_ws)?;
                a.sync_model_blocked_on_save(&mut b, old.as_ref());
                if let Some(prev) = &old {
                    if b.part_cutoff.is_none() {
                        b.part_cutoff = prev.part_cutoff;
                    }
                }
                let moved = old
                    .as_ref()
                    .is_some_and(|prev| prev.workspace != b.workspace);
                let pinned = a.approvals.entry(b.id.clone()).or_default();
                pinned.retain(|tool, _| {
                    b.preapproved.contains(tool) && (!moved || tool.starts_with("mcp__"))
                });
                pinned.extend(bindings.clone());
                b.version += 1;
                let revoked = b.disabled || b.archived;
                a.sync_definition_memory(&mut b)?;
                a.sync_private_archive(&b, old.as_ref(), &candidate_canon);
                a.bots.insert(b.id.clone(), b.clone());
                a.clean_sections();
                let saved = a.bots[&b.id].clone();
                a.tick();
                if revoked {
                    let ids = a
                        .jobs
                        .iter()
                        .filter(|(_, j)| j.task.bot_id == saved.id && !j.task.state.terminal())
                        .map(|(k, _)| k.clone())
                        .collect::<Vec<_>>();
                    for task in ids {
                        a.cancel(&task)
                    }
                }
                a.cancel_revoked();
                if saved.version == 1 && !revoked && saved.introduce == Some(true) {
                    a.queue_introduction(&saved, caller);
                }
                Ok(saved)
            })
            .await?;
        self.notify.notify_one();
        Ok(result)
    }

    pub async fn batch_update_models(
        &self,
        caller: &Caller,
        req: BotBatchModelRequest,
    ) -> Result<BotBatchModelResult> {
        check(
            !req.bot_ids.is_empty() && req.bot_ids.len() <= 256,
            "invalid bot_ids",
        )?;
        let provider = req.provider.trim().to_owned();
        let model = req.model.trim().to_owned();
        let reasoning = req.reasoning.as_deref().map(|s| s.trim().to_owned());
        check(
            provider.len() <= 128
                && model.len() <= 256
                && reasoning.as_deref().is_none_or(|r| r.len() <= 64),
            "invalid model selection",
        )?;

        let (result, changed_rev) = self
            .store
            .update(&caller.owner, |a| {
                let mut seen = std::collections::BTreeSet::new();
                let mut updated = 0u32;
                let mut failed = 0u32;
                let mut results = Vec::with_capacity(req.bot_ids.len());
                for raw_id in &req.bot_ids {
                    let bot_id = raw_id.trim();
                    if bot_id.is_empty() {
                        failed += 1;
                        results.push(BotBatchModelItemResult {
                            bot_id: raw_id.clone(),
                            ok: false,
                            error: Some("invalid bot_id".into()),
                        });
                        continue;
                    }
                    if !seen.insert(bot_id.to_owned()) {
                        failed += 1;
                        results.push(BotBatchModelItemResult {
                            bot_id: bot_id.to_owned(),
                            ok: false,
                            error: Some("duplicate bot_id".into()),
                        });
                        continue;
                    }
                    match a.bots.get_mut(bot_id) {
                        None => {
                            failed += 1;
                            results.push(BotBatchModelItemResult {
                                bot_id: bot_id.to_owned(),
                                ok: false,
                                error: Some("unknown bot".into()),
                            });
                        }
                        Some(bot_def) if bot_def.archived => {
                            failed += 1;
                            results.push(BotBatchModelItemResult {
                                bot_id: bot_id.to_owned(),
                                ok: false,
                                error: Some("archived bot".into()),
                            });
                        }
                        Some(bot_def) if bot_def.disabled => {
                            failed += 1;
                            results.push(BotBatchModelItemResult {
                                bot_id: bot_id.to_owned(),
                                ok: false,
                                error: Some("disabled bot".into()),
                            });
                        }
                        Some(bot_def) => {
                            bot_def.provider = provider.clone();
                            bot_def.model = model.clone();
                            if let Some(ref r) = reasoning {
                                bot_def.reasoning = r.clone();
                            }
                            bot_def.model_blocked = None;
                            bot_def.version += 1;
                            updated += 1;
                            results.push(BotBatchModelItemResult {
                                bot_id: bot_id.to_owned(),
                                ok: true,
                                error: None,
                            });
                        }
                    }
                }
                let rev = (updated > 0).then(|| a.tick());
                Ok((
                    BotBatchModelResult {
                        updated,
                        failed,
                        results,
                    },
                    rev,
                ))
            })
            .await?;

        if let Some(rev) = changed_rev {
            self.notify.notify_one();
            self.ports.changed(caller, rev).await;
        }
        Ok(result)
    }
    pub async fn room(&self, key: &Owner, r: BotRoom) -> Result<BotRoom> {
        self.save_room(
            &Caller {
                owner: key.clone(),
                auth: Value::Null,
            },
            r,
            false,
        )
        .await
    }
    pub async fn save_room(
        &self,
        caller: &Caller,
        r: BotRoom,
        confirm_auto: bool,
    ) -> Result<BotRoom> {
        let key = &caller.owner;
        let prep = self.prepare_room_save(caller, r, confirm_auto).await?;
        let saved = self
            .store
            .update(key, |a| {
                let mut r = prep.room.clone();
                let old = if r.id.is_empty() {
                    r.id = id();
                    r.version = 0;
                    None
                } else {
                    let prev = a.rooms.get(&r.id).ok_or("unknown room")?.clone();
                    check(prev.version == r.version, "version conflict")?;
                    Some(prev)
                };
                let clearing_pause = r.idle_paused == Some(false);
                if let Some(prev) = &old {
                    if r.todos.is_none() {
                        r.todos.clone_from(&prev.todos);
                    }
                    if r.board_tasks.is_none() {
                        r.board_tasks.clone_from(&prev.board_tasks);
                    }
                    if r.goal.is_none() {
                        r.goal.clone_from(&prev.goal);
                    }
                    if r.past_goals.is_none() {
                        r.past_goals.clone_from(&prev.past_goals);
                    }
                    if r.idle_paused.is_none() {
                        r.idle_paused = prev.idle_paused;
                        r.idle_pause_reason.clone_from(&prev.idle_pause_reason);
                    }
                    if r.part_cutoffs.is_none() {
                        r.part_cutoffs.clone_from(&prev.part_cutoffs);
                    }
                }
                if clearing_pause {
                    r.idle_paused = None;
                    r.idle_pause_reason = None;
                }
                check(
                    !r.name.trim().is_empty()
                        && r.members.contains(&r.host_id)
                        && r.members.len() <= 32,
                    "invalid room",
                )?;
                for member in &r.members {
                    a.active(member)?;
                }
                a.validate_room_members_privacy(&r)?;
                a.check_room_workspace_isolation(&r, &prep.candidate_canon, &prep.resolved_ws)?;
                let old_members = old.map(|prev| prev.members).unwrap_or_default();
                r.version += 1;
                let room_id = r.id.clone();
                let new_members = r.members.clone();
                if clearing_pause {
                    a.room_stagnation.remove(&room_id);
                }
                if prep.clear_approvals {
                    a.room_approvals.remove(&room_id);
                } else if let Some(pins) = &prep.pinned_approvals {
                    a.room_approvals.insert(room_id.clone(), pins.clone());
                }
                a.rooms.insert(room_id.clone(), r);
                a.clean_sections();
                let saved = a.rooms[&room_id].clone();
                a.tick();
                a.cancel_removed_room_members(&room_id, &old_members, &new_members);
                a.cancel_revoked();
                if clearing_pause {
                    a.enqueue_room_goal_check(&room_id, caller.auth.clone());
                } else if saved.idle_paused == Some(true) {
                    a.cancel_stale_room_goal_checks(&room_id, None, true);
                }
                Ok(saved)
            })
            .await?;
        self.notify.notify_one();
        Ok(saved)
    }
    pub async fn send(&self, c: &Caller, m: BotMessage) -> Result<BotReceipt> {
        check(
            !m.message_id.is_empty()
                && m.message_id.len() <= 128
                && !m.text.trim().is_empty()
                && m.text.len() <= 65536,
            "invalid message",
        )?;
        // Preserve the original wire digest. A replay is resolved by the
        // receipt first, even if the current package no longer accepts it.
        let route = self.ports.route(c, &m.conversation_id).await;
        let once = self.prepare_once(c, &m).await;
        let digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&m).map_err(|_| "invalid message")?)
        );
        let receipt = self
            .store
            .update_for(&c.owner, Some(&m.message_id), m.reply_to.as_deref(), |a| {
                if let Some((hash, r)) = a.receipts.get(&m.message_id) {
                    check(hash == &digest, "message id conflict")?;
                    return Ok(r.clone());
                }
                check(
                    !a.events.iter().any(|e| e.message_id == m.message_id),
                    "message id conflict",
                )?;
                let (kind, target) = route.as_ref().map_err(Clone::clone)?;
                check(
                    !target.is_empty() && format!("{kind}:{target}") == m.conversation_id,
                    "invalid conversation",
                )?;
                let mentions = m.mentions.clone().unwrap_or_default();
                if kind == "room" {
                    check(m.remember.is_none(), "invalid private memory excerpt")?;
                    check(m.acp_selection.is_none(), "ACP requires a private Bot")?;
                    check(
                        once.as_ref().map_err(Clone::clone)?.is_none(),
                        "Select a folder for a new private request",
                    )?;
                    let r = a
                        .rooms
                        .get(target)
                        .filter(|r| !r.archived)
                        .ok_or("unknown room")?;
                    let members = r.members.clone();
                    check(
                        mentions.iter().all(|id| {
                            a.active(id).is_ok_and(|other| other.private != Some(true))
                                && members.contains(id)
                        }),
                        "recipient not granted",
                    )?;
                    let receipt = a.enqueue_room_message(c, &m, target, &mentions)?;
                    a.receipts
                        .insert(m.message_id.clone(), (digest.clone(), receipt.clone()));
                    return Ok(receipt);
                }
                check(kind == "bot", "invalid conversation")?;
                let owner = target.as_str();
                let mut config = a.active(owner)?.clone();
                // A signed ACP file selection is scoped to the explicit
                // endpoint preview. Never inflate it into an autonomous run.
                if m.acp_selection.is_some() {
                    config.autonomous = Some(false);
                }
                // Replay accepted legacy messages above, but never mix a new
                // private grant with a route to another task or participant.
                check(
                    m.remember.is_none() || (m.reply_to.is_none() && mentions.is_empty()),
                    "invalid private memory excerpt",
                )?;
                check(
                    mentions.iter().all(|id| {
                        a.active(id)
                            .is_ok_and(|other| other.private != Some(true) || id == owner)
                            && id != owner
                            && (config.autonomous == Some(true)
                                || config.targets.contains(&bot(id)))
                    }),
                    "recipient not granted",
                )?;
                let mut followup = false;
                let mut job = if let Some(ref task) = m.reply_to {
                    let old = a.jobs.remove(task).ok_or("unknown task")?;
                    check(
                        old.task.conversation_id == m.conversation_id,
                        "wrong conversation",
                    )?;
                    if old.task.state.terminal() {
                        let mut next = a.new_job(
                            config,
                            c.auth.clone(),
                            m.conversation_id.clone(),
                            m.text.clone(),
                        );
                        // history_context reads the related event through the scoped journal.
                        // Never copy a stale Bot result into the new task's requirements.
                        next.task.related_task_id = Some(task.clone());
                        a.jobs.insert(task.clone(), old);
                        next
                    } else {
                        check(a.valid(&old), "target grant changed")?;
                        followup = true;
                        old
                    }
                } else {
                    a.new_job(
                        config,
                        c.auth.clone(),
                        m.conversation_id.clone(),
                        m.text.clone(),
                    )
                };
                job.restrict_acp(&m)?;
                a.authorize_memory(&mut job, &m)?;
                if let Some(grant) = once.as_ref().map_err(Clone::clone)?.as_ref() {
                    a.check_once_workspace_isolation(
                        &job,
                        &grant.canonical_root,
                        &grant.resolved_protected,
                    )?;
                    job.apply_once(Some(grant))?;
                }
                if !followup {
                    job.context.origin = Some(m.message_id.clone());
                }
                job.mentions.extend(mentions.clone());
                let recipient = job.task.target.clone();
                a.event(&mut job, BotKind::Message, &m.text, "user", &recipient);
                if let Some(e) = a.events.last_mut() {
                    e.message_id = m.message_id.clone();
                    if followup {
                        e.requirements_revision = Some(job.context.revision.saturating_add(1));
                    }
                }
                job.last_message_id = Some(m.message_id.clone());
                if followup {
                    // Any response to an update must sort after that message.
                    a.append_from(&mut job, &m.text, Some(m.message_id.clone()))?;
                }
                let receipt = BotReceipt {
                    message_id: m.message_id.clone(),
                    request_id: job.task.request_id.clone(),
                    task_id: job.task.task_id.clone(),
                };
                if !followup && job.task.state == BotState::Accepted {
                    a.emit(&mut job, BotKind::Accepted, "")
                }
                let record_mission = job.task.memory_receipt.is_none();
                a.save(job);
                if record_mission {
                    a.record_mission_requirement(
                        &m.conversation_id,
                        Some(m.message_id.clone()),
                        &m.text,
                        !followup,
                    );
                }
                a.receipts
                    .insert(m.message_id.clone(), (digest.clone(), receipt.clone()));
                Ok(receipt)
            })
            .await?;
        self.notify.notify_one();
        Ok(receipt)
    }
}

impl Account {
    pub(super) fn active(&self, id: &str) -> Result<&BotDefinition> {
        self.bots
            .get(id)
            .filter(|b| !b.archived && !b.disabled)
            .ok_or_else(|| "bot unavailable".into())
    }
}
