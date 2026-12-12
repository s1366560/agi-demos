//! Iteration 8 deterministic multi-threaded regression suite (`worker_threads = 4`):
//! 1. `G7-FIX-1` (`R2-G7 #1` + `AV7-NEW-1A`): Tenant-fenced `cancel_single_session_slot_for_tenant`
//!    protects reclaimed child turns & inline HITL approval waiters.
//! 2. `G7-FIX-1` (`AV7-NEW-1B/1C/1E`): `SubagentMode::External` child IDs stay out of
//!    `session_to_root`, never hijack/leak/cancel colliding sessions, and survive colliding deletes.
//! 3. `G7-FIX-2` (`AV7-NEW-2`): Deleting a depth-1 child parent mid-grandchild-spawn fails fast
//!    for both `External` (`provider_calls == 0`) and `Spawn` (zero orphan child session header).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{
    LoopCancellation, LoopTurnResult, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, SessionEventEnvelope,
    SessionHeader, SessionMetaUpdate, SessionPersistencePort, StopReason, ToolCallSpec,
    TurnEndReason,
};
use agistack_core::agent::subagent::{SubagentCapabilities, SubagentMode, SubagentProvider};
use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde_json::json;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::tests_m2c_iter5_support::{
    assert_evicts_to_zero, mk_reclaim_cfg, wait_for_pending_approval,
};
use crate::guards::PermissionPreset;
use crate::runtime::approval_broker::ApprovalDecision;
use crate::session_actor::HarnessRuntime;
use crate::subagent_tools::{SubagentSpawnOutcome, SubagentSpawnRequest};

struct BarrierStore {
    inner: InMemorySessionPersistence,
    target: StdMutex<String>,
    pause_on_nth: AtomicUsize,
    paused: watch::Sender<usize>,
    release: watch::Sender<u64>,
}

#[async_trait]
impl SessionPersistencePort for BarrierStore {
    async fn append_events(&self, s: &str, e: &[SessionEventEnvelope]) -> CoreResult<()> {
        self.inner.append_events(s, e).await
    }
    async fn append_events_for_tenant(
        &self,
        s: &str,
        t: &str,
        e: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        self.inner.append_events_for_tenant(s, t, e).await
    }
    async fn load_events(&self, s: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        self.inner.load_events(s).await
    }
    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        self.inner.list_session_ids().await
    }
    async fn write_header(&self, h: &SessionHeader) -> CoreResult<()> {
        self.inner.write_header(h).await
    }
    async fn create_header_if_absent(&self, h: &SessionHeader) -> CoreResult<bool> {
        self.inner.create_header_if_absent(h).await
    }
    async fn read_header(&self, s: &str) -> CoreResult<Option<SessionHeader>> {
        let hit = self.target.lock().unwrap().as_str() == s;
        let res = self.inner.read_header(s).await;
        if hit
            && self
                .pause_on_nth
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
                == Ok(1)
        {
            let (gen, mut rx) = (*self.release.borrow(), self.release.subscribe());
            self.paused.send_modify(|n| *n += 1);
            let _ = rx.wait_for(|&v| v > gen).await;
        }
        res
    }
    async fn update_session_meta(
        &self,
        s: &str,
        u: &SessionMetaUpdate,
        ms: u64,
    ) -> CoreResult<bool> {
        self.inner.update_session_meta(s, u, ms).await
    }
    async fn delete_session(&self, s: &str) -> CoreResult<bool> {
        self.inner.delete_session(s).await
    }
    async fn delete_session_for_tenant(&self, s: &str, e: &str) -> CoreResult<bool> {
        self.inner.delete_session_for_tenant(s, e).await
    }
}

async fn await_cancel(cancel: Option<&LoopCancellation>) {
    let tok = CancellationToken::new();
    let _g = cancel.map(|c| {
        let t = tok.clone();
        c.on_cancel_guard(move || t.cancel())
    });
    if !tok.is_cancelled() {
        tok.cancelled().await;
    }
}

