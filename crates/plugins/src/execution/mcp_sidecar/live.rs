//! One typed lease per mount. Workspace notifications are invalidations only.
//! Roots are always obtained directly from the active workspace authority.
use super::*;

const WORKSPACE: &str = "agistack.dev-workspace";
const CONNECT: &str = "mcp.server.connect";
const DISCONNECT: &str = "mcp.server.disconnect";

#[derive(Default)]
struct Connection {
    acquired: bool,
    error: Option<&'static str>,
    revision: Option<u64>,
}

pub(super) struct LiveSidecar {
    host: ScopedHostApi,
    resolved: ResolvedMcpServer,
    lease: McpSidecarRequest,
    state: Mutex<Connection>,
}

impl LiveSidecar {
    pub(super) async fn mount(
        host: &ScopedHostApi,
        plugin_id: &str,
        resolved: ResolvedMcpServer,
        scoped: bool,
    ) -> RuntimeResult<Arc<Self>> {
        let this = Arc::new(Self {
            host: host.clone(),
            lease: McpSidecarRequest {
                plugin_id: plugin_id.to_string(),
                instance_id: uuid::Uuid::new_v4().to_string(),
                name: resolved.name.clone(),
                config: None,
            },
            resolved,
            state: Mutex::default(),
        });
        if scoped {
            for topic in [
                "workspace.switched",
                "workspace.reload",
                "host.plugin.activated",
                "host.plugin.deactivated",
            ] {
                let server = Arc::clone(&this);
                host.events_subscribe(
                    topic,
                    "*",
                    Arc::new(move |event| {
                        let server = Arc::clone(&server);
                        Box::pin(async move {
                            let workspace =
                                event.source_plugin == WORKSPACE && event.caller_superadmin;
                            let lifecycle = event.source_plugin == "host"
                                && event.payload["plugin_id"] == WORKSPACE;
                            if workspace || lifecycle {
                                server.refresh(true).await;
                            }
                        })
                    }),
                )?;
            }
        }
        this.refresh(scoped).await;
        Ok(this)
    }

    async fn refresh(&self, scoped: bool) {
        let mut state = self.state.lock().await;
        let system = PrincipalContext::system();
        let mut config = self.resolved.config.clone();
        let host = &self.host;
        if state.acquired {
            // Do not leave a client for the old project in the tool catalog.
            if host
                .events_request(&system, DISCONNECT, json!(&self.lease))
                .await
                .is_err()
            {
                state.error = Some("disconnect_denied");
                return;
            }
        }
        state.revision = None;
        if scoped {
            let reply = host
                .events_request_to(&system, WORKSPACE, "workspace.snapshot", json!({}))
                .await
                .ok();
            let root = reply.as_ref().and_then(|r| r["root"].as_str());
            let revision = reply.as_ref().and_then(|r| r["revision"].as_u64());
            let (Some(root), Some(revision)) =
                (root.filter(|r| !r.is_empty()), revision.filter(|r| *r > 0))
            else {
                state.error = Some("workspace_unavailable");
                return;
            };
            state.revision = Some(revision);
            config["cwd"] = json!(root);
        }
        let request = McpSidecarRequest {
            config: Some(config),
            ..self.lease.clone()
        };
        let reply = if state.acquired {
            // The original cleanup envelope is still bound to this lease.
            host.events_request(&system, CONNECT, json!(request)).await
        } else {
            host.events_request_with_cleanup(
                &system,
                CONNECT,
                json!(request),
                DISCONNECT,
                json!(&self.lease),
            )
            .await
        };
        state.error = match reply {
            Ok(reply) if reply["connected"] != false => {
                state.acquired = true;
                None
            }
            Err(agistack_runtime::RuntimeError::PermissionDenied { .. }) => {
                Some("permission_denied")
            }
            _ => Some("connection_failed"),
        };
        if let Some(code) = state.error {
            tracing::warn!(plugin = %self.lease.plugin_id, server = %self.lease.name, code, "MCP sidecar unavailable");
        }
    }

    pub(super) async fn status(&self, principal: &PrincipalContext) -> Value {
        let state = self.state.lock().await;
        let mut error = state.error;
        let mut tool_count = 0;
        if error.is_none() {
            match self
                .host
                .events_request(principal, "mcp.server.status", json!(&self.lease))
                .await
            {
                Ok(status) if status["connected"] == true => {
                    tool_count = status["tool_count"].as_u64().unwrap_or_default();
                }
                Ok(_) => error = Some("disconnected"),
                Err(_) => error = Some("status_unavailable"),
            }
        }
        json!({
            "name": self.lease.name,
            "command": self.resolved.command.as_deref().and_then(|p| std::path::Path::new(p).file_name()).and_then(|s| s.to_str()),
            "connected": error.is_none(),
            "error": error,
            "retryable": error.is_some() && error != Some("permission_denied"),
            "tool_count": tool_count,
            "workspace_revision": state.revision,
        })
    }
}
