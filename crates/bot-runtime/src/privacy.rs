//! One-way Private Bot isolation: mutually exclusive constraints, canonical
//! workspace overlap prevention, post-archive protection, and outbound peer gating.
use super::*;
use std::path::{Component, Path, PathBuf};

/// Lexically normalize a workspace path without touching the filesystem.
pub fn normalize_workspace_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut normalized = PathBuf::new();
    let mut has_root = false;
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Prefix(prefix) => {
                normalized.push(prefix.as_os_str());
                has_root = true;
            }
            Component::RootDir => {
                normalized.push(comp.as_os_str());
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() && !has_root {
                    normalized.push("..");
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    if normalized.as_os_str().is_empty() {
        if has_root {
            "/".into()
        } else {
            ".".into()
        }
    } else {
        normalized.to_string_lossy().into_owned()
    }
}

fn path_components(normalized: &str) -> (bool, Vec<String>) {
    let path = Path::new(normalized);
    let abs = path.is_absolute();
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => parts.push(p.as_os_str().to_string_lossy().into_owned()),
            Component::RootDir => parts.push("/".into()),
            Component::CurDir => {}
            Component::ParentDir => parts.push("..".into()),
            Component::Normal(p) => parts.push(p.to_string_lossy().into_owned()),
        }
    }
    (abs, parts)
}

/// Returns true iff `a` and `b` denote the same directory or parent/child directories.
pub fn paths_overlap(a: &str, b: &str) -> bool {
    let na = normalize_workspace_path(a);
    let nb = normalize_workspace_path(b);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    let (abs_a, ca) = path_components(&na);
    let (abs_b, cb) = path_components(&nb);
    if abs_a != abs_b {
        // Fail closed: an unresolved relative path cannot be proven disjoint
        // from an absolute path.
        return true;
    }
    ca.starts_with(&cb) || cb.starts_with(&ca)
}

/// Rejects any workspace equal to, inside, or containing an existing protected workspace.
pub fn check_workspace_overlap(candidate_canonical: &str, existing: &[(&str, &str)]) -> Result<()> {
    if candidate_canonical.trim().is_empty() {
        return Ok(());
    }
    for &(label, existing_path) in existing {
        if paths_overlap(candidate_canonical, existing_path) {
            return Err(format!(
                "WORKSPACE_CONFLICT: workspace overlaps with protected workspace ({label})"
            ));
        }
    }
    Ok(())
}

impl Job {
    pub(super) fn is_private(&self) -> bool {
        self.config.private == Some(true)
    }

    pub(super) fn is_strictly_guarded(&self) -> bool {
        self.is_private() || self.task.memory_receipt.is_some() || self.acp_selection.is_some()
    }
}

impl Account {
    pub(super) fn validate_private_bot(
        &self,
        b: &mut BotDefinition,
        old: Option<&BotDefinition>,
    ) -> Result<()> {
        b.private = b.private.or_else(|| old.and_then(|prev| prev.private));
        if b.private != Some(true) {
            return Ok(());
        }
        if b.is_main == Some(true) || old.is_some_and(|prev| prev.is_main == Some(true)) {
            return Err("Private Bot cannot be a Main Bot; demote Main Bot first".into());
        }
        if b.autonomous == Some(true)
            || (b.autonomous.is_none() && old.is_some_and(|prev| prev.autonomous == Some(true)))
        {
            return Err("Private Bot cannot run in autonomous mode".into());
        }
        b.autonomous = Some(false);
        if !b.id.is_empty()
            && self
                .rooms
                .values()
                .any(|r| !r.archived && (r.host_id == b.id || r.members.contains(&b.id)))
        {
            return Err(
                "Private Bot cannot belong to a group; remove it from all groups first".into(),
            );
        }
        Ok(())
    }

    pub(super) fn validate_room_members_privacy(&self, r: &BotRoom) -> Result<()> {
        for member in r.members.iter().chain(std::iter::once(&r.host_id)) {
            if self
                .bots
                .get(member)
                .is_some_and(|b| b.private == Some(true))
            {
                return Err("Private Bot cannot be added to a group".into());
            }
        }
        Ok(())
    }

