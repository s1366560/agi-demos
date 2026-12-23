//! Independent, protocol-driven Bot coordinator. No Agent session dependencies.
mod acp;
mod autonomy;
mod changes;
mod context;
mod controls;
mod coordination;
mod event_inbox;
mod failure;
mod group_work;
mod history;
mod inbox;
mod inbox_view;
mod legacy;
mod library;
mod memory;
pub use memory::secret_filter;
mod metering;
mod mission;
mod onboarding;
mod permissions;
pub mod privacy;
mod publication;
pub use agistack_runtime::ExecutionBinding;
pub use publication::Publication;
mod questions;
mod reasoning;
mod recovery;
mod repository;
mod review;
mod roles;
mod rooms;
mod routines;
mod search;
mod sections;
mod side;
mod steering;
mod store;
mod templates;
mod usage;
mod worker;
mod workspace;
use agistack_bot_protocol::*;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
pub use store::Store;
use tokio::sync::Notify;

pub type Result<T> = std::result::Result<T, String>;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Owner {
    pub tenant: String,
    pub user: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Caller {
    pub owner: Owner,
    pub auth: Value,
}

/// Provider and model from a single authorized routing snapshot. Empty
/// members are unknown, not instructions to change the active selection.
#[derive(Debug, Clone, Default)]
pub struct MeteringBinding {
    pub provider: String,
    pub model: String,
    pub context_limit: Option<usize>,
    pub input_limit: Option<usize>,
    pub output_limit: Option<usize>,
}

#[async_trait]
pub trait Ports: Send + Sync {
    /// Admission only. Do not confuse replacement with a revoked user grant.
    fn is_current(&self) -> bool {
        true
    }
    fn bind_work(&self, _caller: &Caller, _task_id: &str) -> Result<Option<ExecutionBinding>> {
        Ok(None)
    }

    async fn decision_policy(
        &self,
        _caller: &Caller,
        observe: bool,
        direct: bool,
        report: bool,
    ) -> Result<(String, Value)> {
        Ok((
            agistack_bot_contracts::decisions::instruction(observe, direct || report).into(),
            reasoning::contract(observe, direct),
        ))
    }
    async fn delegation_topic(&self, _caller: &Caller, target: &str) -> Result<String> {
        Ok(if target.starts_with("acp:") {
            "bot.acp.v1"
        } else {
            "bot.agent.v1"
        }
        .into())
    }

    async fn route(&self, _caller: &Caller, conversation_id: &str) -> Result<(String, String)> {
        let (kind, id) = conversation_id
            .split_once(':')
            .ok_or("invalid conversation")?;
        Ok((kind.into(), id.into()))
    }

    /// Host implementations consult live membership and capability grants.
    fn authorized(&self, _caller: &Caller, _topic: &str) -> bool {
        true
    }

    fn ready(&self, _caller: &Caller, _topic: &str) -> bool {
        true
    }

    async fn metering_model(&self, _c: &Caller, _provider: &str, _model: &str) -> Option<String> {
        None
    }

    async fn metering_binding(
        &self,
        c: &Caller,
        provider: &str,
        model: &str,
    ) -> Result<MeteringBinding> {
        Ok(MeteringBinding {
            provider: provider.trim().to_owned(),
            model: self
                .metering_model(c, provider, model)
                .await
                .unwrap_or_default(),
            ..Default::default()
        })
    }

    /// Best-effort invalidation only. All messages remain recoverable by cursor.
    async fn changed(&self, _caller: &Caller, _revision: i64) {}

    /// Resolve a workspace path to its canonical host path for privacy overlap checks.
    async fn resolve_folder(&self, caller: &Caller, path: &str) -> Option<String> {
        let reply = self
            .request(caller, "tools.catalog", json!({"workspace": path}))
            .await
            .ok()?;
        reply["root"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    }

    async fn request(&self, caller: &Caller, topic: &str, input: Value) -> Result<Value>;
}

#[derive(Clone)]
pub struct Runtime {
    store: Store,
    release: publication::Release,
    ports: Arc<dyn Ports>,
    notify: Arc<Notify>,
}
#[derive(Default, Serialize, Deserialize)]
struct Account {
    #[serde(default)]
    policy_version: u32,
    seq: i64,
    bots: BTreeMap<String, BotDefinition>,
    // Only the trusted provider can mint tool bindings. Never accept them in BotDefinition.
    #[serde(default)]
    approvals: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    memories: BTreeMap<String, memory::MemoryBook>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    group_memories: BTreeMap<String, memory::MemoryBook>,
    #[serde(default, skip_serializing_if = "memory::MemoryBook::is_empty")]
    team_memory: memory::MemoryBook,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    undone_memory_journal: std::collections::BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    memory_mutation_seq: BTreeMap<String, i64>,
    rooms: BTreeMap<String, BotRoom>,
    #[serde(default)]
    routines: BTreeMap<String, routines::Scheduled>,
    jobs: BTreeMap<String, Job>,
    events: Vec<BotEnvelope>,
    #[serde(default)]
    journal_seq: i64,
    #[serde(default)]
    material_versions: BTreeMap<String, u32>,
    #[serde(skip)]
    additions: Vec<store::Entry>,
    receipts: BTreeMap<String, (String, BotReceipt)>,
    read: BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    activity_reads: BTreeMap<String, i64>,
    #[serde(default)]
    unread: Option<store::Unread>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    missions: BTreeMap<String, BotMissionLedger>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sections: Vec<BotSection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    private_archives: Vec<BotPrivateArchive>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    room_approvals: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    room_stagnation: BTreeMap<String, rooms::RoomStagnation>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    room_goal_stagnant: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    room_goal_review: BTreeMap<String, group_work::RoomGoalReview>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    side_chat_counts: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    side_chat_seqs: BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    deleted_side_chats: std::collections::BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    room_mission_cutoffs: BTreeMap<String, BTreeMap<String, u32>>,
}
#[derive(Clone, Serialize, Deserialize, Debug)]
struct BridgeOwner {
    instance: String,
    generation: u64,
    heartbeat: i64,
}
#[derive(Clone, Serialize, Deserialize, Debug)]
struct Job {
    task: BotTask,
    config: BotDefinition,
    auth: Value,
    phase: Phase,
    due: i64,
    // Only the local in-flight call sees a renewable deadline. The stored
    // account uses due and the unguessable fence as its authority.
    #[serde(skip)]
    lease: Option<Arc<std::sync::atomic::AtomicI64>>,
    // Legacy task deadlines apply only to an outstanding cancellation.
    deadline: i64,
    fence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bridge_owner: Option<BridgeOwner>,
    seq: i64,
    steps: u32,
    depth: u32,
    trail: Vec<String>,
    #[serde(default)]
    memory_pins: Option<BTreeMap<String, u32>>,
    #[serde(default)]
    material_reads: Vec<library::Selection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    history_reads: Vec<history::Selection>,
    #[serde(default)]
    history_before: i64,
    #[serde(default)]
    context: context::RequestContext,
    input: Vec<String>,
    audit: Vec<Value>,
    mentions: Vec<String>,
    followups: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    reviews: BTreeMap<String, review::Review>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    offered_revisions: BTreeMap<String, i64>,
    #[serde(default)]
    pending_supplement: bool,
    #[serde(default)]
    once_workspace: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_scope: Option<workspace::Candidate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    workspace_offers: Vec<workspace::Candidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_steer: Option<AgentSteer>,
    #[serde(default)]
    parent_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    report_first: Option<review::Language>,
    #[serde(default)]
    last_observed_at: i64,
    #[serde(default)]
    peer_accepted: bool,
    #[serde(default)]
    retry_request_id: Option<String>,
    #[serde(default)]
    inference_started: bool,
    #[serde(default)]
    last_message_id: Option<String>,
    #[serde(default)]
    answer: Option<String>,
    #[serde(default)]
    observations: BTreeMap<String, Value>,
    /// A policy denial pauses in Idle, including for pre-upgrade workers.
    /// Only the journal retains the exact undispatched proposal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocked_call: Option<Value>,
    /// Pinned at receipt. Old v1 jobs have no snapshot and can only use the
    /// current grant bindings while their definition version still matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval_bindings: Option<BTreeMap<String, String>>,
    #[serde(default)]
    workspace_pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    baseline: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acp_selection: Option<BotAcpSelection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    coordinator_inbox: Vec<BotDomainEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    seen_event_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_peer: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    room_round_queue: Vec<String>,
    #[serde(default)]
    room_round_sequential: bool,
    #[serde(default)]
    room_unified_policy: bool,
    #[serde(default)]
    room_post_request: bool,
    #[serde(default)]
    room_goal_check: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cross_room_goal_rooms: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
enum Phase {
    Decide,
    Review,
    Observe,
    Introduce,
    Tool(Value),
    Bridge(String),
    Idle,
}
impl Phase {
    fn effect(&self) -> bool {
        match self {
            Self::Tool(call) => !call["tool"].as_str().is_some_and(is_workspace_read),
            Self::Bridge(action) => action != "poll",
            _ => false,
        }
    }
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn bot(id: &str) -> String {
    format!("bot:{id}")
}
fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
impl Runtime {
    pub fn new(store: Store, ports: Arc<dyn Ports>) -> Self {
        Self {
            store,
            ports,
            release: publication::Release::new(&Publication::default(), "embedded"),
            notify: Arc::new(Notify::new()),
        }
    }
    /// Request handlers share the scheduler wakeup but receive a journal
    /// already bound to the authenticated route principal.
    pub fn with_store(&self, store: Store) -> Self {
        Self {
            store: self.store.with_journal(store),
            ..self.clone()
        }
    }

    pub fn wake(&self) {
        self.notify.notify_one();
    }

    pub async fn snapshot(&self, key: &Owner, after: i64) -> Result<BotSnapshot> {
        self.project(key, after, after > 0, false).await
    }
    // A client can disconnect before receiving its first event. Unlike a
    // fresh snapshot, an explicit zero cursor must replay from the beginning.
    pub async fn changes(&self, key: &Owner, after: i64) -> Result<BotSnapshot> {
        self.project(key, after, true, false).await
    }
    async fn project(
        &self,
        key: &Owner,
        after: i64,
        replay: bool,
        paged: bool,
    ) -> Result<BotSnapshot> {
        if after < 0 {
            return Err("invalid cursor".into());
        }
        let a = self.store.read(key).await?;
        if paged && after == a.seq {
            return Ok(BotSnapshot {
                revision: a.seq,
                has_more: Some(false),
                ..Default::default()
            });
        }
        let inbox = a.project_inbox();
        let unread_by_conversation = a
            .unread
            .as_ref()
            .map(|u| u.by_conversation(&a))
            .unwrap_or_default();
        let mut snap = BotSnapshot {
            activity_reads: Some(a.activity_reads),
            sections: Some(a.sections),
            inbox: Some(inbox),
            unread_by_conversation: Some(unread_by_conversation),
            missions: (!a.missions.is_empty()).then_some(a.missions),
            private_archives: Some(a.private_archives),
            side_chat_counts: Some(a.side_chat_counts),
            has_more: None,
            revision: a.seq,
            bots: a.bots.into_values().collect(),
            rooms: a.rooms.into_values().collect(),
            tasks: Vec::new(),
            messages: Vec::new(),
        };
        // The recent event window can still cover this cursor after a
        // terminal task has been evicted. Page both streams on every delta.
        if replay && after < a.seq {
            self.store.catch_up(key, after, &mut snap).await?;
        } else {
            snap.messages = a.events.into_iter().filter(|e| e.seq > after).collect();
        }
        let mut tasks = BTreeMap::new();
        for task in snap.tasks.drain(..) {
            tasks.insert(task.task_id.clone(), task);
        }
        for (id, mut j) in a.jobs {
            if j.seq > after && j.seq <= snap.revision {
                j.project_retry();
                // Project the resource at read time. A lease or partial text
                // does not establish that a model has delivered an answer.
                j.task.activity = match (&j.phase, j.task.state) {
                    (Phase::Tool(_), BotState::Running) => Some(BotActivity::Tool),
                    (Phase::Bridge(_), BotState::Running) => Some(BotActivity::Peer),
                    (
                        Phase::Decide | Phase::Review | Phase::Introduce,
                        BotState::Planning | BotState::Reviewing,
                    ) if j.context.repository.is_none() => Some(BotActivity::Model),
                    _ => None,
                };
                tasks.insert(id, j.task);
            }
        }
        snap.tasks = tasks.into_values().collect();
        snap.has_more = paged.then_some(snap.revision < a.seq);
        Ok(snap)
    }
    pub async fn status(&self, key: &Owner) -> Result<BotStatus> {
        let a = self.store.read(key).await?;
        Ok(BotStatus {
            revision: a.seq,
            pending_approvals: a
                .jobs
                .values()
                .filter(|j| j.task.state == BotState::WaitingApproval)
                .count() as u32,
            unread: a.unread.as_ref().ok_or("storage unavailable")?.count(&a),
        })
    }
}
impl Account {
    fn review_due(&self) -> Option<i64> {
        let room_due = self.room_stagnation.values().filter_map(|t| {
            if t.review_pending && !t.review_in_flight {
                Some(0)
            } else if t.review_in_flight && t.review_deadline > 0 {
                Some(t.review_deadline)
            } else {
                None
            }
        });
        let goal_due = self.room_goal_review.values().filter_map(|r| {
            if r.review_pending && !r.review_in_flight {
                Some(0)
            } else if r.review_in_flight && r.review_deadline > 0 {
                Some(r.review_deadline)
            } else {
                None
            }
        });
        room_due.chain(goal_due).min()
    }
    fn next_due(&self) -> Option<i64> {
        self.jobs
            .values()
            .filter(|j| j.runnable())
            .map(|j| j.due)
            .chain(self.routine_due())
            .chain(self.review_due())
            .min()
    }
    fn tick(&mut self) -> i64 {
        self.seq += 1;
        self.seq
    }
    fn event(&mut self, job: &mut Job, kind: BotKind, text: &str, from: &str, to: &str) {
        if job.history_before == 0 {
            job.history_before = self.seq.saturating_add(1);
        }
        job.seq = self.tick();
        job.task.updated_at = now();
        let t = &job.task;
        // Visibility controls the projection only. A card in chat does not
        // give the user or any peer the authority to impersonate the sender.
        let visible = match kind {
            BotKind::Accepted => false,
            BotKind::Result if t.control == Some(true) && text.is_empty() => false,
            BotKind::Delegate => job.depth == 1,
            BotKind::Message => from == "user" || to == "user" || job.depth == 1,
            BotKind::Input | BotKind::Approval => true,
            BotKind::Progress => t.state == BotState::Unknown,
            _ => job.depth == 0,
        };
        let audience = if to != "user" && from != "user" {
            BotAudience::Agent
        } else if visible {
            BotAudience::User
        } else {
            BotAudience::Activity
        };
        let message_id = id();
        // Keep the causal link even when older messages move out of the hot
        // history window. Older serialized jobs have no last_message_id.
        let reply_to = job.last_message_id.replace(message_id.clone()).or_else(|| {
            self.events
                .iter()
                .rev()
                .find(|e| e.task_id == t.task_id)
                .map(|e| e.message_id.clone())
        });
        let room_mode = self.classify_room_mode(job, kind, from, to);
        self.events.push(BotEnvelope {
            version: VERSION.into(),
            message_id,
            kind,
            audience: Some(audience),
            visible: Some(visible),
            room_mode,
            from: from.into(),
            to: to.into(),
            conversation_id: t.conversation_id.clone(),
            request_id: t.request_id.clone(),
            task_id: t.task_id.clone(),
            parent_task_id: t.parent_task_id.clone(),
            root_task_id: t.root_task_id.clone(),
            delegation_id: t.parent_task_id.as_ref().map(|_| t.task_id.clone()),
            requirements_revision: Some(job.parent_revision.unwrap_or(job.context.revision)),
            reply_to,
            payload: BotPayload {
                progress_code: if kind == BotKind::Progress {
                    t.progress_code.clone()
                } else {
                    None
                },
                text: text.into(),
                objective: if kind == BotKind::Delegate {
                    t.objective.clone()
                } else {
                    String::new()
                },
                deliverables: if kind == BotKind::Result && t.control != Some(true) {
                    vec![text.into()]
                } else {
                    vec![]
                },
            },
            seq: self.seq,
            created_at: t.updated_at,
        });
    }
    fn emit(&mut self, j: &mut Job, kind: BotKind, text: &str) {
        let target = j.task.target.clone();
        // The parent can be temporarily absent from the map while walking
        // a cancellation tree. Use the pinned route, never fall back to user.
        let recipient = j
            .trail
            .iter()
            .rev()
            .nth(1)
            .cloned()
            .unwrap_or_else(|| "user".into());
        self.event(j, kind, text, &target, &recipient)
    }
    fn save(&mut self, mut j: Job) {
        self.activity_reads.remove(&j.task.task_id);
        j.project_retry();
        j.task.once_workspace = j.once_workspace.then_some(true);
        self.project_reviews(&mut j);
        j.seq = self.tick();
        j.task.revision = Some(j.seq);
        j.task.updated_at = now();
        let conv_id = j.task.conversation_id.clone();
        let parent = j
            .task
            .parent_task_id
            .clone()
            .filter(|_| j.task.state.terminal());
        self.jobs.insert(j.task.task_id.clone(), j);
        // wake_owner runs before the terminal child is saved. Refresh its
        // owner's projection in this same transaction with the actual receipt.
        if let Some(mut owner) = parent.and_then(|key| self.jobs.remove(&key)) {
            self.project_reviews(&mut owner);
            self.jobs.insert(owner.task.task_id.clone(), owner);
        }
        self.sync_mission_tasks(&conv_id);
    }
}
impl Job {
    fn set(&mut self, s: BotState, phase: Phase) {
        if self.task.blocked_tool.take().is_some() {
            self.blocked_call = None;
            if !matches!(s, BotState::Unknown | BotState::Failed) {
                self.task.failure = None;
            }
        }
        self.task.state = s;
        self.context.question = None;
        if s != BotState::WaitingInput {
            self.workspace_offers.clear();
            self.task.workspace_choices = None;
            self.task.budget_block = None;
            self.task.pending_control = None;
            self.task.related_candidates = None;
        }
        self.inference_started = false;
        self.phase = phase;
        if !matches!(self.phase, Phase::Bridge(_)) {
            self.bridge_owner = None;
        }
        self.due = now();
        self.fence.clear();
        if s != BotState::WaitingApproval {
            self.task.approval = None;
            self.pending_peer = None;
        } else if let Phase::Tool(call) = &self.phase {
            let file = self.task.changes.is_some();
            self.task.approval = Some(BotApproval {
                kind: if file {
                    BotApprovalKind::File
                } else {
                    BotApprovalKind::Tool
                },
                target: self.task.target.clone(),
                tool: call["tool"].as_str().map(str::to_owned),
                workspace: Some(self.config.workspace.clone()),
                network: Some(self.config.allow_network),
                arguments: (!file).then(|| call["arguments"].to_string()),
            });
        }
        if s != BotState::WaitingApproval && !matches!(self.phase, Phase::Bridge(_)) {
            self.task.approval_id = None;
            self.task.approval_text.clear()
        }
    }
    fn new(config: BotDefinition, auth: Value, conversation_id: String, objective: String) -> Self {
        let task_id = id();
        let target = bot(&config.id);
        let t = now();
        Self {
            task: BotTask {
                root_task_id: task_id.clone(),
                task_id,
                request_id: id(),
                conversation_id,
                bot_id: config.id.clone(),
                target: target.clone(),
                objective,
                created_at: t,
                updated_at: t,
                ..Default::default()
            },
            deadline: 0,
            config,
            auth,
            phase: Phase::Decide,
            due: t,
            lease: None,
            fence: String::new(),
            bridge_owner: None,
            seq: 0,
            steps: 0,
            depth: 0,
            trail: vec![target],
            memory_pins: None,
            material_reads: vec![],
            history_reads: vec![],
            history_before: 0,
            context: context::RequestContext {
                template_generation: Some(2),
                ..Default::default()
            },
            input: vec![],
            audit: vec![],
            mentions: vec![],
            followups: vec![],
            reviews: BTreeMap::new(),
            offered_revisions: BTreeMap::new(),
            pending_supplement: false,
            once_workspace: false,
            workspace_scope: None,
            workspace_offers: Vec::new(),
            agent_run_id: None,
            pending_steer: None,
            parent_revision: None,
            report_first: None,
            last_observed_at: 0,
            peer_accepted: false,
            retry_request_id: None,
            inference_started: false,
            last_message_id: None,
            answer: None,
            observations: BTreeMap::new(),
            blocked_call: None,
            approval_bindings: None,
            workspace_pinned: false,
            baseline: None,
            acp_selection: None,
            coordinator_inbox: vec![],
            seen_event_keys: vec![],
            pending_peer: None,
            room_round_queue: vec![],
            room_round_sequential: false,
            room_unified_policy: false,
            room_post_request: false,
            room_goal_check: false,
            cross_room_goal_rooms: vec![],
        }
    }
}

#[cfg(test)]
mod replay_tests;
#[cfg(test)]
mod replies_tests;
