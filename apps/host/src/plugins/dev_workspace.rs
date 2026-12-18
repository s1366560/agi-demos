use super::dev_workspace_registry::DesktopFolders;
#[cfg(test)]
pub use agistack_dev_workspace_contracts::DEV_WORKSPACE_PLUGIN_ID;
pub(super) type DevWorkspaceFactory = agistack_dev_workspace::DevWorkspaceFactory<DesktopFolders>;
#[cfg(test)]
pub(super) type DevWorkspacePlugin = agistack_dev_workspace::DevWorkspacePlugin<DesktopFolders>;

#[cfg(test)]
mod terminal_tests {
    use super::*;
    use agistack_plugins::PluginManager;
    use agistack_ptc_wasm::WasmtimePtcRuntime;
    use agistack_runtime::{
        ws_channel_pair, HostKernel, PluginHttpRequest, PluginWsSession, PrincipalContext,
        ScopedWsPort, WsFrame, WsStream,
    };
    use serde_json::{json, Value};
    use std::sync::Arc;

    async fn request(
        kernel: &HostKernel,
        method: &str,
        path: &str,
        principal: &PrincipalContext,
    ) -> (u16, Value) {
        let route = kernel
            .routes()
            .match_route(DEV_WORKSPACE_PLUGIN_ID, method, path)
            .unwrap();
        let response = (route.handler)(PluginHttpRequest {
            method: method.to_owned(),
            plugin_id: DEV_WORKSPACE_PLUGIN_ID.to_owned(),
            relative_path: path.to_owned(),
            full_path: route.info.full_path,
            path_params: route.path_params,
            query: Default::default(),
            headers: Default::default(),
            body: Vec::new(),
            principal: principal.clone(),
            trace_id: "pty-test".into(),
        })
        .await;
        (
            response.status,
            serde_json::from_slice(response.body_bytes()).unwrap(),
        )
    }

    #[tokio::test]
    async fn a_published_pool_survives_draft_rollback_and_retiring_a_predecessor() {
        use agistack_runtime::PluginFactory;
        let dir = tempfile::tempdir().unwrap();
        let kernel = HostKernel::new("desktop");
        let factory = DevWorkspaceFactory::new(dir.path().canonicalize().unwrap());
        let row = DEV_WORKSPACE_PLUGIN_ID;
        let owner = PrincipalContext::local_desktop();
        kernel
            .mount_plugin(factory.build(), None, None)
            .await
            .unwrap();
        let (status, created) = request(&kernel, "POST", "/terminals", &owner).await;
        assert_eq!(status, 200);
        for commit in [false, true] {
            let batch = kernel.defer_lifecycle([row].into_iter()).unwrap();
            batch.preserve_executions(row).unwrap();
            batch
                .view()
                .run(async {
                    kernel.unload_plugin(row, false).await.unwrap();
                    kernel
                        .mount_plugin(factory.build(), None, None)
                        .await
                        .unwrap();
                })
                .await;
            if commit {
                batch.commit().await;
            } else {
                batch.rollback().await;
            }
            let (status, items) = request(&kernel, "GET", "/terminals", &owner).await;
            assert_eq!(status, 200);
            assert_eq!(items[0]["terminal_id"], created["terminal_id"]);
            assert_eq!(items[0]["alive"], true);
        }
        kernel.unload_plugin(row, false).await.unwrap();
        kernel
            .mount_plugin(factory.build(), None, None)
            .await
            .unwrap();
        assert_eq!(
            request(&kernel, "GET", "/terminals", &owner).await,
            (200, json!([]))
        );
        kernel.dispose().await;
    }

    #[tokio::test]
    async fn standalone_terminals_are_scoped_by_tenant_and_user() {
        let dir = tempfile::tempdir().unwrap();
        let kernel = HostKernel::new("desktop");
        let pm = PluginManager::new(
            "desktop",
            dir.path(),
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        let mounted = dir.path().join("mounted");
        std::fs::create_dir(&mounted).unwrap();
        pm.register_native_plugin(Arc::new(DevWorkspaceFactory::new(mounted.clone())));
        pm.bootstrap_all(&[DEV_WORKSPACE_PLUGIN_ID.to_owned()])
            .await;
        let owner = PrincipalContext::local_desktop();
        let (status, created) = request(&kernel, "POST", "/terminals", &owner).await;
        assert_eq!(status, 200);
        assert_eq!(created["session_id"], Value::Null);
        let id = created["terminal_id"].as_str().unwrap();
        let path = format!("/terminals/{id}");
        for other in [
            PrincipalContext {
                tenant_id: "another".into(),
                ..owner.clone()
            },
            PrincipalContext {
                user_id: "another".into(),
                ..owner.clone()
            },
        ] {
            assert_eq!(
                request(&kernel, "GET", "/terminals", &other).await,
                (200, json!([]))
            );
            assert_eq!(request(&kernel, "DELETE", &path, &other).await.0, 404);
            let route = kernel
                .ws_routes()
                .match_ws(DEV_WORKSPACE_PLUGIN_ID, &path)
                .unwrap();
            let ((_tx, mut output), (sink, stream)) = ws_channel_pair(4);
            let ws = PluginWsSession {
                plugin_id: DEV_WORKSPACE_PLUGIN_ID.to_owned(),
                relative_path: path.clone(),
                path_params: route.path_params,
                query: Default::default(),
                principal: other,
                stream: Box::new(stream),
                sink: Box::new(sink),
            };
            tokio::time::timeout(std::time::Duration::from_secs(2), (route.handler)(ws))
                .await
                .unwrap();
            assert_eq!(output.next_frame().await, Some(WsFrame::Close));
        }
        assert_eq!(
            request(&kernel, "GET", "/terminals", &owner).await.1[0]["terminal_id"],
            id
        );
        assert_eq!(request(&kernel, "DELETE", &path, &owner).await.0, 200);
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let original = dir.path().join("original");
            std::fs::rename(&mounted, original).unwrap();
            std::os::unix::fs::symlink(outside.path(), &mounted).unwrap();
            assert_eq!(request(&kernel, "POST", "/terminals", &owner).await.0, 403);
        }
        kernel.dispose().await;
    }
}

#[cfg(test)]
#[path = "dev_workspace_git_tests.rs"]
mod git_tests;
