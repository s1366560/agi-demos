//! Resolve the original tool path through current workspace authorization.
//! The fresh native stat must agree with both the prepared target and inode.
use super::*;
use agistack_core::agent::loop_driver::{EffectAuthority, EffectCapture};
use agistack_core::ToolCallSpec;

#[derive(Clone)]
pub(super) struct LocalObserver {
    capture: Arc<dyn EffectCapture>,
    local: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl crate::runtime::HarnessRuntime {
    pub fn with_file_commit_observer(
        mut self,
        observer: Arc<dyn EffectCapture>,
        local: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        self.fs_observations.set_effect_capture(observer, local);
        self
    }
}
impl FsObservationPolicy {
    pub fn set_effect_capture(
        &mut self,
        observer: Arc<dyn EffectCapture>,
        local: Arc<dyn Fn() -> bool + Send + Sync>,
    ) {
        self.observer = Some(LocalObserver {
            capture: observer,
            local,
        });
    }

    fn local_capture(&self) -> Option<&dyn EffectCapture> {
        self.observer
            .as_ref()
            .filter(|o| (o.local)())
            .map(|o| o.capture.as_ref())
    }
}

#[async_trait]
impl EffectAuthority for FsObservationPolicy {
    fn capture(&self, provider: &str, call: &ToolCallSpec) -> Option<&dyn EffectCapture> {
        let provider_id = provider.split('@').next().unwrap_or("");
        if !cfg!(unix)
            || !matches!(call.name.as_str(), "write" | "edit" | "patch")
            || !self.is_workspace_tools_provider(provider_id)
        {
            return None;
        }
        self.local_capture()
    }
    async fn verify(&self, sid: &str, call: &ToolCallSpec, receipt: &Value) -> Option<String> {
        self.local_capture()?;
        if receipt["kind"] != "atomic-rename.v1" {
            return None;
        }
        let args: Value = serde_json::from_str(&call.raw_arguments).ok()?;
        let AuthorizedWorkspace::Authorized(root, relative) = self
            .resolve_authorized_workspace(sid, None, args["path"].as_str()?)
            .await
        else {
            return None;
        };
        let (target, info) = self.resolve_and_stat(&root, &relative).await.ok()?;
        let info = info?;
        let key = agistack_core::tool_permission::permission_input_digest(
            &serde_json::to_string(&target.target_key).ok()?,
        )
        .ok()?;
        if receipt["target"] != key
            || info.target.target_key != target.target_key
            || info.kind != agistack_core::fs_port::FsEntryKind::File
            || receipt["version"] != info.version.as_str()
        {
            return None;
        }
        self.local_capture()?;
        Some(serde_json::json!({"resolved":target.target_key,"fs_version":info.version.as_str(),"verified":true}).to_string())
    }
}
