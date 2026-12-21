//! Targeted host EventBus tests verifying `TOPIC_AGENT_SUBAGENT_{LIST,WAIT,CANCEL}`
//! tenant fencing across direct cross-tenant access AND deterministic delete +
//! same-ID reclaim TOCTOU windows between `authorize_existing_session` and
//! `HarnessRuntime` subagent calls (`G6-FIX-2`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, SessionEventEnvelope,
    SessionHeader, SessionMetaUpdate, SessionPersistencePort, StopReason,
};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_SUBAGENT_CANCEL, TOPIC_AGENT_SUBAGENT_LIST, TOPIC_AGENT_SUBAGENT_SPAWN,
    TOPIC_AGENT_SUBAGENT_WAIT,
};
use agistack_harness::{HarnessConfig, HarnessRuntime};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{EventEnvelope, HostKernel, PrincipalContext, RuntimeError};
use agistack_storage_sqlite::SqliteStore;
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::{oneshot, watch, Notify};

use crate::plugins::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID};
use crate::plugins::test_support::TestLlmCapabilityFactory;
use agistack_llm_router::LLM_PLUGIN_ID;

struct SqliteReadBarrier {
    inner: Arc<dyn SessionPersistencePort>,
    target: String,
    pause_after: AtomicUsize,
    paused_tx: watch::Sender<usize>,
    waiters: StdMutex<VecDeque<oneshot::Sender<()>>>,
}

impl SqliteReadBarrier {
    fn new(inner: Arc<dyn SessionPersistencePort>, target: &str) -> Self {
        Self {
            inner,
            target: target.into(),
            pause_after: AtomicUsize::new(0),
            paused_tx: watch::channel(0).0,
            waiters: StdMutex::new(VecDeque::new()),
        }
    }

    fn take(c: &AtomicUsize) -> bool {
        c.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
            .is_ok()
    }

    async fn wait_paused(&self, expected: usize) {
        let mut rx = self.paused_tx.subscribe();
        tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|&v| v >= expected))
            .await
            .expect("barrier wait timed out")
            .expect("watch closed");
    }

    fn release_all(&self) {
        let drained: Vec<_> = self.waiters.lock().unwrap().drain(..).collect();
        for tx in drained {
            let _ = tx.send(());
        }
    }
}

#[async_trait]
impl SessionPersistencePort for SqliteReadBarrier {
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
        let res = self.inner.read_header(s).await;
        if s == self.target && Self::take(&self.pause_after) {
            let (tx, rx) = oneshot::channel();
            self.waiters.lock().unwrap().push_back(tx);
            self.paused_tx.send_modify(|n| *n += 1);
            let _ = rx.await;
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

struct GatedHostModel {
    entered: watch::Sender<usize>,
    release: watch::Sender<u64>,
    cancelled: AtomicBool,
}

impl GatedHostModel {
    fn new() -> Self {
        Self {
            entered: watch::channel(0).0,
            release: watch::channel(0).0,
            cancelled: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl SurfaceModelPort for GatedHostModel {
    async fn generate_step(
        &self,
        _h: &EpochHeader,
        _m: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text { text: "ok".into() }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }

    async fn stream_step(
        &self,
        req: &ModelStepRequest<'_>,
        _on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        let is_secret = req.messages.iter().any(|m| {
            m.content
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { text } if text.contains("PROMPT_B_HOST")))
        });
        if is_secret {
            let (gen, mut rx) = (*self.release.borrow(), self.release.subscribe());
            let notify = Arc::new(Notify::new());
            let _g = cancel.map(|c| {
                let n = Arc::clone(&notify);
                c.on_cancel_guard(move || n.notify_one())
            });
            self.entered.send_modify(|n| *n += 1);
            if cancel.is_some_and(LoopCancellation::is_cancelled) {
                self.cancelled.store(true, Ordering::SeqCst);
                return Err(CoreError::Cancelled("host sub-B cancelled".into()));
            }
            tokio::select! {
                biased;
                _ = notify.notified() => {
                    self.cancelled.store(true, Ordering::SeqCst);
                    return Err(CoreError::Cancelled("host sub-B cancelled".into()));
                }
                _ = rx.wait_for(|&v| v > gen) => {}
            }
            return Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "TENANT_B_HOST_SECRET".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            });
        }
        self.generate_step(req.header, req.messages).await
    }
}

fn principal(kernel: &HostKernel, tenant: &str) -> PrincipalContext {
    PrincipalContext {
        tenant_id: tenant.to_string(),
        user_id: format!("usr-{tenant}"),
        email: format!("member@{}.test", tenant.trim()),
        role: "member".into(),
        permissions: kernel
            .permissions()
            .effective_permissions_for_role("member"),
        auth_method: "jwt".into(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn topic_agent_subagent_list_wait_cancel_fenced_across_reclaim_toctou() {
    let tmp = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(&tmp.path().join("host_subagent_fence.db")).unwrap();
    let sid = "s-host-subagent-toctou";
    let barrier = Arc::new(SqliteReadBarrier::new(
        Arc::new(sqlite.sessions()) as Arc<dyn SessionPersistencePort>,
        sid,
    ));
    let model = Arc::new(GatedHostModel::new());
    let kernel = HostKernel::new("cloud");
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::clone(&barrier) as Arc<dyn SessionPersistencePort>,
        Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();

    let mgr = PluginManager::new(
        "cloud",
        tmp.path(),
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    mgr.register_native_plugin(TestLlmCapabilityFactory::passthrough());
    mgr.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        Arc::clone(&harness),
        "workspace_write".into(),
    )));
    mgr.bootstrap_all(&[
        LLM_PLUGIN_ID.to_string(),
        AGENT_RUNTIME_PLUGIN_ID.to_string(),
    ])
    .await;

    // Seed sid for tenant-a, then park 3 concurrent tenant-a EventBus handlers
    // (LIST, WAIT, CANCEL) right AFTER authorize_existing_session reads tenant-a's header!
    assert!(harness
        .create_session_header_if_absent_for_tenant(sid, "tenant-a", None, None, None)
        .await
        .unwrap());
    // Login alone does not authorize the team's read-only status check.
    let mut no_read = principal(&kernel, "tenant-a");
    no_read.role = "unassigned".into();
    no_read.permissions.clear();
    let denied = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_SUBAGENT_LIST,
            "agistack.subagent-team",
            &no_read,
            json!({ "session_id": sid }),
        ))
        .await;
    assert!(matches!(
        denied,
        Err(RuntimeError::PermissionDenied { ref capability, .. })
            if capability == "agistack.agent-runtime:read"
    ));
    barrier.pause_after.store(3, Ordering::SeqCst);