async fn wait_n(tx: &watch::Sender<usize>, n: usize, label: &str) {
    let mut rx = tx.subscribe();
    tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|&v| v >= n))
        .await
        .unwrap_or_else(|_| panic!("{label} timed out"))
        .expect("watch closed");
}

fn step_out(text: Option<&str>, tool_calls: Vec<ToolCallSpec>) -> ModelStepOutput {
    let stop = if tool_calls.is_empty() {
        StopReason::EndTurn
    } else {
        StopReason::ToolUse
    };
    ModelStepOutput {
        content: text
            .map(|t| vec![ContentBlock::Text { text: t.into() }])
            .unwrap_or_default(),
        tool_calls,
        stream: vec![],
        usage: None,
        stop_reason: Some(stop),
        resolved_route: None,
    }
}

fn mk_rt(
    store: Arc<dyn SessionPersistencePort>,
    model: Arc<Iter8Model>,
    hitl: bool,
) -> Arc<HarnessRuntime> {
    let mut cfg = mk_reclaim_cfg();
    if hitl {
        cfg.default_permission_preset = PermissionPreset::WorkspaceWrite;
    }
    let mut rt = HarnessRuntime::new(cfg, store, model as Arc<dyn SurfaceModelPort>);
    if hitl {
        rt = rt.with_tool_provider(Arc::new(ElevatedHost));
    }
    rt.into_arc()
}

async fn mk_hdr(rt: &HarnessRuntime, sid: &str, t: &str) {
    let ok = rt
        .create_session_header_if_absent_for_tenant(sid, t, None, None, None)
        .await;
    assert!(ok.unwrap());
}

fn req(sid: &str, p: &str, wait: bool, ext: Option<&str>) -> SubagentSpawnRequest {
    let mut r = SubagentSpawnRequest::simple(sid, p, None, 1);
    r.wait = wait;
    if let Some(b) = ext {
        r.mode = SubagentMode::External;
        r.external_backend = Some(b.into());
    }
    r
}

async fn spawn_ok(
    rt: &Arc<HarnessRuntime>,
    r: SubagentSpawnRequest,
    t: &str,
) -> SubagentSpawnOutcome {
    rt.spawn_subagent_managed(r, Some(t))
        .await
        .expect("spawn ok")
}

fn spawn_b_turn(
    rt: &Arc<HarnessRuntime>,
    sid: &str,
    p: &'static str,
) -> tokio::task::JoinHandle<CoreResult<LoopTurnResult>> {
    let (rt_c, sid_c) = (Arc::clone(rt), sid.to_string());
    tokio::spawn(async move {
        rt_c.send_message_with_attachments_for_tenant(&sid_c, "tenant-b", p, None, &[])
            .await
    })
}

