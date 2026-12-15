//! Shared deterministic multi-threaded test fixtures and wave-safe `watch`
//! barriers for Iteration 5 Cluster 1 (`tests_m2c_iter5.rs`) and Cluster 2
//! (`tests_m2c_iter5_delete.rs`) regression tests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, SessionEventEnvelope, SessionEventPayload,
    SessionHeader, SessionMetaUpdate, SessionPersistencePort, StopReason, ToolCallSpec,
};
use agistack_core::agent::subagent::SubagentSettledEvent;
use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde_json::json;
use tokio::sync::watch;

use crate::guards::PermissionPreset;
use crate::runtime::actor_registry::SessionSlot;
use crate::runtime::approval_broker::PendingApproval;
use crate::runtime::durable_inbox::{DurableInboxPort, InMemoryDurableInbox};
use crate::runtime_types::HarnessConfig;
use crate::session_actor::HarnessRuntime;

pub(super) struct Iter5Persistence {
    inner: InMemorySessionPersistence,
    target_session: String,
    pub pause_read_remaining: AtomicUsize,
    read_paused_tx: watch::Sender<usize>,
    read_release_tx: watch::Sender<u64>,
    pub pause_append_remaining: AtomicUsize,
    append_paused_tx: watch::Sender<usize>,
    append_release_tx: watch::Sender<u64>,
    pub fail_append_remaining: AtomicUsize,
    fail_append_match: Option<String>,
}

impl Iter5Persistence {
    pub fn new(target_session: &str) -> Self {
        let (read_paused_tx, _) = watch::channel(0usize);
        let (read_release_tx, _) = watch::channel(0u64);
        let (append_paused_tx, _) = watch::channel(0usize);
        let (append_release_tx, _) = watch::channel(0u64);
        Self {
            inner: InMemorySessionPersistence::new(),
            target_session: target_session.to_string(),
            pause_read_remaining: AtomicUsize::new(0),
            read_paused_tx,
            read_release_tx,
            pause_append_remaining: AtomicUsize::new(0),
            append_paused_tx,
            append_release_tx,
            fail_append_remaining: AtomicUsize::new(0),
            fail_append_match: None,
        }
    }

    pub fn with_fail_append_match(mut self, needle: &str) -> Self {
        self.fail_append_match = Some(needle.to_string());
        self
    }

    fn take_budget(counter: &AtomicUsize) -> bool {
        counter
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
            .is_ok()
    }

    fn matches_fail_filter(&self, events: &[SessionEventEnvelope]) -> bool {
        let Some(needle) = &self.fail_append_match else {
            return true;
        };
        collect_spliced_texts(events)
            .iter()
            .any(|text| text == needle)
    }

    pub async fn wait_reads_paused(&self, expected: usize) {
        let mut rx = self.read_paused_tx.subscribe();
        tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|&n| n >= expected))
            .await
            .expect("wait_reads_paused timed out")
            .expect("read_paused watch closed");
    }

    pub fn release_reads(&self) {
        self.read_release_tx.send_modify(|g| *g += 1);
    }

    pub async fn wait_appends_paused(&self, expected: usize) {
        let mut rx = self.append_paused_tx.subscribe();
        tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|&n| n >= expected))
            .await
            .expect("wait_appends_paused timed out")
            .expect("append_paused watch closed");
    }

    pub fn release_appends(&self) {
        self.append_release_tx.send_modify(|g| *g += 1);
    }

    async fn maybe_pause_append(&self, sid: &str) {
        if sid == self.target_session && Self::take_budget(&self.pause_append_remaining) {
            let gen = *self.append_release_tx.borrow();
            let mut rx = self.append_release_tx.subscribe();
            self.append_paused_tx.send_modify(|n| *n += 1);
            let _ = rx.wait_for(|&v| v > gen).await;
        }
    }
}

#[async_trait]
impl SessionPersistencePort for Iter5Persistence {
    async fn append_events(&self, sid: &str, events: &[SessionEventEnvelope]) -> CoreResult<()> {
        self.maybe_pause_append(sid).await;
        if sid == self.target_session
            && self.matches_fail_filter(events)
            && Self::take_budget(&self.fail_append_remaining)
        {
            return Err(CoreError::Storage("injected append_events failure".into()));
        }
        self.inner.append_events(sid, events).await
    }

    async fn append_events_for_tenant(
        &self,
        sid: &str,
        expected_tenant: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        self.maybe_pause_append(sid).await;
        if sid == self.target_session
            && self.matches_fail_filter(events)
            && Self::take_budget(&self.fail_append_remaining)
        {
            return Err(CoreError::Storage(
                "injected append_events_for_tenant failure".into(),
            ));
        }
        self.inner
            .append_events_for_tenant(sid, expected_tenant, events)
            .await
    }

    async fn load_events(&self, sid: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        self.inner.load_events(sid).await
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        self.inner.list_session_ids().await
    }

    async fn write_header(&self, header: &SessionHeader) -> CoreResult<()> {
        self.inner.write_header(header).await
    }

