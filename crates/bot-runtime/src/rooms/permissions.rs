//! Unified Room workspace, approval mode pinning (`Account.room_approvals`),
//! and room-scoped tool / grant enforcement.
use super::super::*;
use std::path::{Component, Path};

pub(crate) struct PreparedRoomSave {
    pub room: BotRoom,
    pub candidate_canon: String,
    pub resolved_ws: BTreeMap<String, String>,
    pub pinned_approvals: Option<BTreeMap<String, String>>,
    pub clear_approvals: bool,
}

fn validate_workspace_path(path: &str) -> Result<()> {
    let workspace = Path::new(path);
    let ok = !path.contains('\0')
        && workspace.components().all(|part| match part {
            Component::Normal(_) | Component::CurDir => true,
            Component::ParentDir => false,
            Component::RootDir | Component::Prefix(_) => {
                workspace.is_absolute() && workspace.parent().is_some()
            }
        });
    if !ok {
        return Err("invalid workspace".into());
    }
    Ok(())
}

fn mcp(name: &str) -> bool {
    name.starts_with("mcp__")
}

impl Runtime {
    pub(crate) async fn prepare_room_save(
        &self,
        caller: &Caller,
        mut r: BotRoom,
        confirm_auto: bool,
    ) -> Result<PreparedRoomSave> {
        let key = &caller.owner;
        r.name = r.name.trim().to_owned();
        if r.name.is_empty() || r.name.len() > 256 {
            return Err("invalid room".into());
        }
        if let Some(notice) = r.notice.as_deref() {
            let trimmed = notice.trim();
            if trimmed.is_empty() {
                r.notice = None;
            } else if trimmed.chars().count() > 2000 {
                return Err("room notice exceeds 2000 characters".into());
            } else {
                r.notice = Some(trimmed.to_owned());
            }
        }
        if let Some(ws) = r.workspace.as_deref() {
            let trimmed = ws.trim();
            r.workspace = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        if let Some(ws) = r.workspace.as_deref() {
            validate_workspace_path(ws)?;
        }
        r.members.sort();
        r.members.dedup();
        if let Some(mode) = r.approval_mode {
            if r.workspace.is_none() {
                return Err(if mode == BotApprovalMode::Auto {
                    "Select a workspace before enabling automatic execution".into()
                } else {
                    "Select a workspace before setting group approval mode".into()
                });
            }
        }

        let (old, old_pins) = if r.id.is_empty() {
            (None, BTreeMap::new())
        } else {
            let account = self.store.read(key).await?;
            let prev = account.rooms.get(&r.id).ok_or("unknown room")?.clone();
            if prev.version != r.version {
                return Err("version conflict".into());
            }
            let pins = account
                .room_approvals
                .get(&r.id)
                .cloned()
                .unwrap_or_default();
            (Some(prev), pins)
        };

        let room_ws = r.workspace.as_deref().unwrap_or_default();
        let (candidate_canon, resolved_ws) = self
            .resolve_account_workspaces(Some(caller), key, room_ws, false, r.archived, None)
            .await?;

        let active = !r.archived;
        let is_auto = r.approval_mode == Some(BotApprovalMode::Auto);
        let ws_changed = old
            .as_ref()
            .is_none_or(|prev| prev.workspace != r.workspace);
        let enabling_auto = is_auto
            && old.as_ref().is_none_or(|prev| {
                prev.approval_mode != Some(BotApprovalMode::Auto) || prev.archived
            });
        let added_member = old
            .as_ref()
            .is_some_and(|prev| r.members.iter().any(|m| !prev.members.contains(m)));

        if active && is_auto && (enabling_auto || ws_changed || added_member) && !confirm_auto {
            return Err("Confirm automatic execution for this group workspace".into());
        }

        let absolute = !room_ws.is_empty() && Path::new(room_ws).is_absolute();
        let restoring = active && old.as_ref().is_some_and(|prev| prev.archived);
        let verify_root = active && absolute && (ws_changed || restoring);
        let need_auto_pin = active
            && is_auto
            && (enabling_auto || ws_changed || confirm_auto || old_pins.is_empty());

        let mut pinned_approvals = None;
        let mut clear_approvals = false;
        if !active || !is_auto || r.workspace.is_none() {
            clear_approvals = true;
        }
        if verify_root || need_auto_pin {
            let catalog = self
                .ports
                .request(caller, "tools.catalog", json!({"workspace": room_ws}))
                .await?;
            let root = catalog["root"].as_str().unwrap_or_default();
            if root.is_empty() || (absolute && root != room_ws) {
                return Err("Workspace unavailable or not authorized".into());
            }
            if need_auto_pin {
                let live: BTreeMap<String, String> = catalog["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|t| {
                        Some((
                            t["name"].as_str()?.to_owned(),
                            t["binding"].as_str()?.to_owned(),
                        ))
                    })
                    .collect();
                let mut verified = BTreeMap::new();
                for &name in WORKSPACE_TOOLS {
                    if is_workspace_read(name) {
                        continue;
                    }
                    let binding = live
                        .get(name)
                        .filter(|b| !b.is_empty())
                        .ok_or("Unavailable tool cannot receive preapproval")?;
                    verified.insert(name.to_owned(), binding.clone());
                }
                pinned_approvals = Some(verified);
            }
        }

        Ok(PreparedRoomSave {
            room: r,
            candidate_canon,
            resolved_ws,
            pinned_approvals,
            clear_approvals,
        })
    }
}

