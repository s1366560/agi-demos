use super::*;

pub struct WorkflowsFactory {
    memory: Option<WorkflowService>,
    documents: Option<CloudDocuments>,
    access: Arc<dyn WorkspaceAccess>,
    workspace_root: PathBuf,
    persistence: Option<Arc<dyn WorkflowStore>>,
}

impl WorkflowsFactory {
    pub fn new(
        workspace_root: PathBuf,
        access: Arc<dyn WorkspaceAccess>,
        persistence: Option<Arc<dyn WorkflowStore>>,
    ) -> Self {
        Self {
            memory: persistence
                .is_none()
                .then(|| WorkflowService::discover(&workspace_root)),
            documents: None,
            workspace_root,
            access,
            persistence,
        }
    }

    pub fn with_session_documents(
        mut self,
        project: String,
        store: Arc<dyn SessionDocumentPort>,
    ) -> Self {
        self.documents = Some(CloudDocuments { project, store });
        self
    }
}

impl PluginFactory for WorkflowsFactory {
    fn retains_policy(&self) -> bool {
        true
    }

    fn journal_retention(&self) -> Option<agistack_plugin_sdk::native::journal::JournalRetention> {
        Some(crate::service::retention(
            self.documents.as_ref().map(|d| d.project.clone()),
        ))
    }

    fn policy_in_use(&self, artifact: &str) -> RuntimeResult<bool> {
        let result = match &self.persistence {
            Some(store) => store.workflow_policy_in_use(artifact),
            None => self
                .memory
                .as_ref()
                .ok_or_else(|| RuntimeError::Other("workflow registry unavailable".into()))?
                .policy_in_use(artifact),
        };
        result.map_err(|_| RuntimeError::Other("workflow registry unavailable".into()))
    }

    fn manifest(&self) -> PluginManifestV2 {
        WorkflowsPlugin::build_manifest()
    }

    fn legacy_guest_contract(
        &self,
        _profile: &str,
        base_version: &str,
    ) -> Option<PluginManifestV2> {
        if !matches!(base_version, "0.2.1" | "0.2.2" | "0.3.0" | "0.3.1") {
            return None;
        }
        let mut old = self.guest_contract();
        old.version = base_version.into();
        if !matches!(base_version, "0.3.0" | "0.3.1") {
            old.runtime.parallel = false;
            old.permissions.required.retain(|c| !c.starts_with("ui:"));
            old.ui = Default::default();
            old.assets.ui_dir = None;
        }
        old.permissions
            .required
            .retain(|cap| cap != "storage:journal:self");
        Some(old)
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let mut plugin = WorkflowsPlugin::new(
            self.workspace_root.clone(),
            self.access.clone(),
            self.persistence.clone(),
        );
        if let Some(memory) = &self.memory {
            plugin.service = memory.clone();
        }
        plugin.documents = self.documents.clone();
        Arc::new(plugin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_agent_steps_never_recreate_a_session_deleted_after_authorization() {
        for preset in [None, Some("reviewer")] {
            let command = agent_step_payload("original", "continue", preset);
            assert_eq!(command["session_id"], "original");
            assert_eq!(command["message"], "continue");
            assert_eq!(command["preset_id"], json!(preset));
            assert_eq!(command["require_existing"], true);
        }
    }

    #[test]
    fn ptc_results_distinguish_json_null_from_absent_or_failed_output() {
        for value in [
            json!({"ok":true}),
            json!([1, 2]),
            json!(42),
            json!(false),
            json!(null),
        ] {
            let text = ptc_step_output(&json!({"output":value})).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&text).unwrap(),
                value
            );
        }
        assert_eq!(ptc_step_output(&json!({"output":"raw"})).unwrap(), "raw");
        assert!(ptc_step_output(&json!({})).is_err());
        assert!(ptc_step_output(&json!({"output":{},"is_error":true})).is_err());
    }
}
