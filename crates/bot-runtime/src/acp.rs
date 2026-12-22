//! Task-scoped reductions of existing Docker grants. Never infer a selection
//! from a tool call, a model response or a previous conversation.
use super::*;
use agistack_contracts::recovery::{EffectStatus, FailureDomain, FailureInfo, RecoveryAction};

const DENIED: &str = "workspace or grant changed";

fn endpoint<'a>(b: &'a BotDefinition, r: &BotAcpPaths) -> Result<&'a BotEndpoint> {
    let grant = b
        .acp_grants
        .iter()
        .flatten()
        .find(|g| {
            g.target == r.target
                && g.transport == "docker_stdio"
                && matches!(g.workspace.as_str(), "read" | "changes")
        })
        .ok_or(DENIED)?;
    if b.id != r.bot_id
        || !b.targets.contains(&r.target)
        || b.workspace.is_empty()
        || !b.tools.iter().any(|t| t == "read")
        || (grant.workspace == "changes" && !b.tools.iter().any(|t| t == "write"))
        || !r.valid(grant.workspace == "changes")
    {
        return Err(DENIED.into());
    }
    Ok(grant)
}

impl Runtime {
    /// A configured ACP file grant is scoped to its original Bot directory.
    /// Resolve relative grants through the workspace provider, then verify the
    /// selected checkout and each authorized file operation before exporting.
    pub(super) async fn check_acp_workspace(
        &self,
        c: &Caller,
        a: &Account,
        j: &Job,
        grant: &BotEndpoint,
    ) -> Result<()> {
        if !j.autonomous() || grant.workspace == "none" {
            return Ok(());
        }
        let changed = workspace::CHANGED;
        let live = a.active(&j.task.bot_id)?;
        let folder = j
            .workspace_scope
            .as_ref()
            .and_then(|s| s.binding.folders.first())
            .ok_or(changed)?;
        if live.workspace.is_empty() || !j.workspace_pinned {
            return Err(changed.into());
        }
        let catalog = self
            .ports
            .request(c, "tools.catalog", json!({"workspace":live.workspace}))
            .await
            .map_err(|_| changed)?;
        let granted = |name: &str| {
            live.tools.iter().any(|n| n == name)
                && catalog["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|t| t["name"] == name && j.binding_matches(name, &t["binding"]))
        };
        if catalog["root"] != folder.path
            || !granted("read")
            || (grant.workspace == "changes" && !granted("write"))
        {
            return Err(changed.into());
        }
        Ok(())
    }

    pub async fn acp_files(&self, c: &Caller, bot_id: &str) -> Result<Vec<String>> {
        let a = self.store.read(&c.owner).await?;
        let b = a.active(bot_id)?;
        if !b.tools.iter().any(|t| t == "list")
            || !b.tools.iter().any(|t| t == "read")
            || !b
                .acp_grants
                .iter()
                .flatten()
                .any(|g| matches!(g.workspace.as_str(), "read" | "changes"))
        {
            return Err(DENIED.into());
        }
        let inventory = self
            .ports
            .request(c, "tools.inventory", json!({"workspace": b.workspace}))
            .await?;
        if self.store.read(&c.owner).await?.active(bot_id)?.version != b.version {
            return Err(DENIED.into());
        }
        Ok(inventory["paths"]
            .as_array()
            .ok_or(DENIED)?
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|p| !p.split('/').any(|s| s.starts_with('.')))
            .map(String::from)
            .collect())
    }

    pub async fn preview_acp(&self, c: &Caller, request: BotAcpPaths) -> Result<BotAcpSelection> {
        let a = self.store.read(&c.owner).await?;
        let b = a.active(&request.bot_id)?;
        let grant = endpoint(b, &request)?;
        let preview = self.ports.request(c,"acp.preview",json!({
            "grant":grant, "directory":b.workspace, "request":request, "bot_version":b.version,
        })).await?;
        if self
            .store
            .read(&c.owner)
            .await?
            .active(&request.bot_id)?
            .version
            != b.version
        {
            return Err(DENIED.into());
        }
        serde_json::from_value(preview).map_err(|_| DENIED.into())
    }
}