async fn join_ok<T>(h: tokio::task::JoinHandle<CoreResult<T>>) -> T {
    tokio::time::timeout(Duration::from_secs(5), h)
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

async fn reclaim_child(rt: &Arc<HarnessRuntime>, root: &str) -> String {
    mk_hdr(rt, root, "tenant-a").await;
    let cid = spawn_ok(rt, req(root, "A", true, None), "tenant-a")
        .await
        .child_session_id;
    assert!(rt
        .delete_session_for_tenant(&cid, "tenant-a")
        .await
        .unwrap());
    mk_hdr(rt, &cid, "tenant-b").await;
    cid
}

async fn attack_root(rt: &HarnessRuntime, root: &str, target: &str, cid: &str) {
    let ids = rt
        .cancel_subagent_for_tenant(root, target, Some("tenant-a"))
        .await
        .unwrap();
    assert_eq!(ids, vec![cid.to_string()]);
    let _ = rt.cancel_session_for_tenant(root, "tenant-a").await;
    assert!(rt
        .delete_session_for_tenant(root, "tenant-a")
        .await
        .unwrap());
}

struct ElevatedHost;
#[async_trait]
impl ToolHost for ElevatedHost {
    fn list_tools(&self) -> Vec<String> {
        vec!["bash".into()]
    }
    fn tool_definition(&self, n: &str) -> Option<ToolDefinition> {
        (n == "bash").then(|| ToolDefinition::new("bash", "elevated", json!({})))
    }
    fn tool_risk(&self, _: &str) -> ToolRiskMetadata {
        ToolRiskMetadata::elevated()
    }
    async fn call(&self, _: &str, _: &str) -> CoreResult<String> {
        Ok("bash_ok".into())
    }
}

struct Iter8Model {
    entered: watch::Sender<usize>,
    release: watch::Sender<u64>,
    cancelled: AtomicBool,
}
impl Iter8Model {
    fn new() -> Self {
        Self {
            entered: watch::channel(0).0,
            release: watch::channel(0).0,
            cancelled: AtomicBool::new(false),
        }
    }
    fn has(msgs: &[DerivedModelMessage], s: &str) -> bool {
        msgs.iter().any(|m| {
            m.content
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { text } if text.contains(s)))
        })
    }
}
#[async_trait]
impl SurfaceModelPort for Iter8Model {
    async fn generate_step(
        &self,
        _: &EpochHeader,
        _: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        Ok(step_out(Some("ok"), vec![]))
    }
    async fn stream_step(
        &self,
        req: &ModelStepRequest<'_>,
        _: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        if Self::has(req.messages, "TENANT_B_HITL") {
            let ran = req
                .messages
                .iter()
                .any(|m| m.call_id.as_deref() == Some("hitl-c1"));
            return Ok(if !ran {
                step_out(
                    None,
                    vec![ToolCallSpec {
                        call_id: "hitl-c1".into(),
                        name: "bash".into(),
                        raw_arguments: r#"{"command":"ok"}"#.into(),
                    }],
                )
            } else {
                step_out(Some("TENANT_B_HITL_OK"), vec![])
            });
        }
        if Self::has(req.messages, "TENANT_B_BLOCK") {
            let (gen, mut rx) = (*self.release.borrow(), self.release.subscribe());
            self.entered.send_modify(|n| *n += 1);
            tokio::select! {
                biased;
                _ = await_cancel(cancel) => {
                    self.cancelled.store(true, Ordering::SeqCst);
                    return Err(CoreError::Cancelled("aborted".into()));
                }
                _ = rx.wait_for(|&v| v > gen) => return Ok(step_out(Some("TENANT_B_TURN_OK"), vec![])),
            }
        }
        Ok(step_out(Some("settled-ok"), vec![]))
    }
}

