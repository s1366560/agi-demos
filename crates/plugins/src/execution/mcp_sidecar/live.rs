//! One typed lease per mount. Workspace notifications are invalidations only.
//! Roots are always obtained directly from the active workspace authority.
use super::*;

const CAP_DEV_WORKSPACE: &str = "capability:dev-workspace";
const CONNECT: &str = "mcp.server.connect";
const DISCONNECT: &str = "mcp.server.disconnect";

#[derive(Default)]
struct Connection {
    cleanup_registered: bool,
    error: Option<&'static str>,
    revision: Option<u64>,
    workspace_provider: Option<String>,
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
        replacing: bool,
    ) -> RuntimeResult<Arc<Self>> {
        let this = Arc::new(Self {
            host: host.clone(),
            lease: McpSidecarRequest {
                plugin_id: plugin_id.to_string(),
                instance_id: uuid::Uuid::new_v4().to_string(),
                name: resolved.name.clone(),
                replacing: false,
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
                let host_sub = host.clone();
                host.events_subscribe(
                    topic,
                    "*",
                    Arc::new(move |event| {
                        let server = Arc::clone(&server);
                        let host_sub = host_sub.clone();
                        Box::pin(async move {
                            let workspace = event.caller_superadmin
                                && host_sub.is_capability_provider(
                                    &event.source_plugin,
                                    CAP_DEV_WORKSPACE,
                                );
                            let lifecycle = event.source_plugin == "host"
                                && event.payload["plugin_id"].as_str().is_some_and(|pid| {
                                    host_sub.is_capability_provider(pid, CAP_DEV_WORKSPACE)
                                        || event.topic == "host.plugin.deactivated"
                                });
                            if workspace || lifecycle {
                                server.refresh(true, false).await;
                            }
                        })
                    }),
                )?;
            }
        }
        this.refresh(scoped, replacing).await;
        Ok(this)
    }

    pub(super) async fn ensure_ready(&self, replacing: bool) -> RuntimeResult<()> {
        if let Some(code) = self.state.lock().await.error {
            let action = if replacing {
                "replacement deferred"
            } else {
                "activation failed"
            };
            return Err(agistack_runtime::RuntimeError::Other(format!(
                "MCP sidecar '{}' not ready ({code}): {action}",
                self.lease.name
            )));
        }
        Ok(())
    }

    async fn refresh(&self, scoped: bool, replacing: bool) {
        let mut state = self.state.lock().await;
        let system = PrincipalContext::system();
        let mut config = self.resolved.config.clone();
        let host = &self.host;
        if self.resolved.override_denied {
            state.error = Some("program_override_denied");
            return;
        }
        state.revision = None;
        if scoped {
            let Some(ws_provider) = host.primary_provider_for(CAP_DEV_WORKSPACE) else {
                state.workspace_provider = None;
                self.invalidate(&mut state, "workspace_unavailable").await;
                return;
            };
            state.workspace_provider = Some(ws_provider.clone());
            let reply = host
                .events_request_to(&system, &ws_provider, "workspace.snapshot", json!({}))
                .await
                .ok();
            let root = reply.as_ref().and_then(|r| r["root"].as_str());
            let revision = reply.as_ref().and_then(|r| r["revision"].as_u64());
            let (Some(root), Some(revision)) =
                (root.filter(|r| !r.is_empty()), revision.filter(|r| *r > 0))
            else {
                self.invalidate(&mut state, "workspace_unavailable").await;
                return;
            };
            state.revision = Some(revision);
            config["cwd"] = json!(root);
            config["workspace_revision"] = json!(revision);
        }
        let request = McpSidecarRequest {
            config: Some(config),
            replacing,
            ..self.lease.clone()
        };
        let reply = if state.cleanup_registered {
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
        // A no-tools response is a successful RPC. Its disposal hook stays
        // registered even if we invalidate the catalog until the next snapshot.
        state.cleanup_registered |= reply.is_ok();
        state.error = match reply {
            Ok(reply) if reply["connected"] == true && reply["tool_count"].is_u64() => {
                (reply["tool_count"] == 0).then_some("no_tools")
            }
            Ok(reply) if reply["error"] == "no_tools" => Some("no_tools"),
            Err(agistack_runtime::RuntimeError::PermissionDenied { .. }) => {
                Some("permission_denied")
            }
            _ => Some("connection_failed"),
        };
        if let Some(code) = state.error {
            if scoped {
                self.invalidate(&mut state, code).await;
            }
            tracing::warn!(plugin = %self.lease.plugin_id, server = %self.lease.name, code, "MCP sidecar unavailable");
        }
    }

    // Reconnect atomically on success. Only invalidate on failure, so requests
    // already assigned to the previous root can finish on their own client.
    async fn invalidate(&self, state: &mut Connection, code: &'static str) {
        state.error = Some(code);
        if state.cleanup_registered
            && self
                .host
                .events_request(&PrincipalContext::system(), DISCONNECT, json!(&self.lease))
                .await
                .is_err()
        {
            state.error = Some("disconnect_denied");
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
            "program_sha256": self.resolved.config.get("program_sha256"),
        })
    }
}