impl Account {
    pub(crate) fn apply_room_policy(&self, job: &mut Job) {
        let Some(room_id) = job.task.conversation_id.strip_prefix("room:") else {
            return;
        };
        let Some(room) = self.rooms.get(room_id) else {
            return;
        };
        let room_ws = room
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty());
        if let Some(ws) = room_ws {
            let mode = room
                .approval_mode
                .unwrap_or(BotApprovalMode::AskBeforeAction);
            job.room_unified_policy = true;
            job.config.autonomous = Some(false);
            job.config.workspace = ws.to_owned();
            job.task.workspace = Some(ws.to_owned());
            job.config.approval_mode = Some(mode);
            job.config.allow_network = false;
            job.config.tools.retain(|t| mcp(t));
            job.config.preapproved.retain(|t| mcp(t));
            for &name in WORKSPACE_TOOLS {
                if is_workspace_read(name) {
                    job.config.tools.push(name.into());
                } else if mode != BotApprovalMode::ReadOnly {
                    job.config.tools.push(name.into());
                    if mode == BotApprovalMode::Auto {
                        job.config.preapproved.push(name.into());
                    }
                }
            }
            let mut pins = self
                .approvals
                .get(&job.config.id)
                .map(|m| {
                    m.iter()
                        .filter(|(k, _)| mcp(k))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect::<BTreeMap<_, _>>()
                })
                .unwrap_or_default();
            if mode == BotApprovalMode::Auto {
                if let Some(room_pins) = self.room_approvals.get(room_id) {
                    pins.extend(room_pins.iter().map(|(k, v)| (k.clone(), v.clone())));
                }
            }
            job.approval_bindings = (!pins.is_empty()).then_some(pins);
            return;
        }
        if let Some(mode) = room.approval_mode {
            job.config.autonomous = Some(false);
            job.config.allow_network = false;
            match mode {
                BotApprovalMode::ReadOnly => {
                    job.config.tools.retain(|t| mcp(t) || is_workspace_read(t));
                    job.config.preapproved.retain(|t| mcp(t));
                    job.config.approval_mode = Some(BotApprovalMode::ReadOnly);
                }
                BotApprovalMode::AskBeforeAction => {
                    job.config.preapproved.retain(|t| mcp(t));
                    job.config.approval_mode = Some(BotApprovalMode::AskBeforeAction);
                }
                BotApprovalMode::Auto => {
                    // Auto without a room workspace is invalid; fail closed.
                    job.config.tools.retain(|t| mcp(t));
                    job.config.preapproved.retain(|t| mcp(t));
                    job.config.approval_mode = Some(BotApprovalMode::AskBeforeAction);
                }
            }
        }
    }

    pub(crate) fn permits_tool_for(&self, j: &Job, live: &BotDefinition, name: &str) -> bool {
        if !j.room_unified_policy {
            if let Some(room) = j
                .task
                .conversation_id
                .strip_prefix("room:")
                .and_then(|id| self.rooms.get(id))
            {
                if room.archived || !room.members.contains(&j.task.bot_id) {
                    return false;
                }
                if !mcp(name) {
                    if room
                        .workspace
                        .as_deref()
                        .is_some_and(|w| !w.trim().is_empty())
                    {
                        return false;
                    }
                    if room.approval_mode == Some(BotApprovalMode::ReadOnly)
                        && !is_workspace_read(name)
                    {
                        return false;
                    }
                }
            }
            return j.permits_tool(live, name);
        }
        if mcp(name) {
            return j.config.tools.iter().any(|n| n == name)
                && live.tools.iter().any(|n| n == name);
        }
        let Some(room) = j
            .task
            .conversation_id
            .strip_prefix("room:")
            .and_then(|id| self.rooms.get(id))
        else {
            return false;
        };
        if room.archived || !room.members.contains(&j.task.bot_id) {
            return false;
        }
        let mode = room
            .approval_mode
            .unwrap_or(BotApprovalMode::AskBeforeAction);
        room.workspace.as_deref() == Some(j.config.workspace.as_str())
            && !j.config.workspace.is_empty()
            && j.config.tools.iter().any(|n| n == name)
            && (is_workspace_read(name) || mode != BotApprovalMode::ReadOnly)
    }

    pub(crate) fn room_tool_pinned(&self, j: &Job, name: &str, binding: &Value) -> bool {
        let Some(room_id) = j.task.conversation_id.strip_prefix("room:") else {
            return false;
        };
        self.room_approvals
            .get(room_id)
            .and_then(|pins| pins.get(name))
            .is_some_and(|saved| {
                binding == saved
                    && j.approval_bindings
                        .as_ref()
                        .is_some_and(|orig| orig.get(name) == Some(saved))
            })
    }

    pub(crate) fn room_tool_auto_allowed(&self, j: &Job, name: &str) -> bool {
        if mcp(name) {
            return self
                .bots
                .get(&j.task.bot_id)
                .is_some_and(|live| live.preapproved.iter().any(|x| x == name));
        }
        j.task
            .conversation_id
            .strip_prefix("room:")
            .and_then(|id| self.rooms.get(id))
            .is_some_and(|r| {
                !r.archived
                    && r.workspace.as_deref() == Some(j.config.workspace.as_str())
                    && r.approval_mode == Some(BotApprovalMode::Auto)
            })
    }

    pub(crate) fn grants_still_valid_for(&self, j: &Job, live: &BotDefinition) -> bool {
        if !j.room_unified_policy {
            if let Some(room_id) = j.task.conversation_id.strip_prefix("room:") {
                let Some(room) = self.rooms.get(room_id) else {
                    return false;
                };
                if room.archived || !room.members.contains(&j.task.bot_id) {
                    return false;
                }
                if room
                    .workspace
                    .as_deref()
                    .is_some_and(|w| !w.trim().is_empty())
                {
                    return false;
                }
                if let Some(mode) = room.approval_mode {
                    if j.autonomous() || j.config.approval_mode != Some(mode) {
                        return false;
                    }
                }
            }
            return j.grants_still_valid(live);
        }
        if (j.config.private == Some(true)) != (live.private == Some(true)) {
            return false;
        }
        let Some(room) = j
            .task
            .conversation_id
            .strip_prefix("room:")
            .and_then(|id| self.rooms.get(id))
        else {
            return false;
        };
        if room.archived
            || !room.members.contains(&j.task.bot_id)
            || room.workspace.as_deref() != Some(j.config.workspace.as_str())
        {
            return false;
        }
        if let Phase::Tool(call) = &j.phase {
            let name = call["tool"].as_str().unwrap_or_default();
            let automatic = call["automatic"].as_bool().unwrap_or_else(|| {
                j.task.changes.is_none() && j.config.preapproved.iter().any(|n| n == name)
            });
            return self.permits_tool_for(j, live, name)
                && (!automatic || self.room_tool_auto_allowed(j, name));
        }
        true
    }

    pub(crate) fn workspace_matches_for(&self, j: &Job, live: &BotDefinition) -> bool {
        if j.room_unified_policy {
            return j
                .task
                .conversation_id
                .strip_prefix("room:")
                .and_then(|id| self.rooms.get(id))
                .is_some_and(|r| {
                    !r.archived && r.workspace.as_deref() == Some(j.config.workspace.as_str())
                });
        }
        j.workspace_matches(live)
    }

    pub(crate) fn valid_room_post_child(&self, parent: &Job, child: &Job) -> bool {
        let Some(room_id) = child.task.conversation_id.strip_prefix("room:") else {
            return false;
        };
        let Some(room) = self.rooms.get(room_id).filter(|r| !r.archived) else {
            return false;
        };
        if !room.members.contains(&child.task.bot_id) {
            return false;
        }
        let Ok(actor) = self.active(&parent.task.bot_id) else {
            return false;
        };
        actor.is_main == Some(true)
            || actor.private == Some(true)
            || room.members.contains(&actor.id)
    }
}