struct GatedExt {
    name: &'static str,
    calls: AtomicUsize,
    entered: watch::Sender<usize>,
    release: watch::Sender<u64>,
    output: &'static str,
}
impl GatedExt {
    fn new(name: &'static str, output: &'static str) -> Self {
        Self {
            name,
            calls: AtomicUsize::new(0),
            entered: watch::channel(0).0,
            release: watch::channel(0).0,
            output,
        }
    }
}
#[async_trait]
impl SubagentProvider for GatedExt {
    fn provider_name(&self) -> &str {
        self.name
    }
    async fn run_external(
        &self,
        _: &str,
        _: &[ContentBlock],
        _: &SubagentCapabilities,
    ) -> CoreResult<(String, String)> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok((self.output.into(), "completed".into()))
    }
    async fn run_external_cancellable(
        &self,
        _: &str,
        _: &[ContentBlock],
        _: &SubagentCapabilities,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<(String, String)> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (gen, mut rx) = (*self.release.borrow(), self.release.subscribe());
        self.entered.send_modify(|n| *n += 1);
        tokio::select! {
            biased;
            _ = await_cancel(cancel) => Err(CoreError::Cancelled("ext cancelled".into())),
            _ = rx.wait_for(|&v| v > gen) => Ok((self.output.into(), "completed".into())),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn av7_new_1a_settled_child_reclaimed_cancel_never_kills_other_tenant() {
    for round in 0..5usize {
        let model = Arc::new(Iter8Model::new());
        let rt = mk_rt(
            Arc::new(InMemorySessionPersistence::new()),
            Arc::clone(&model),
            true,
        );

        let r1 = format!("s-i8-1a-turn-{round}");
        let c1 = reclaim_child(&rt, &r1).await;
        let turn_b = spawn_b_turn(&rt, &c1, "TENANT_B_BLOCK");
        wait_n(&model.entered, 1, "turn_b entered").await;
        attack_root(&rt, &r1, "lead/worker", &c1).await;
        assert!(
            !rt.cancel_single_session_slot_for_tenant(&c1, Some("tenant-a"))
                .await
        );
        assert!(!model.cancelled.load(Ordering::SeqCst));
        model.release.send_modify(|g| *g += 1);
        let res = join_ok(turn_b).await;
        assert_eq!(
            (res.reason, res.final_text.as_deref()),
            (TurnEndReason::Completed, Some("TENANT_B_TURN_OK"))
        );

        let r2 = format!("s-i8-1a-hitl-{round}");
        let c2 = reclaim_child(&rt, &r2).await;
        let hitl_turn = spawn_b_turn(&rt, &c2, "TENANT_B_HITL");
        assert_eq!(wait_for_pending_approval(&rt, &c2).await.call_id, "hitl-c1");
        attack_root(&rt, &r2, "lead/worker", &c2).await;
        assert!(
            !rt.cancel_single_session_slot_for_tenant(&c2, Some("tenant-a"))
                .await
        );
        assert_eq!(rt.list_pending_approvals(&c2).len(), 1);
        let _ = rt
            .resolve_approval_for_tenant(&c2, "tenant-b", "hitl-c1", ApprovalDecision::ApproveOnce)
            .await
            .unwrap();
        let hres = join_ok(hitl_turn).await;
        assert_eq!(
            (hres.reason, hres.final_text.as_deref()),
            (TurnEndReason::Completed, Some("TENANT_B_HITL_OK"))
        );
        assert_evicts_to_zero(&rt, "av7_new_1a").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn av7_new_1b_1c_1e_external_subagent_isolated_from_colliding_tenant_session() {
    for round in 0..5usize {
        let model = Arc::new(Iter8Model::new());
        let rt = mk_rt(
            Arc::new(InMemorySessionPersistence::new()),
            Arc::clone(&model),
            false,
        );
        let prov = Arc::new(GatedExt::new("ext-iso", "TENANT_A_EXT_OK"));
        rt.register_subagent_provider(Arc::clone(&prov) as Arc<dyn SubagentProvider>);

        let root_a = format!("s-i8-SECRET-TENANT-A-ROOT-{round}");
        mk_hdr(&rt, &root_a, "tenant-a").await;
        let ext_a = spawn_ok(&rt, req(&root_a, "E1", false, Some("ext-iso")), "tenant-a").await;
        wait_n(&prov.entered, 1, "ext_a entered").await;
        let cid = ext_a.child_session_id.clone();

        mk_hdr(&rt, &cid, "tenant-b").await;
        let b_child = spawn_ok(&rt, req(&cid, "B", true, None), "tenant-b").await;
        let subs_b = rt.list_subagents_for_tenant(&cid, Some("tenant-b"));
        assert_eq!(subs_b.len(), 1);
        assert_eq!(subs_b[0].child_session_id, b_child.child_session_id);

        let turn_b = spawn_b_turn(&rt, &cid, "TENANT_B_BLOCK");
        wait_n(&model.entered, 1, "turn_b entered").await;
        attack_root(&rt, &root_a, &ext_a.path, &cid).await;
        assert!(!model.cancelled.load(Ordering::SeqCst));
        model.release.send_modify(|g| *g += 1);
        let res_b = join_ok(turn_b).await;
        assert_eq!(
            (res_b.reason, res_b.final_text.as_deref()),
            (TurnEndReason::Completed, Some("TENANT_B_TURN_OK"))
        );

        let root_a2 = format!("s-i8-ext-survive-{round}");
        mk_hdr(&rt, &root_a2, "tenant-a").await;
        let cid2 = spawn_ok(&rt, req(&root_a2, "E2", false, Some("ext-iso")), "tenant-a")
            .await
            .child_session_id;
        wait_n(&prov.entered, 2, "ext_a2 entered").await;
        let (rt_w, r_w, c_w) = (Arc::clone(&rt), root_a2.clone(), cid2.clone());
        let wait_a = tokio::spawn(async move {
            rt_w.wait_subagent_for_tenant(&r_w, &c_w, None, Some("tenant-a"))
                .await
        });
        mk_hdr(&rt, &cid2, "tenant-b").await;
        let _ = spawn_ok(&rt, req(&cid2, "B2", true, None), "tenant-b").await;
        assert!(rt
            .delete_session_for_tenant(&cid2, "tenant-b")
            .await
            .unwrap());
        prov.release.send_modify(|g| *g += 1);
        let settled = join_ok(wait_a).await;
        assert!(!settled.failed && settled.summary == "TENANT_A_EXT_OK");
        assert_evicts_to_zero(&rt, "av7_new_1b_1c_1e").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn av7_new_2_child_parent_deleted_mid_grandchild_spawn_fails_fast_no_orphan() {
    for mode in [SubagentMode::External, SubagentMode::Spawn] {
        for round in 0..5usize {
            let store = Arc::new(BarrierStore {
                inner: InMemorySessionPersistence::new(),
                target: StdMutex::new(String::new()),
                pause_on_nth: AtomicUsize::new(0),
                paused: watch::channel(0).0,
                release: watch::channel(0).0,
            });
            let rt = mk_rt(
                Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
                Arc::new(Iter8Model::new()),
                false,
            );
            let prov = Arc::new(GatedExt::new("ext-gc", "UNREACHABLE"));
            rt.register_subagent_provider(Arc::clone(&prov) as Arc<dyn SubagentProvider>);

            let root = format!("s-i8-gc-{mode:?}-{round}");
            mk_hdr(&rt, &root, "tenant-a").await;
            let c1 = spawn_ok(&rt, req(&root, "C1", true, None), "tenant-a")
                .await
                .child_session_id;
            *store.target.lock().unwrap() = c1.clone();
            store.pause_on_nth.store(3, Ordering::SeqCst);
            let gc_req = req(
                &c1,
                "GC",
                false,
                (mode == SubagentMode::External).then_some("ext-gc"),
            );
            let rt_s = Arc::clone(&rt);
            let spawn_gc =
                tokio::spawn(
                    async move { rt_s.spawn_subagent_managed(gc_req, Some("tenant-a")).await },
                );
            wait_n(&store.paused, 1, "grandchild verify read #3").await;
            assert!(rt.delete_session_for_tenant(&c1, "tenant-a").await.unwrap());
            store.release.send_modify(|g| *g += 1);

            let err = tokio::time::timeout(Duration::from_secs(5), spawn_gc)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert!(err.to_string().contains("was deleted"), "err={err}");
            if mode == SubagentMode::External {
                assert_eq!(prov.calls.load(Ordering::SeqCst), 0);
            } else {
                assert_eq!(store.list_session_ids().await.unwrap(), vec![root.clone()]);
            }
            let subs = rt.list_subagents_for_tenant(&root, Some("tenant-a"));
            assert_eq!(
                (subs.len(), subs[0].child_session_id.as_str()),
                (1, c1.as_str())
            );
            assert_evicts_to_zero(&rt, "av7_new_2").await;
        }
    }
}
