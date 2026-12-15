//! Bot plugin. Only this boundary knows the Host, user roles and plugin topics.
use super::bot_ports;
use agistack_bot_protocol::*;
use agistack_bot_runtime::{Caller, MeteringBinding, Owner, Ports, Runtime, Store};
use agistack_contracts::recovery::{FailureDomain, FailureInfo};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    DeclaredPermission, EventPublishSpec, EventSubscribeSpec, PluginDependencySpec,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind,
    PluginUiCommandSpec, PluginUiRenderer, PluginUiSlotSpec, PluginUiViewSpec, PrincipalContext,
    RouteAuthMode, RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;

const ID: &str = "agistack.bot";
const USE: &str = "agistack.bot:use";
const STORE: &str = agistack_runtime::journal::JOURNAL_CAPABILITY;
const ACTIVATED: &str = "host.plugin.activated";
const SUBSCRIBE: &str = "event:subscribe:host.plugin.activated";

pub(super) fn migrate_grants(manager: &agistack_plugins::PluginManager) {
    manager.rename_legacy_grant(ID, "storage:bot:self", STORE);
}

const ROUTES: [(&str, &str); 26] = [
    ("GET", "/acp/files"),
    ("POST", "/acp/preview"),
    ("POST", "/acp/messages"),
    ("GET", "/memories"),
    ("POST", "/memories/control"),
    ("GET", "/operations/{id}"),
    ("GET", "/runs"),
    ("GET", "/routines"),
    ("POST", "/routines/save"),
    ("POST", "/routines/control"),
    ("POST", "/suggest"),
    ("GET", "/materials"),
    ("GET", "/material"),
    ("POST", "/materials/save"),
    ("GET", "/deliveries"),
    ("GET", "/history"),
    ("GET", "/exchange"),
    ("GET", "/directories"),
    ("GET", "/snapshot"),
    ("GET", "/events"),
    ("GET", "/status"),
    ("GET", "/capabilities"),
    ("POST", "/bots"),
    ("POST", "/rooms"),
    ("POST", "/messages"),
    ("POST", "/control"),
];
fn manifest() -> PluginManifestV2 {
    let mut m = PluginManifestV2::new(
        ID,
        "Bot",
        env!("CARGO_PKG_VERSION"),
        PluginRuntimeKind::NativeModule,
    );
    m.description = "Independent personal Bots, conversations and delegated tasks".into();
    m.events.metadata_only_topics = vec!["*".into()];
    m.category = "productivity".into();
    for (target, optional) in [
        ("capability:llm", false),
        ("capability:workspace-tools", true),
        ("capability:mcp", true),
        ("capability:bot.agent.v1", true),
        ("capability:bot.acp.v1", true),
    ] {
        m.dependencies.push(PluginDependencySpec {
            target: target.into(),
            version_range: None,
            optional,
        });
    }
    m.events.subscribes.push(EventSubscribeSpec {
        topic: ACTIVATED.into(),
        description: "Wake pending work when a provider starts".into(),
    });
    m.permissions.declares.push(DeclaredPermission {
        id: USE.into(),
        description: "Manage your own Bots and tasks".into(),
        default_roles: vec!["owner".into(), "admin".into(), "member".into()],
    });
    m.events.publishes.push(EventPublishSpec {
        client_visible: false,
        mode: None,
        topic: "bot.v1.changed".into(),
        description: "Notify subscribers after a durable Bot delivery".into(),
        payload_schema: None,
    });
    m.permissions.required = [
        "event:publish:bot.v1.changed",
        STORE,
        SUBSCRIBE,
        "ui:view",
        "ui:slot:header.actions",
        "event:request:llm.bot.generate",
        "event:request:llm.bot.models",
        "event:request:tools.catalog",
        "event:request:tools.pipeline",
        "event:request:tools.bot.root",
        "event:request:tools.invoke.bot_workspace",
        "event:request:tools.invoke.bot_reference",
        "event:request:tools.invoke.bot_mcp",
        "event:request:bot.agent.v1",
        "event:request:bot.acp.v1",
    ]
    .map(String::from)
    .to_vec();
    for (method, path) in ROUTES {
        m.permissions
            .required
            .push(format!("route:register:{path}"));
        m.routes.push(PluginRouteSpec {
            response_mode: Default::default(),
            method: method.into(),
            path: path.into(),
            auth: RouteAuthMode::Required,
            permission: Some(USE.into()),
            description: format!("Bot {path}"),
            request_schema: None,
            response_schema: None,
        });
    }
    m.ui.views.push(PluginUiViewSpec {
        id: "workspace".into(),
        title: "Bot".into(),
        description: m.description.clone(),
        icon: "bot".into(),
        nav_group: "standalone".into(),
        chrome: agistack_runtime::PluginUiViewChrome::Fullscreen,
        order: 15,
        renderer: PluginUiRenderer::ClientModule,
        entry: None,
        declarative_spec: None,
    });
    m.ui.slots.push(PluginUiSlotSpec {
        id: "open-bot".into(),
        slot: "header.actions".into(),
        title: "Bot".into(),
        description: m.description.clone(),
        order: 10,
        badge: None,
        renderer: PluginUiRenderer::ClientModule,
        action_view: Some("agistack.bot:workspace".into()),
        action_event: None,
        scope: Default::default(),
        entry: None,
        export_name: None,
        match_key: None,
    });
    m.ui.commands.push(PluginUiCommandSpec {
        id: "open-bot".into(),
        title: "Bot".into(),
        keywords: vec!["bots".into(), "assistant".into()],
        view_id: Some("agistack.bot:workspace".into()),
        event_topic: None,
    });
    m
}

