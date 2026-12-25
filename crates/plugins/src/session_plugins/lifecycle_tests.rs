use super::*;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{JsExecOutcome, JsExecRequest, JsToolInvoker, RuntimeResult};
use std::sync::{mpsc, Mutex};
use tokio::sync::oneshot;

const AGENT: &str = "agistack.agent-runtime";
const PLUGIN: &str = "demo.calc";

struct Fixture {
    dir: tempfile::TempDir,
    manager: Arc<SessionDynamicPluginManager>,
    kernel: HostKernel,
    ptc: Arc<dyn WasmJsExecutorPort>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            manager: Arc::new(SessionDynamicPluginManager::new(dir.path())),
            dir,
            kernel: HostKernel::new("desktop"),
            ptc: Arc::new(WasmtimePtcRuntime::new()),
        }
    }

    async fn propose(&self, tenant: &str, session: &str, rev: &str, tools: &[&str]) {
        let input = serde_json::from_value(json!({
            "session_id": session, "plugin_id": PLUGIN, "rev": rev, "title": "Test",
            "tools": tools.iter().map(|name| json!({"name":name,"read_only":true})).collect::<Vec<_>>(),
            "backend_js": format!("function handleTool() {{ return '{tenant}:{session}:{rev}'; }}")
        })).unwrap();
        self.manager
            .propose(&self.kernel, tenant, input)
            .await
            .unwrap();
    }

    async fn approve(
        &self,
        tenant: &str,
        session: &str,
        rev: &str,
    ) -> Result<SessionPluginView, String> {
        self.manager
            .approve(&self.kernel, &self.ptc, tenant, session, PLUGIN, rev)
            .await
    }

    async fn call(&self, tenant: &str, session: &str) -> String {
        let mut caller = PrincipalContext::system();
        caller.tenant_id = tenant.into();
        let value = self
            .kernel
            .events()
            .request_in(
                &ScopePath::for_session(tenant, session),
                EventEnvelope::new("tools.invoke.calc", AGENT, &caller, json!({"arguments":{}})),
            )
            .await
            .unwrap();
        value["output"].as_str().unwrap().to_string()
    }
}

#[tokio::test]
async fn mounting_and_disposing_never_touch_shared_session_paths() {
    let f = Fixture::new();
    let existing = f
        .dir
        .path()
        .join("session-plugins")
        .join("same")
        .join(PLUGIN)
        .join("v1");
    std::fs::create_dir_all(&existing).unwrap();
    let sentinel = existing.join("entry.mjs");
    std::fs::write(&sentinel, "unrelated").unwrap();

    for (tenant, session) in [("a", "same"), ("b", "same"), ("a", "x:y"), ("a", "x_y")] {
        f.propose(tenant, session, "v1", &["calc"]).await;
        f.approve(tenant, session, "v1").await.unwrap();
    }
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "unrelated");
    for session in ["same", "x:y"] {
        assert_eq!(f.manager.dispose_session(&f.kernel, "a", session).await, 1);
    }
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "unrelated");
    assert!(f.call("b", "same").await.contains("b:same:v1"));
    assert!(f.call("a", "x_y").await.contains("a:x_y:v1"));
}

#[tokio::test]
async fn failed_registration_keeps_original_handlers_and_rolls_back_partial_mount() {
    let f = Fixture::new();
    let scope = ScopePath::for_session("a", "s");
    f.propose("a", "s", "v1", &["calc"]).await;
    f.approve("a", "s", "v1").await.unwrap();
    let occupied = EffectStack::new();
    f.kernel
        .events()
        .handle_in(
            &scope,
            "other",
            "tools.invoke.taken",
            Arc::new(|_| Box::pin(async { Ok(json!({})) })),
            &occupied,
        )
        .unwrap();
    f.propose("a", "s", "v2", &["calc", "extra", "taken"]).await;
    assert!(f.approve("a", "s", "v2").await.is_err());
    let views = f.manager.list("a", "s");
    assert_eq!(views[0].status, SessionPluginStatus::Mounted);
    assert_eq!(views[1].status, SessionPluginStatus::PendingApproval);
    assert!(!f
        .kernel
        .events()
        .has_handler_in(&scope, "tools.invoke.extra"));
    assert!(f.call("a", "s").await.contains("a:s:v1"));

    occupied.dispose().await;
    f.approve("a", "s", "v2").await.unwrap();
    assert!(f.call("a", "s").await.contains("a:s:v2"));
    f.manager.dispose_session(&f.kernel, "a", "s").await;
    assert!(!f
        .kernel
        .events()
        .has_interceptors_in(&scope, TOPIC_TOOLS_CATALOG));
    assert!(!f
        .kernel
        .events()
        .has_handler_in(&scope, "tools.invoke.calc"));
}

#[tokio::test]
async fn session_html_cannot_impersonate_a_sidebar_package() {
    let f = Fixture::new();
    for slot in [
        "workspace.rightbar",
        "workspace.bottom",
        "rightbar.tab.title",
        "rightbar.tab.body",
        "rightbar.guide",
    ] {
        let input = serde_json::from_value(json!({
            "session_id":"s", "plugin_id":PLUGIN, "rev":"v1", "title":"Panel",
            "ui_slot":{"slot":slot,"entry_id":"panel","html":"Panel","match_key":"other:panel"}
        }))
        .unwrap();
        let error = f.manager.propose(&f.kernel, "a", input).await.unwrap_err();
        assert!(error.contains("sidebar"));
    }
}

