use super::{
    prepare_plugin, EventBusPtcInvoker, JsExecRequest, PluginManifestV2, PrincipalContext,
    RuntimeError, RuntimeResult, WasmPluginToolHost,
};
use agistack_runtime::redact_value;
use serde_json::json;

impl WasmPluginToolHost {
    /// Run the same compiled driver as a real caller, in a disposable pool.
    /// No principal, credentials or tool grants are supplied to the script.
    pub(in crate::execution) async fn preflight(
        &self,
        manifest: &PluginManifestV2,
    ) -> RuntimeResult<()> {
        if self.prepared.is_none() {
            // One-shot executors do not support guest lifecycle hooks.
            return Ok(());
        }
        let failed = || {
            RuntimeError::Other(format!(
                "QuickJS activation failed for '{}'",
                self.plugin_id()
            ))
        };
        let mut quota = self.quota.clone();
        quota.max_tool_calls = 0;
        // The cache authenticates both the entry and the complete wrapped
        // source. Only bytecode is shared with the real prepared instance.
        let probe = prepare_plugin(self.ptc.as_ref(), &self.source_code, &quota, None)
            .map_err(|_| failed())?
            .ok_or_else(failed)?;
        let secrets = manifest.settings.effective_secret_fields();
        let paths = secrets.iter().map(String::as_str).collect();
        let config = redact_value(&self.config_cell.get(), &paths);
        let request = JsExecRequest {
            program_id: format!("plugin:{}:preflight", self.plugin_id()),
            source: String::new(),
            input: json!({ "config": config }),
            allowed_tools: Vec::new(),
            quota,
        };
        let invoker = EventBusPtcInvoker {
            allowed_host_tools: Vec::new(),
            host: None,
            principal: PrincipalContext::anonymous(""),
        };
        let result = probe
            .invoke("activate", &request, &invoker.principal, &invoker)
            .await;
        probe.dispose().await;
        // Guest exception text may include configuration or other private data.
        result.map(|_| ()).map_err(|_| failed())
    }
}
