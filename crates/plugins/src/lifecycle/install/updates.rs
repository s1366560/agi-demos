//! Resolve an installed row to its selected update source before queueing.
use super::*;
use crate::task_queue::PreparedTask;

impl PluginManager {
    pub fn enqueue_update(self: &Arc<Self>, plugin_id: &str) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_update_with_request(plugin_id, PluginUpdateRequest::default())
    }

    pub fn enqueue_update_with_request(
        self: &Arc<Self>,
        plugin_id: &str,
        update_req: PluginUpdateRequest,
    ) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_reviewed_update(plugin_id, update_req, None)
    }

    pub fn enqueue_update_with_review(
        self: &Arc<Self>,
        plugin_id: &str,
        update_req: PluginUpdateRequest,
        session_document_migration: Option<String>,
        ui_module_migration: Option<String>,
    ) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_update_with_notifications(
            plugin_id,
            update_req,
            session_document_migration,
            ui_module_migration,
            None,
        )
    }

    pub fn enqueue_update_with_notifications(
        self: &Arc<Self>,
        plugin_id: &str,
        update_req: PluginUpdateRequest,
        session_document_migration: Option<String>,
        ui_module_migration: Option<String>,
        allow_notifications: Option<bool>,
    ) -> Result<PluginTaskSnapshot, String> {
        session_approval::validate(
            &session_document_migration,
            &ui_module_migration,
            &update_req.expected_sha256,
        )?;
        let notification_revision =
            self.notification_revision(allow_notifications, &update_req.expected_sha256)?;
        self.queue_update(
            plugin_id,
            update_req,
            UpdateExecutionOptions {
                notification_revision,
                allow_notifications,
                session_document_migration,
                ui_module_migration,
                ..Default::default()
            },
        )
    }

    pub(super) fn queue_update(
        self: &Arc<Self>,
        plugin_id: &str,
        update_req: PluginUpdateRequest,
        options: UpdateExecutionOptions,
    ) -> Result<PluginTaskSnapshot, String> {
        self.tasks
            .enqueue_prepared(self.prepare_update(plugin_id, update_req, options)?)
    }

    pub(super) fn prepare_update(
        self: &Arc<Self>,
        plugin_id: &str,
        update_req: PluginUpdateRequest,
        mut options: UpdateExecutionOptions,
    ) -> Result<PreparedTask, String> {
        if self.external_plugins_disabled() {
            return Err("external plugins disabled".into());
        }
        let pid = plugin_id.trim().to_string();
        if !self
            .packages
            .read()
            .ok()
            .is_some_and(|g| g.contains_key(&pid))
            && !(options.approval.is_some() && self.skipped_guest(&pid).is_some())
        {
            return Err(format!("plugin '{pid}' is not a disk-installed package"));
        }
        let source = self
            .ledger
            .read()
            .ok()
            .and_then(|l| l.packages.get(&pid).map(|r| r.source.clone()))
            .unwrap_or_else(|| pid.clone());
        let preferred_index_id = source.strip_prefix("market:").map(str::to_owned);
        let target_ver = update_req
            .target_version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let spec = if let Some(local) = update_req.local_spec {
            let (id, version) = self
                .market()
                .local_selection(&local, update_req.expected_sha256.as_deref())?;
            if id != pid || target_ver.is_some_and(|v| v != version) {
                return Err("local market update target does not match selected release".into());
            }
            local
        } else if preferred_index_id.as_deref() == Some(LOCAL_INDEX_ID) {
            return Err("select and inspect a release in the local market before updating".into());
        } else if let Some(ver) = target_ver {
            format!("{pid}@{ver}")
        } else if let Some(local) = source.strip_prefix("local:") {
            local.to_string()
        } else if let Some(url) = source.strip_prefix("url:") {
            url.to_string()
        } else {
            pid.clone()
        };
        let mgr = Arc::clone(self);
        let expected_sha256 = update_req.expected_sha256.clone();
        let req = PluginInstallRequest {
            spec: spec.clone(),
            allow_incompatible: update_req.allow_incompatible,
            accept_risk: update_req.accept_risk,
            risk_reason: update_req.risk_reason,
        };
        options.preferred_index_id = preferred_index_id;
        options.allow_downgrade = update_req.allow_downgrade;
        options.force = update_req.force;
        Ok(PreparedTask::new(
            PluginTaskKind::Update,
            pid.clone(),
            spec.clone(),
            move |ctx| async move {
                mgr.execute_install_task(
                    ctx,
                    req,
                    &spec,
                    agipkg::InstallBinding {
                        expected_sha256: expected_sha256.as_deref(),
                        update_id: Some(&pid),
                    },
                    options,
                )
                .await
            },
        ))
    }

    /// Queue updates for all (or a selected subset of) installed plugins that have
    /// newer versions available in enabled market indexes.
    pub async fn enqueue_batch_update(
        self: &Arc<Self>,
        plugin_ids: Option<Vec<String>>,
    ) -> Result<Vec<PluginTaskSnapshot>, String> {
        let candidates = self.check_updates(false).await?;
        let filter: Option<std::collections::BTreeSet<String>> =
            plugin_ids.map(|ids| ids.into_iter().map(|s| s.trim().to_owned()).collect());
        let mut tasks = Vec::new();
        for cand in candidates {
            if cand.requires_client_upgrade || cand.latest_version == cand.current_version {
                continue;
            }
            if let Some(allowed) = &filter {
                if !allowed.contains(&cand.plugin_id) {
                    continue;
                }
            }
            let task = self.prepare_update(
                &cand.plugin_id,
                PluginUpdateRequest {
                    target_version: Some(cand.latest_version),
                    ..PluginUpdateRequest::default()
                },
                UpdateExecutionOptions::default(),
            )?;
            tasks.push(task);
        }
        self.tasks.enqueue_batch(tasks)
    }
}
