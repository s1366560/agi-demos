//! One typed lease per mount. Workspace notifications are invalidations only.
//! Roots are always obtained directly from the active workspace authority.
use super::*;
use std::{collections::BTreeMap, sync::Weak};

const CAP_DEV_WORKSPACE: &str = "capability:dev-workspace";
const CONNECT: &str = "mcp.server.connect";
const DISCONNECT: &str = "mcp.server.disconnect";

#[derive(Default)]
struct Connection {
    cleanup_registered: bool,
    error: Option<&'static str>,
    // Only a confirmed empty catalog or an already spawned peer closing
    // during the handshake can represent an unchanged offline installation.
    offline: bool,
    workspace: Option<(String, u64)>,
    workspace_provider: Option<String>,
}

// Each manager tracks its own published mount. Only a singleton optional
// server can be compared without dropping a sibling's readiness constraint.
#[derive(Clone, Default)]
pub(crate) struct PublishedSidecars(Arc<std::sync::Mutex<BTreeMap<String, Weak<LiveSidecar>>>>);

impl PublishedSidecars {
    pub(super) async fn prepare(
        &self,
        server: &Arc<LiveSidecar>,
        replacing: bool,
        required: bool,
    ) -> RuntimeResult<()> {
        let manifest = server.host.manifest();
        let optional = !required
            && manifest.runtime.kind == PluginRuntimeKind::Mcp
            && manifest.runtime.mcp_servers.len() == 1;
        let id = server.host.plugin_id().to_owned();
        let current = server.state.lock().await;
        let mut held = None;
        if let Some(code) = current.error.filter(|_| required || replacing) {
            if optional && current.offline {
                let old = self.0.lock().ok().and_then(|map| map.get(&id)?.upgrade());
                held = old
                    .filter(|old| server.same_target(old))
                    .and_then(|old| old.state.clone().try_lock_owned().ok())
                    .filter(|prior| {
                        prior.offline
                            && prior.error == current.error
                            && prior.workspace == current.workspace
                            && prior.workspace_provider == current.workspace_provider
                    });
            }
            if held.is_none() {
                let action = if replacing {
                    "replacement deferred"
                } else {
                    "activation failed"
                };
                return Err(agistack_runtime::RuntimeError::Other(format!(
                    "MCP sidecar '{}' not ready ({code}): {action}",
                    server.lease.name
                )));
            }
        }
        if !optional {
            return Ok(());
        }
        // Keep a workspace refresh from restoring the old connection between
        // comparison and cutover. A discarded draft drops this guard as well.
        let published = self.clone();
        let weak = Arc::downgrade(server);
        server.host.on_published(move || async move {
            drop(held);
            let mut entries = published.0.lock().unwrap_or_else(|e| e.into_inner());
            entries.retain(|_, value| value.strong_count() != 0);
            entries.insert(id, weak);
        })
    }
}

pub(super) struct LiveSidecar {
    host: ScopedHostApi,
    resolved: ResolvedMcpServer,
    lease: McpSidecarRequest,
    state: Arc<Mutex<Connection>>,
}

impl LiveSidecar {
    fn same_target(&self, old: &Self) -> bool {
        if old.host.effects().state() != agistack_runtime::EffectState::Active
            || old.host.has_published_replacement()
            || !self.host.manifest().runtime.parallel
            || !self.resolved.config["program_sha256"].is_string()
        {
            return false;
        }
        let new = &self.host.manifest().runtime.mcp_servers[0];
        let before = &old.host.manifest().runtime.mcp_servers[0];
        let Some(program) = new["program"].as_str() else {
            return false;
        };
        if before["sidecar_bin"] != program
            || before["workspace_snapshot"] != new["workspace_snapshot"]
            || (!old.resolved.config["program_sha256"].is_string()
                && old.resolved.command.as_deref() != Some(&resolve_sidecar_bin("", program)))
        {
            return false;
        }
        // Compare the effective invocation after settings expansion. A signed
        // program has a new private pathname and digest for every release.
        let target = |server: &Self| {
            let mut config = server.resolved.config.clone();
            if let Some(object) = config.as_object_mut() {
                object.remove("program_sha256");
                object.remove("command");
            }
            config
        };
        target(self) == target(old)
    }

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
            state: Default::default(),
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

    async fn refresh(&self, scoped: bool, replacing: bool) {
        let mut state = self.state.lock().await;
        state.offline = false;
        let system = PrincipalContext::system();
        let mut config = self.resolved.config.clone();
        let host = &self.host;
        if self.resolved.override_denied {
            state.error = Some("program_override_denied");
            return;
        }
        state.workspace = None;
        state.workspace_provider = None;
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
            state.workspace = Some((root.to_owned(), revision));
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
            Ok(reply) if reply["error"] == "no_tools" => {
                state.offline = reply["connected"] == false && reply["tool_count"] == 0;
                Some("no_tools")
            }
            Err(agistack_runtime::RuntimeError::Other(s))
                if s == "MCP sidecar closed during handshake" =>
            {
                state.offline = true;
                Some("connection_failed")
            }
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
            state.offline = false;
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
            "workspace_revision": state.workspace.as_ref().map(|(_, revision)| revision),
            "program_sha256": self.resolved.config.get("program_sha256"),
        })
    }
}
