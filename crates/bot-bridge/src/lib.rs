//! Independent outbound Bot Protocol v1 adapters. The durable task/outbox belongs
//! to the caller. Only a live delegation and its last progress are retained here.
mod admission;
mod events;
mod lifecycle;
mod receipts;
use agistack_plugin_sdk::native::{
    journal::ScopedJournal,
    sandbox_duplex::{SnapshotFile, WorkspaceAccess},
    EventEnvelope, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
};
use async_trait::async_trait;
use lifecycle::Owner;
pub use lifecycle::{activate, shared_factory};
pub use receipts::Receipts;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock, Weak,
};
use std::time::Duration;
use tokio::sync::{mpsc, watch, Mutex};
use tokio::time::Instant;
use uuid::Uuid;

const DEACTIVATED: &str = "host.plugin.deactivated";
pub const MAX_BYTES: usize = 64 * 1024;
pub const DEFAULT_TIMEOUT_MS: u64 = 600_000;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
const HEARTBEAT_LEASE_MS: i64 = 25_000;

/// Both releases use a factory-local job table. Each live worker retains
/// the original delegation, authority and transport until it exits.
#[async_trait]
pub trait Transport: Send + Sync + 'static {
    fn topic(&self) -> &'static str;
    fn permission(&self) -> &'static str;
    fn dependency(&self) -> Option<&'static str> {
        None
    }
    fn check_permission(&self, host: &ScopedHostApi, p: &PrincipalContext) -> RuntimeResult<()> {
        host.check_principal_permission(p, self.permission())
    }
    fn journaled(&self) -> bool {
        false
    }
    fn strict_journal(&self) -> bool {
        self.journaled()
    }
    fn default_timeout_ms(&self) -> Option<u64> {
        Some(DEFAULT_TIMEOUT_MS)
    }
    fn authorize(&self, _host: &ScopedHostApi, _p: &PrincipalContext) -> RuntimeResult<()> {
        Ok(())
    }
    async fn list(&self, host: &ScopedHostApi, p: &PrincipalContext) -> RuntimeResult<Value>;
    async fn steer(
        &self,
        _runtime: &Runtime,
        _p: &PrincipalContext,
        _req: Request,
    ) -> RuntimeResult<Value> {
        Err(error("steering unavailable for this transport"))
    }
    async fn recover(
        &self,
        _host: &ScopedHostApi,
        _p: &PrincipalContext,
        _key: &str,
        _run_id: Option<&str>,
    ) -> Value {
        receipts::unknown()
    }
    async fn validate_start(
        &self,
        _host: &ScopedHostApi,
        _p: &PrincipalContext,
        _req: &Request,
    ) -> RuntimeResult<Option<u64>> {
        Ok(None)
    }
    async fn drive(
        &self,
        host: ScopedHostApi,
        principal: PrincipalContext,
        req: Request,
        worker: Worker,
    ) -> Value;
}

pub fn require_authority(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    bridge: &dyn Transport,
) -> RuntimeResult<()> {
    require_actor(host, p, bridge)?;
    bridge.authorize(host, p)
}

fn require_actor(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    bridge: &dyn Transport,
) -> RuntimeResult<()> {
    host.require_capability(&p.tenant_id, &format!("event:handle:{}", bridge.topic()))?;
    if host.has_stream_policy() {
        // Event envelopes deliberately normalize auth methods. The original
        // credential stays private to the execution and cannot widen an event.
        let origin = host
            .execution_principal()
            .filter(|actor| {
                actor.tenant_id == p.tenant_id
                    && actor.user_id == p.user_id
                    && actor.role == p.role
                    && actor.is_platform_superadmin() == p.is_platform_superadmin()
            })
            .ok_or_else(|| error("delegation identity unavailable"))?;
        host.verify_execution_identity(&origin)?;
        if !host.source_can_request("agistack.bot", &p.tenant_id, bridge.topic()) {
            return Err(error("Bot delegation permission revoked"));
        }
    }
    bridge.check_permission(host, p)
}

#[derive(Deserialize)]
pub struct Request {
    pub action: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub task_id: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub root_task_id: String,
    #[serde(default)]
    pub parent_task_id: Option<String>,
    #[serde(default)]
    pub message: String,
    pub approved: Option<bool>,
    pub answer: Option<String>,
    pub approval_id: Option<String>,
    pub run_id: Option<String>,
    pub steer: Option<agistack_bot_protocol::AgentSteer>,
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub binding: String,
    #[serde(default)]
    pub workspace: WorkspaceAccess,
    /// Provider-validated desktop selection for private Agent sessions only.
    /// Forwarded unchanged to the Agent's workspace authority for validation.
    pub workspace_binding: Option<Value>,
    #[serde(default)]
    pub allow_network: bool,
    #[serde(default)]
    pub files: Vec<SnapshotFile>,
}

