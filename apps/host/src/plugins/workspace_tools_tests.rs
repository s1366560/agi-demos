#[cfg(test)]
mod tests {
    use agistack_core::SandboxMode;
    use agistack_runtime::HostKernel;
    use agistack_runtime::{PluginFactory, PrincipalContext};
    use agistack_tools_builtin::{SandboxBackendMode, DEFAULT_DOCKER_SANDBOX_IMAGE};
    use agistack_tools_workspace::{WorkspaceToolsFactory, WorkspaceToolsPlugin, TOOLS_PLUGIN_ID};
    use serde_json::{json, Value};
    use std::sync::Arc;

    #[tokio::test]
    async fn workspace_tools_manifest_defaults_match_boot_sandbox_mode_and_resist_unrelated_updates(
    ) {
        let ws = tempfile::tempdir().unwrap();
        let factory = WorkspaceToolsFactory::new(
            std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
            ws.path().to_path_buf(),
            "local".into(),
            SandboxMode::ReadOnly,
            false,
            30_000,
            DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
        );

        assert_eq!(
            factory.manifest().settings.defaults["sandbox_mode"],
            "read_only"
        );
        assert_eq!(
            factory.build().manifest().settings.defaults["sandbox_mode"],
            "read_only"
        );

        let kernel = HostKernel::new("desktop");
        kernel
            .mount_plugin(factory.build(), None, None)
            .await
            .unwrap();

        let key = format!("plugin:{TOOLS_PLUGIN_ID}");
        let mut cfg = kernel.context().settings().get_raw(&key).unwrap();
        assert_eq!(cfg["sandbox_mode"], "read_only");

        let matched = kernel
            .routes()
            .match_route(TOOLS_PLUGIN_ID, "GET", "/status")
            .unwrap();
        let req = |p| agistack_runtime::PluginHttpRequest {
            method: "GET".into(),
            plugin_id: TOOLS_PLUGIN_ID.into(),
            relative_path: "/status".into(),
            full_path: format!("/api/v1/p/{TOOLS_PLUGIN_ID}/status"),
            path_params: Default::default(),
            query: Default::default(),
            headers: Default::default(),
            body: Vec::new(),
            principal: p,
            trace_id: String::new(),
        };

        cfg["timeout_ms"] = json!(45_000);
        kernel
            .context()
            .settings()
            .update_checked(&key, cfg, None)
            .unwrap();
        let r1 = (matched.handler)(req(PrincipalContext::local_desktop())).await;
        let b1: Value = serde_json::from_slice(r1.body_bytes()).unwrap();
        assert_eq!(b1["sandbox_mode"], "read_only");

        kernel
            .context()
            .settings()
            .update_checked(&key, json!({ "sandbox_mode": "workspace_write" }), None)
            .unwrap();
        let r2 = (matched.handler)(req(PrincipalContext::local_desktop())).await;
        let b2: Value = serde_json::from_slice(r2.body_bytes()).unwrap();
        assert_eq!(b2["sandbox_mode"], "workspace_write");
        assert_eq!(
            factory.manifest().settings.defaults["sandbox_mode"],
            "read_only"
        );
    }

    #[tokio::test]
    async fn workspace_tools_activate_hydrates_all_persisted_settings_immediately() {
        let ws = tempfile::tempdir().unwrap();
        let plugin = Arc::new(WorkspaceToolsPlugin::from_config(
            std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
            ws.path().to_path_buf(),
            "local".into(),
            SandboxMode::WorkspaceWrite,
            false,
            30_000,
            DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
        ));
        let kernel = HostKernel::new("desktop");
        let persisted = json!({
            "backend": "docker",
            "sandbox_mode": "read_only",
            "allow_network": true,
            "timeout_ms": 45_000,
            "docker_image": "custom-hardened:1.0"
        });
        kernel
            .mount_plugin(Arc::clone(&plugin) as _, Some(persisted), None)
            .await
            .unwrap();

        assert_eq!(plugin.sandbox_settings().0, SandboxBackendMode::Docker);
        assert_eq!(plugin.sandbox_settings().1, SandboxMode::ReadOnly);
        assert!(plugin.sandbox_settings().2);
        assert_eq!(plugin.sandbox_settings().3, "custom-hardened:1.0");
    }
}
