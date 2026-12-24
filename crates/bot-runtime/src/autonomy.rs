//! Account policy and execution snapshots have separate lifetimes. Only
//! definitions are upgraded. No migration re-opens an approval or queues work.
use super::*;

pub(super) const VERSION: u32 = 1;
const CLIENT: &str = "agent:default";

impl Account {
    pub(super) fn needs_policy_upgrade(&self) -> bool {
        self.policy_version < VERSION || self.bots.values().any(|b| b.autonomous.is_none())
    }

    pub(super) fn upgrade_policy(&mut self) {
        // Preserve the original grant lists, per-tool bindings and definition
        // revision for in-flight workers and for rollback to custom mode.
        let mut changed = false;
        for b in self.bots.values_mut().filter(|b| b.autonomous.is_none()) {
            b.autonomous = Some(b.private != Some(true));
            changed = true;
        }
        self.policy_version = self.policy_version.max(VERSION);
        if changed {
            self.tick();
        }
    }

    pub(super) fn snapshot_peers(&self, b: &mut BotDefinition, conversation: &str) {
        // External endpoints always need their own grant. The existing
        // default Agent transport is discovered through the authenticated port.
        b.targets.retain(|t| !t.starts_with("bot:") && t != CLIENT);
        let room = conversation.strip_prefix("room:");
        b.targets.extend(
            self.bots
                .values()
                .filter(|other| {
                    other.id != b.id
                        && !other.archived
                        && !other.disabled
                        && other.private != Some(true)
                        && room.is_none_or(|id| {
                            self.rooms.get(id).is_some_and(|r| {
                                !r.archived
                                    && r.members.contains(&b.id)
                                    && r.members.contains(&other.id)
                            })
                        })
                })
                .map(|other| bot(&other.id)),
        );
        b.targets.sort();
        b.targets.dedup();
    }
}

impl Job {
    pub(super) fn autonomous(&self) -> bool {
        self.config.autonomous == Some(true)
            && !self.once_workspace
            && !self.context.report
            && self.task.memory_receipt.is_none()
            && self.acp_selection.is_none()
    }

    pub(super) fn binding_matches(&self, name: &str, binding: &Value) -> bool {
        self.approval_bindings
            .as_ref()
            .and_then(|pins| pins.get(name))
            .is_some_and(|p| !p.is_empty() && binding == p)
    }

    fn pin_catalog(&mut self, catalog: &Value) {
        let selected = !self.config.workspace.is_empty();
        let first = self.approval_bindings.is_none();
        let pins = self.approval_bindings.get_or_insert_with(BTreeMap::new);
        for tool in catalog["tools"].as_array().into_iter().flatten() {
            let (Some(name), Some(binding)) = (tool["name"].as_str(), tool["binding"].as_str())
            else {
                continue;
            };
            if binding.is_empty() || tool["available"] == false {
                continue;
            }
            if WORKSPACE_TOOLS.contains(&name) {
                if !selected
                    || self.workspace_pinned
                    || catalog["root"].as_str().is_none_or(str::is_empty)
                {
                    continue;
                }
            } else if !first || !name.starts_with("mcp__") {
                continue;
            }
            pins.entry(name.to_owned())
                .or_insert_with(|| binding.to_owned());
        }
        self.workspace_pinned |= selected;
        self.config.tools = pins.keys().cloned().collect();
        self.config.preapproved = self
            .config
            .tools
            .iter()
            .filter(|n| !is_workspace_read(n))
            .cloned()
            .collect();
        self.config.allow_network = pins.contains_key("bash") && catalog["allow_network"] == true;
    }
}

impl Runtime {
    async fn tool_catalog(&self, c: &Caller, j: &Job) -> Result<Value> {
        self.ports
            .request(
                c,
                "tools.catalog",
                json!({
                    "workspace":j.config.workspace,
                    "client_sandbox":j.autonomous(),
                    "check_terminal":j.autonomous() || j.config.tools.iter().any(|t|t=="bash")
                }),
            )
            .await
    }

