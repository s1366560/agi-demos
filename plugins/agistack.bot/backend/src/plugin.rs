//! Bot plugin. Only this boundary knows the Host, user roles and plugin topics.
pub mod bot_ports;
mod legacy;
use agistack_bot_protocol::*;
use agistack_bot_runtime::{Caller, MeteringBinding, Owner, Ports, Runtime, Store};
use agistack_contracts::recovery::{FailureDomain, FailureInfo};
use agistack_plugin_sdk::native::PluginFactory;
use agistack_plugin_sdk::native::{
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2, PrincipalContext, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;

const ID: &str = "agistack.bot";
const USE: &str = "agistack.bot:use";
const STORE: &str = agistack_plugin_sdk::native::journal::JOURNAL_CAPABILITY;
const ACTIVATED: &str = "host.plugin.activated";
const SUBSCRIBE: &str = "event:subscribe:host.plugin.activated";

pub const LEGACY_GRANT: (&str, &str, &str) = (ID, "storage:bot:self", STORE);

#[derive(Clone)]
pub struct BotFactory;

impl PluginFactory for BotFactory {
    fn manifest(&self) -> PluginManifestV2 {
        crate::manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(self.clone())
    }
}

struct Providers {
    host: ScopedHostApi,
    claims: tokio::sync::Mutex<()>,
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
        crate::manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let store = Store::new(host.journal(USE)?);
        let ports = Arc::new(Providers {
            host: host.clone(),
            claims: tokio::sync::Mutex::new(()),
        });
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
        let bridge_sub_cap = format!("event:subscribe:{TOPIC_BRIDGE_EVENT_V2}");
        if host.require_capability("default", &bridge_sub_cap).is_ok() {
            let runtime = rt.clone();
            let bridge_ports = ports.clone();
            host.events_subscribe(
                TOPIC_BRIDGE_EVENT_V2,
                "*",
                Arc::new(move |env| {
                    let runtime = runtime.clone();
                    let bridge_ports = bridge_ports.clone();
                    Box::pin(async move {
                        if !matches!(
                            env.source_plugin.as_str(),
                            "agistack.bot-agent-bridge" | "agistack.bot-acp"
                        ) {
                            return;
                        }
                        if env.tenant_id.trim().is_empty() || env.user_id.trim().is_empty() {
                            return;
                        }
                        let Ok(event) = serde_json::from_value::<BotDomainEvent>(env.payload)
                        else {
                            return;
                        };
                        let owner = Owner {
                            tenant: env.tenant_id,
                            user: env.user_id,
                        };
                        if let Ok(true) = runtime.ingest_bridge_event(&owner, event).await {
                            let caller = Caller {
                                owner: owner.clone(),
                                auth: Value::Null,
                            };
                            if let Ok(status) = runtime.status(&owner).await {
                                bridge_ports.changed(&caller, status.revision).await;
                            }
                        }
                    })
                }),
            )?;
        }
        for route in &host.manifest().routes {
            let (method, path) = (route.method.as_str(), route.path.as_str());
            if (path.starts_with("/acp/") || path == "/stream")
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
    ports: &Arc<Providers>,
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
        "/legacy" => return legacy::handle(rt, ports, &r).await,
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
        "/stream" => {
            let after = r
                .query
                .get("after")
                .or_else(|| r.headers.get("last-event-id"))
                .map(|n| n.parse::<i64>())
                .transpose()
                .map_err(|_| "invalid cursor")?
                .unwrap_or(0);
            let stream_rt = rt.clone();
            let stream_ports = Arc::clone(ports);
            let stream_caller = c.clone();
            let stream_owner = key.clone();
            let stream = futures::stream::unfold(after, move |cursor| {
                let rt = stream_rt.clone();
                let ports = stream_ports.clone();
                let caller = stream_caller.clone();
                let owner = stream_owner.clone();
                async move {
                    if ports.principal(&caller).is_err() {
                        return None;
                    }
                    let page = match rt.event_page(&owner, cursor, 15_000).await {
                        Ok(page) => page,
                        Err(_) => return None,
                    };
                    if ports.principal(&caller).is_err() {
                        return None;
                    }
                    if page.revision == cursor && page.messages.is_empty() && page.tasks.is_empty()
                    {
                        return Some((Ok(b": keepalive\n\n".to_vec()), cursor));
                    }
                    let next_cursor = page.revision.max(cursor);
                    let data = serde_json::to_string(&page).unwrap_or_else(|_| "{}".to_string());
                    let frame = format!("id: {next_cursor}\nevent: snapshot\ndata: {data}\n\n")
                        .into_bytes();
                    Some((Ok(frame), next_cursor))
                }
            });
            return Ok(PluginHttpResponse::sse(Box::pin(stream)));
        }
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