    async fn create_header_if_absent(&self, header: &SessionHeader) -> CoreResult<bool> {
        self.inner.create_header_if_absent(header).await
    }

    async fn read_header(&self, sid: &str) -> CoreResult<Option<SessionHeader>> {
        let res = self.inner.read_header(sid).await;
        if sid == self.target_session && Self::take_budget(&self.pause_read_remaining) {
            let gen = *self.read_release_tx.borrow();
            let mut rx = self.read_release_tx.subscribe();
            self.read_paused_tx.send_modify(|n| *n += 1);
            let _ = rx.wait_for(|&v| v > gen).await;
        }
        res
    }

    async fn update_session_meta(
        &self,
        sid: &str,
        update: &SessionMetaUpdate,
        now_ms: u64,
    ) -> CoreResult<bool> {
        self.inner.update_session_meta(sid, update, now_ms).await
    }

    async fn delete_session(&self, sid: &str) -> CoreResult<bool> {
        self.inner.delete_session(sid).await
    }

    async fn delete_session_for_tenant(&self, sid: &str, expected: &str) -> CoreResult<bool> {
        self.inner.delete_session_for_tenant(sid, expected).await
    }
}

pub(super) struct GatedStepModel {
    calls: AtomicUsize,
    gate_step: Option<usize>,
    tool_on_step0: Option<&'static str>,
    entered_tx: watch::Sender<usize>,
    release_tx: watch::Sender<u64>,
}

impl GatedStepModel {
    pub fn new(gate_step: Option<usize>, tool_on_step0: Option<&'static str>) -> Self {
        let (entered_tx, _) = watch::channel(0usize);
        let (release_tx, _) = watch::channel(0u64);
        Self {
            calls: AtomicUsize::new(0),
            gate_step,
            tool_on_step0,
            entered_tx,
            release_tx,
        }
    }

    pub async fn wait_entered(&self, expected: usize) {
        let mut rx = self.entered_tx.subscribe();
        tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|&n| n >= expected))
            .await
            .expect("model wait_entered timed out")
            .expect("model entered watch closed");
    }

    pub fn release(&self) {
        self.release_tx.send_modify(|g| *g += 1);
    }
}

#[async_trait]
impl SurfaceModelPort for GatedStepModel {
    async fn generate_step(
        &self,
        _h: &EpochHeader,
        _m: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        let gen = *self.release_tx.borrow();
        let mut rx = self.release_tx.subscribe();
        self.entered_tx.send_modify(|n| *n += 1);
        if self.gate_step == Some(idx) {
            let _ = rx.wait_for(|&v| v > gen).await;
        }
        if idx == 0 {
            if let Some(tool) = self.tool_on_step0 {
                return Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c-echo-0".into(),
                        name: tool.into(),
                        raw_arguments: "{}".into(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                });
            }
        }
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text { text: "ok".into() }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

pub(super) struct GatedEchoTool {
    entered_tx: watch::Sender<usize>,
    release_tx: watch::Sender<u64>,
}

impl GatedEchoTool {
    pub fn new() -> Self {
        let (entered_tx, _) = watch::channel(0usize);
        let (release_tx, _) = watch::channel(0u64);
        Self {
            entered_tx,
            release_tx,
        }
    }

    pub async fn wait_entered(&self, expected: usize) {
        let mut rx = self.entered_tx.subscribe();
        tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|&n| n >= expected))
            .await
            .expect("echo tool wait_entered timed out")
            .expect("echo entered watch closed");
    }

    pub fn release(&self) {
        self.release_tx.send_modify(|g| *g += 1);
    }
}

#[async_trait]
impl ToolHost for GatedEchoTool {
    fn list_tools(&self) -> Vec<String> {
        vec!["echo".into()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == "echo").then(|| ToolDefinition {
            exclusive: false,
            name: "echo".into(),
            description: Some("Read-only gated echo tool".into()),
            input_schema: Some(json!({ "type": "object", "properties": {} })),
        })
    }

    fn tool_risk(&self, _name: &str) -> ToolRiskMetadata {
        ToolRiskMetadata::read_only()
    }

    async fn call(&self, _tool: &str, _input_json: &str) -> CoreResult<String> {
        let gen = *self.release_tx.borrow();
        let mut rx = self.release_tx.subscribe();
        self.entered_tx.send_modify(|n| *n += 1);
        let _ = rx.wait_for(|&v| v > gen).await;
        Ok(json!({ "ok": true }).to_string())
    }
}

struct HitlEveryTurnModel {
    tool: &'static str,
    calls: Arc<AtomicUsize>,
    next_call_id: AtomicUsize,
}