impl Request {
    pub fn deadline(&self, now: Instant, endpoint_ms: Option<u64>) -> Option<Instant> {
        let ms = match (self.timeout_ms, endpoint_ms) {
            (Some(request), Some(limit)) => request.min(limit),
            (request, limit) => request.or(limit)?,
        };
        Some(now + Duration::from_millis(ms.clamp(1, 86_400_000)))
    }

    pub fn key(&self, principal: &PrincipalContext) -> String {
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
}

struct Job {
    run_id: Option<String>,
    owner: Weak<Owner>,
    decisions: BTreeMap<String, String>,
    digest: String,
    progress: watch::Sender<Value>,
    controls: mpsc::Sender<Control>,
    stop: watch::Sender<bool>,
    handle: tokio::task::JoinHandle<()>,
    expires: Arc<OnceLock<Instant>>,
    receipts: Option<Receipts>,
    events: Option<events::EventContext>,
}

pub struct Worker {
    pub receipts: Option<Receipts>,
    pub progress: watch::Sender<Value>,
    pub commands: mpsc::Receiver<Control>,
    pub stop: watch::Receiver<bool>,
    pub until: Option<Instant>,
}

pub enum Control {
    Approve {
        id: String,
        approved: bool,
        text: String,
    },
}

#[derive(Clone)]
pub struct Runtime {
    closed: Arc<AtomicBool>,
    bridge: Arc<dyn Transport>,
    pub host: ScopedHostApi,
    jobs: Arc<Mutex<Jobs>>,
}

pub fn error(msg: &str) -> RuntimeError {
    RuntimeError::Other(msg.to_string())
}

pub fn update(status: &str, text: &str) -> Value {
    if text.len() > MAX_BYTES {
        return json!({"status":"unknown","text":"Agent response exceeds limit"});
    }
    json!({"status":status,"text":text})
}

/// Preserve an unresolved owner decision on transports without a supervision
/// command. No approval ID or replay permission may be synthesized here.
pub fn intervention(code: Option<&str>, external: bool) -> Value {
    let code = code
        .filter(|c| matches!(*c, "SUPERVISOR_UNAVAILABLE" | "LOOP_PAUSED"))
        .unwrap_or("AWAITING_HUMAN");
    let (location, note) = if external {
        (
            "original_endpoint",
            "Check the original session at the configured ACP endpoint with its owner.",
        )
    } else {
        ("owner_task","Check the delegated task with its owner in Bot task details. Do not resend the request.")
    };
    json!({"status":"waiting_intervention","text":format!("{code}. {note}"),"code":code,
        "handling_location":location,"side_effects_possible":true})
}

/// The harness has distinct typed question and permission records. A bare
/// call ID (projection fallback) cannot authorize an operation.
pub fn question(kind: &Value, tool: &Value) -> Option<bool> {
    match (kind.as_str()?, tool.as_str()?.trim()) {
        ("ask_user", "ask_user") => Some(true),
        ("tool_approval" | "approval", name) if !name.is_empty() && name != "ask_user" => {
            Some(false)
        }
        _ => None,
    }
}

#[test]
fn unknown_approval_kinds_never_grant_permission() {
    for kind in [Value::Null, json!("future_kind"), json!("ask_user")] {
        assert_eq!(question(&kind, &json!("edit")), None);
    }
    assert_eq!(question(&json!("tool_approval"), &json!("ask_user")), None);
    assert_eq!(question(&json!("ask_user"), &json!("ask_user")), Some(true));
    assert_eq!(
        question(&json!("approval"), &json!("workflow_approval_gate")),
        Some(false)
    );
}

pub fn approval_action(approved: bool, question: bool, answer: &str) -> &'static str {
    match (approved, question) {
        (true, true) if !answer.trim().is_empty() => "answer",
        (true, false) => "approve_once",
        _ => "deny",
    }
}

