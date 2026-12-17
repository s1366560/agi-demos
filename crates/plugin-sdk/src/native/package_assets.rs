//! Validate the lifecycle envelope before accepting a declarative package directory.
use super::{EventEnvelope, RuntimeError, RuntimeResult};
use std::path::PathBuf;

pub fn package_owner(env: &EventEnvelope) -> RuntimeResult<&str> {
    if env.caller_auth_method != "system"
        || env.user_id != "system"
        || !env.caller_superadmin
        || env.payload["plugin_id"] != env.source_plugin
    {
        return Err(RuntimeError::PermissionDenied {
            plugin: env.source_plugin.clone(),
            capability: format!("event:request:{}", env.topic),
            reason: "package directories are bound to their own activation".into(),
        });
    }
    Ok(&env.source_plugin)
}

pub fn package_dir(env: &EventEnvelope) -> RuntimeResult<PathBuf> {
    package_owner(env)?;
    let path = env.payload["dir"]
        .as_str()
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir() && !dir.is_symlink())
        .ok_or_else(|| RuntimeError::Other("invalid package directory".into()))?;
    path.canonicalize()
        .map_err(|_| RuntimeError::Other("package directory unavailable".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::PrincipalContext;
    use serde_json::json;

    #[test]
    fn package_assets_require_the_same_owner_and_a_system_activation() {
        let mut event = EventEnvelope::new(
            "workflows.mount_dir",
            "demo",
            &PrincipalContext::system(),
            json!({"plugin_id":"demo","dir":std::env::temp_dir()}),
        );
        assert_eq!(package_owner(&event).unwrap(), "demo");
        event.payload["plugin_id"] = json!("other");
        assert!(package_dir(&event).is_err());
        event.payload["plugin_id"] = json!("demo");
        event.caller_auth_method = "event_bus".into();
        assert!(package_owner(&event).is_err());
    }
}
