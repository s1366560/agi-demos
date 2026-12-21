//! Authenticate plugin-private commands before dispatching to the same
//! tenant-fenced handlers used by public Agent sessions.
use super::*;
use agistack_harness::PresetCatalog;
use agistack_plugin_sdk::native::{EventRequestHandler, RuntimeError};

pub(crate) const TARGETS: &str = "agent.command.targets";
pub(crate) const OPEN_PRIVATE: &str = "agent.command.open_private";
pub(crate) const STEER_PRIVATE: &str = "agent.command.steer_private";

pub(crate) fn private_caller(
    env: &agistack_plugin_sdk::native::EventEnvelope,
) -> Option<&agistack_plugin_sdk::native::EventEnvelope> {
    (env.payload.get("private") == Some(&Value::Bool(true))).then_some(env)
}

pub(crate) fn register(
    host: &ScopedHostApi,
    topic: &str,
    next: EventRequestHandler,
) -> RuntimeResult<()> {
    host.events_handle(topic, checked(host, next))
}

pub(crate) fn checked(host: &ScopedHostApi, next: EventRequestHandler) -> EventRequestHandler {
    let scoped = host.clone();
    Arc::new(move |env| {
        let next = Arc::clone(&next);
        let scoped = scoped.clone();
        Box::pin(async move {
            if env.payload.get("principal").is_some() {
                return Err(RuntimeError::Other(
                    "payload identity is not accepted".into(),
                ));
            }
            if env.topic == OPEN_PRIVATE || private_caller(&env).is_some() {
                let trusted = !env.source_plugin.trim().is_empty()
                    && !env.tenant_id.trim().is_empty()
                    && !env.user_id.trim().is_empty()
                    && matches!(
                        env.topic.as_str(),
                        OPEN_PRIVATE
                            | STEER_PRIVATE
                            | TOPIC_AGENT_CMD_SEND
                            | TOPIC_AGENT_CMD_CANCEL
                            | TOPIC_AGENT_CMD_STEER
                            | TOPIC_AGENT_CMD_APPROVAL
                            | TOPIC_AGENT_SESSION_EVENTS
                    );
                if !trusted {
                    return Err(RuntimeError::Other("private session".into()));
                }
                scoped.check_principal_permission(
                    &env.to_principal(),
                    "agistack.agent-runtime:write",
                )?;
            }
            next(env).await
        })
    })
}

// The directory is a presentation surface. A previously granted, hidden
// target is still resolvable by its exact ID when the bridge starts a turn.
fn preset_targets(catalog: &PresetCatalog, resolve: Option<&str>) -> Vec<String> {
    const DEFAULT: &str = "agent:default";
    if let Some(target) = resolve {
        let known = target == DEFAULT
            || target
                .strip_prefix("agent:")
                .is_some_and(|id| catalog.get(id).is_some_and(|p| p.enabled && p.id == id));
        return known.then(|| target.to_string()).into_iter().collect();
    }
    std::iter::once(DEFAULT.to_string())
        .chain(
            catalog
                .discoverable()
                .filter(|p| p.id != "default")
                .map(|p| format!("agent:{}", p.id)),
        )
        .collect()
}

impl AgentRuntimePlugin {
    pub(crate) fn register_targets(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.register_live_input(host)?;
        let rt = self.harness.clone();
        let api = host.clone();
        register(
            host,
            OPEN_PRIVATE,
            Arc::new(move |env| {
                let rt = rt.clone();
                let api = api.clone();
                Box::pin(async move {
                    let sid = super::auth::validate_session_id(
                        env.payload["session_id"].as_str().unwrap_or(""),
                    )
                    .map_err(|e| e.into_runtime_error())?;
                    let mut root = None;
                    let mut binding = None;
                    if let Some(raw) = env.payload.get("workspace_binding") {
                        let denied = || RuntimeError::Other("private workspace unavailable".into());
                        if env.source_plugin != "agistack.bot-agent-bridge" {
                            return Err(denied());
                        }
                        if raw == &json!({"no_workspace":true}) {
                            binding = Some(agistack_core::agent::session::SessionWorkspaceBinding::no_workspace());
                        } else {
                            let who = env.to_principal();
                            api.check_principal_permission(
                                &who,
                                "agistack.tools-workspace:execute",
                            )?;
                            if let Some(managed) = raw.get("managed_root") {
                                if raw.as_object().is_none_or(|obj| obj.len() != 1) {
                                    return Err(denied());
                                }
                                let requested = managed.as_str().ok_or_else(denied)?;
                                root = Some(
                                    super::workspace::private_root(
                                        requested,
                                        rt.default_workspace_root(),
                                        api.runtime_profile() == "cloud",
                                        who.is_platform_superadmin(),
                                    )
                                    .await
                                    .ok_or_else(denied)?,
                                );
                            } else {
                                let selection =
                                    serde_json::from_value(raw.clone()).map_err(|_| denied())?;
                                binding = Some(
                                    super::workspace::resolve_binding(&api, &who, selection, None)
                                        .await
                                        .map_err(|_| denied())?,
                                );
                            }
                        }
                    }
                    let bound = binding.is_some() || root.is_some();
                    rt.open_private_session_with_workspace(
                        sid,
                        &env.tenant_id,
                        &env.source_plugin,
                        &env.user_id,
                        root.as_deref(),
                        binding,
                    )
                    .await
                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                    Ok(json!({"opened":true,"session_id":sid,"workspace_bound":bound}))
                })
            }),
        )?;
        let harness = Arc::clone(&self.harness);
        let provider = host.clone();
        register(
            host,
            TARGETS,
            Arc::new(move |env| {
                let rt = Arc::clone(&harness);
                let provider = provider.clone();
                Box::pin(async move {
                    let resolve = env.payload["resolve"].as_str();
                    let ids = super::policy::presets(
                        &provider,
                        &env.to_principal(),
                        rt.presets(),
                        resolve.and_then(|s| s.strip_prefix("agent:")),
                    )
                    .await?;
                    let mut targets = preset_targets(rt.presets(), resolve);
                    targets.retain(|t| {
                        t == "agent:default"
                            || t.strip_prefix("agent:")
                                .is_some_and(|id| ids.iter().any(|v| v == id))
                    });
                    Ok(json!({"targets":targets}))
                })
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_directory_omits_hidden_presets_but_explicit_grants_still_resolve() {
        let catalog = PresetCatalog::from_yaml_str(
            r#"
schema_version: 1
presets:
  - { id: public, name: public, display_name: Public, enabled: true }
  - { id: private, name: internal, display_name: Internal, enabled: true, discoverable: false }
  - { id: off, name: off, display_name: Disabled, enabled: false }
"#,
        )
        .unwrap();
        assert_eq!(
            preset_targets(&catalog, None),
            ["agent:default", "agent:public"]
        );
        assert_eq!(
            preset_targets(&catalog, Some("agent:private")),
            ["agent:private"]
        );
        assert_eq!(
            preset_targets(&catalog, Some("agent:default")),
            ["agent:default"]
        );
        for id in [
            "agent:off",
            "agent:internal",
            "agent:missing",
            "bot:private",
        ] {
            assert!(preset_targets(&catalog, Some(id)).is_empty());
        }
    }
}
