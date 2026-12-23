//! Explicit transitions for session documents and the first signed workspace UI.
//! Review and commit bind both packages and the current grant revision. The
//! request cannot supply a permission list, change the signer or enable a row.
use super::{PluginInstallRequest, PluginManager, PluginTaskSnapshot, UpdateExecutionOptions};
use crate::agipkg::PackageTrust;
use agistack_runtime::{permission_matches, scoped_api::service::service_name, PluginManifestV2};
use std::sync::Arc;

pub(super) const DOCUMENT: &str = "event:request:host.session.document";
pub(super) const STALE: &str = "plugin migration requires a fresh authorized preview";
pub(super) fn ui_grants(candidate: &PluginManifestV2) -> Option<Vec<&'static str>> {
    let [slot] = candidate.ui.slots.as_slice() else {
        return None;
    };
    let permission = match slot.slot.as_str() {
        "workspace.resources" => "ui:slot:workspace.resources",
        "orchestration.workflows" => "ui:slot:orchestration.workflows",
        _ => return None,
    };
    let mut grants = vec!["ui:client_module", permission];
    if let Some(sv) = &candidate.ui.settings_view {
        if sv.renderer != agistack_runtime::PluginUiRenderer::ClientModule || sv.entry != slot.entry
        {
            return None;
        }
        grants.push("ui:view");
    }
    Some(grants)
}
const STORAGE: &str = "storage:kv:self";

pub(super) fn validate(
    session: &Option<String>,
    ui: &Option<String>,
    digest: &Option<String>,
) -> Result<(), String> {
    let valid = |s: &String| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if session.is_some() && ui.is_some() {
        return Err(STALE.into());
    }
    if let Some(value) = session.as_ref().or(ui.as_ref()) {
        if !valid(value) || !digest.as_ref().is_some_and(valid) {
            return Err(STALE.into());
        }
    }
    Ok(())
}

