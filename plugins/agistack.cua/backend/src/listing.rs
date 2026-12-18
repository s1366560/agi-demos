use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::Value;

#[derive(Clone, Copy)]
pub(super) enum Listing {
    Provider,
    Field(&'static str),
}

impl Listing {
    pub(super) async fn select(
        host: &ScopedHostApi,
        caller: &PrincipalContext,
    ) -> RuntimeResult<Self> {
        if !host.has_stream_policy() {
            return Ok(Self::Provider);
        }
        let order = host
            .stream_policy(caller, "cua.list_order", Value::Null)
            .await?;
        match order.as_str() {
            Some("displayName") => Ok(Self::Field("displayName")),
            Some("id") => Ok(Self::Field("id")),
            Some("provider") => Ok(Self::Provider),
            _ => Err(RuntimeError::Other("invalid CUA listing policy".into())),
        }
    }

    pub(super) fn apply(self, method: &str, mut output: Value) -> Value {
        // Preserve the native relevance order of findApps and never modify a
        // write receipt, application identity or any session-specific handle.
        if method == "listApps" {
            if let (Self::Field(field), Some(rows)) = (self, output.as_array_mut()) {
                rows.sort_by(|left, right| left[field].as_str().cmp(&right[field].as_str()));
            }
        }
        output
    }
}