    // The first decision freezes available MCP endpoints. File tools are
    // independently frozen when the task selects an authorized checkout.
    pub(super) async fn prepare_autonomy(&self, c: &Caller, j: &Job) -> Result<Job> {
        let mut effective = j.clone();
        if j.stopping() {
            return Ok(effective);
        }
        self.check_workspace(c, j).await?;
        if !j.autonomous()
            || !matches!(j.phase, Phase::Introduce | Phase::Decide | Phase::Review)
            || j.approval_bindings.is_some()
                && (j.config.workspace.is_empty() || j.workspace_pinned)
        {
            return Ok(effective);
        }
        let catalog = self.tool_catalog(c, j).await?;
        effective.pin_catalog(&catalog);
        let first = j.approval_bindings.is_none();
        if first && self.ports.authorized(c, "bot.agent.v1") {
            let client = self
                .ports
                .request(c, "bot.agent.v1", json!({"action":"list"}))
                .await;
            if client.is_ok_and(|v| {
                v["targets"]
                    .as_array()
                    .is_some_and(|ts| ts.iter().any(|t| t == CLIENT))
            }) && !effective.config.targets.iter().any(|t| t == CLIENT)
            {
                effective.config.targets.push(CLIENT.into());
            }
        }
        let _lease = j.lock_lease().await;
        self.store
            .update_guarded(&c.owner, None, None, Some(j.expires()), |a| {
                if !a.valid(j) || !self.ports.authorized(c, j.provider()) {
                    return Err("Grant revoked".into());
                }
                let current = a
                    .jobs
                    .get_mut(&j.task.task_id)
                    .filter(|v| v.holds(j))
                    .ok_or("stale lease")?;
                current
                    .approval_bindings
                    .clone_from(&effective.approval_bindings);
                current.workspace_pinned = effective.workspace_pinned;
                current.config.clone_from(&effective.config);
                current
                    .audit
                    .push(json!({"action":"capabilities","at":now(),
                "tools":current.config.tools,"workspace_bound":current.workspace_pinned,
                "targets":current.config.targets}));
                Ok(())
            })
            .await?;
        drop(_lease);
        Ok(effective)
    }

    pub(super) async fn job_tools(&self, c: &Caller, a: &Account, j: &Job) -> Result<Vec<Value>> {
        if j.config.tools.is_empty() {
            return Ok(vec![]);
        }
        let catalog = self.tool_catalog(c, j).await?;
        j.check_once(&catalog)?;
        let live = a.active(&j.task.bot_id)?;
        Ok(catalog["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| {
                let name = t["name"].as_str().unwrap_or_default();
                a.permits_tool_for(j, live, name)
                    && (!j.autonomous() || j.binding_matches(name, &t["binding"]))
            })
            .cloned()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selected_checkout_cannot_refresh_an_earlier_mcp_grant() {
        let config = BotDefinition {
            id: "worker".into(),
            autonomous: Some(true),
            ..Default::default()
        };
        let mut job =
            Account::default().new_job(config.clone(), Value::Null, bot("worker"), "test".into());
        let catalog = json!({"root":"/project","tools":[
            {"name":"list","binding":"a"},{"name":"mcp__browser__open","binding":"b"},
            {"name":"bash","binding":"c","available":false}]});
        job.pin_catalog(&catalog);
        assert_eq!(job.config.tools, ["mcp__browser__open"]);
        job.config.workspace = "/project".into();
        let mut next = catalog.clone();
        next["tools"][1]["binding"] = json!("replacement");
        job.pin_catalog(&next);
        assert!(job.permits_tool(&config, "list"));
        assert!(!job.permits_tool(&config, "bash"));
        assert!(!job.binding_matches("mcp__browser__open", &json!("replacement")));
        assert!(job.binding_matches("mcp__browser__open", &json!("b")));
        let mut revoked = config;
        revoked.autonomous = Some(false);
        assert!(!job.permits_tool(&revoked, "list"));
    }

    #[test]
    fn upgrade_policy_keeps_private_bot_non_autonomous() {
        let mut a = Account::default();
        a.bots.insert(
            "priv".into(),
            BotDefinition {
                id: "priv".into(),
                name: "Vault".into(),
                private: Some(true),
                autonomous: None,
                ..Default::default()
            },
        );
        a.bots.insert(
            "pub".into(),
            BotDefinition {
                id: "pub".into(),
                name: "Helper".into(),
                private: None,
                autonomous: None,
                ..Default::default()
            },
        );
        a.upgrade_policy();
        assert_eq!(a.bots["priv"].autonomous, Some(false));
        assert_eq!(a.bots["pub"].autonomous, Some(true));
    }
}