    let p_a = principal(&kernel, "tenant-a");
    let p_b = principal(&kernel, "tenant-b");
    let p_b_padded = principal(&kernel, " tenant-b ");

    let k1 = kernel.clone();
    let pa1 = p_a.clone();
    let list_a = tokio::spawn(async move {
        k1.events()
            .request(EventEnvelope::new(
                TOPIC_AGENT_SUBAGENT_LIST,
                "agistack.subagent-team",
                &pa1,
                json!({ "session_id": sid }),
            ))
            .await
    });
    let k2 = kernel.clone();
    let pa2 = p_a.clone();
    let wait_a = tokio::spawn(async move {
        k2.events()
            .request(EventEnvelope::new(
                TOPIC_AGENT_SUBAGENT_WAIT,
                "agistack.subagent-team",
                &pa2,
                json!({ "session_id": sid, "target": "lead/worker" }),
            ))
            .await
    });
    let k3 = kernel.clone();
    let pa3 = p_a.clone();
    let cancel_a = tokio::spawn(async move {
        k3.events()
            .request(EventEnvelope::new(
                TOPIC_AGENT_SUBAGENT_CANCEL,
                "agistack.subagent-team",
                &pa3,
                json!({ "session_id": sid, "target": "lead/worker" }),
            ))
            .await
    });
    barrier.wait_paused(3).await;

    // Delete tenant-a's session and reclaim same sid as tenant-b, spawning active "lead/worker".
    assert!(harness
        .delete_session_for_tenant(sid, "tenant-a")
        .await
        .unwrap());
    assert!(harness
        .create_session_header_if_absent_for_tenant(sid, "tenant-b", None, None, None)
        .await
        .unwrap());

    let spawn_b = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_SUBAGENT_SPAWN,
            "agistack.subagent-team",
            &p_b,
            json!({
                "parent_session_id": sid,
                "prompt": "PROMPT_B_HOST",
                "role": "worker",
                "mode": "spawn",
                "wait": false,
            }),
        ))
        .await
        .expect("tenant-b spawn over EventBus must succeed");
    assert_eq!(
        spawn_b.get("path").and_then(Value::as_str),
        Some("lead/worker")
    );

    let mut entered_rx = model.entered.subscribe();
    tokio::time::timeout(Duration::from_secs(5), entered_rx.wait_for(|&v| v >= 1))
        .await
        .expect("sub-B entered timed out")
        .unwrap();

    // Release all 3 stale tenant-a EventBus handlers after reclaim!
    barrier.release_all();

    let list_res = list_a.await.unwrap().expect("list returns empty array");
    assert_eq!(
        list_res
            .get("subagents")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "stale tenant-a TOPIC_AGENT_SUBAGENT_LIST must NOT leak tenant-b subagents: {list_res}"
    );

    let wait_err = wait_a
        .await
        .unwrap()
        .expect_err("stale tenant-a TOPIC_AGENT_SUBAGENT_WAIT must fail with PermissionDenied");
    assert!(
        matches!(wait_err, RuntimeError::PermissionDenied { .. }),
        "expected PermissionDenied for stale wait, got: {wait_err:?}"
    );

    let cancel_err = cancel_a
        .await
        .unwrap()
        .expect_err("stale tenant-a TOPIC_AGENT_SUBAGENT_CANCEL must fail with PermissionDenied");
    assert!(
        matches!(cancel_err, RuntimeError::PermissionDenied { .. }),
        "expected PermissionDenied for stale cancel, got: {cancel_err:?}"
    );
    assert!(
        !model.cancelled.load(Ordering::SeqCst),
        "stale tenant-a cancel must NEVER cancel tenant-b's active subagent"
    );

    // Legitimate tenant-b (whitespace-padded) succeeds on LIST and WAIT, and receives secret.
    let list_b = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_SUBAGENT_LIST,
            "agistack.subagent-team",
            &p_b_padded,
            json!({ "session_id": sid }),
        ))
        .await
        .unwrap();
    assert_eq!(
        list_b
            .get("subagents")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );

    model.release.send_modify(|g| *g += 1);
    let wait_b = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_SUBAGENT_WAIT,
            "agistack.subagent-team",
            &p_b_padded,
            json!({ "session_id": sid, "target": "lead/worker" }),
        ))
        .await
        .unwrap();
    assert_eq!(
        wait_b.get("summary").and_then(Value::as_str),
        Some("TENANT_B_HOST_SECRET")
    );
}
