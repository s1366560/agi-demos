use super::*;
use std::path::{Component, Path};

pub(crate) struct Once {
    workspace: String,
    pub(crate) canonical_root: String,
    pub(crate) resolved_protected: BTreeMap<String, String>,
    bindings: BTreeMap<String, String>,
}

impl Runtime {
    pub(crate) async fn prepare_once(
        &self,
        caller: &Caller,
        message: &BotMessage,
    ) -> Result<Option<Once>> {
        let Some(workspace) = &message.workspace_once else {
            return Ok(None);
        };
        let path = Path::new(workspace);
        if workspace.is_empty()
            || workspace.len() > 4096
            || workspace.contains('\0')
            || path.components().any(|part| part == Component::ParentDir)
            || (path.is_absolute() && path.parent().is_none())
            || !message.conversation_id.starts_with("bot:")
            || message.reply_to.is_some()
            || message.remember.is_some()
            || message.mentions.as_ref().is_some_and(|m| !m.is_empty())
        {
            return Err("Select a folder for a new private request".into());
        }
        let catalog = self
            .ports
            .request(caller, "tools.catalog", json!({"workspace":workspace}))
            .await?;
        let root = catalog["root"].as_str().unwrap_or_default();
        if root.is_empty() || (path.is_absolute() && workspace != root) {
            return Err("Workspace unavailable or not authorized".into());
        }
        let target_bot_id = message.conversation_id.strip_prefix("bot:");
        let (canonical_root, resolved_protected) = self
            .resolve_account_workspaces(
                Some(caller),
                &caller.owner,
                root,
                false,
                false,
                target_bot_id,
            )
            .await?;
        let bindings = catalog["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let name = v["name"].as_str()?;
                let binding = v["binding"].as_str()?;
                (is_workspace_read(name) && !binding.is_empty())
                    .then(|| (name.to_string(), binding.to_string()))
            })
            .collect::<BTreeMap<_, _>>();
        if !bindings.contains_key("read") {
            return Err("Workspace read unavailable".into());
        }
        Ok(Some(Once {
            workspace: workspace.clone(),
            canonical_root,
            resolved_protected,
            bindings,
        }))
    }
}

impl Job {
    pub(crate) fn apply_once(&mut self, grant: Option<&Once>) -> Result<()> {
        let Some(grant) = grant else {
            return Ok(());
        };
        if !self.config.workspace.is_empty() || self.task.conversation_id != bot(&self.config.id) {
            return Err("One-time access requires a private Bot without a workspace".into());
        }
        self.once_workspace = true;
        self.config.workspace = grant.workspace.clone();
        self.task.workspace = Some(grant.workspace.clone());
        self.config.approval_mode = Some(BotApprovalMode::ReadOnly);
        self.config.tools = grant.bindings.keys().cloned().collect();
        self.config.preapproved.clear();
        self.config.targets.clear();
        self.config.acp_grants = None;
        self.config.allow_network = false;
        self.config.allow_public_links = Some(false);
        self.approval_bindings = Some(grant.bindings.clone());
        Ok(())
    }

    // A relative path may resolve to a different authorized directory by the
    // next inference. A replacement provider must never inherit this grant.
    pub(crate) fn check_once(&self, catalog: &Value) -> Result<()> {
        if !self.once_workspace {
            return Ok(());
        }
        let pinned = self
            .approval_bindings
            .as_ref()
            .ok_or("Missing workspace grant")?;
        if !self.config.tools.iter().all(|name| {
            pinned.get(name).is_some_and(|binding| {
                catalog["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|v| v["name"] == *name && v["binding"] == *binding)
            })
        }) {
            return Err("One-time workspace changed".into());
        }
        Ok(())
    }

    pub(super) fn once_valid(&self, live: &BotDefinition) -> bool {
        !live.disabled
            && !live.archived
            && live.workspace.is_empty()
            && live.id == self.config.id
            && live.version == self.config.version
            && self.config.tools.iter().all(|name| is_workspace_read(name))
            && self
                .approval_bindings
                .as_ref()
                .is_some_and(|pins| pins.contains_key("read"))
    }
}

#[test]
fn temporary_access_is_read_only_pinned_and_revocable() {
    let mut live = BotDefinition {
        id: "host".into(),
        version: 2,
        targets: vec!["bot:other".into()],
        allow_network: true,
        ..Default::default()
    };
    let mut job = Job::new(
        live.clone(),
        Value::Null,
        "bot:host".into(),
        "review".into(),
    );
    let grant = Once {
        workspace: ".".into(),
        canonical_root: ".".into(),
        resolved_protected: BTreeMap::new(),
        bindings: BTreeMap::from([("read".into(), "original".into())]),
    };
    job.apply_once(Some(&grant)).unwrap();
    assert!(job.permits_tool(&live, "read"));
    assert!(!job.permits_tool(&live, "write") && !job.permits_tool(&live, "bash"));
    assert!(
        job.config.targets.is_empty() && !job.config.allow_network && live.workspace.is_empty()
    );
    assert!(job
        .check_once(&json!({"tools":[{"name":"read","binding":"changed"}]}))
        .is_err());
    live.version += 1;
    assert!(!job.permits_tool(&live, "read") && !job.grants_still_valid(&live));
}