#[async_trait]
impl SurfaceModelPort for HitlEveryTurnModel {
    async fn generate_step(
        &self,
        _h: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let after_tool = messages.last().is_some_and(|m| m.call_id.is_some());
        if !after_tool {
            let id = self.next_call_id.fetch_add(1, Ordering::SeqCst);
            let raw_arguments = if self.tool == "ask_user" {
                json!({ "question": "proceed?" }).to_string()
            } else {
                json!({ "command": "echo ok" }).to_string()
            };
            return Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: format!("hitl-call-{id}"),
                    name: self.tool.into(),
                    raw_arguments,
                }],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            });
        }
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "hitl-done".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

struct ElevatedBashTool {
    exec_count: Arc<AtomicUsize>,
}

#[async_trait]
impl ToolHost for ElevatedBashTool {
    fn list_tools(&self) -> Vec<String> {
        vec!["bash".into()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == "bash").then(|| ToolDefinition {
            exclusive: false,
            name: "bash".into(),
            description: Some("Elevated bash tool".into()),
            input_schema: Some(json!({
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"]
            })),
        })
    }

    fn tool_risk(&self, _name: &str) -> ToolRiskMetadata {
        ToolRiskMetadata::elevated()
    }

    async fn call(&self, _tool: &str, _input_json: &str) -> CoreResult<String> {
        self.exec_count.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "stdout": "ok" }).to_string())
    }
}

pub(super) fn mk_reclaim_cfg() -> HarnessConfig {
    HarnessConfig {
        slot_idle_ttl_secs: 0,
        ..HarnessConfig::default()
    }
}

pub(super) fn mk_hitl_rt(
    preset: PermissionPreset,
    tool: &'static str,
    store: Arc<Iter5Persistence>,
    durable: Option<Arc<InMemoryDurableInbox>>,
    llm_calls: Arc<AtomicUsize>,
    exec_count: Arc<AtomicUsize>,
) -> Arc<HarnessRuntime> {
    let mut cfg = mk_reclaim_cfg();
    cfg.default_permission_preset = preset;
    let model = Arc::new(HitlEveryTurnModel {
        tool,
        calls: llm_calls,
        next_call_id: AtomicUsize::new(1),
    });
    let mut rt = HarnessRuntime::new(cfg, store as Arc<dyn SessionPersistencePort>, model);
    if tool == "bash" {
        rt = rt.with_tool_provider(Arc::new(ElevatedBashTool { exec_count }) as Arc<dyn ToolHost>);
    }
    if let Some(d) = durable {
        rt = rt.with_durable_inbox(d as Arc<dyn DurableInboxPort>);
    }
    rt.into_arc()
}

pub(super) fn settled_evt(child_id: &str, summary: &str) -> SubagentSettledEvent {
    SubagentSettledEvent {
        path: format!("lead/{child_id}"),
        child_session_id: child_id.into(),
        parent_path: "lead".into(),
        summary: summary.into(),
        stop_reason: "completed".into(),
        failed: false,
    }
}

pub(super) fn collect_spliced_texts(events: &[SessionEventEnvelope]) -> Vec<String> {
    let mut out = Vec::new();
    for ev in events {
        if let SessionEventPayload::InboxSpliced { inserted, .. } = &ev.payload {
            for item in inserted {
                for block in &item.content {
                    if let ContentBlock::Text { text } = block {
                        out.push(text.clone());
                    }
                }
            }
        }
    }
    out
}

pub(super) async fn wait_for_inbox_seqs(slot: &SessionSlot, seqs: &[u64]) {
    let dl = tokio::time::Instant::now() + Duration::from_secs(5);
    while !seqs.iter().all(|&s| slot.inbox.contains_seq(s)) {
        assert!(
            tokio::time::Instant::now() < dl,
            "timed out waiting for inbox seqs {seqs:?}"
        );
        tokio::task::yield_now().await;
    }
}

pub(super) async fn wait_for_lock_waiters(slot: &SessionSlot, min_strong: usize) {
    let dl = tokio::time::Instant::now() + Duration::from_secs(5);
    while Arc::strong_count(&slot.lock) < min_strong {
        assert!(
            tokio::time::Instant::now() < dl,
            "timed out waiting for lock waiter strong_count >= {min_strong} (got {})",
            Arc::strong_count(&slot.lock)
        );
        tokio::task::yield_now().await;
    }
    for _ in 0..3 {
        tokio::task::yield_now().await;
    }
}

pub(super) async fn wait_for_pending_approval(rt: &HarnessRuntime, sid: &str) -> PendingApproval {
    let mut rx = rt.approvals().subscribe_waiter_events();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let _ = *rx.borrow_and_update();
            if let Some(item) = rt.list_pending_approvals(sid).into_iter().next() {
                return item;
            }
            rx.changed().await.expect("approval waiter watch closed");
        }
    })
    .await
    .expect("timed out waiting for pending approval")
}

pub(super) async fn assert_evicts_to_zero(rt: &HarnessRuntime, ctx: &str) {
    let dl = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        rt.evict_idle_slots().await;
        if rt.cached_slot_count().await == 0 {
            return;
        }
        assert!(
            tokio::time::Instant::now() < dl,
            "{ctx}: slot failed to evict to 0 (count={})",
            rt.cached_slot_count().await
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