impl Job {
    pub(super) fn restrict_acp(&mut self, m: &BotMessage) -> Result<()> {
        let Some(selection) = &m.acp_selection else {
            return Ok(());
        };
        let req = &selection.request;
        let grant = endpoint(&self.config, req)?;
        if self.config.version != selection.bot_version
            || m.conversation_id != bot(&self.config.id)
            || m.workspace_once.is_some()
            || m.remember.is_some()
            || m.reply_to.is_some()
            || m.mentions.as_ref().is_some_and(|ids| !ids.is_empty())
            || selection.workspace != grant.workspace
            || selection.allow_network != grant.allow_network
            || selection.binding.len() != 64
            || selection.files.len() != req.paths.len()
            || selection.files.iter().zip(&req.paths).any(|(file, path)| {
                file.path != *path || file.version.is_empty() || file.size > 262144
            })
        {
            return Err(DENIED.into());
        }
        self.config.targets.retain(|t| t == &req.target);
        self.acp_selection = Some(selection.clone());
        Ok(())
    }
}

impl Account {
    pub(super) fn acp_not_started(&mut self, j: &mut Job, reply: &Value) -> bool {
        if !matches!(&j.phase, Phase::Bridge(action) if action=="start")
            || !j.task.target.starts_with("acp:")
            || j.peer_accepted
            || reply["execution"] != "not_started"
        {
            return false;
        }
        let Some(code) = reply["code"].as_str() else {
            return false;
        };
        let text = match code {
            "ACP_ENDPOINT_UNAVAILABLE" => "ACP agent not started. Check the endpoint and its permissions.",
            "ACP_SNAPSHOT_REJECTED" => "ACP agent not started. Select a smaller set of UTF-8 files or check workspace access.",
            "ACP_SELECTION_CHANGED" => "ACP agent not started. Review the selected files and permissions again.",
            _ => return false,
        };
        let mut failure = FailureInfo::new(FailureDomain::Coordination, code)
            .operation(j.task.request_id.clone());
        failure.effect = EffectStatus::None;
        failure.actions = vec![RecoveryAction::CopyDiagnostic];
        j.task.failure = Some(failure);
        j.audit
            .push(json!({"action":"acp_not_started","code":code,"at":now()}));
        self.publish_outcome(j, BotState::Failed, text);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected_request() -> (Account, Job, BotMessage) {
        let target = String::from("acp:review");
        let def = BotDefinition {
            id: "coordinator".into(),
            version: 7,
            workspace: "project".into(),
            max_depth: 2,
            tools: vec!["read".into(), "write".into()],
            targets: vec![target.clone(), "agent:other".into()],
            acp_grants: Some(vec![BotEndpoint {
                target: target.clone(),
                transport: "docker_stdio".into(),
                workspace: "changes".into(),
                binding: "image".into(),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let mut a = Account::default();
        a.bots.insert(def.id.clone(), def.clone());
        let j = Job::new(def, Value::Null, "bot:coordinator".into(), "check".into());
        let message=serde_json::from_value(json!({"conversation_id":"bot:coordinator","text":"check","message_id":"unique",
          "acp_selection":{"bot_version":7,"binding":"a".repeat(64),"workspace":"changes","allow_network":false,
            "request":{"bot_id":"coordinator","target":target,"paths":["one","two"],"editable":["one"],"create":["new"]},
            "files":[{"path":"one","version":"1","size":1},{"path":"two","version":"2","size":1}]}
        })).unwrap();
        (a, j, message)
    }

    #[test]
    fn scoped_acp_never_widens_to_another_recipient_or_workspace() {
        let (a, mut j, m) = selected_request();
        for attr in [
            json!({"workspace_once":"project"}),
            json!({"reply_to":"old"}),
            json!({"conversation_id":"room:group"}),
            json!({"remember":"check"}),
            json!({"mentions":["other"]}),
        ] {
            let mut raw = json!(m);
            raw.as_object_mut()
                .unwrap()
                .extend(attr.as_object().unwrap().clone());
            assert!(j
                .restrict_acp(&serde_json::from_value(raw).unwrap())
                .is_err());
        }
        j.restrict_acp(&m).unwrap();
        assert!(!j.can_route_control());
        assert_eq!(a.targets(&j), ["acp:review"]);
        assert!(a.prepare_child(&j, "agent:other", "check".into()).is_err());
        let child = a.prepare_child(&j, "acp:review", "check".into()).unwrap();
        let recovered: Job = serde_json::from_value(json!(child)).unwrap();
        assert_eq!(recovered.acp_selection, m.acp_selection);
        let mut changed = j.config.clone();
        changed.version += 1;
        assert!(!recovered.grants_still_valid(&changed));
    }

    #[test]
    fn scoped_acp_proposals_reject_unselected_edits_and_unlisted_creations_before_approval() {
        let (mut a, mut j, m) = selected_request();
        j.restrict_acp(&m).unwrap();
        let mut child = a.prepare_child(&j, "acp:review", "check".into()).unwrap();
        child.baseline = Some(json!({"root":"/bound","binding":"tool","files":[
          {"path":"one","version":"1","content":"a"},{"path":"two","version":"2","content":"b"}]}));
        for (path, version) in [
            ("two", Some("2")),
            ("third", None),
            ("one", None),
            ("new", Some("2")),
        ] {
            let response = json!({"changes":[{"path":path,"content":"new","version":version}]});
            assert!(a.propose_changes(&mut child, &response).is_err());
            assert!(child.task.approval_id.is_none());
        }
        let response = json!({"changes":[{"path":"one","content":"new","version":"1"},{"path":"new","content":"ok","version":null}]});
        a.propose_changes(&mut child, &response).unwrap();
        assert_eq!(child.task.state, BotState::WaitingApproval);
        a.change_done(&mut child, "applied");
        if let Phase::Tool(call) = &child.phase {
            assert_eq!(call["arguments"]["path"], "new");
            assert!(call["observation"].is_null());
        } else {
            panic!("second approval missing");
        }
        a.change_done(&mut child, "rejected");
        assert_eq!(child.task.changes.unwrap()[1].status, "rejected");
    }

    #[test]
    fn scoped_acp_strips_and_rejects_team_post_room_and_memory_actions() {
        let (mut a, mut j, m) = selected_request();
        a.bots.get_mut("coordinator").unwrap().is_main = Some(true);
        j.config.is_main = Some(true);
        a.rooms.insert(
            "ops".into(),
            BotRoom {
                id: "ops".into(),
                name: "Ops".into(),
                host_id: "coordinator".into(),
                members: vec!["coordinator".into()],
                version: 1,
                archived: false,
                ..Default::default()
            },
        );
        j.restrict_acp(&m).unwrap();

        let payload = a.prompt(&j, &[], "");
        let props = &payload["tool"]["parameters"]["properties"];
        let actions = props["action"]["enum"].as_array().unwrap();
        for forbidden in [
            "team_action",
            "post_to_group",
            "room_action",
            "memory_action",
        ] {
            assert!(
                !actions.contains(&json!(forbidden)),
                "ACP selection turn must strip {forbidden} from action enum"
            );
            assert!(
                props.get(forbidden).is_none(),
                "ACP selection turn must strip {forbidden} schema property"
            );
        }
        let ctx: Value = serde_json::from_str(payload["prompt"].as_str().unwrap()).unwrap();
        assert!(ctx.get("groups").is_none());

        let bots_before = a.bots.len();
        let events_before = a.events.len();
        assert!(a
            .team_action(
                &mut j,
                &json!({"action":"team_action","text":"","team_action":{"op":"create_bot","name":"Leak"}})
            )
            .is_err());
        assert!(a
            .post_to_group(
                &mut j,
                &json!({"action":"post_to_group","text":"leak","post_to_group":{"group_id":"ops","intent":"notice","text":"leak"}})
            )
            .is_err());
        assert!(a
            .room_action(
                &mut j,
                &json!({"action":"room_action","text":"","room_action":{"kind":"todo","op":"add","room_id":"ops","text":"leak"}})
            )
            .is_err());
        assert!(a
            .memory_action(
                &mut j,
                &json!({"action":"memory_action","text":"","memory_action":{"op":"remember","scope":"team","text":"leak"}})
            )
            .is_err());

        assert_eq!(a.bots.len(), bots_before);
        assert_eq!(a.events.len(), events_before);
        assert!(a.rooms["ops"].todos.as_ref().is_none_or(Vec::is_empty));
        assert!(a.team_memory.entries.is_empty());
        assert!(a.additions.is_empty());
    }
}
