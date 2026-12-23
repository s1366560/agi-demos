//! Derive the workspace portion of a definition on the trusted side. The
//! resulting grant lists remain the execution snapshot used by v1 workers.
use super::*;
mod once;

fn mcp(name: &str) -> bool {
    name.starts_with("mcp__")
}

fn derive_workspace(b: &mut BotDefinition) -> Result<()> {
    let Some(mode) = b.approval_mode else {
        // A v1 definition can grant any subset, including no tools at all.
        return Ok(());
    };
    b.tools.retain(|s| mcp(s));
    b.preapproved.retain(|s| mcp(s));
    if b.workspace.is_empty() {
        if mode == BotApprovalMode::Auto {
            return Err("Select a workspace before enabling automatic execution".into());
        }
        return Ok(());
    }
    for &name in WORKSPACE_TOOLS {
        if is_workspace_read(name) {
            b.tools.push(name.into());
        } else if mode != BotApprovalMode::ReadOnly {
            b.tools.push(name.into());
            if mode == BotApprovalMode::Auto {
                b.preapproved.push(name.into());
            }
        }
    }
    Ok(())
}

fn prepare(b: &mut BotDefinition, old: Option<&BotDefinition>, confirm_auto: bool) -> Result<()> {
    let moved = old.is_some_and(|previous| previous.workspace != b.workspace);
    if moved && b.approval_mode == Some(BotApprovalMode::Auto) && !confirm_auto {
        return Err("Confirm automatic execution for the new workspace".into());
    }
    if moved {
        // Older clients may send the previous grant list along with a new root.
        b.preapproved.retain(|s| mcp(s));
        if b.workspace.is_empty() {
            b.tools.retain(|s| mcp(s));
        }
    }
    derive_workspace(b)?;
    if moved || b.workspace.is_empty() || !b.tools.iter().any(|name| name == "bash") {
        b.allow_network = false;
    }
    for grant in b.acp_grants.iter_mut().flatten() {
        if moved
            || b.workspace.is_empty()
            || (grant.workspace == "changes" && b.approval_mode == Some(BotApprovalMode::ReadOnly))
        {
            grant.workspace = "none".into();
        }
    }
    if b.preapproved.iter().any(|t| !b.tools.contains(t)) {
        return Err("preapproval outside grants".into());
    }
    Ok(())
}

impl Runtime {
    pub(super) async fn prepare_grants(
        &self,
        caller: &Caller,
        b: &mut BotDefinition,
        supplied: Option<BTreeMap<String, String>>,
        confirm_auto: bool,
    ) -> Result<BTreeMap<String, String>> {
        // No catalog request holds a journal transaction. define_checked
        // rechecks this revision in its conditional commit.
        let (old, pinned) = if b.id.is_empty() {
            (None, BTreeMap::new())
        } else {
            let mut account = self.store.read(&caller.owner).await?;
            let previous = account.bots.remove(&b.id).ok_or("unknown bot")?;
            if b.version != previous.version {
                return Err("version conflict".into());
            }
            (
                Some(previous),
                account.approvals.remove(&b.id).unwrap_or_default(),
            )
        };
        let is_private = b.private.or_else(|| old.as_ref().and_then(|v| v.private)) == Some(true);
        if is_private {
            if b.autonomous == Some(true)
                || (b.autonomous.is_none()
                    && old.as_ref().is_some_and(|v| v.autonomous == Some(true)))
            {
                return Err("Private Bot cannot run in autonomous mode".into());
            }
            b.autonomous = Some(false);
        }
        // Unversioned clients editing an existing definition must not change its mode.
        // Explicit v1 tool lists and the trusted define_bound API remain custom policies.
        let implicit = supplied.is_none()
            && b.approval_mode.is_none()
            && b.workspace.is_empty()
            && b.tools.is_empty()
            && b.preapproved.is_empty();
        b.autonomous = b
            .autonomous
            .or_else(|| old.as_ref().and_then(|v| v.autonomous))
            .or(Some(implicit));
        if b.autonomous == Some(true) {
            // Dormant custom grants are never a source of automatic authority.
            // Only retain previously validated settings, including old job pins.
            if let Some(previous) = old.as_ref() {
                b.workspace.clone_from(&previous.workspace);
                b.tools.clone_from(&previous.tools);
                b.preapproved.clone_from(&previous.preapproved);
                b.allow_network = previous.allow_network;
                b.approval_mode = previous.approval_mode;
            } else {
                b.workspace.clear();
                b.tools.clear();
                b.preapproved.clear();
                b.allow_network = false;
                b.approval_mode = None;
            }
            return Ok(BTreeMap::new());
        }
        prepare(b, old.as_ref(), confirm_auto)?;
        let active = !b.disabled && !b.archived;
        let absolute = std::path::Path::new(&b.workspace).is_absolute();
        let new_root =
            !b.workspace.is_empty() && old.as_ref().is_none_or(|v| v.workspace != b.workspace);
        // A draft may have been saved while disabled. On enable, verify any
        // missing workspace binding. Never silently replace a stale binding.
        let enabling = active && old.as_ref().is_some_and(|v| v.disabled || v.archived);
        let needs_pin = |name: &String| {
            if !active {
                return false;
            }
            old.as_ref().is_none_or(|v| !v.preapproved.contains(name))
                || (!mcp(name)
                    && b.approval_mode == Some(BotApprovalMode::Auto)
                    && (new_root || confirm_auto || enabling && !pinned.contains_key(name)))
        };
        // Only the live provider can authorize a system folder. Validate it
        // even for legacy definitions, disabled drafts and supplied bindings.
        let verify_root = if absolute {
            new_root || enabling
        } else {
            active && new_root && b.approval_mode.is_some()
        };
        if !(verify_root || b.preapproved.iter().any(needs_pin)) {
            return Ok(BTreeMap::new());
        }
        let bindings = if let Some(bindings) = supplied.filter(|_| !absolute) {
            bindings
        } else {
            let catalog = self
                .ports
                .request(caller, "tools.catalog", json!({"workspace": b.workspace}))
                .await?;
            let root = catalog["root"].as_str().unwrap_or_default();
            if (verify_root && root.is_empty()) || (absolute && root != b.workspace) {
                return Err("Workspace unavailable or not authorized".into());
            }
            catalog["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| {
                    Some((
                        t["name"].as_str()?.to_owned(),
                        t["binding"].as_str()?.to_owned(),
                    ))
                })
                .collect()
        };
        let mut verified = BTreeMap::new();
        for name in b.preapproved.iter().filter(|n| needs_pin(n)) {
            let binding = bindings
                .get(name)
                .filter(|s| !s.is_empty())
                .ok_or("Unavailable tool cannot receive preapproval")?;
            verified.insert(name.clone(), binding.clone());
        }
        Ok(verified)
    }
}