pub fn approval(id: &str, text: &str, question: bool) -> Value {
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
    /// Inspect an existing private turn without holding a lock over transport I/O.
    pub async fn poll_live(&self, sid: &str, req: Request) -> RuntimeResult<Option<(Value, bool)>> {
        if req.action != "poll" {
            return Err(error("expected a poll"));
        }
        let mut jobs = self.jobs.lock().await;
        if self.closed.load(Ordering::Acquire) {
            return Err(error("adapter unloading"));
        }
        jobs.lookup(sid)
            .map(|job| {
                if job.run_id != req.run_id {
                    let mut rejected = receipts::unknown();
                    rejected["steer_status"] = json!("rejected");
                    return Ok((rejected, false));
                }
                let running = !*job.stop.borrow() && !job.handle.is_finished();
                job.respond(req, "").map(|v| (v, running))
            })
            .transpose()
    }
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
        require_actor(&self.host, p, self.bridge.as_ref())?;
        // A live caller may still stop a worker whose endpoint was revoked.
        if req.action != "cancel" {
            self.bridge.authorize(&self.host, p)?;
        }
        if req.action == "list" {
            return self.bridge.list(&self.host, p).await;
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
        let key = req.key(p);
        let run_id = req.run_id.clone();
        if run_id
            .as_deref()
            .is_some_and(|id| Uuid::parse_str(id).is_err())
        {
            return Err(error("invalid delegation run"));
        }
        if req.steer.is_some() {
            let owner = self
                .jobs
                .lock()
                .await
                .lookup(&key)
                .and_then(|job| job.owner.upgrade());
            if let Some(owner) = owner {
                let original = &owner.runtime;
                return owner
                    .binding
                    .run(async {
                        require_authority(&original.host, p, original.bridge.as_ref())?;
                        original.bridge.steer(original, p, req).await
                    })
                    .await;
            }
            return self.bridge.steer(self, p, req).await;
        }
        let launch_key = format!("{key}:{}", run_id.as_deref().unwrap_or_default());
        let receipts = journal.map(|j| Receipts::for_run(j, p, &key, run_id.clone()));
        // Discovery and the durable launch reservation can both block on I/O.
        // Leave the job table available for concurrent cancellation and approval.
        let permit = if req.action == "start" {
            let mut jobs = self.jobs.lock().await;
            if self.closed.load(Ordering::Acquire) {
                return Err(error("adapter unloading"));
            }
            jobs.prune(Instant::now());
            if let Some(job) = jobs.entries.get_mut(&key) {
                return job.respond(req, &digest);
            }
            if req.message.trim().is_empty() {
                return Err(error("empty delegation"));
            }
            if !jobs.window.allows(&launch_key, began, Instant::now()) {
                return Ok(receipts::unknown());
            }
            Some(jobs.admission.acquire(&p.tenant_id, &p.user_id)?)
        } else {
            None
        };
        let (saved, endpoint_ms) = if permit.is_some() {
            let limit = self.bridge.validate_start(&self.host, p, &req).await?;
            let saved = if let Some(r) = receipts.as_ref() {
                r.reserve(&digest).await?
            } else if self.bridge.strict_journal() {
                return Err(error("ACP receipts unavailable"));
            } else {
                None
            };
            (saved, limit)
        } else {
            (None, None)
        };
        let mut jobs = self.jobs.lock().await;
        if self.closed.load(Ordering::Acquire) {
            return Err(error("adapter unloading"));
        }
        if req.action == "ack" {
            if let Some(job) = jobs.entries.get(&key) {
                if job.run_id != run_id || job.expires.get().is_none() {
                    return Err(error("unconfirmed delegation acknowledgement"));
                }
            }
            let removed = jobs.entries.remove(&key);
            drop(jobs);
            if let Some(receipts) = receipts {
                receipts.ack().await?;
            }
            return Ok(json!({"status": "acked", "removed": removed.is_some()}));
        }
        if let Some(job) = jobs.lookup(&key) {
            return job.respond(req, &digest);
        }
        if req.action != "start" {
            if req.action == "cancel" {
                jobs.window.cancel(launch_key, Instant::now());
            }
            drop(jobs);
            if let Some(receipts) = receipts {
                let recovered = receipts.recover_request(&req).await?;
                if recovered["status"] != "unknown" || self.bridge.strict_journal() {
                    return Ok(recovered);
                }
            }
            if matches!(req.action.as_str(), "poll" | "reconcile") {
                return Ok(self
                    .bridge
                    .recover(&self.host, p, &key, run_id.as_deref())
                    .await);
            }
            return Ok(receipts::unknown());
        }
        if let Some(result) = saved {
            return Ok(result);
        }
        if !jobs.window.allows(&launch_key, began, Instant::now()) {
            return Ok(receipts::unknown());
        }
        let until = req.deadline(
            began,
            endpoint_ms.or_else(|| self.bridge.default_timeout_ms()),
        );
        // Allocating the adapter's worker is not yet a peer acknowledgement.
        let queued = json!({"status":"running","text":"","accepted":false});
        let (progress, progress_rx) = watch::channel(queued.clone());
        let (controls, commands) = mpsc::channel(16);
        let (stop, rx) = watch::channel(false);
        let worker = Worker {
            receipts: receipts.clone(),
            progress: progress.clone(),
            commands,
            stop: rx,
            until,
        };
        let event_ctx = events::EventContext {
            host: self.host.clone(),
            principal: principal.clone(),
            source: self.bridge.topic().to_string(),
            delegation_key: key.clone(),
            conversation_id: req.conversation_id.clone(),
            root_task_id: req.root_task_id.clone(),
            parent_task_id: req.parent_task_id.clone(),
            task_id: req.task_id.clone(),
            target: req.target.clone(),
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
        let job_receipts = receipts.clone();
        let job_events = event_ctx.clone();
        let owner = Arc::new(Owner {
            runtime: self.clone(),
            binding: self.host.bind_execution(&principal)?,
        });
        let live = Arc::downgrade(&owner);
        let shutdown = stop.clone();
        let handle = tokio::spawn(async move {
            let host = &owner.runtime.host;
            let bridge = owner.runtime.bridge.as_ref();
            owner
                .binding
                .run(async {
                    let started = Instant::now();
                    event_ctx.emit_accepted().await;
                    // The watcher shares the original binding and cannot outlive
                    // its worker when the host unloads or cancels it.
                    let drive = owner.drive(principal.clone(), req, worker, shutdown);
                    tokio::pin!(drive);
                    let result = tokio::select! {
                        value = &mut drive => value,
                        () = event_ctx.track(progress_rx) => drive.await,
                    };
                    let published = match receipts {
                        Some(receipts)
                            if bridge.authorize(host, &principal).is_err()
                                || receipts.finish(&result).await.is_err() =>
                        {
                            receipts::unknown()
                        }
                        _ => result,
                    };
                    event_ctx
                        .emit_terminal_value(&published, started.elapsed().as_millis() as i64)
                        .await;
                    finish(published).await;
                })
                .await;
        });
        jobs.entries.insert(
            key,
            Job {
                run_id,
                owner: live,
                decisions: BTreeMap::new(),
                digest,
                progress,
                controls,
                stop,
                handle,
                expires,
                receipts: job_receipts,
                events: Some(job_events),
            },
        );
        Ok(queued)
    }
}

impl Job {
    fn respond(&mut self, req: Request, digest: &str) -> RuntimeResult<Value> {
        if req.run_id != self.run_id || (req.action == "start" && digest != self.digest) {
            return Err(error("delegation id conflict"));
        }
        // Sample the join handle before the watch value. If completion races
        // this poll, the next poll must see the actual result, not "unknown".
        let finished = self.handle.is_finished();
        let last = self.progress.borrow().clone();
        if req.action == "approve" {
            let id = req
                .approval_id
                .as_deref()
                .ok_or_else(|| error("missing approval ID"))?;
            let approved = req
                .approved
                .ok_or_else(|| error("missing approval decision"))?;
            if let Some(saved) = self.decisions.get(id) {
                let digest = receipts::decision_digest(
                    id,
                    approved,
                    req.answer.as_deref().unwrap_or_default(),
                );
                if *saved != digest {
                    return Err(error("approval decision conflict"));
                }
                if finished
                    && matches!(
                        last["status"].as_str(),
                        Some("running" | "waiting_approval")
                    )
                {
                    return Ok(update("unknown", "Agent worker stopped without a result"));
                }
                return Ok(last);
            } else if last["status"] != "waiting_approval" || last["approval_id"] != id {
                return Err(error("stale approval ID"));
            }
        }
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
                if req.approved == Some(true) {
                    let answered = req.answer.as_ref().is_some_and(|s| !s.trim().is_empty());
                    if !matches!(
                        (last["approval_kind"].as_str(), answered),
                        (Some("question"), true) | (Some("peer"), false)
                    ) {
                        return Err(error("approval does not match the requested action"));
                    }
                }
                let approved = req
                    .approved
                    .ok_or_else(|| error("missing approval decision"))?;
                let text = req.answer.unwrap_or_default();
                let digest = receipts::decision_digest(&id, approved, &text);
                // Reserve the one-shot response before waking the adapter.
                let permit = self
                    .controls
                    .try_reserve()
                    .map_err(|_| error("approval unavailable"))?;
                if !self.progress.send_if_modified(|current| {
                    if *current != last {
                        return false;
                    }
                    *current = update("running", "");
                    true
                }) {
                    return Err(error("approval is no longer pending"));
                }
                self.decisions.insert(id.clone(), digest);
                permit.send(Control::Approve { id, approved, text });
            }
            "poll" | "reconcile" | "start" => (),
            _ => return Err(error("unsupported delegation action")),
        }
        Ok(self.progress.borrow().clone())
    }
}