impl PluginManager {
    pub fn enqueue_reviewed_install(
        self: &Arc<Self>,
        req: PluginInstallRequest,
        expected_sha256: Option<String>,
        session_document_migration: Option<String>,
    ) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_install_with_review(req, expected_sha256, session_document_migration, None)
    }

    pub fn enqueue_reviewed_update(
        self: &Arc<Self>,
        plugin_id: &str,
        req: super::PluginUpdateRequest,
        migration: Option<String>,
    ) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_update_with_review(plugin_id, req, migration, None)
    }

    pub fn enqueue_install_with_review(
        self: &Arc<Self>,
        req: PluginInstallRequest,
        expected_sha256: Option<String>,
        session_document_migration: Option<String>,
        ui_module_migration: Option<String>,
    ) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_install_with_notifications(
            req,
            expected_sha256,
            session_document_migration,
            ui_module_migration,
            None,
        )
    }

    pub fn enqueue_install_with_notifications(
        self: &Arc<Self>,
        req: PluginInstallRequest,
        expected_sha256: Option<String>,
        session_document_migration: Option<String>,
        ui_module_migration: Option<String>,
        allow_notifications: Option<bool>,
    ) -> Result<PluginTaskSnapshot, String> {
        validate(
            &session_document_migration,
            &ui_module_migration,
            &expected_sha256,
        )?;
        let notification_revision =
            self.notification_revision(allow_notifications, &expected_sha256)?;
        self.enqueue_install_with_options(
            req,
            expected_sha256,
            UpdateExecutionOptions {
                notification_revision,
                allow_notifications,
                session_document_migration,
                ui_module_migration,
                ..Default::default()
            },
        )
    }

    pub(super) fn notification_revision(
        &self,
        choice: Option<bool>,
        digest: &Option<String>,
    ) -> Result<Option<u64>, String> {
        if choice.is_none() {
            return Ok(None);
        }
        if !digest
            .as_ref()
            .is_some_and(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("notification selection requires a package preview".into());
        }
        self.patch_revision().map(Some)
    }

    pub(super) fn verify_migrations(
        &self,
        candidate: &PluginManifestV2,
        trust: &PackageTrust,
        digest: Option<&str>,
        options: &UpdateExecutionOptions,
    ) -> Result<Vec<&'static str>, String> {
        if let Some(key) = options.ui_module_migration.as_deref() {
            if self
                .ui_module_migration(candidate, trust, digest.ok_or(STALE)?)
                .as_deref()
                != Some(key)
            {
                return Err(STALE.into());
            }
            return ui_grants(candidate).ok_or_else(|| STALE.to_string());
        }
        if let Some(key) = options.session_document_migration.as_deref() {
            if self
                .session_document_migration(candidate, trust, digest.ok_or(STALE)?)
                .as_deref()
                != Some(key)
            {
                return Err(STALE.into());
            }
            return Ok(vec![DOCUMENT]);
        }
        Ok(vec![])
    }

    pub(crate) fn ui_module_migration(
        &self,
        candidate: &PluginManifestV2,
        trust: &PackageTrust,
        digest: &str,
    ) -> Option<String> {
        let grants = ui_grants(candidate)?;
        if !agistack_runtime::scoped_api::service::stream_service(candidate)
            || !candidate.ui.views.is_empty()
            || !grants
                .iter()
                .all(|grant| candidate.permissions.required.iter().any(|p| p == grant))
        {
            return None;
        }
        self.kernel.preflight_guest_service(candidate).ok()?;
        self.approval(candidate, trust, digest, true)
    }

    pub(crate) fn session_document_migration(
        &self,
        candidate: &PluginManifestV2,
        trust: &PackageTrust,
        digest: &str,
    ) -> Option<String> {
        if !agistack_runtime::session_module(candidate) || service_name(candidate).ok()?.is_some() {
            return None;
        }
        self.approval(candidate, trust, digest, false)
    }

    fn approval(
        &self,
        candidate: &PluginManifestV2,
        trust: &PackageTrust,
        digest: &str,
        ui: bool,
    ) -> Option<String> {
        if !trust.trusted || !trust.portable || trust.risk_accepted {
            return None;
        }
        let id = &candidate.id;
        let pkg = self.packages.read().ok()?.get(id)?.clone();
        let previous = self
            .ledger
            .read()
            .ok()?
            .packages
            .get(id)?
            .package_trust
            .clone()?;
        if !previous.trusted
            || !previous.portable
            || previous.risk_accepted
            || previous.signer_key_id.as_ref()? != trust.signer_key_id.as_ref()?
        {
            return None;
        }
        // This also checks the installed tree against its ledger digest and
        // the original service against the actual registered factory contract.
        let (old, binding) = self.read_installed(&pkg.dir).ok()?;
        if old != pkg.manifest
            || old.id != *id
            || old.runtime.parallel
            || binding != pkg.package_binding
        {
            return None;
        }
        let service = format!("event:request:host.service.{}", service_name(&old).ok()??);
        let (revision, grants) = {
            let patch = self.patch.read().ok()?;
            (
                patch.revision,
                patch.granted_permissions_for(id, &old.permissions.required),
            )
        };
        if ui {
            let added = ui_grants(candidate)?;
            if service_name(candidate).ok() != service_name(&old).ok()
                || old.assets.ui_dir.is_some()
                || old
                    .permissions
                    .required
                    .iter()
                    .chain(&old.permissions.optional)
                    .any(|p| p.starts_with("ui:"))
                || candidate.permissions.required.iter().any(|p| {
                    !added.contains(&p.as_str()) && !grants.iter().any(|g| permission_matches(g, p))
                })
                || !grants.contains(&service)
            {
                return None;
            }
            let bytes =
                serde_json::to_vec(&(added, id, binding?, digest, revision, grants)).ok()?;
            return Some(crate::market_download::sha256_hex(&bytes));
        }
        let eligible =
            |items: &[String]| items.contains(&service) && items.iter().any(|s| s == STORAGE);
        if !eligible(&old.permissions.required)
            || !eligible(&grants)
            || (self.runtime().plugin_registry().is_active(id)
                && !eligible(&self.kernel.permissions().plugin_grants(id)))
            || grants.iter().any(|g| permission_matches(g, DOCUMENT))
            || candidate
                .permissions
                .required
                .iter()
                .any(|cap| cap != DOCUMENT && !grants.iter().any(|g| permission_matches(g, cap)))
        {
            return None;
        }
        let bytes = serde_json::to_vec(&(DOCUMENT, id, binding?, digest, revision, grants)).ok()?;
        Some(crate::market_download::sha256_hex(&bytes))
    }
}