    fn check_workspace_isolation(
        &self,
        is_private: bool,
        self_bot_id: Option<&str>,
        canonical_candidate: &str,
        resolved: &BTreeMap<String, String>,
    ) -> Result<()> {
        let candidate = normalize_workspace_path(canonical_candidate);
        if candidate.is_empty() {
            return Ok(());
        }
        let canon = |ws: &str| {
            resolved
                .get(ws)
                .or_else(|| resolved.get(ws.trim()))
                .cloned()
                .unwrap_or_else(|| normalize_workspace_path(ws))
        };
        let mut owned: Vec<(String, String)> = Vec::new();
        if is_private {
            for other in self.bots.values() {
                if self_bot_id != Some(other.id.as_str())
                    && !other.archived
                    && !other.workspace.trim().is_empty()
                {
                    owned.push((other.name.clone(), canon(&other.workspace)));
                }
            }
            for room in self.rooms.values() {
                if !room.archived {
                    if let Some(ws) = room.workspace.as_deref().filter(|w| !w.trim().is_empty()) {
                        owned.push((room.name.clone(), canon(ws)));
                    }
                }
            }
            for archive in &self.private_archives {
                if self_bot_id != Some(archive.bot_id.as_str())
                    && !archive.workspace.trim().is_empty()
                {
                    owned.push((archive.bot_name.clone(), canon(&archive.workspace)));
                }
            }
        } else {
            for other in self.bots.values() {
                if self_bot_id != Some(other.id.as_str())
                    && !other.archived
                    && other.private == Some(true)
                    && !other.workspace.trim().is_empty()
                {
                    owned.push((other.name.clone(), canon(&other.workspace)));
                }
            }
            for archive in &self.private_archives {
                if !archive.workspace.trim().is_empty() {
                    owned.push((archive.bot_name.clone(), canon(&archive.workspace)));
                }
            }
        }
        if owned.is_empty() {
            return Ok(());
        }
        let refs: Vec<(&str, &str)> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        check_workspace_overlap(&candidate, &refs)?;
        if !Path::new(&candidate).is_absolute()
            || owned.iter().any(|(_, path)| !Path::new(path).is_absolute())
        {
            return Err(
                "WORKSPACE_CONFLICT: workspace path could not be canonically resolved".into(),
            );
        }
        Ok(())
    }

    pub(super) fn check_bot_workspace_isolation(
        &self,
        b: &BotDefinition,
        canonical_candidate: &str,
        resolved: &BTreeMap<String, String>,
    ) -> Result<()> {
        if b.archived {
            return Ok(());
        }
        self.check_workspace_isolation(
            b.private == Some(true),
            (!b.id.is_empty()).then_some(b.id.as_str()),
            canonical_candidate,
            resolved,
        )
    }

    pub(super) fn check_room_workspace_isolation(
        &self,
        r: &BotRoom,
        canonical_candidate: &str,
        resolved: &BTreeMap<String, String>,
    ) -> Result<()> {
        if r.archived {
            return Ok(());
        }
        self.check_workspace_isolation(false, None, canonical_candidate, resolved)
    }

    pub(super) fn check_once_workspace_isolation(
        &self,
        j: &Job,
        canonical_root: &str,
        resolved: &BTreeMap<String, String>,
    ) -> Result<()> {
        self.check_workspace_isolation(
            j.is_private(),
            Some(j.config.id.as_str()),
            canonical_root,
            resolved,
        )
    }

    pub(super) fn sync_private_archive(
        &mut self,
        b: &BotDefinition,
        old: Option<&BotDefinition>,
        canonical_ws: &str,
    ) {
        if b.private != Some(true) {
            return;
        }
        if b.archived && old.is_none_or(|prev| !prev.archived) {
            self.private_archives.retain(|pa| pa.bot_id != b.id);
            self.private_archives.push(BotPrivateArchive {
                bot_id: b.id.clone(),
                bot_name: b.name.clone(),
                workspace: if canonical_ws.is_empty() {
                    normalize_workspace_path(&b.workspace)
                } else {
                    canonical_ws.to_owned()
                },
                archived_at: now(),
            });
        } else if !b.archived && old.is_some_and(|prev| prev.archived) {
            self.private_archives.retain(|pa| pa.bot_id != b.id);
        }
    }

