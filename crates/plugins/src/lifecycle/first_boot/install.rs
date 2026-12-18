use super::{find_seed_archive, Arc, Path, PluginManager};
use crate::{PluginInstallRequest, PluginTaskStatus};
impl PluginManager {
    pub(super) async fn install_default(
        self: &Arc<Self>,
        id: &str,
        seed: Option<&Path>,
        catalog: &mut Option<Result<Vec<crate::MarketPluginSummary>, String>>,
    ) -> Result<(), String> {
        if !agistack_runtime::is_valid_plugin_id(id) {
            return Err("invalid default plugin id".into());
        }
        if self.runtime().plugin_registry().is_active(id) {
            return Ok(());
        }
        if self.parallel_entry(id).is_some()
            || self
                .installed_dir
                .join(id)
                .try_exists()
                .map_err(|e| e.to_string())?
        {
            return Err(format!("{id} is disabled or requires explicit repair"));
        }
        let req = |spec| PluginInstallRequest {
            spec,
            accept_risk: false,
            allow_incompatible: false,
            risk_reason: None,
        };
        let task = if let Some(path) = seed.and_then(|dir| find_seed_archive(dir, id)) {
            let spec = path
                .canonicalize()
                .map_err(|e| e.to_string())?
                .to_str()
                .ok_or("invalid seed path")?
                .to_owned();
            let preview = self.inspect_spec(&spec).await?;
            self.ensure_provisionable(id, &preview)?;
            if !preview.trusted
                || !preview.entries_valid
                || preview.compatibility.state == crate::CompatibilityState::Incompatible
            {
                return Err(preview
                    .entry_error
                    .unwrap_or_else(|| format!("untrusted or incompatible seed for {id}")));
            }
            let digest = preview.package_sha256.ok_or("missing seed digest")?;
            self.enqueue_missing_at_digest(req(spec), Some(digest))?
        } else {
            if catalog.is_none() {
                *catalog = Some(self.market.default_catalog().await);
            }
            let items = catalog
                .as_ref()
                .expect("catalog loaded")
                .as_ref()
                .map_err(Clone::clone)?;
            let item = items
                .iter()
                .find(|item| item.id == id)
                .ok_or_else(|| format!("{id} missing from official index"))?;
            let remote = crate::market_packs::official_remote(item)?;
            self.enqueue_default_remote(req(id.to_owned()), remote, None)?
        };
        let done = self
            .tasks
            .wait_for(&task.id, 120_000)
            .await
            .ok_or("bootstrap task missing")?;
        if done.status != PluginTaskStatus::Done {
            return Err(done.error.unwrap_or(done.stage));
        }
        if !self.runtime().plugin_registry().is_active(id) {
            return Err(format!("{id} did not activate"));
        }
        Ok(())
    }
}