impl Account {
    pub(super) fn new_job(
        &self,
        config: BotDefinition,
        auth: Value,
        conversation_id: String,
        objective: String,
    ) -> Job {
        let mut config = config;
        if config.autonomous == Some(true) {
            self.snapshot_peers(&mut config, &conversation_id);
            config.tools.clear();
            config.preapproved.clear();
            config.allow_network = false;
            config.approval_mode = Some(BotApprovalMode::Auto);
            config.workspace.clear();
        }
        let mut job = Job::new(config, auth, conversation_id, objective);
        if !job.config.workspace.is_empty() {
            job.task.workspace = Some(job.config.workspace.clone());
        }
        self.pin_memories(&mut job);
        if !job.config.preapproved.is_empty() {
            job.approval_bindings = Some(
                self.approvals
                    .get(&job.config.id)
                    .cloned()
                    .unwrap_or_default(),
            );
        }
        self.apply_room_policy(&mut job);
        job
    }
}

impl Job {
    pub(super) fn permits_tool(&self, live: &BotDefinition, name: &str) -> bool {
        if self.once_workspace {
            return self.once_valid(live) && self.config.tools.iter().any(|n| n == name);
        }
        if self.autonomous() {
            return live.autonomous == Some(true)
                && self.config.tools.iter().any(|n| n == name)
                && self
                    .approval_bindings
                    .as_ref()
                    .is_some_and(|pins| pins.contains_key(name))
                && (!WORKSPACE_TOOLS.contains(&name)
                    || self.workspace_pinned && !self.config.workspace.is_empty());
        }
        self.config.tools.iter().any(|n| n == name)
            && live.tools.iter().any(|n| n == name)
            && (name != "bash" || !self.config.allow_network || live.allow_network)
            && (mcp(name)
                || !self.config.workspace.is_empty() && self.config.workspace == live.workspace)
    }

