//! The stdio owner is supplied separately from model-controlled arguments.
//! The transport authenticates the caller; the sidecar checks its own instance.
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
pub struct SidecarCaller {
    pub instance_id: String,
    pub user_id: String,
    pub tenant_id: String,
    pub project_id: Option<String>,
    pub session_id: Option<String>,
    pub device_id: Option<String>,
}

impl SidecarCaller {
    pub fn checked(params: &Value, instance: &str) -> Option<Self> {
        let caller: Self = serde_json::from_value(params["_meta"]["agistack"].clone()).ok()?;
        let required = [&caller.instance_id, &caller.user_id, &caller.tenant_id];
        let optional = [&caller.project_id, &caller.session_id, &caller.device_id];
        let valid = required
            .into_iter()
            .chain(optional.into_iter().flatten())
            .all(|s| !s.trim().is_empty() && s.len() <= 256 && !s.contains(char::is_control));
        (valid && caller.instance_id == instance).then_some(caller)
    }

    /// Opaque, unambiguous local namespace, distinct even when callers reuse
    /// session IDs in different projects or two deployments run concurrently.
    pub fn scope_id(&self) -> String {
        let mut digest = Sha256::new();
        for part in [
            &self.instance_id,
            &self.tenant_id,
            &self.user_id,
            self.project_id.as_deref().unwrap_or_default(),
            self.session_id.as_deref().unwrap_or_default(),
            self.device_id.as_deref().unwrap_or_default(),
        ] {
            digest.update((part.len() as u64).to_be_bytes());
            digest.update(part.as_bytes());
        }
        format!("{:x}", digest.finalize())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sidecar_scope_requires_an_authenticated_source_and_unique_namespace() {
        let meta = json!({"instance_id":"v1","tenant_id":"t","user_id":"alice","session_id":"s"});
        let mut params = json!({"arguments":{"_meta":{"agistack":meta}}});
        assert!(SidecarCaller::checked(&params, "v1").is_none());
        params["_meta"] = json!({"agistack":meta});
        assert!(SidecarCaller::checked(&params, "v2").is_none());
        let first = SidecarCaller::checked(&params, "v1").unwrap().scope_id();
        for field in [
            "tenant_id",
            "user_id",
            "session_id",
            "project_id",
            "device_id",
        ] {
            params["_meta"]["agistack"] = meta.clone();
            params["_meta"]["agistack"][field] = json!("another");
            assert_ne!(
                first,
                SidecarCaller::checked(&params, "v1").unwrap().scope_id()
            );
        }
    }
}