#[derive(Clone)]
pub struct BotFactory;

impl PluginFactory for BotFactory {
    fn manifest(&self) -> PluginManifestV2 {
        manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(self.clone())
    }
}

struct Providers {
    host: ScopedHostApi,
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
            && self
                .host
                .check_principal_permission(&principal, permission)
                .is_ok()
    }

    fn ready(&self, topic: &str) -> bool {
        let provider = match topic {
            bot_ports::GENERATE => "agistack.llm-router",
            bot_ports::WORKSPACE => "agistack.tools-workspace",
            bot_ports::MCP => "agistack.mcp",
            "bot.acp.v1" => "agistack.bot-acp",
            "bot.agent.v1" => "agistack.bot-agent-bridge",
            _ => return false,
        };
        self.host.provider_ready(provider, topic)
    }

    async fn changed(&self, c: &Caller, revision: i64) {
        if let Ok(p) = self.principal(c) {
            let _ = self
                .host
                .events_publish(
                    &p,
                    "bot.v1.changed",
                    json!({"version":VERSION,"revision":revision}),
                )
                .await;
        }
    }

    async fn request(&self, c: &Caller, topic: &str, input: Value) -> Result<Value, String> {
        let p = self.principal(c)?;
        let h = &self.host;
        let result = match topic {
            "tools.inventory" => {
                let folder = input["workspace"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("Missing authorized workspace")?;
                bot_ports::source_inventory(h, &p, folder).await
            }
            "tools.catalog" => match input["workspace"].as_str().filter(|w| !w.is_empty()) {
                Some(ws) if input["check_terminal"] == true => {
                    bot_ports::checked_catalog(h, &p, ws, true).await
                }
                Some(ws) => bot_ports::catalog_for(h, &p, ws).await,
                None => bot_ports::catalog(h, &p).await,
            },
            bot_ports::REFERENCE => {
                h.events_request_to(&p, "agistack.tools-workspace", topic, input)
                    .await
            }
            "tools.invoke" => bot_ports::execute(h, &p, input).await,
            bot_ports::GENERATE | bot_ports::MODELS => {
                h.check_principal_permission(&p, "agistack.llm-router:generate")
                    .map_err(|_| "model access denied")?;
                h.events_request_to(&p, "agistack.llm-router", topic, input)
                    .await
            }
            "bot.agent.v1" => {
                h.check_principal_permission(&p, "agistack.agent-runtime:write")
                    .map_err(|_| "Agent unavailable or denied")?;
                h.events_request_to(&p, "agistack.bot-agent-bridge", topic, input)
                    .await
            }
            "acp.preview" => {
                h.check_principal_permission(&p, "agistack.bot-acp:use")
                    .map_err(|_| "ACP unavailable or denied")?;
                bot_ports::preview_acp(h, &p, input).await
            }
            "bot.acp.v1" => {
                h.check_principal_permission(&p, "agistack.bot-acp:use")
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
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for BotFactory {
    fn manifest(&self) -> PluginManifestV2 {
        manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let store = Store::new(host.journal(USE)?);
        let ports = Arc::new(Providers { host: host.clone() });
        let rt = Runtime::new(store, ports.clone());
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
        for (method, path) in ROUTES {
            if path.starts_with("/acp/")
                && host
                    .require_capability("default", &format!("route:register:{path}"))
                    .is_err()
            {
                continue;
            }
            let backend = rt.clone();
            let service = ports.clone();
            host.routes_register_journal(method, path, move |req, journal| {
                let rt = backend.with_store(Store::new(journal));
                let ports = service.clone();
                async move {
                    match handle(&rt, &ports, req).await {
                        Ok(resp) => resp,
                        Err(msg) => failure_response(&msg),
                    }
                    .with_header("Cache-Control", "no-store")
                }
            })?;
        }
        let task = tokio::spawn(async move { rt.serve().await });
        host.on_dispose_async(move || async move {
            task.abort();
            let _ = task.await;
        });
        Ok(())
    }
}
fn failure_response(msg: &str) -> PluginHttpResponse {
    use FailureDomain::*;
    // Parsing errors may quote user input. Never serialize the raw exception.
    let (status, domain, code) = match msg {
        "storage unavailable" => (503, Storage, "OPERATION_UNCONFIRMED"),
        "membership changed"
        | "Bot permission revoked"
        | "storage grant revoked"
        | "Bot access denied" => (403, Permission, "PERMISSION_DENIED"),
        "Bot input too large" => (413, Client, "INPUT_TOO_LARGE"),
        "unknown Bot route" => (404, Client, "ROUTE_NOT_FOUND"),
        "stale task revision" | "stale approval" | "concurrent update, retry" => {
            (409, Client, "STALE_OPERATION")
        }
        "workspace or grant changed" | "approval grant changed" => {
            (409, Workspace, "WORKSPACE_CHANGED")
        }
        "Insufficient context window. Increase the context window or narrow the scope before continuing." =>
            (409, Model, "CONTEXT_WINDOW_INSUFFICIENT"),
        "reconcile child outcomes first" => (409, Coordination, "OUTCOME_UNKNOWN"),
        "memory full" => (400, Client, "MEMORY_FULL"),
        "invalid private memory excerpt" => (400, Client, "INVALID_MEMORY_EXCERPT"),
        "STREAM_INTERRUPTED"
        | "INVALID_STREAM"
        | "INCOMPLETE_TOOL_CALL"
        | "FIRST_TOKEN_TIMEOUT"
        | "STREAM_IDLE_TIMEOUT"
        | "AUTH_ERROR"
        | "INSUFFICIENT_QUOTA"
        | "PROVIDER_GATEWAY_UNAVAILABLE"
        | "PROVIDER_GATEWAY_TIMEOUT"
        | "PROVIDER_OVERLOADED"
        | "MODEL_CLIENT_UNAVAILABLE"
        | "PROVIDER_SERVER_FAILED"
        | "PROVIDER_INVALID_STATUS"
        | "PROVIDER_REDIRECT"
        | "MODEL_PORT_FAILED"
        | "TLS_FAILED"
        | "DNS_LOOKUP_FAILED"
        | "CONNECT_FAILED"
        | "TRANSPORT_FAILED"
        | "PROVIDER_REQUEST_REJECTED"
        | "PROVIDER_STREAM_REJECTED"
        | "PROVIDER_UNAVAILABLE"
        | "PROVIDER_FAILURE"
        | "RATE_LIMITED"
        | "OUTPUT_LIMIT"
        | "MODEL_REFUSAL" => (502, Model, msg),
        _ if msg.starts_with("SSRF_DENIED: ") => (403, Model, "SSRF_DENIED"),
        _ if msg.starts_with("stale") || msg.contains("conflict") => {
            (409, Client, "OPERATION_CONFLICT")
        }
        _ => (400, Client, "INVALID_OPERATION"),
    };
    let failure = FailureInfo::new(domain, code);
    PluginHttpResponse::json(status, &json!({"error": code,"failure": failure}))
}

async fn handle(
    rt: &Runtime,
    ports: &Providers,
    r: PluginHttpRequest,
) -> Result<PluginHttpResponse, String> {
    let c = caller(&r.principal);
    if ports.principal(&c).is_err() {
        return Ok(failure_response("Bot access denied"));
    }
    if r.body.len() > 262144 {
        return Ok(failure_response("Bot input too large"));
    }
    let key = &c.owner;
    let channel = r
        .query
        .get("conversation_id")
        .map(String::as_str)
        .unwrap_or_default();
    let task = r
        .query
        .get("task_id")
        .map(String::as_str)
        .unwrap_or_default();
    let before = r
        .query
        .get("before")
        .map(|s| s.parse::<i64>())
        .transpose()
        .map_err(|_| "invalid cursor")?
        .unwrap_or(0);
    if before < 0 {
        return Err("invalid cursor".into());
    }
    let data = match r.relative_path.as_str() {
        _ if r.path_params.contains_key("id") => {
            json!(rt.operation(key, &r.path_params["id"]).await?)
        }
        "/runs" => json!(
            rt.routine_history(
                key,
                r.query.get("routine_id").ok_or("missing routine")?,
                before
            )
            .await?
        ),
        "/routines" => json!(rt.routines(key).await?),
        "/routines/save" => json!(rt.save_routine(&c, r.json_body()?).await?),
        "/routines/control" => json!(rt.control_routine(&c, r.json_body()?).await?),
        "/suggest" => json!(
            rt.suggest(&c, r.json_body()?, ports.capabilities(&c).await)
                .await?
        ),
        "/history" if r.query.get("kind").is_some_and(|v| v == "tasks") => {
            json!(rt.task_history(key, channel, before).await?)
        }
        "/history" if !channel.is_empty() => json!(rt.history(key, channel, task, before).await?),
        "/exchange" if !task.is_empty() => json!(rt.history(key, channel, task, before).await?),
        "/deliveries" => json!(rt.deliveries(key, channel, before).await?),
        "/materials" => json!(rt.materials(key, channel, before).await?),
        "/material" => {
            let id = r.query.get("id").ok_or("missing material id")?;
            let version = r
                .query
                .get("version")
                .map(|s| s.parse::<u32>())
                .transpose()
                .map_err(|_| "invalid version")?
                .unwrap_or(0);
            json!(rt.material(key, channel, id, version).await?)
        }
        "/materials/save" => json!(rt.save_material(&c, r.json_body()?).await?),
        "/memories" => json!(
            rt.memories(key, r.query.get("bot_id").ok_or("missing bot")?)
                .await?
        ),
        "/memories/control" => json!(rt.control_memory(&c, r.json_body()?).await?),
        "/snapshot" | "/events" => {
            let after = r
                .query
                .get("after")
                .map(|n| n.parse::<i64>())
                .transpose()
                .map_err(|_| "invalid cursor")?
                .unwrap_or(0);
            if r.relative_path == "/events" && r.query.get("page").is_some_and(|v| v == "1") {
                let wait_ms = r
                    .query
                    .get("wait_ms")
                    .map(|ms| ms.parse::<u64>())
                    .transpose()
                    .map_err(|_| "invalid wait")?
                    .unwrap_or_default();
                let page = rt.event_page(key, after, wait_ms).await;
                // Waiting can straddle a role change or plugin revocation.
                ports.principal(&c)?;
                json!(page?)
            } else if r.relative_path == "/events" {
                json!(rt.changes(key, after).await?)
            } else {
                json!(rt.snapshot(key, after).await?)
            }
        }
        "/status" => json!(rt.status(key).await?),
        "/directories" if r.query.get("system").is_some_and(|flag| flag == "1") => {
            let path = r.query.get("path").map(String::as_str).unwrap_or(".");
            let resolve_only = r.query.get("resolve").is_some_and(|flag| flag == "1");
            json!(
                bot_ports::system_folder(&ports.host, &r.principal, path, resolve_only)
                    .await
                    .map_err(|_| "Directory unavailable or not authorized")?
            )
        }
        "/directories" => {
            let path = r.query.get("path").map(String::as_str).unwrap_or(".");
            json!(bot_ports::directories(&ports.host, &r.principal, path)
                .await
                .map_err(|_| "directory unavailable")?)
        }
        "/capabilities" => json!(ports.capabilities(&c).await),
        "/bots" => {
            let confirm_auto = r.query.get("confirm_auto").is_some_and(|v| v == "true");
            json!(rt.save_definition(&c, r.json_body()?, confirm_auto).await?)
        }
        "/rooms" => json!(rt.room(key, r.json_body()?).await?),
        "/acp/files" => json!(
            rt.acp_files(&c, r.query.get("bot_id").ok_or("missing bot")?)
                .await?
        ),
        "/acp/preview" => json!(rt.preview_acp(&c, r.json_body()?).await?),
        "/acp/messages" => {
            let message: BotMessage = r.json_body()?;
            if message.acp_selection.is_none() {
                return Err("missing ACP selection".into());
            }
            return Ok(PluginHttpResponse::json(202, &rt.send(&c, message).await?));
        }
        "/messages" => {
            return Ok(PluginHttpResponse::json(
                202,
                &rt.send(&c, r.json_body()?).await?,
            ))
        }
        "/control" => {
            let receipt = rt.submit_control(&c, r.json_body()?).await?;
            json!({"ok":true,"receipt":receipt})
        }
        _ => return Ok(failure_response("unknown Bot route")),
    };
    Ok(PluginHttpResponse::ok_json(&data))
}
