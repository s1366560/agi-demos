//! Bot plugin. Only this boundary knows the Host, user roles and plugin topics.
pub mod bot_ports;
mod legacy;
mod routes;
use agistack_bot_protocol::*;
use agistack_bot_runtime::{Caller, MeteringBinding, Owner, Ports, Runtime, Store};
use agistack_contracts::recovery::{FailureDomain, FailureInfo};
use agistack_plugin_sdk::native::PluginFactory;
use agistack_plugin_sdk::native::{
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2, PrincipalContext, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use routes::{failure_response, handle};
use serde_json::{json, Value};
use std::sync::Arc;

const ID: &str = "agistack.bot";
const USE: &str = "agistack.bot:use";
const STORE: &str = agistack_plugin_sdk::native::journal::JOURNAL_CAPABILITY;
const ACTIVATED: &str = "host.plugin.activated";
const SUBSCRIBE: &str = "event:subscribe:host.plugin.activated";

pub const LEGACY_GRANT: (&str, &str, &str) = (ID, "storage:bot:self", STORE);

const V0_4_0_ROUTES: &[&str] = &[
    "/bootstrap",
    "/sections",
    "/privacy/release",
    "/rooms/stop",
    "/rooms/todos",
    "/rooms/tasks",
    "/rooms/goal",
    "/memories/journal",
    "/memories/undo",
    "/search",
    "/side",
    "/side/{id}",
    "/usage",
    "/bots/batch-model",
];

#[derive(Clone, Default)]
pub struct BotFactory(agistack_bot_runtime::Publication);

impl PluginFactory for BotFactory {
    fn manifest(&self) -> PluginManifestV2 {
        crate::manifest()
    }
    fn legacy_guest_contract(&self, _profile: &str, version: &str) -> Option<PluginManifestV2> {
        let is_pre_v2 = matches!(version, "0.2.1" | "0.2.2" | "0.2.3");
        let is_v0_3 = matches!(
            version,
            "0.3.0" | "0.3.1" | "0.3.2" | "0.3.3" | "0.3.4" | "0.3.5" | "0.3.6"
        );
        if !is_pre_v2 && !is_v0_3 {
            return None;
        }
        let mut old = crate::manifest();
        old.version = version.to_string();
        // Pre-0.4.0 guests lack the 0.4.0 team/mission/memory/console routes and grants.
        old.permissions.required.retain(|grant| {
            grant
                .strip_prefix("route:register:")
                .is_none_or(|path| !V0_4_0_ROUTES.contains(&path))
        });
        old.routes
            .retain(|route| !V0_4_0_ROUTES.contains(&route.path.as_str()));
        if is_pre_v2 {
            // Polling 0.2.1-0.2.3 guests also lack parallel leases, V2 event grants, and SSE streaming.
            old.runtime.parallel = false;
            old.permissions.required.retain(|grant| {
                !matches!(
                    grant.as_str(),
                    "event:publish:bot.v2.changed"
                        | "event:subscribe:bot.v2.event.bridge"
                        | "route:register:/stream"
                )
            });
            old.events
                .publishes
                .retain(|spec| spec.topic != TOPIC_BOT_CHANGED_V2);
            old.events
                .subscribes
                .retain(|spec| spec.topic != TOPIC_BRIDGE_EVENT_V2);
            old.routes.retain(|route| route.path != "/stream");
        }
        Some(old)
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(self.clone())
    }
}

struct Providers {
    host: ScopedHostApi,
    claims: tokio::sync::Mutex<()>,
}

fn is_legacy_decision_version(version: &str) -> bool {
    matches!(
        version,
        "0.2.1"
            | "0.2.2"
            | "0.2.3"
            | "0.3.0"
            | "0.3.1"
            | "0.3.2"
            | "0.3.3"
            | "0.3.4"
            | "0.3.5"
            | "0.3.6"
    )
}

fn expected_decision_contract(version: &str, observe: bool, direct: bool) -> Value {
    if is_legacy_decision_version(version) {
        agistack_bot_contracts::decisions::legacy_contract(observe, direct)
    } else {
        agistack_bot_contracts::decisions::contract(observe, direct)
    }
}

fn validate_decision_policy(
    version: &str,
    observe: bool,
    direct: bool,
    system: String,
    tool: Value,
) -> Result<(String, Value), String> {
    let expected = expected_decision_contract(version, observe, direct);
    if system.trim().is_empty()
        || system.len() > 4096
        || tool["name"] != expected["name"]
        || tool["parameters"] != expected["parameters"]
        || !tool["description"].is_string()
    {
        return Err("invalid Bot decision protocol".into());
    }
    Ok((system, tool))
}

fn caller(p: &PrincipalContext) -> Caller {
    let mut auth = p.clone();
    auth.email.clear();
    auth.permissions.clear();
    Caller {
        owner: Owner {
            tenant: p.tenant_id.clone(),
            user: p.user_id.clone(),
        },
        auth: json!(auth),
    }
}

impl Providers {
    fn principal(&self, c: &Caller) -> Result<PrincipalContext, String> {
        let p: PrincipalContext =
            serde_json::from_value(c.auth.clone()).map_err(|_| "missing authentication")?;
        if p.tenant_id != c.owner.tenant || p.user_id != c.owner.user {
            return Err("owner mismatch".into());
        }
        if self.host.verify_identity(&p).is_err() {
            return Err("membership changed".into());
        }
        self.host
            .require_capability(&p.tenant_id, STORE)
            .map_err(|_| "storage grant revoked")?;
        self.host
            .check_principal_permission(&p, USE)
            .map_err(|_| "Bot permission revoked")?;
        Ok(p)
    }
    async fn capabilities(&self, c: &Caller) -> BotCapabilities {
        let catalog = self
            .request(c, "tools.catalog", json!({}))
            .await
            .unwrap_or_default();
        let mut endpoints = None;
        let mut targets = Vec::new();
        for topic in ["bot.agent.v1", "bot.acp.v1"] {
            if let Ok(v) = self.request(c, topic, json!({"action":"list"})).await {
                if topic == "bot.acp.v1" {
                    endpoints = serde_json::from_value(v["endpoints"].clone()).ok();
                }
                targets.extend(
                    v["targets"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|t| t.as_str().map(String::from)),
                );
            }
        }
        let models = self
            .request(c, bot_ports::MODELS, json!({}))
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok());
        BotCapabilities {
            system_folders: catalog["system_folders"].as_bool(),
            endpoints,
            models,
            targets,
            root: catalog["root"].as_str().unwrap_or_default().into(),
            tools: catalog["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["name"].as_str().map(String::from))
                .collect(),
        }
    }
}
#[async_trait]
impl Ports for Providers {
    fn is_current(&self) -> bool {
        self.host.is_current()
    }
    fn bind_work(
        &self,
        c: &Caller,
        _task: &str,
    ) -> Result<Option<agistack_plugin_sdk::native::ExecutionBinding>, String> {
        self.host
            .bind_execution(&self.principal(c)?)
            .map(Some)
            .map_err(|_| "Bot admission failed".into())
    }

    async fn route(&self, c: &Caller, conversation: &str) -> Result<(String, String), String> {
        if !self.host.has_stream_policy() {
            let (kind, id) = conversation.split_once(':').ok_or("invalid conversation")?;
            return Ok((kind.into(), id.into()));
        }
        let reply = self
            .host
            .stream_policy(
                &self.principal(c)?,
                "bot.receive",
                json!({"conversation_id":conversation}),
            )
            .await
            .map_err(|_| "invalid conversation")?;
        serde_json::from_value(reply).map_err(|_| "invalid conversation".into())
    }

    async fn decision_policy(
        &self,
        c: &Caller,
        observe: bool,
        direct: bool,
        report: bool,
    ) -> Result<(String, Value), String> {
        let ver = self.host.manifest().version.as_str();
        let expected = expected_decision_contract(ver, observe, direct);
        if !self.host.has_stream_policy() {
            return Ok((
                agistack_bot_contracts::decisions::instruction(observe, direct || report).into(),
                expected,
            ));
        }
        let reply = self
            .host
            .stream_policy(
                &self.principal(c)?,
                "bot.execute",
                json!({"observe":observe,"direct":direct,"report":report}),
            )
            .await
            .map_err(|_| "Bot policy failed")?;
        let (system, tool): (String, Value) =
            serde_json::from_value(reply).map_err(|_| "invalid Bot policy")?;
        // The signed package owns prompts and the decision description. It
        // cannot replace the audited structured call or widen its argument schema.
        validate_decision_policy(ver, observe, direct, system, tool)
    }

    async fn delegation_topic(&self, c: &Caller, target: &str) -> Result<String, String> {
        if !self.host.has_stream_policy() {
            return Ok(if target.starts_with("acp:") {
                "bot.acp.v1"
            } else {
                "bot.agent.v1"
            }
            .into());
        }
        let reply = self
            .host
            .stream_policy(&self.principal(c)?, "bot.route", json!({"target":target}))
            .await
            .map_err(|_| "Bot routing failed")?;
        serde_json::from_value(reply).map_err(|_| "invalid Bot transport".into())
    }

    async fn metering_binding(
        &self,
        c: &Caller,
        provider: &str,
        model: &str,
    ) -> Result<MeteringBinding, String> {
        let snapshot = self
            .request(
                c,
                bot_ports::MODELS,
                json!({"metering":true,"provider":provider,"model":model}),
            )
            .await?;
        let field = |key: &str| {
            snapshot[key]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .ok_or_else(|| "Model unavailable".to_string())
        };
        let limit = |key: &str| {
            snapshot["limits"][key]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
        };
        Ok(MeteringBinding {
            provider: field("provider")?,
            model: field("model")?,
            context_limit: limit("context"),
            input_limit: limit("input"),
            output_limit: limit("output"),
        })
    }

    fn authorized(&self, caller: &Caller, topic: &str) -> bool {
        let Ok(principal) = self.principal(caller) else {
            return false;
        };
        let permission = match topic {
            "" => return true,
            bot_ports::GENERATE => "agistack.llm-router:generate",
            bot_ports::WORKSPACE => "agistack.tools-workspace:execute",
            bot_ports::MCP => "agistack.mcp:execute",
            "bot.agent.v1" => "agistack.agent-runtime:write",
            "bot.acp.v1" => "agistack.bot-acp:use",
            _ => return false,
        };
        self.host
            .require_capability(&principal.tenant_id, &format!("event:request:{topic}"))
            .is_ok()
            && if self.host.is_current() {
                self.host
                    .check_principal_permission(&principal, permission)
                    .is_ok()
            } else {
                bot_ports::permission(&self.host, &principal, topic, permission).is_ok()
            }
    }

    fn ready(&self, caller: &Caller, topic: &str) -> bool {
        bot_ports::provider(&self.host, &caller.owner.tenant, topic).is_ok()
    }

    async fn changed(&self, c: &Caller, revision: i64) {
        if let Ok(p) = self.principal(c) {
            let payload = json!({"version":VERSION,"revision":revision});
            let _ = self
                .host
                .events_publish(&p, "bot.v1.changed", payload.clone())
                .await;
            if self
                .host
                .require_capability(
                    &p.tenant_id,
                    &format!("event:publish:{TOPIC_BOT_CHANGED_V2}"),
                )
                .is_ok()
            {
                let _ = self
                    .host
                    .events_publish(&p, TOPIC_BOT_CHANGED_V2, payload)
                    .await;
            }
        }
    }

    async fn resolve_folder(&self, c: &Caller, path: &str) -> Option<String> {
        let p = self.principal(c).ok()?;
        let h = &self.host;
        let binding = h.bind_execution(&p).ok()?;
        binding
            .run(async {
                if let Ok(folder) = bot_ports::system_folder(h, &p, path, true).await {
                    if !folder.path.trim().is_empty() {
                        return Some(folder.path);
                    }
                }
                bot_ports::catalog_for(h, &p, path)
                    .await
                    .ok()
                    .and_then(|v| {
                        v["root"]
                            .as_str()
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_owned)
                    })
            })
            .await
    }

    async fn request(&self, c: &Caller, topic: &str, input: Value) -> Result<Value, String> {
        let p = self.principal(c)?;
        let h = &self.host;
        let binding = h
            .bind_execution(&p)
            .map_err(|_| "Bot request unavailable")?;
        binding
            .run(async {
                let result = match topic {
                    "workspace.snapshot" => bot_ports::workspace_snapshot(h, &p, input).await,
                    "tools.inventory" => {
                        let folder = input["workspace"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or("Missing authorized workspace")?;
                        bot_ports::source_inventory(h, &p, folder).await
                    }
                    "tools.catalog" => {
                        match input["workspace"].as_str().filter(|w| !w.is_empty()) {
                            Some(ws) if input["check_terminal"] == true => {
                                bot_ports::resolve_catalog(
                                    h,
                                    &p,
                                    ws,
                                    true,
                                    input["client_sandbox"] == true,
                                )
                                .await
                            }
                            Some(ws) => bot_ports::catalog_for(h, &p, ws).await,
                            None => bot_ports::catalog(h, &p).await,
                        }
                    }
                    bot_ports::REFERENCE => bot_ports::request(h, &p, topic, input).await,
                    "tools.invoke" => bot_ports::execute(h, &p, input).await,
                    bot_ports::GENERATE | bot_ports::MODELS => {
                        bot_ports::permission(h, &p, topic, "agistack.llm-router:generate")
                            .map_err(|_| "model access denied")?;
                        bot_ports::request(h, &p, topic, input).await
                    }
                    "bot.agent.v1" => {
                        bot_ports::permission(h, &p, topic, "agistack.agent-runtime:write")
                            .map_err(|_| "Agent unavailable or denied")?;
                        bot_ports::request(h, &p, topic, input).await
                    }
                    "acp.preview" => {
                        bot_ports::permission(h, &p, "bot.acp.v1", "agistack.bot-acp:use")
                            .map_err(|_| "ACP unavailable or denied")?;
                        bot_ports::preview_acp(h, &p, input).await
                    }
                    "bot.acp.v1" => {
                        bot_ports::permission(h, &p, topic, "agistack.bot-acp:use")
                            .map_err(|_| "ACP unavailable or denied")?;
                        bot_ports::dispatch_acp(h, &p, input).await
                    }
                    _ => return Err("unknown Bot operation".into()),
                };
                result.map_err(|e| match e {
                    RuntimeError::Other(msg)
                        if matches!(topic, "llm.bot.generate" | bot_ports::REFERENCE) =>
                    {
                        msg
                    }
                    _ => format!("Provider unavailable or permission denied for {topic}"),
                })
            })
            .await
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for BotFactory {
    fn manifest(&self) -> PluginManifestV2 {
        crate::manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let store = Store::new(host.journal(USE)?);
        let ports = Arc::new(Providers {
            host: host.clone(),
            claims: tokio::sync::Mutex::new(()),
        });
        let rt = Runtime::new(store, ports.clone()).with_publication(
            &self.0,
            host.policy_artifact().unwrap_or(&host.manifest().version),
        );
        if host.require_capability("default", SUBSCRIBE).is_ok() {
            let scheduler = rt.clone();
            host.events_subscribe(
                ACTIVATED,
                "*",
                Arc::new(move |env| {
                    if env.source_plugin == "host" {
                        scheduler.wake();
                    }
                    Box::pin(async {})
                }),
            )?;
        }
        let bridge_sub_cap = format!("event:subscribe:{TOPIC_BRIDGE_EVENT_V2}");
        if host.require_capability("default", &bridge_sub_cap).is_ok() {
            let runtime = rt.clone();
            let bridge_ports = ports.clone();
            host.events_subscribe_with_journal(
                TOPIC_BRIDGE_EVENT_V2,
                "*",
                USE,
                move |env, journal| {
                    let runtime = runtime.with_store(Store::new(journal));
                    let bridge_ports = bridge_ports.clone();
                    async move {
                        let (topic, prefix) = match env.source_plugin.as_str() {
                            "agistack.bot-agent-bridge" => ("bot.agent.v1", "agent:"),
                            "agistack.bot-acp" => ("bot.acp.v1", "acp:"),
                            _ => return,
                        };
                        let caller = caller(&env.to_principal());
                        let Ok(event) = serde_json::from_value::<BotDomainEvent>(env.payload)
                        else {
                            return;
                        };
                        if event.source != topic || !event.target.starts_with(prefix) {
                            return;
                        }
                        let owner = Owner {
                            tenant: env.tenant_id,
                            user: env.user_id,
                        };
                        if let Ok(true) = runtime.ingest_bridge_event(&owner, event).await {
                            if let Ok(status) = runtime.status(&owner).await {
                                bridge_ports.changed(&caller, status.revision).await;
                            }
                        }
                    }
                },
            )?;
        }
        for route in &host.manifest().routes {
            let (method, path) = (route.method.as_str(), route.path.as_str());
            if (path.starts_with("/acp/") || path == "/stream" || V0_4_0_ROUTES.contains(&path))
                && host
                    .require_capability("default", &format!("route:register:{path}"))
                    .is_err()
            {
                continue;
            }
            let backend = rt.clone();
            let service = ports.clone();
            host.routes_register_journal(method, path, move |req, journal| {
                // Publication may still be completing on startup. Use the
                // unbound scheduler handle, never a caller's journal, to join.
                let pending =
                    (req.method != "GET" && !backend.published()).then(|| backend.clone());
                let rt = backend.with_store(Store::new(journal));
                let ports = service.clone();
                async move {
                    if let Some(scheduler) = pending {
                        if scheduler.publish().await.is_err() {
                            return failure_response("worker publication unavailable")
                                .with_header("Cache-Control", "no-store");
                        }
                    }
                    match handle(&rt, &ports, req).await {
                        Ok(resp) => resp,
                        Err(msg) => failure_response(&msg),
                    }
                    .with_header("Cache-Control", "no-store")
                }
            })?;
        }
        let published = host.clone();
        host.on_published(move || async move {
            if rt.publish().await.is_err() && published.is_current() {
                tracing::warn!("Bot worker could not join the published release. Retrying before admitting writes");
            }
            if !published.is_current() {
                return;
            }
            let task = tokio::spawn(async move { rt.serve().await });
            published.on_dispose_async(move || async move {
                task.abort();
                let _ = task.await;
            });
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_guest_contract_handles_0_2_and_0_3_releases_and_validates() {
        let factory = BotFactory::default();
        let current = PluginFactory::manifest(&factory);
        assert_eq!(current.version, "0.4.0");
        current
            .validate()
            .expect("current manifest must validate cleanly");
        let new_routes = [
            ("POST", "/bootstrap"),
            ("POST", "/sections"),
            ("POST", "/privacy/release"),
            ("POST", "/rooms/stop"),
            ("POST", "/rooms/todos"),
            ("POST", "/rooms/tasks"),
            ("POST", "/rooms/goal"),
            ("GET", "/memories/journal"),
            ("POST", "/memories/undo"),
            ("GET", "/search"),
            ("GET", "/side"),
            ("POST", "/side"),
            ("DELETE", "/side/{id}"),
            ("GET", "/usage"),
            ("POST", "/bots/batch-model"),
        ];
        for (method, path) in new_routes {
            assert!(
                current
                    .routes
                    .iter()
                    .any(|r| r.path == path && r.method == method),
                "current manifest must declare {method} {path}"
            );
            assert!(
                current
                    .permissions
                    .required
                    .iter()
                    .any(|g| g == &format!("route:register:{path}")),
                "current manifest must declare route:register:{path}"
            );
        }
        for current_or_unknown in ["0.4.0", "0.2.0", "0.2.4", "0.3.7", "0.4.1"] {
            assert!(
                factory
                    .legacy_guest_contract("cloud", current_or_unknown)
                    .is_none(),
                "{current_or_unknown} must not return a legacy guest contract"
            );
        }
        for version in [
            "0.3.0", "0.3.1", "0.3.2", "0.3.3", "0.3.4", "0.3.5", "0.3.6",
        ] {
            let old = factory
                .legacy_guest_contract("cloud", version)
                .unwrap_or_else(|| panic!("{version} legacy guest contract"));
            assert_eq!(old.version, version);
            assert!(old.runtime.parallel);
            old.validate()
                .expect("0.3.x legacy guest contract must validate cleanly");
            assert!(
                old.routes.iter().any(|r| r.path == "/stream"),
                "{version} must keep /stream"
            );
            assert!(
                old.permissions
                    .required
                    .iter()
                    .any(|g| g == "route:register:/stream"),
                "{version} must keep route:register:/stream"
            );
            assert!(
                old.permissions
                    .required
                    .iter()
                    .any(|g| g == "event:publish:bot.v2.changed")
                    && old
                        .permissions
                        .required
                        .iter()
                        .any(|g| g == "event:subscribe:bot.v2.event.bridge"),
                "{version} must keep V2 event grants"
            );
            assert!(
                old.events
                    .publishes
                    .iter()
                    .any(|spec| spec.topic == TOPIC_BOT_CHANGED_V2)
                    && old
                        .events
                        .subscribes
                        .iter()
                        .any(|spec| spec.topic == TOPIC_BRIDGE_EVENT_V2),
                "{version} must keep V2 event specs"
            );
            for path in V0_4_0_ROUTES {
                assert!(
                    !old.routes.iter().any(|r| r.path == *path),
                    "{version} legacy contract must exclude route {path}"
                );
                assert!(
                    !old.permissions
                        .required
                        .iter()
                        .any(|g| g == &format!("route:register:{path}")),
                    "{version} legacy contract must exclude grant route:register:{path}"
                );
            }
        }
        for version in ["0.2.1", "0.2.2", "0.2.3"] {
            let old = factory
                .legacy_guest_contract("cloud", version)
                .unwrap_or_else(|| panic!("{version} legacy guest contract"));
            assert_eq!(old.version, version);
            assert!(!old.runtime.parallel);
            old.validate()
                .expect("0.2.x legacy guest contract must validate cleanly");
            assert!(
                !old.events
                    .publishes
                    .iter()
                    .any(|spec| spec.topic == TOPIC_BOT_CHANGED_V2)
                    && !old
                        .events
                        .subscribes
                        .iter()
                        .any(|spec| spec.topic == TOPIC_BRIDGE_EVENT_V2),
                "{version} legacy contract must exclude V2 events"
            );
            assert!(
                !old.permissions
                    .required
                    .iter()
                    .any(|g| g == "event:publish:bot.v2.changed"
                        || g == "event:subscribe:bot.v2.event.bridge"),
                "{version} legacy contract must exclude V2 event grants"
            );
            for path in std::iter::once(&"/stream").chain(V0_4_0_ROUTES.iter()) {
                assert!(
                    !old.routes.iter().any(|r| r.path == *path),
                    "{version} legacy contract must exclude route {path}"
                );
                assert!(
                    !old.permissions
                        .required
                        .iter()
                        .any(|g| g == &format!("route:register:{path}")),
                    "{version} legacy contract must exclude grant route:register:{path}"
                );
            }
        }
    }

    #[test]
    fn decision_policy_validates_legacy_pre_0_4_and_current_0_4_contracts_strictly() {
        let legacy = agistack_bot_contracts::decisions::legacy_contract(false, false);
        let current = agistack_bot_contracts::decisions::contract(false, false);
        assert_ne!(legacy["parameters"], current["parameters"]);
        let mut malformed = legacy.clone();
        malformed["parameters"]["properties"]["action"]["enum"]
            .as_array_mut()
            .unwrap()
            .push(json!("extra_action"));

        for ver in ["0.2.3", "0.3.5", "0.3.6"] {
            assert!(
                validate_decision_policy(ver, false, false, "p".into(), legacy.clone()).is_ok()
            );
            assert!(
                validate_decision_policy(ver, false, false, "p".into(), current.clone()).is_err()
            );
            assert!(
                validate_decision_policy(ver, false, false, "p".into(), malformed.clone()).is_err()
            );
        }
        assert!(validate_decision_policy("0.4.0", false, false, "p".into(), current).is_ok());
        assert!(validate_decision_policy("0.4.0", false, false, "p".into(), legacy).is_err());
    }
}