    pub(super) fn pause_private_peer_delegate(
        &mut self,
        j: &mut Job,
        d: &Value,
        planned: Vec<(String, String, bool, bool)>,
    ) -> Result<()> {
        let action = d["action"].as_str().unwrap_or("delegate");
        let target_label = if planned.len() == 1 {
            planned[0].0.clone()
        } else {
            planned
                .iter()
                .map(|(t, _, _, _)| t.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let assignments_json: Vec<Value> = planned
            .iter()
            .map(|(target, objective, required, choose_workspace)| {
                json!({
                    "target": target,
                    "objective": objective,
                    "required": required,
                    "choose_workspace": choose_workspace,
                })
            })
            .collect();
        let summary = json!({
            "kind": "peer",
            "action": action,
            "assignments": assignments_json,
        })
        .to_string();
        let proposal = json!({
            "phase": "decide",
            "action": action,
            "report_first": d["report_first"],
            "text": d["text"],
            "announce": d["announce"],
            "assignments": assignments_json,
        });
        j.task.approval_id = Some(id());
        j.task.approval_text = summary.clone();
        j.set(BotState::WaitingApproval, Phase::Idle);
        j.pending_peer = Some(proposal);
        j.task.approval = Some(BotApproval {
            kind: BotApprovalKind::Peer,
            target: target_label,
            tool: Some(action.to_owned()),
            workspace: None,
            network: None,
            arguments: Some(summary.clone()),
        });
        self.emit(j, BotKind::Approval, &summary);
        self.wake_owner(j, &summary);
        Ok(())
    }

    pub(super) fn pause_private_peer_observe(
        &mut self,
        j: &mut Job,
        action: &str,
        target: &str,
        proposal: Value,
        summary_body: Value,
    ) -> Result<()> {
        let summary = summary_body.to_string();
        j.task.approval_id = Some(id());
        j.task.approval_text = summary.clone();
        j.set(BotState::WaitingApproval, Phase::Idle);
        j.pending_peer = Some(proposal);
        j.task.approval = Some(BotApproval {
            kind: BotApprovalKind::Peer,
            target: target.to_owned(),
            tool: Some(action.to_owned()),
            workspace: None,
            network: None,
            arguments: Some(summary.clone()),
        });
        self.emit(j, BotKind::Approval, &summary);
        self.wake_owner(j, &summary);
        Ok(())
    }

    pub(super) fn resolve_private_peer_approval(
        &mut self,
        j: &mut Job,
        allow: bool,
    ) -> Result<bool> {
        let Some(proposal) = j.pending_peer.take() else {
            return Ok(false);
        };
        let is_observe = proposal["phase"] == "observe";
        if !allow {
            j.record(
                context::Kind::Approval,
                None,
                "Outbound peer request denied by user".into(),
            );
            if is_observe {
                let pending = self.jobs.values().any(|x| {
                    x.task.parent_task_id.as_ref() == Some(&j.task.task_id)
                        && !x.task.state.terminal()
                });
                if pending {
                    j.set(BotState::WaitingChildren, Phase::Idle);
                } else {
                    j.set(BotState::Reviewing, Phase::Review);
                }
            } else {
                j.set(BotState::Planning, Phase::Decide);
            }
            return Ok(true);
        }
        if is_observe {
            self.dispatch_observe_peer(j, &proposal)?;
        } else if proposal["phase"] == "post_to_group" {
            self.dispatch_post_to_group(j, &proposal)?;
        } else {
            self.dispatch_delegation(j, &proposal)?;
        }
        Ok(true)
    }
}

impl Runtime {
    pub(super) async fn resolve_canonical_workspace(
        &self,
        caller: Option<&Caller>,
        workspace: &str,
    ) -> Option<String> {
        let trimmed = workspace.trim();
        if trimmed.is_empty() {
            return Some(String::new());
        }
        if let Some(c) = caller {
            if let Some(path) = self.ports.resolve_folder(c, trimmed).await {
                let norm = normalize_workspace_path(&path);
                if !norm.is_empty() && Path::new(&norm).is_absolute() {
                    return Some(norm);
                }
            }
        }
        let norm = normalize_workspace_path(trimmed);
        Path::new(&norm).is_absolute().then_some(norm)
    }

    pub(super) async fn resolve_account_workspaces(
        &self,
        caller: Option<&Caller>,
        owner: &Owner,
        candidate_ws: &str,
        candidate_private: bool,
        candidate_archived: bool,
        bot_id: Option<&str>,
    ) -> Result<(String, BTreeMap<String, String>)> {
        let trimmed_candidate = candidate_ws.trim();
        if trimmed_candidate.is_empty() {
            return Ok((String::new(), BTreeMap::new()));
        }
        let account = self.store.read(owner).await.ok();
        let existing_private = bot_id.is_some_and(|id| {
            !id.is_empty()
                && account
                    .as_ref()
                    .and_then(|a| a.bots.get(id))
                    .is_some_and(|b| b.private == Some(true))
        });
        let effective_private = candidate_private || existing_private;
        if candidate_archived {
            if !effective_private {
                return Ok((normalize_workspace_path(trimmed_candidate), BTreeMap::new()));
            }
            let canon = self
                .resolve_canonical_workspace(caller, trimmed_candidate)
                .await
                .unwrap_or_else(|| normalize_workspace_path(trimmed_candidate));
            return Ok((canon, BTreeMap::new()));
        }
        let has_private_state = effective_private
            || account.as_ref().is_some_and(|a| {
                !a.private_archives.is_empty()
                    || a.bots
                        .values()
                        .any(|b| !b.archived && b.private == Some(true))
            });
        if !has_private_state {
            return Ok((normalize_workspace_path(trimmed_candidate), BTreeMap::new()));
        }
        let mut raw_paths = std::collections::BTreeSet::new();
        raw_paths.insert(trimmed_candidate.to_owned());
        if let Some(a) = account {
            if effective_private {
                for b in a.bots.values() {
                    if bot_id != Some(b.id.as_str())
                        && !b.archived
                        && !b.workspace.trim().is_empty()
                    {
                        raw_paths.insert(b.workspace.trim().to_owned());
                    }
                }
                for r in a.rooms.values() {
                    if !r.archived {
                        if let Some(ws) = r.workspace.as_deref().filter(|w| !w.trim().is_empty()) {
                            raw_paths.insert(ws.trim().to_owned());
                        }
                    }
                }
                for pa in &a.private_archives {
                    if bot_id != Some(pa.bot_id.as_str()) && !pa.workspace.trim().is_empty() {
                        raw_paths.insert(pa.workspace.trim().to_owned());
                    }
                }
            } else {
                for b in a.bots.values() {
                    if bot_id != Some(b.id.as_str())
                        && !b.archived
                        && b.private == Some(true)
                        && !b.workspace.trim().is_empty()
                    {
                        raw_paths.insert(b.workspace.trim().to_owned());
                    }
                }
                for pa in &a.private_archives {
                    if !pa.workspace.trim().is_empty() {
                        raw_paths.insert(pa.workspace.trim().to_owned());
                    }
                }
            }
        }
        let mut resolved = BTreeMap::new();
        for raw in raw_paths {
            let canon = self
                .resolve_canonical_workspace(caller, &raw)
                .await
                .ok_or_else(|| "Workspace unavailable or not authorized".to_owned())?;
            resolved.insert(raw, canon);
        }
        let candidate_canon = resolved
            .get(trimmed_candidate)
            .cloned()
            .unwrap_or_else(|| normalize_workspace_path(trimmed_candidate));
        Ok((candidate_canon, resolved))
    }

    pub(super) async fn protected_canonical_workspaces(
        &self,
        caller: &Caller,
        a: &Account,
    ) -> Vec<String> {
        let mut raw = std::collections::BTreeSet::new();
        for b in a.bots.values() {
            if !b.archived && b.private == Some(true) && !b.workspace.trim().is_empty() {
                raw.insert(b.workspace.clone());
            }
        }
        for pa in &a.private_archives {
            if !pa.workspace.trim().is_empty() {
                raw.insert(pa.workspace.clone());
            }
        }
        let mut out = Vec::with_capacity(raw.len());
        for ws in raw {
            let canon = self
                .resolve_canonical_workspace(Some(caller), &ws)
                .await
                .unwrap_or_else(|| normalize_workspace_path(&ws));
            if !canon.is_empty() {
                out.push(canon);
            }
        }
        out
    }

    /// Release post-archive protection for an archived Private Bot so its workspace can be reused.
    pub async fn release_private_archive(
        &self,
        owner: &Owner,
        bot_id: &str,
    ) -> Result<Vec<BotPrivateArchive>> {
        if bot_id.trim().is_empty() {
            return Err("missing bot_id".into());
        }
        let remaining = self
            .store
            .update(owner, |a| {
                let before = a.private_archives.len();
                a.private_archives.retain(|pa| pa.bot_id != bot_id);
                if a.private_archives.len() == before {
                    return Err("unknown private archive".into());
                }
                a.tick();
                Ok(a.private_archives.clone())
            })
            .await?;
        self.notify.notify_one();
        Ok(remaining)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_overlap_fails_closed_on_relative_vs_absolute() {
        assert!(paths_overlap(".", "/repo/secret"));
        assert!(paths_overlap("/repo/secret", "."));
        assert!(paths_overlap("sub", "/repo/secret"));
        assert!(paths_overlap("/repo/secret", "sub"));
        assert!(check_workspace_overlap(".", &[("SecretBot", "/repo/secret")]).is_err());
        assert!(check_workspace_overlap("/repo/secret", &[("PublicBot", ".")]).is_err());
        assert!(check_workspace_overlap("/repo/secret2", &[("SecretBot", "/repo/secret")]).is_ok());
    }

    #[test]
    fn isolation_checks_fail_closed_when_concurrent_save_leaves_relative_unresolved() {
        let mut a = Account::default();
        let priv_bot = BotDefinition {
            id: "priv".into(),
            name: "SecretBot".into(),
            private: Some(true),
            autonomous: Some(false),
            workspace: "/repo/secret".into(),
            ..Default::default()
        };
        a.bots.insert(priv_bot.id.clone(), priv_bot);

        // Simulated concurrent race: public Bot/Room/once ran resolve_account_workspaces
        // before Private Bot committed, entering store.update with relative "." and resolved = {}.
        let pub_bot = BotDefinition {
            id: "pub".into(),
            name: "PublicBot".into(),
            workspace: ".".into(),
            ..Default::default()
        };
        let err = a
            .check_bot_workspace_isolation(&pub_bot, ".", &BTreeMap::new())
            .unwrap_err();
        assert!(err.contains("WORKSPACE_CONFLICT"), "got: {err}");

        let room = BotRoom {
            id: "r1".into(),
            name: "Shared".into(),
            host_id: "pub".into(),
            members: vec!["pub".into()],
            workspace: Some(".".into()),
            ..Default::default()
        };
        let rerr = a
            .check_room_workspace_isolation(&room, ".", &BTreeMap::new())
            .unwrap_err();
        assert!(rerr.contains("WORKSPACE_CONFLICT"), "got: {rerr}");

        let job = Job::new(pub_bot, Value::Null, "bot:pub".into(), "read".into());
        let oerr = a
            .check_once_workspace_isolation(&job, ".", &BTreeMap::new())
            .unwrap_err();
        assert!(oerr.contains("WORKSPACE_CONFLICT"), "got: {oerr}");

        // Even relative vs relative fails closed when unresolved against private state.
        a.bots.get_mut("priv").unwrap().workspace = "secret_rel".into();
        let rel_err = a
            .check_once_workspace_isolation(&job, "other_rel", &BTreeMap::new())
            .unwrap_err();
        assert!(rel_err.contains("WORKSPACE_CONFLICT"), "got: {rel_err}");
    }
}
