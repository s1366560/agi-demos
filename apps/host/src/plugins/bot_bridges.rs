//! Independent outbound Bot Protocol v1 adapters. The durable task/outbox belongs
//! to the caller. Only a live delegation and its last progress are retained here.

mod acp;
mod admission;
mod internal;
mod receipts;
mod steer;
use agistack_runtime::journal::ScopedJournal;
use receipts::Receipts;
use sha2::{Digest, Sha256};
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use agistack_plugins::PluginFactory;
use agistack_runtime::sandbox_duplex::{SnapshotFile, WorkspaceAccess, DUPLEX_CAPABILITY};
use agistack_runtime::{
    DeclaredPermission, EventEnvelope, EventHandleSpec, EventSubscribeSpec, PluginManifestV2,
    PluginRuntimeKind, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::time::Instant;
use uuid::Uuid;

const AGENT_PLUGIN: &str = "agistack.bot-agent-bridge";
const ACP_PLUGIN: &str = "agistack.bot-acp";
pub(super) const ACP_ENDPOINT_SOURCE: (&str, &str) = (ACP_PLUGIN, "AGISTACK_BOT_ACP_ENDPOINTS");
const AGENT: &str = "bot.agent.v1";
const ACP: &str = "bot.acp.v1";
const DEACTIVATED: &str = "host.plugin.deactivated";
const MAX_BYTES: usize = 64 * 1024;

#[derive(Clone)]
enum Bridge {
    Internal,
    Acp,
}

pub fn factories() -> Vec<Arc<dyn PluginFactory>> {
    vec![Arc::new(Bridge::Internal), Arc::new(Bridge::Acp)]
}

impl Bridge {
    fn topic(&self) -> &'static str {
        match self {
            Self::Internal => AGENT,
            Self::Acp => ACP,
        }
    }

    fn spec(&self) -> PluginManifestV2 {
        let (id, name) = match self {
            Self::Internal => (AGENT_PLUGIN, "Bot · Agent Bridge"),
            Self::Acp => (ACP_PLUGIN, "Bot · ACP Client"),
        };
        let mut m = PluginManifestV2::new(
            id,
            name,
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.events.metadata_only_topics = vec!["*".into()];
        m.category = "integrations".into();
        m.description = format!("Isolated Bot delegation and progress via {}", self.topic());
        m.provides = vec![format!("capability:{}", self.topic())];
        m.permissions
            .required
            .push(format!("event:handle:{}", self.topic()));
        m.permissions
            .required
            .push(format!("event:subscribe:{DEACTIVATED}"));
        m.events.subscribes.push(EventSubscribeSpec {
            topic: DEACTIVATED.into(),
            description: "Stop live delegations when the requester or provider unloads".into(),
        });
        m.events.handles.push(EventHandleSpec {
            topic: self.topic().into(),
            description: m.description.clone(),
            input_schema: None,
            output_schema: None,
        });
        if matches!(self, Self::Acp) {
            m.permissions.required.extend([
                "process:acp".into(),
                agistack_runtime::journal::JOURNAL_CAPABILITY.into(),
                DUPLEX_CAPABILITY.into(),
                "secret:self".into(),
            ]);
        }
        match self {
            Self::Internal => m.permissions.required.extend(
                internal::TOPICS
                    .iter()
                    .map(|t| format!("event:request:{t}")),
            ),
            Self::Acp => m.permissions.declares.push(DeclaredPermission {
                id: format!("{ACP_PLUGIN}:use"),
                description: "Delegate to operator-provisioned ACP endpoints assigned to this user"
                    .into(),
                default_roles: vec!["owner".into(), "admin".into(), "member".into()],
            }),
        }
        m
    }
}

impl PluginFactory for Bridge {
    fn manifest(&self) -> PluginManifestV2 {
        self.spec()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(self.clone())
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for Bridge {
    fn manifest(&self) -> PluginManifestV2 {
        self.spec()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let jobs = Arc::new(Mutex::new(Jobs::default()));
        let runtime = Arc::new(Runtime {
            bridge: self.clone(),
            host: host.clone(),
            jobs: jobs.clone(),
        });
        if matches!(self, Self::Acp) {
            host.events_handle_with_journal(
                self.topic(),
                "agistack.bot-acp:use",
                move |env, journal| {
                    let runtime = runtime.clone();
                    async move { runtime.handle(env, Some(journal?)).await }
                },
            )?;
        } else {
            host.events_handle(
                self.topic(),
                Arc::new(move |env| {
                    let runtime = runtime.clone();
                    Box::pin(async move { runtime.handle(env, None).await })
                }),
            )?;
        }
        let active = jobs.clone();
        let internal = matches!(self, Self::Internal);
        host.events_subscribe(
            DEACTIVATED,
            "*",
            Arc::new(move |env| {
                let active = active.clone();
                Box::pin(async move {
                    let target = &env.payload["plugin_id"];
                    if env.source_plugin == "host"
                        && (target == "agistack.bot"
                            || internal && target == "agistack.agent-runtime")
                    {
                        let mut state = active.lock().await;
                        state.window.deactivated = Some(Instant::now());
                        for job in state.entries.values() {
                            job.stop.send_replace(true);
                        }
                    }
                })
            }),
        )?;
        host.on_dispose_async(move || async move {
            let handles = {
                let mut state = jobs.lock().await;
                state.closed = true;
                std::mem::take(&mut state.entries)
                    .into_values()
                    .map(|job| {
                        job.stop.send_replace(true);
                        job.handle
                    })
                    .collect::<Vec<_>>()
            };
            let until = Instant::now() + Duration::from_secs(2);
            for mut handle in handles {
                if tokio::time::timeout_at(until, &mut handle).await.is_err() {
                    handle.abort();
                    let _ = handle.await;
                }
            }
        });
        Ok(())
    }
}

#[derive(Deserialize)]
struct Request {
    action: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    task_id: String,
    #[serde(default)]
    message: String,
    approved: Option<bool>,
    answer: Option<String>,
    approval_id: Option<String>,
    run_id: Option<String>,
    steer: Option<agistack_bot_protocol::AgentSteer>,
    timeout_ms: Option<u64>,
    #[serde(default)]
    binding: String,
    #[serde(default)]
    workspace: WorkspaceAccess,
    #[serde(default)]
    allow_network: bool,
    #[serde(default)]
    files: Vec<SnapshotFile>,
}

impl Request {
    fn deadline(&self, now: Instant, endpoint_ms: Option<u64>) -> Option<Instant> {
        let ms = match (self.timeout_ms, endpoint_ms) {
            (Some(request), Some(limit)) => request.min(limit),
            (request, limit) => request.or(limit)?,
        };
        Some(now + Duration::from_millis(ms.clamp(1, 86_400_000)))
    }

    fn key(&self, principal: &PrincipalContext) -> String {
        let name = json!([
            principal.tenant_id,
            principal.user_id,
            self.task_id,
            self.target
        ]);
        format!(
            "delegated-v1-{}",
            Uuid::new_v5(&Uuid::NAMESPACE_OID, name.to_string().as_bytes())
        )
    }
}

#[derive(Default)]
struct Jobs {
    window: admission::LaunchWindow,
    admission: admission::Admission,
    entries: BTreeMap<String, Job>,
    closed: bool,
}

struct Job {
    digest: String,
    progress: watch::Sender<Value>,
    controls: mpsc::Sender<Control>,
    stop: watch::Sender<bool>,
    handle: tokio::task::JoinHandle<()>,
    expires: Arc<OnceLock<Instant>>,
}

struct Worker {
    receipts: Option<Receipts>,
    progress: watch::Sender<Value>,
    commands: mpsc::Receiver<Control>,
    stop: watch::Receiver<bool>,
    until: Option<Instant>,
}

enum Control {
    Approve {
        id: String,
        approved: bool,
        text: String,
    },
}

struct Runtime {
    bridge: Bridge,
    host: ScopedHostApi,
    jobs: Arc<Mutex<Jobs>>,
}

fn error(msg: &str) -> RuntimeError {
    RuntimeError::Other(msg.to_string())
}

fn update(status: &str, text: &str) -> Value {
    if text.len() > MAX_BYTES {
        return json!({"status":"unknown","text":"Agent response exceeds limit"});
    }
    json!({"status":status,"text":text})
}

fn approval_action(approved: bool, question: bool, answer: &str) -> &'static str {
    match (approved, question) {
        (true, true) if !answer.trim().is_empty() => "answer",
        (true, false) => "approve_once",
        _ => "deny",
    }
}

fn approval(id: &str, text: &str, question: bool) -> Value {
    // Legacy clients reserve the first line "ask_user" for a question.
    // A standard ACP permission title is peer-provided display text.
    let first = text
        .split('\n')
        .next()
        .unwrap_or_default()
        .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let prefix = match (question, first == "ask_user") {
        (false, true) => "Permission request\n",
        (true, false) => "ask_user\n",
        _ => "",
    };
    let text = format!("{prefix}{text}");
    json!({"status":"waiting_approval","text":text,"approval_id":id,
        "approval_kind": if question { "question" } else { "peer" }})
}

impl Runtime {
    async fn handle(
        &self,
        env: EventEnvelope,
        journal: Option<ScopedJournal>,
    ) -> RuntimeResult<Value> {
        let began = Instant::now();
        if env.source_plugin != "agistack.bot" {
            return Err(error("only the Bot plugin may use this adapter"));
        }
        if env.payload.get("principal").is_some()
            || env.user_id.trim().is_empty()
            || env.tenant_id.trim().is_empty()
        {
            return Err(error("delegation requires an authenticated host identity"));
        }
        self.host.require_capability(
            &env.tenant_id,
            &format!("event:handle:{}", self.bridge.topic()),
        )?;
        let principal = env.to_principal();
        let p = &principal;
        let mut launch = env.payload.clone();
        if let Some(obj) = launch.as_object_mut() {
            obj.remove("timeout_ms");
        }
        let digest = if launch["action"] == "start" {
            format!("{:x}", Sha256::digest(launch.to_string().as_bytes()))
        } else {
            String::new()
        };
        let req: Request =
            serde_json::from_value(env.payload).map_err(|_| error("invalid delegation request"))?;
        let permission = match self.bridge {
            Bridge::Internal => "agistack.agent-runtime:write",
            Bridge::Acp => "agistack.bot-acp:use",
        };
        self.host.check_principal_permission(p, permission)?;
        if matches!(self.bridge, Bridge::Acp) && req.action != "cancel" {
            acp::authorize(&self.host, p)?;
        }
        if req.action == "list" {
            let targets = match &self.bridge {
                Bridge::Internal => internal::targets(&self.host, p).await,
                Bridge::Acp => return acp::list(&self.host, p).await,
            };
            return Ok(json!({"status":"completed","text":"","targets":targets}));
        }
        if req.task_id.is_empty()
            || req.task_id.len() > 256
            || req.target.is_empty()
            || req.target.len() > 256
            || req.message.len() > MAX_BYTES
            || req.answer.as_ref().is_some_and(|v| v.len() > MAX_BYTES)
        {
            return Err(error("invalid target, task ID or message length"));
        }
        if matches!(self.bridge, Bridge::Internal) && req.steer.is_some() {
            return self.steer_request(p, req).await;
        }
        let key = req.key(p);
        let receipts = journal.map(|j| Receipts::new(j, p, &key));
        // Discovery and the durable launch reservation can both block on I/O.
        // Leave the job table available for concurrent cancellation and approval.
        let permit = if req.action == "start" {
            let mut jobs = self.jobs.lock().await;
            if jobs.closed {
                return Err(error("adapter unloading"));
            }
            jobs.prune(Instant::now());
            if let Some(job) = jobs.entries.get(&key) {
                return job.respond(req, &digest);
            }
            if req.message.trim().is_empty() {
                return Err(error("empty delegation"));
            }
            if !jobs.window.allows(&key, began, Instant::now()) {
                return Ok(receipts::unknown());
            }
            Some(jobs.admission.acquire(&p.tenant_id, &p.user_id)?)
        } else {
            None
        };
        let (saved, endpoint_ms) = if matches!(self.bridge, Bridge::Acp) && permit.is_some() {
            let limit = acp::validate_start(&self.host, p, &req).await?;
            let saved = receipts
                .as_ref()
                .ok_or_else(|| error("ACP receipts unavailable"))?
                .reserve(&digest)
                .await?;
            (saved, Some(limit))
        } else {
            (None, None)
        };
        let mut jobs = self.jobs.lock().await;
        if jobs.closed {
            return Err(error("adapter unloading"));
        }
        if let Some(job) = jobs.lookup(&key) {
            return job.respond(req, &digest);
        }
        if req.action != "start" {
            if req.action == "cancel" {
                jobs.window.cancel(key.clone(), Instant::now());
            }
            drop(jobs);
            if req.action == "poll" && matches!(self.bridge, Bridge::Internal) {
                return Ok(internal::recover(&self.host, p, &key).await);
            }
            if let Some(receipts) = receipts {
                return receipts.recover().await;
            }
            return Ok(receipts::unknown());
        }
        if let Some(result) = saved {
            return Ok(result);
        }
        if !jobs.window.allows(&key, began, Instant::now()) {
            return Ok(receipts::unknown());
        }
        let until = req.deadline(Instant::now(), endpoint_ms);
        // Allocating the adapter's worker is not yet a peer acknowledgement.
        let queued = json!({"status":"running","text":"","accepted":false});
        let (progress, _) = watch::channel(queued.clone());
        let (controls, commands) = mpsc::channel(16);
        let (stop, rx) = watch::channel(false);
        let worker = Worker {
            receipts: receipts.clone(),
            progress: progress.clone(),
            commands,
            stop: rx,
            until,
        };
        // Retain the terminal reply for late polls, even when the live turn
        // ran longer than the retention interval or had no deadline at all.
        let expires = Arc::new(OnceLock::new());
        let finish = {
            let expiry = expires.clone();
            let done = progress.clone();
            let table = Arc::downgrade(&self.jobs);
            move |result| async move {
                done.send_replace(result);
                drop(permit);
                expiry.get_or_init(|| Instant::now() + Duration::from_secs(300));
                if let Some(table) = table.upgrade() {
                    table.lock().await.prune(Instant::now());
                }
            }
        };
        let handle = match &self.bridge {
            Bridge::Internal => {
                let host = self.host.clone();
                tokio::spawn(async move {
                    finish(internal::drive(host, principal, req, worker).await).await;
                })
            }
            Bridge::Acp => {
                let host = self.host.clone();
                let receipts = receipts.ok_or_else(|| error("ACP receipts unavailable"))?;
                tokio::spawn(async move {
                    let result = acp::drive(host.clone(), principal.clone(), req, worker).await;
                    let published = if acp::authorize(&host, &principal).is_ok()
                        && receipts.finish(&result).await.is_ok()
                    {
                        result
                    } else {
                        receipts::unknown()
                    };
                    finish(published).await;
                })
            }
        };
        jobs.entries.insert(
            key,
            Job {
                digest,
                progress,
                controls,
                stop,
                handle,
                expires,
            },
        );
        Ok(queued)
    }
}

impl Job {
    fn respond(&self, req: Request, digest: &str) -> RuntimeResult<Value> {
        if req.action == "start" && digest != self.digest {
            return Err(error("delegation id conflict"));
        }
        // Sample the join handle before the watch value. If completion races
        // this poll, the next poll must see the actual result, not "unknown".
        let finished = self.handle.is_finished();
        let last = self.progress.borrow().clone();
        if !matches!(
            last["status"].as_str(),
            Some("running" | "waiting_approval")
        ) {
            return Ok(last);
        }
        if finished {
            return Ok(update("unknown", "Agent worker stopped without a result"));
        }
        if *self.stop.borrow() {
            return Ok(update("running", "Stopping delegation"));
        }
        match req.action.as_str() {
            "cancel" => {
                self.stop.send_replace(true);
                return Ok(update("running", "Stopping delegation"));
            }
            "approve" => {
                let id = req
                    .approval_id
                    .ok_or_else(|| error("missing approval ID"))?;
                if last["status"] != "waiting_approval" || last["approval_id"] != id {
                    return Err(error("stale approval ID"));
                }
                if req.approved == Some(true) {
                    let answered = req.answer.as_ref().is_some_and(|s| !s.trim().is_empty());
                    if !matches!(
                        (last["approval_kind"].as_str(), answered),
                        (Some("question"), true) | (Some("peer"), false)
                    ) {
                        return Err(error("approval does not match the requested action"));
                    }
                }
                let decision = Control::Approve {
                    id,
                    approved: req
                        .approved
                        .ok_or_else(|| error("missing approval decision"))?,
                    text: req.answer.unwrap_or_default(),
                };
                // Reserve the one-shot response before waking the adapter.
                let permit = self
                    .controls
                    .try_reserve()
                    .map_err(|_| error("approval unavailable"))?;
                if self.progress.send_if_modified(|current| {
                    if *current != last {
                        return false;
                    }
                    *current = update("running", "");
                    true
                }) {
                    permit.send(decision);
                }
            }
            "poll" | "start" => (),
            _ => return Err(error("unsupported delegation action")),
        }
        Ok(self.progress.borrow().clone())
    }
}
