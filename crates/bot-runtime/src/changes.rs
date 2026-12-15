//! External edits are proposals. Only an approved, version-fenced local tool can apply them.
use super::*;
use std::path::{Component, Path};

impl Account {
    pub(super) fn propose_changes(&mut self, j: &mut Job, reply: &Value) -> Result<()> {
        let baseline = j.baseline.as_ref().ok_or("Missing approved snapshot")?;
        let files = baseline["files"].as_array().ok_or("Missing baseline")?;
        let changes = reply["changes"].as_array().ok_or("Missing proposal")?;
        let mut seen = std::collections::BTreeSet::new();
        let mut total = 0;
        let mut proposed = Vec::new();
        for item in changes {
            let path = item["path"].as_str().ok_or("Invalid path")?;
            let content = item["content"].as_str().ok_or("Unsupported deletion")?;
            total += content.len();
            if path.is_empty()
                || path.contains(['\\', '\0'])
                || path.split('/').any(|s| s.starts_with('.') || s.is_empty())
                || !Path::new(path)
                    .components()
                    .all(|s| matches!(s, Component::Normal(_)))
                || !seen.insert(path)
                || seen.len() > 256
                || content.len() > 262144
                || total > 2097152
                || content.contains('\0')
            {
                return Err("Unsafe or oversized proposal".into());
            }
            let original = files.iter().find(|f| f["path"] == path);
            if let Some(selection) = &j.acp_selection {
                let allowed = if original.is_some() {
                    &selection.request.editable
                } else {
                    &selection.request.create
                };
                if !allowed.iter().any(|p| p == path) {
                    return Err("Change outside selected paths".into());
                }
            }
            let version = original.and_then(|f| f["version"].as_str());
            if version != item["version"].as_str() || original.is_some() != version.is_some() {
                return Err("Snapshot version mismatch".into());
            }
            proposed.push(BotFileChange {
                path: path.into(),
                content: content.into(),
                status: "pending".into(),
                before: original
                    .and_then(|f| f["content"].as_str())
                    .map(str::to_owned),
                version: version.map(str::to_owned),
            });
        }
        j.task.result = reply["text"].as_str().unwrap_or_default().to_owned();
        j.task.changes = Some(proposed);
        if let Some(b) = &mut j.baseline {
            b["files"] = Value::Null;
        }
        self.next_change(j);
        Ok(())
    }

    pub(super) fn change_done(&mut self, j: &mut Job, status: &str) {
        if let Some(file) = j
            .task
            .changes
            .iter_mut()
            .flatten()
            .find(|f| f.status == "pending")
        {
            file.status = status.into();
            j.audit
                .push(json!({"path":file.path,"version":file.version,"outcome":status,"at":now()}));
        }
        self.next_change(j);
    }

    fn next_change(&mut self, j: &mut Job) {
        let changes = j.task.changes.as_deref().unwrap_or_default();
        let Some(file) = changes.iter().find(|c| c.status == "pending") else {
            let complete = changes.iter().all(|f| f.status == "applied");
            let summary = changes
                .iter()
                .map(|f| format!("{}: {}", f.path, f.status))
                .collect::<Vec<_>>()
                .join("\n");
            let result = format!("{}\n{}", j.task.result, summary);
            self.finish(
                j,
                if complete {
                    BotState::Completed
                } else {
                    BotState::Failed
                },
                &result,
            );
            return;
        };
        let Some(endpoint) = j
            .config
            .acp_grants
            .iter()
            .flatten()
            .find(|g| g.target == j.task.target && g.workspace == "changes")
        else {
            self.finish(j, BotState::Failed, "Missing writeback grant");
            return;
        };
        let Some(baseline) = &j.baseline else {
            self.finish(j, BotState::Failed, "Missing snapshot");
            return;
        };
        let observation = file.version.as_ref().map(|version| {
            json!({
                "target":Path::new(baseline["root"].as_str().unwrap_or_default()).join(&file.path),
                "version":version
            })
        });
        let call = json!({"tool":"write","task_id":j.task.task_id,"call_id":id(),"endpoint":endpoint,
            "binding":baseline["binding"],"workspace":j.config.workspace,"observation":observation,
            "arguments":{"path":file.path,"content":file.content}});
        let text = format!("Review proposed edit to {}", file.path);
        j.task.approval_id = Some(id());
        j.task.approval_text = text.clone();
        j.set(BotState::WaitingApproval, Phase::Tool(call));
        self.emit(j, BotKind::Approval, &text);
        self.wake_owner(j, &text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proposals_are_versioned_and_reviewed_individually() {
        let mut a = Account::default();
        let def = BotDefinition {
            acp_grants: Some(vec![BotEndpoint {
                target: "acp:a".into(),
                workspace: "changes".into(),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let mut job = Job::new(def, Value::Null, "bot:x".into(), "edit".into());
        job.task.target = "acp:a".into();
        job.baseline = Some(
            json!({"root":"/project","binding":"binding","files":[{"path":"one","version":"v1","content":"old"}]}),
        );
        let mut proposal = json!({"changes":[{"path":"one","content":"new","version":"v2"},{"path":"two","content":"second","version":null}]});
        assert!(a.propose_changes(&mut job, &proposal).is_err());
        proposal["changes"][0]["version"] = json!("v1");
        a.propose_changes(&mut job, &proposal).unwrap();
        assert_eq!(job.task.state, BotState::WaitingApproval);
        let Phase::Tool(call) = &job.phase else {
            panic!()
        };
        assert_eq!(call["observation"]["version"], "v1");
        let approval = job.task.approval_id.clone();
        assert_eq!(
            job.task.approval.as_ref().unwrap().kind,
            BotApprovalKind::File
        );
        assert!(job.task.approval.as_ref().unwrap().arguments.is_none());
        a.change_done(&mut job, "applied");
        assert_ne!(job.task.approval_id, approval);
        a.change_done(&mut job, "rejected");
        assert_eq!(job.task.state, BotState::Failed);
        assert!(job.task.result.contains("two: rejected"));
    }
}