#[tokio::test]
async fn ui_only_approval_needs_no_registry_transaction_and_cannot_retire_another_stack() {
    let f = Fixture::new();
    let input = serde_json::from_value(json!({
        "session_id":"s", "plugin_id":PLUGIN, "rev":"v1", "title":"Panel",
        "ui_slot":{"slot":"conversation.composer","entry_id":"panel","html":"Panel"}
    }))
    .unwrap();
    f.manager.propose(&f.kernel, "a", input).await.unwrap();
    let effects = EffectStack::new();
    f.kernel
        .events()
        .handle(
            "other",
            "test.other",
            Arc::new(|_| Box::pin(async { Ok(json!(true)) })),
            &effects,
        )
        .unwrap();
    let batch = f.kernel.defer_lifecycle(std::iter::empty()).unwrap();
    assert!(batch.retire_registrations(&effects).is_err());
    assert_eq!(
        f.approve("a", "s", "v1").await.unwrap().status,
        SessionPluginStatus::Mounted
    );
    batch.rollback().await;
    assert!(f.kernel.events().has_handler("test.other"));
    effects.dispose().await;
}

#[tokio::test]
async fn invalid_source_never_supersedes_a_working_revision() {
    let f = Fixture::new();
    f.propose("a", "s", "v1", &["calc"]).await;
    f.approve("a", "s", "v1").await.unwrap();
    let input = serde_json::from_value(json!({
        "session_id":"s", "plugin_id":PLUGIN, "rev":"v2", "title":"Broken",
        "backend_js":"function handleTool( {"
    }))
    .unwrap();
    f.manager.propose(&f.kernel, "a", input).await.unwrap();
    assert!(f.approve("a", "s", "v2").await.is_err());
    assert!(f.call("a", "s").await.contains("a:s:v1"));
}

#[tokio::test]
async fn deletion_requires_the_session_publisher_and_matching_tenant() {
    let f = Fixture::new();
    for tenant in ["a", "b"] {
        f.propose(tenant, "s", "v1", &["calc"]).await;
    }
    for (publisher, tenant, payload_tenant) in
        [("other", "a", "a"), (AGENT, "b", "a"), (AGENT, "a", "a")]
    {
        let mut caller = PrincipalContext::system();
        caller.tenant_id = tenant.into();
        f.kernel
            .events()
            .publish(EventEnvelope::new(
                "agent.session.deleted",
                publisher,
                &caller,
                json!({"tenant_id":payload_tenant,"session_id":"s"}),
            ))
            .await;
        assert_eq!(
            f.manager.list("a", "s").is_empty(),
            publisher == AGENT && tenant == "a"
        );
        assert_eq!(f.manager.list("b", "s").len(), 1);
    }
}

// Hold validation open so a competing decision can finish before activation.
struct PausedValidator {
    ready: Mutex<Option<oneshot::Sender<()>>>,
    resume: Mutex<mpsc::Receiver<()>>,
}

#[async_trait::async_trait]
impl WasmJsExecutorPort for PausedValidator {
    async fn execute(
        &self,
        _: &JsExecRequest,
        _: &dyn JsToolInvoker,
    ) -> RuntimeResult<JsExecOutcome> {
        unreachable!()
    }

    fn validate_js_syntax(&self, _: &str) -> RuntimeResult<()> {
        self.ready.lock().unwrap().take().unwrap().send(()).unwrap();
        self.resume
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        Ok(())
    }
}

#[tokio::test]
async fn competing_decisions_or_session_recreation_invalidate_an_inflight_approval() {
    use SessionPluginStatus::{Denied, Mounted, PendingApproval};
    // Pre-compile the process-wide Wasmtime QuickJS `OnceLock` module before
    // opening `PausedValidator`'s 5s wait barrier so cold Cranelift compilation
    // in an isolated test process does not race with the synchronization window.
    tokio::task::spawn_blocking(|| {
        WasmtimePtcRuntime::new().validate_js_syntax("function handleTool() {}")
    })
    .await
    .unwrap()
    .unwrap();
    for expected in [PendingApproval, Denied, Mounted] {
        let f = Fixture::new();
        f.propose("a", "s", "v1", &["calc"]).await;
        let (started, ready) = oneshot::channel();
        let (resume, receive) = mpsc::channel();
        let validator: Arc<dyn WasmJsExecutorPort> = Arc::new(PausedValidator {
            ready: Mutex::new(Some(started)),
            resume: Mutex::new(receive),
        });
        let manager = f.manager.clone();
        let kernel = f.kernel.clone();
        let mut approval = tokio::spawn(async move {
            manager
                .approve(&kernel, &validator, "a", "s", PLUGIN, "v1")
                .await
        });
        tokio::select! {
            result = &mut approval => panic!("approval completed before validation: {result:?}"),
            result = ready => result.unwrap(),
        }
        if expected == PendingApproval {
            f.manager.dispose_session(&f.kernel, "a", "s").await;
            f.propose("a", "s", "v1", &["calc"]).await;
        } else if expected == Denied {
            f.manager
                .deny(&f.kernel, "a", "s", PLUGIN, "v1", None)
                .await
                .unwrap();
        } else {
            f.approve("a", "s", "v1").await.unwrap();
        }
        resume.send(()).unwrap();
        assert!(approval.await.unwrap().is_err());
        assert_eq!(f.manager.list("a", "s")[0].status, expected);
        assert_eq!(
            f.kernel
                .events()
                .has_handler_in(&ScopePath::for_session("a", "s"), "tools.invoke.calc"),
            expected == Mounted
        );
    }
}
