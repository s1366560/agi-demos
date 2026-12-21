use super::*;

impl PluginManager {
    pub(crate) fn enqueue_missing_at_digest(
        self: &Arc<Self>,
        req: PluginInstallRequest,
        expected_sha256: Option<String>,
    ) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_install_with_options(
            req,
            expected_sha256,
            UpdateExecutionOptions {
                only_missing: true,
                ..Default::default()
            },
        )
    }

    pub(crate) fn enqueue_default_remote(
        self: &Arc<Self>,
        req: PluginInstallRequest,
        remote: crate::ResolvedRemotePackage,
        expected_sha256: Option<String>,
    ) -> Result<PluginTaskSnapshot, String> {
        self.enqueue_install_with_options(
            req,
            expected_sha256,
            UpdateExecutionOptions {
                only_missing: true,
                pinned_remote: Some(remote),
                ..Default::default()
            },
        )
    }
}