    /// An expanded policy cannot grant an existing job new powers, or consume
    /// its pending approval. Its original snapshot still gates the tool call.
    pub(super) fn grants_still_valid(&self, live: &BotDefinition) -> bool {
        if (self.config.private == Some(true)) != (live.private == Some(true)) {
            return false;
        }
        if self.once_workspace {
            return self.once_valid(live);
        }
        if self.acp_selection.is_some() && self.config.version != live.version {
            return false;
        }
        let original = &self.config;
        if self.task.target.starts_with("acp:") {
            let previous = original
                .acp_grants
                .iter()
                .flatten()
                .find(|g| g.target == self.task.target);
            let current = live
                .acp_grants
                .iter()
                .flatten()
                .find(|g| g.target == self.task.target);
            if previous != current {
                return false;
            }
        }
        if let Phase::Tool(call) = &self.phase {
            let name = call["tool"].as_str().unwrap_or_default();
            // Re-check automatic mutations just before dispatch. An operation
            // routed to manual approval already requires a separate user decision.
            let automatic = call["automatic"].as_bool().unwrap_or_else(|| {
                self.task.changes.is_none() && original.preapproved.iter().any(|n| n == name)
            });
            return self.permits_tool(live, name)
                && if self.autonomous() {
                    self.binding_matches(name, &call["binding"])
                } else {
                    !automatic || live.preapproved.iter().any(|n| n == name)
                };
        }
        (!self.autonomous() || live.autonomous == Some(true))
            && (!self.task.target.starts_with("acp:") || self.workspace_matches(live))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> (Account, Job) {
        let mut acct = Account::default();
        let mut cfg = BotDefinition {
            id: "lead".into(),
            token_budget: 64000,
            workspace: ".".into(),
            version: 1,
            approval_mode: Some(BotApprovalMode::Auto),
            ..Default::default()
        };
        derive_workspace(&mut cfg).unwrap();
        acct.approvals
            .insert("lead".into(), [("write".into(), "old".into())].into());
        acct.bots.insert("lead".into(), cfg.clone());
        let job = acct.new_job(cfg, Value::Null, "bot:lead".into(), "edit".into());
        (acct, job)
    }

    fn write(acct: &mut Account, job: &mut Job, binding: &str) {
        let intent = json!({"action":"tool", "tool":"write",
            "arguments":{"path":"note","content":"new"}});
        acct.decide(
            job,
            json!({"arguments": intent}),
            &[json!({"name":"write", "binding":binding})],
        )
        .unwrap();
    }

    #[test]
    fn reduced_automation_while_planning_produces_a_usable_manual_approval() {
        let (mut acct, mut job) = snapshot();
        let active = acct.bots.get_mut("lead").unwrap();
        active.approval_mode = Some(BotApprovalMode::AskBeforeAction);
        active.preapproved.clear();
        write(&mut acct, &mut job, "old");
        assert_eq!(job.task.state, BotState::WaitingApproval);
        assert!(job.grants_still_valid(&acct.bots["lead"]));
    }

    #[test]
    fn renewing_a_binding_does_not_automate_an_older_request() {
        let (mut acct, mut job) = snapshot();
        acct.bots.get_mut("lead").unwrap().version += 1;
        acct.approvals
            .get_mut("lead")
            .unwrap()
            .insert("write".into(), "new".into());
        write(&mut acct, &mut job, "new");
        assert_eq!(job.task.state, BotState::WaitingApproval);
    }

    #[test]
    fn toggling_private_invalidates_in_flight_job_grants() {
        let (mut acct, job) = snapshot();
        assert!(job.grants_still_valid(&acct.bots["lead"]));

        // Explicitly setting private = Some(false) keeps public jobs valid.
        acct.bots.get_mut("lead").unwrap().private = Some(false);
        assert!(job.grants_still_valid(&acct.bots["lead"]));

        // Toggling private = Some(true) invalidates in-flight public jobs.
        acct.bots.get_mut("lead").unwrap().private = Some(true);
        assert!(!job.grants_still_valid(&acct.bots["lead"]));

        // Toggling private = Some(false) invalidates in-flight private jobs too.
        let mut priv_cfg = acct.bots["lead"].clone();
        priv_cfg.private = Some(true);
        let priv_job = acct.new_job(priv_cfg, Value::Null, "bot:lead".into(), "secret".into());
        assert!(priv_job.grants_still_valid(&acct.bots["lead"]));
        acct.bots.get_mut("lead").unwrap().private = Some(false);
        assert!(!priv_job.grants_still_valid(&acct.bots["lead"]));
    }
}

#[cfg(test)]
mod autonomy_tests {
    use super::*;

    #[test]
    fn bidirectional_peers_are_scoped_to_the_task_and_live_account() {
        let mut a = Account::default();
        for id in ["alpha", "beta", "retired"] {
            a.bots.insert(
                id.into(),
                BotDefinition {
                    id: id.into(),
                    autonomous: Some(true),
                    max_depth: 3,
                    archived: id == "retired",
                    ..Default::default()
                },
            );
        }
        let root = |a: &Account, id: &str| {
            a.new_job(a.bots[id].clone(), Value::Null, bot(id), "check".into())
        };
        // A migrated grant alone cannot advertise a currently offline bridge.
        a.bots
            .get_mut("alpha")
            .unwrap()
            .targets
            .push("agent:default".into());
        let job = root(&a, "alpha");
        assert_eq!(a.targets(&job), ["bot:beta"]);
        assert_eq!(a.targets(&root(&a, "beta")), ["bot:alpha"]);
        let child = a.prepare_child(&job, "bot:beta", "review".into()).unwrap();
        assert!(a.targets(&child).is_empty());
        a.bots.get_mut("retired").unwrap().archived = false;
        a.bots.get_mut("beta").unwrap().disabled = true;
        assert!(a.targets(&job).is_empty());
        assert_eq!(a.targets(&root(&a, "alpha")), ["bot:retired"]);
    }
}
