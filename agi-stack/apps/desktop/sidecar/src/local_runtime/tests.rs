use super::*;
use agistack_adapters_mem::ScriptedLlm;
use axum::{body::Body, http::Request};
use tower::ServiceExt;

mod streaming_tests {
    include!("streaming_tests.rs");
}

mod conversation_history_tests {
    include!("conversation_history_tests.rs");
}

#[cfg(feature = "legacy-business")]
mod conversation_llm_route_tests {
    use super::*;
    include!("conversation_llm_route_tests.rs");
}

mod provider_audio_declaration_tests {
    use super::*;
    include!("provider_audio_declaration_tests.rs");
}

mod provider_ark_environment_tests {
    include!("provider_ark_environment_tests.rs");
}

mod provider_audio_failover_tests {
    include!("provider_audio_failover_tests.rs");
}

#[cfg(feature = "legacy-business")]
mod provider_request_timeout_tests {
    use super::*;
    include!("provider_request_timeout_tests.rs");
}

mod run_control_http_tests {
    include!("run_control_http_tests.rs");
}

mod hitl_request_identity_tests {
    include!("hitl_request_identity_tests.rs");
}

mod provider_embedding_declaration_tests {
    use super::*;
    include!("provider_embedding_declaration_tests.rs");
}

#[cfg(feature = "legacy-business")]
mod provider_management_tests {
    use super::*;
    include!("provider_management_tests.rs");
}

mod subagent_runtime_tests {
    use super::*;
    include!("subagent_runtime_tests.rs");
}

mod subagent_control_tests {
    use super::*;
    include!("subagent_control_tests.rs");
}

#[derive(Debug, PartialEq, Eq)]
struct CheckpointOperationCounts {
    loads: u64,
    saves: u64,
    deletes: u64,
}

struct CountingCheckpointStore {
    inner: Arc<dyn CheckpointStore>,
    loads: AtomicU64,
    saves: AtomicU64,
    deletes: AtomicU64,
}

impl CountingCheckpointStore {
    fn new(inner: Arc<dyn CheckpointStore>) -> Self {
        Self {
            inner,
            loads: AtomicU64::new(0),
            saves: AtomicU64::new(0),
            deletes: AtomicU64::new(0),
        }
    }

    fn reset(&self) {
        self.loads.store(0, Ordering::SeqCst);
        self.saves.store(0, Ordering::SeqCst);
        self.deletes.store(0, Ordering::SeqCst);
    }

    fn operation_counts(&self) -> CheckpointOperationCounts {
        CheckpointOperationCounts {
            loads: self.loads.load(Ordering::SeqCst),
            saves: self.saves.load(Ordering::SeqCst),
            deletes: self.deletes.load(Ordering::SeqCst),
        }
    }
}

#[async_trait]
impl CheckpointStore for CountingCheckpointStore {
    async fn save(&self, state: &SessionState) -> CoreResult<()> {
        self.saves.fetch_add(1, Ordering::SeqCst);
        self.inner.save(state).await
    }

    async fn load(&self, session_id: &str) -> CoreResult<Option<SessionState>> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        self.inner.load(session_id).await
    }

    async fn delete(&self, session_id: &str) -> CoreResult<()> {
        self.deletes.fetch_add(1, Ordering::SeqCst);
        self.inner.delete(session_id).await
    }
}

struct UnavailableProviderCredentialStore;

impl ProviderCredentialStore for UnavailableProviderCredentialStore {
    fn save(&self, _account: &str, _value: &str) -> Result<(), ProviderCredentialStoreError> {
        Err(ProviderCredentialStoreError::Unavailable)
    }

    fn load(&self, _account: &str) -> Result<Option<String>, ProviderCredentialStoreError> {
        Err(ProviderCredentialStoreError::Unavailable)
    }

    fn clear(&self, _account: &str) -> Result<(), ProviderCredentialStoreError> {
        Err(ProviderCredentialStoreError::Unavailable)
    }
}

struct WriteOnlyProviderCredentialStore;

impl ProviderCredentialStore for WriteOnlyProviderCredentialStore {
    fn save(&self, _account: &str, _value: &str) -> Result<(), ProviderCredentialStoreError> {
        Ok(())
    }

    fn load(&self, _account: &str) -> Result<Option<String>, ProviderCredentialStoreError> {
        Ok(None)
    }

    fn clear(&self, _account: &str) -> Result<(), ProviderCredentialStoreError> {
        Ok(())
    }
}

struct ScopedEnvironmentVariable {
    name: &'static str,
    previous: Option<std::ffi::OsString>,
}

static PROVIDER_ENVIRONMENT_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl ScopedEnvironmentVariable {
    fn set(name: &'static str, value: &str) -> Self {
        let previous = std::env::var_os(name);
        std::env::set_var(name, value);
        Self { name, previous }
    }
}

impl Drop for ScopedEnvironmentVariable {
    fn drop(&mut self) {
        if let Some(previous) = &self.previous {
            std::env::set_var(self.name, previous);
        } else {
            std::env::remove_var(self.name);
        }
    }
}

fn test_root() -> PathBuf {
    std::env::temp_dir().join(format!("agistack-local-runtime-{}", Uuid::new_v4()))
}

fn run_test_git(root: &FsPath, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("run git test command");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("git output must be UTF-8")
}

pub(super) fn test_state(token: &str) -> Arc<LocalRuntimeState> {
    let state = test_state_without_session(token);
    state
        .session_store
        .seed_test_session(token)
        .expect("authenticated test session");
    state
}

fn test_state_without_session(token: &str) -> Arc<LocalRuntimeState> {
    let root = test_root();
    let tool_host = LocalToolHost::new(&root).expect("tool host");
    let checkpoints = Arc::new(SqliteCheckpointStore::in_memory().expect("checkpoints"));
    let session_store = DesktopSessionStore::in_memory().expect("session store");
    let state = Arc::new(
        LocalRuntimeState::new(
            root,
            tool_host,
            checkpoints,
            token.to_string(),
            session_store,
        )
        .expect("local runtime state"),
    );
    state.mock_llm_enabled.store(1, Ordering::Release);
    state
}

fn test_automation_worker_config() -> automation_worker::AutomationWorkerConfig {
    automation_worker::AutomationWorkerConfig {
        worker_id: format!("test-automation-worker-{}", Uuid::new_v4()),
        batch_size: 2,
        lease_duration: std::time::Duration::from_secs(2),
        heartbeat_interval: std::time::Duration::from_millis(250),
        poll_interval: std::time::Duration::from_millis(10),
        retry_backoff: std::time::Duration::ZERO,
        shutdown_grace: std::time::Duration::from_millis(100),
    }
}

fn test_state_with_counting_checkpoints(
    token: &str,
) -> (Arc<LocalRuntimeState>, Arc<CountingCheckpointStore>) {
    let root = test_root();
    let tool_host = LocalToolHost::new(&root).expect("tool host");
    let inner: Arc<dyn CheckpointStore> =
        Arc::new(SqliteCheckpointStore::in_memory().expect("checkpoints"));
    let checkpoints = Arc::new(CountingCheckpointStore::new(inner));
    let checkpoint_store: Arc<dyn CheckpointStore> = checkpoints.clone();
    let session_store = DesktopSessionStore::in_memory().expect("session store");
    let state = Arc::new(
        LocalRuntimeState::new(
            root,
            tool_host,
            checkpoint_store,
            token.to_string(),
            session_store,
        )
        .expect("local runtime state"),
    );
    state.mock_llm_enabled.store(1, Ordering::Release);
    state
        .session_store
        .seed_test_session(token)
        .expect("authenticated test session");
    (state, checkpoints)
}

fn test_state_with_file_checkpoint(token: &str) -> (Arc<LocalRuntimeState>, PathBuf, PathBuf) {
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create test root");
    let checkpoint_path = root.join("checkpoints.db");
    let tool_host = LocalToolHost::new(&root).expect("tool host");
    let checkpoints = Arc::new(
        SqliteCheckpointStore::open(&checkpoint_path.to_string_lossy())
            .expect("file checkpoint store"),
    );
    let session_store = DesktopSessionStore::in_memory().expect("session store");
    let state = Arc::new(
        LocalRuntimeState::new(
            root.clone(),
            tool_host,
            checkpoints,
            token.to_string(),
            session_store,
        )
        .expect("local runtime state"),
    );
    state.mock_llm_enabled.store(1, Ordering::Release);
    state
        .session_store
        .seed_test_session(token)
        .expect("authenticated test session");
    (state, checkpoint_path, root)
}

fn authenticated_json_request(
    method: &str,
    uri: &str,
    credential: &str,
    body: Value,
) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {credential}"))
        .header("x-agistack-launch", credential)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("authenticated JSON request")
}

pub(super) fn seed_plan_conversation(state: &LocalRuntimeState, conversation_id: &str) {
    state
        .session_store
        .insert_conversation(&LocalConversation {
            id: conversation_id.to_string(),
            project_id: "local-project".to_string(),
            tenant_id: "local".to_string(),
            title: "Client turn idempotency".to_string(),
            workspace_id: Some("local-workspace".to_string()),
            capability_mode: ConversationCapabilityMode::Unavailable,
            current_mode: ConversationRunMode::Plan,
            created_at: now_iso(),
            updated_at: now_iso(),
        })
        .expect("insert plan conversation");
}

fn conversation_message_request(
    credential: &str,
    conversation_id: &str,
    message_id: &str,
    message: &str,
) -> Request<Body> {
    conversation_message_request_for_role(credential, conversation_id, message_id, message, None)
}

fn conversation_message_request_for_role(
    credential: &str,
    conversation_id: &str,
    message_id: &str,
    message: &str,
    workload_role: Option<LlmWorkloadRole>,
) -> Request<Body> {
    let mut body = json!({
        "project_id": "local-project",
        "message": message,
        "message_id": message_id,
    });
    if let Some(workload_role) = workload_role {
        body["workload_role"] = json!(workload_role);
    }
    authenticated_json_request(
        "POST",
        &format!("/api/v1/agent/conversations/{conversation_id}/messages"),
        credential,
        body,
    )
}

async fn wait_for_agent_message_completion(
    state: &LocalRuntimeState,
    conversation_id: &str,
) -> Vec<Value> {
    for _ in 0..200 {
        let timeline = state
            .session_store
            .timeline(conversation_id, 100)
            .expect("timeline");
        let has_assistant = timeline
            .iter()
            .any(|event| event["type"] == "assistant_message");
        let is_active = state
            .agent_runs
            .lock()
            .expect("active agent runs")
            .contains_key(conversation_id);
        if has_assistant && !is_active {
            return timeline;
        }
        tokio::task::yield_now().await;
    }
    panic!("agent message did not finish");
}

async fn response_json(response: axum::response::Response) -> Value {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("response body");
    serde_json::from_slice(&body).expect("response JSON")
}

async fn spawn_provider_model_server(
    model_ids: &[&str],
) -> (String, tokio::sync::oneshot::Sender<()>) {
    let payload = Arc::new(json!({
        "data": model_ids
            .iter()
            .map(|id| json!({ "id": id }))
            .collect::<Vec<_>>()
    }));
    let app = Router::new().route(
        "/v1/models",
        get({
            let payload = Arc::clone(&payload);
            move || {
                let payload = Arc::clone(&payload);
                async move { Json((*payload).clone()) }
            }
        }),
    );
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("provider model listener");
    let address = listener.local_addr().expect("provider model address");
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                shutdown_rx.await.ok();
            })
            .await
            .ok();
    });
    (format!("http://{address}/v1"), shutdown_tx)
}

async fn spawn_authorized_provider_model_server(
    expected_credential: &str,
    model_ids: &[&str],
) -> (
    String,
    Arc<Mutex<Vec<String>>>,
    tokio::sync::oneshot::Sender<()>,
) {
    let payload = Arc::new(json!({
        "data": model_ids
            .iter()
            .map(|id| json!({ "id": id }))
            .collect::<Vec<_>>()
    }));
    let expected_authorization = format!("Bearer {expected_credential}");
    let observed_authorizations = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new().route(
        "/v1/models",
        get({
            let payload = Arc::clone(&payload);
            let expected_authorization = expected_authorization.clone();
            let observed_authorizations = Arc::clone(&observed_authorizations);
            move |headers: HeaderMap| {
                let payload = Arc::clone(&payload);
                let expected_authorization = expected_authorization.clone();
                let observed_authorizations = Arc::clone(&observed_authorizations);
                async move {
                    let authorization = headers
                        .get(AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_string();
                    if authorization != expected_authorization {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({ "error": "unauthorized" })),
                        );
                    }
                    observed_authorizations
                        .lock()
                        .expect("observed provider authorizations")
                        .push(authorization);
                    (StatusCode::OK, Json((*payload).clone()))
                }
            }
        }),
    );
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("authorized provider model listener");
    let address = listener.local_addr().expect("authorized provider address");
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                shutdown_rx.await.ok();
            })
            .await
            .ok();
    });
    (
        format!("http://{address}/v1"),
        observed_authorizations,
        shutdown_tx,
    )
}

fn timeline_test_item(id: &str, time_us: i64, counter: i64) -> Value {
    json!({
        "id": id,
        "type": "assistant_message",
        "eventTimeUs": time_us,
        "eventCounter": counter,
    })
}

fn timeline_response_ids(payload: &Value) -> Vec<&str> {
    payload["timeline"]
        .as_array()
        .expect("timeline array")
        .iter()
        .map(|item| item["id"].as_str().expect("timeline item id"))
        .collect()
}

pub(super) fn test_decision_context() -> agistack_core::agent::types::DecisionContext {
    use agistack_core::agent::types::{
        DecisionAction, DecisionContext, DecisionData, DecisionEvidence, DecisionReversibility,
        DecisionReversibilityMode, DecisionRisk, DecisionRiskLevel, DecisionScope, DecisionTarget,
    };

    DecisionContext {
        action: DecisionAction {
            name: "workspace.write".to_string(),
            label: "Apply reviewed patch".to_string(),
        },
        target: DecisionTarget {
            kind: "worktree".to_string(),
            id: "worktree-test".to_string(),
            version_id: Some("checkpoint-test".to_string()),
            path: Some("src/lib.rs".to_string()),
        },
        data: DecisionData {
            summary: "Apply the reviewed source patch".to_string(),
            redacted_fields: vec![],
        },
        reason: "The approved implementation requires this edit".to_string(),
        risk: DecisionRisk {
            level: DecisionRiskLevel::Medium,
            rationale: "The patch changes runtime behavior".to_string(),
        },
        reversibility: DecisionReversibility {
            mode: DecisionReversibilityMode::Reversible,
            recovery: Some("Restore the saved checkpoint".to_string()),
        },
        scope: DecisionScope {
            kind: "files".to_string(),
            ids: vec!["src/lib.rs".to_string()],
        },
        evidence: vec![DecisionEvidence {
            kind: "diff".to_string(),
            id: "diff-test".to_string(),
            label: "Patch preview".to_string(),
            uri: None,
            digest: Some("sha256:test".to_string()),
        }],
    }
}

fn browser_origin_hitl_request(run_id: Option<&str>) -> DesktopHitlRequest {
    let mut decision = test_decision_context();
    decision.target.kind = BROWSER_ORIGIN_TARGET_KIND.to_string();
    decision.target.id = "Example.COM".to_string();
    DesktopHitlRequest {
        id: "browser-origin-hitl".to_string(),
        conversation_id: "conversation-browser-origin".to_string(),
        run_id: run_id.map(ToString::to_string),
        round: 1,
        kind: HitlKind::Permission,
        prompt: "Allow the agent to interact with example.com?".to_string(),
        decision: Some(decision),
        a2ui_action: None,
        status: DesktopHitlStatus::Pending,
        authority_revision: 1,
        created_at: now_iso(),
        responded_at: None,
        response_data: None,
        response_actor: None,
        response_revision: None,
        idempotency_key: None,
    }
}

fn workspace_permission_hitl_request(
    run_id: Option<&str>,
    canonical_tool_name: &str,
) -> DesktopHitlRequest {
    let mut request = browser_origin_hitl_request(run_id);
    request.decision.as_mut().expect("decision").target.kind = "file".to_string();
    request.decision.as_mut().expect("decision").action.name = canonical_tool_name.to_string();
    request
}

#[test]
fn repl_step_permission_response_requires_explicit_once_scope() {
    let mut request = workspace_permission_hitl_request(Some("run-1"), "write");
    request.decision.as_mut().unwrap().target.kind = "repl_step".into();
    for response in [
        json!({"action":"allow","granted":true,"scope":"once"}),
        json!({"action":"deny","granted":false,"scope":"once"}),
    ] {
        assert!(valid_permission_response(&request, &response));
    }
    for response in [
        json!({"granted":true}),
        json!({"action":"allow","granted":true,"scope":"session"}),
        json!({"action":"allow_always","granted":true,"scope":"workspace_tool"}),
        json!({"action":"allow","granted":true,"scope":"once","tool":"bash"}),
        json!({"action":"deny","granted":true,"scope":"once"}),
    ] {
        assert!(!valid_permission_response(&request, &response));
    }
}

#[test]
fn browser_origin_permission_response_accepts_once_site_all_and_deny() {
    let request = browser_origin_hitl_request(Some("run-1"));
    for response in [
        json!({"action": "allow", "granted": true, "scope": "once"}),
        json!({"action": "allow", "granted": true, "scope": "site"}),
        json!({"action": "allow", "granted": true, "scope": "all"}),
        json!({"action": "deny", "granted": false, "scope": "once"}),
    ] {
        assert!(
            valid_permission_response(&request, &response),
            "response must be valid: {response}"
        );
    }
    for response in [
        // workspace_tool scope stays reserved for tool grants.
        json!({"action": "allow_always", "granted": true, "scope": "workspace_tool"}),
        json!({"action": "allow", "granted": true, "scope": "workspace_tool"}),
        json!({"action": "deny", "granted": false, "scope": "site"}),
        json!({"action": "allow", "granted": true, "scope": "bogus"}),
        json!({"action": "allow", "granted": true}),
        json!({"action": "allow", "scope": "once"}),
        json!({"action": "allow", "granted": true, "scope": "once", "tool": "browser_navigate"}),
    ] {
        assert!(
            !valid_permission_response(&request, &response),
            "response must be rejected: {response}"
        );
    }
    // Existing non-browser semantics are unchanged.
    let mut other = browser_origin_hitl_request(Some("run-1"));
    other.decision.as_mut().unwrap().target.kind = "worktree".to_string();
    assert!(valid_permission_response(
        &other,
        &json!({"action": "allow_always", "granted": true, "scope": "workspace_tool"})
    ));
    assert!(!valid_permission_response(
        &other,
        &json!({"action": "allow", "granted": true, "scope": "site"})
    ));
    assert!(!valid_permission_response(
        &other,
        &json!({"action": "allow", "granted": true, "scope": "all"})
    ));
}

#[test]
fn run_once_tool_permission_extracts_only_an_allowed_canonical_tool() {
    let request = workspace_permission_hitl_request(Some("run-once"), "write");
    assert_eq!(
        run_once_tool_permission_from_hitl(
            &request,
            &json!({"action": "allow", "granted": true, "scope": "once"}),
        ),
        Some(("run-once".to_string(), "write".to_string()))
    );
    for response in [
        json!({"action": "allow_always", "granted": true, "scope": "workspace_tool"}),
        json!({"action": "deny", "granted": false, "scope": "once"}),
        json!({"action": "allow", "granted": false, "scope": "once"}),
        json!({"action": "allow", "granted": true, "scope": "site"}),
    ] {
        assert_eq!(
            run_once_tool_permission_from_hitl(&request, &response),
            None
        );
    }
    assert_eq!(
        run_once_tool_permission_from_hitl(
            &workspace_permission_hitl_request(None, "write"),
            &json!({"action": "allow", "granted": true, "scope": "once"}),
        ),
        None
    );
}

#[test]
fn browser_origin_grant_from_hitl_maps_each_scope() {
    let request = browser_origin_hitl_request(Some("run-1"));

    let Some(BrowserOriginConsent::Persist(grant)) = browser_origin_grant_from_hitl(
        &request,
        &json!({"action": "allow", "granted": true, "scope": "site"}),
    )
    .expect("site consent") else {
        panic!("site scope must persist a grant");
    };
    assert_eq!(grant.host, "example.com");
    assert_eq!(grant.decision, BrowserOriginDecision::Site);
    assert_eq!(grant.source_hitl_request_id, request.id);

    let Some(BrowserOriginConsent::Persist(grant)) = browser_origin_grant_from_hitl(
        &request,
        &json!({"action": "allow", "granted": true, "scope": "all"}),
    )
    .expect("all consent") else {
        panic!("all scope must persist a grant");
    };
    assert_eq!(grant.host, "*");
    assert_eq!(grant.decision, BrowserOriginDecision::All);

    let Some(BrowserOriginConsent::Persist(grant)) = browser_origin_grant_from_hitl(
        &request,
        &json!({"action": "deny", "granted": false, "scope": "once"}),
    )
    .expect("deny consent") else {
        panic!("deny must persist a decline grant");
    };
    assert_eq!(grant.host, "example.com");
    assert_eq!(grant.decision, BrowserOriginDecision::Decline);

    // `once` is run-scoped only and never becomes a grant row.
    let Some(BrowserOriginConsent::Once { run_id, host }) = browser_origin_grant_from_hitl(
        &request,
        &json!({"action": "allow", "granted": true, "scope": "once"}),
    )
    .expect("once consent") else {
        panic!("once scope must stay in the run-scoped cache");
    };
    assert_eq!(run_id, "run-1");
    assert_eq!(host, "example.com");

    // `once` without an active run cannot be honored.
    let without_run = browser_origin_hitl_request(None);
    assert!(browser_origin_grant_from_hitl(
        &without_run,
        &json!({"action": "allow", "granted": true, "scope": "once"}),
    )
    .is_err());

    // Non-browser permission requests produce no origin consent.
    let mut other = browser_origin_hitl_request(Some("run-1"));
    other.decision.as_mut().unwrap().target.kind = "worktree".to_string();
    assert!(browser_origin_grant_from_hitl(
        &other,
        &json!({"action": "allow", "granted": true, "scope": "site"}),
    )
    .expect("non-browser request")
    .is_none());
}

fn browser_capability_hitl_request(kind: &str, run_id: Option<&str>) -> DesktopHitlRequest {
    let mut request = browser_origin_hitl_request(run_id);
    request.decision.as_mut().unwrap().target.kind = kind.to_string();
    request
}

#[test]
fn browser_full_cdp_permission_response_accepts_once_site_and_deny_only() {
    let request = browser_capability_hitl_request(BROWSER_FULL_CDP_TARGET_KIND, Some("run-1"));
    for response in [
        json!({"action": "allow", "granted": true, "scope": "once"}),
        json!({"action": "allow", "granted": true, "scope": "site"}),
        json!({"action": "deny", "granted": false, "scope": "once"}),
    ] {
        assert!(
            valid_permission_response(&request, &response),
            "response must be valid: {response}"
        );
    }
    for response in [
        // No all-sites scope exists for full CDP.
        json!({"action": "allow", "granted": true, "scope": "all"}),
        json!({"action": "allow_always", "granted": true, "scope": "workspace_tool"}),
        json!({"action": "deny", "granted": false, "scope": "site"}),
        json!({"action": "allow", "granted": true}),
    ] {
        assert!(
            !valid_permission_response(&request, &response),
            "response must be rejected: {response}"
        );
    }
}

#[test]
fn browser_credential_fill_permission_response_accepts_once_and_deny_only() {
    let request =
        browser_capability_hitl_request(BROWSER_CREDENTIAL_FILL_TARGET_KIND, Some("run-1"));
    for response in [
        json!({"action": "allow", "granted": true, "scope": "once"}),
        json!({"action": "deny", "granted": false, "scope": "once"}),
    ] {
        assert!(
            valid_permission_response(&request, &response),
            "response must be valid: {response}"
        );
    }
    for response in [
        // Credential-fill consent is never persisted.
        json!({"action": "allow", "granted": true, "scope": "site"}),
        json!({"action": "allow", "granted": true, "scope": "all"}),
        json!({"action": "deny", "granted": false, "scope": "site"}),
    ] {
        assert!(
            !valid_permission_response(&request, &response),
            "response must be rejected: {response}"
        );
    }
}

#[test]
fn browser_capability_grant_from_hitl_maps_each_scope() {
    let request = browser_capability_hitl_request(BROWSER_FULL_CDP_TARGET_KIND, Some("run-1"));

    let Some(BrowserCapabilityConsent::Persist(grant)) = browser_capability_grant_from_hitl(
        &request,
        &json!({"action": "allow", "granted": true, "scope": "site"}),
    )
    .expect("site consent") else {
        panic!("site scope must persist a capability grant");
    };
    assert_eq!(grant.host, "example.com");
    assert_eq!(grant.capability, FULL_CDP_CAPABILITY);
    assert_eq!(grant.decision, BrowserCapabilityDecision::Site);
    assert_eq!(grant.source_hitl_request_id, request.id);

    let Some(BrowserCapabilityConsent::Persist(grant)) = browser_capability_grant_from_hitl(
        &request,
        &json!({"action": "deny", "granted": false, "scope": "once"}),
    )
    .expect("deny consent") else {
        panic!("deny must persist a capability decline");
    };
    assert_eq!(grant.decision, BrowserCapabilityDecision::Decline);

    // `once` is run-scoped only and never becomes a grant row.
    let Some(BrowserCapabilityConsent::Once { run_id, key }) = browser_capability_grant_from_hitl(
        &request,
        &json!({"action": "allow", "granted": true, "scope": "once"}),
    )
    .expect("once consent") else {
        panic!("once scope must stay in the run-scoped cache");
    };
    assert_eq!(run_id, "run-1");
    assert_eq!(key, full_cdp_once_key("example.com"));

    // Credential fill: once maps to its own cache key; deny persists
    // nothing.
    let fill = browser_capability_hitl_request(BROWSER_CREDENTIAL_FILL_TARGET_KIND, Some("run-1"));
    let Some(BrowserCapabilityConsent::Once { run_id, key }) = browser_capability_grant_from_hitl(
        &fill,
        &json!({"action": "allow", "granted": true, "scope": "once"}),
    )
    .expect("fill once consent") else {
        panic!("credential-fill once consent must stay in the run-scoped cache");
    };
    assert_eq!(run_id, "run-1");
    assert_eq!(key, credential_fill_once_key("example.com"));
    assert!(browser_capability_grant_from_hitl(
        &fill,
        &json!({"action": "deny", "granted": false, "scope": "once"}),
    )
    .expect("fill deny")
    .is_none());

    // Non-capability permission requests produce no capability consent.
    let mut other = browser_capability_hitl_request(BROWSER_FULL_CDP_TARGET_KIND, Some("run-1"));
    other.decision.as_mut().unwrap().target.kind = "worktree".to_string();
    assert!(browser_capability_grant_from_hitl(
        &other,
        &json!({"action": "allow", "granted": true, "scope": "site"}),
    )
    .expect("non-capability request")
    .is_none());
}

#[tokio::test]
async fn browser_run_cleanup_clears_once_consents_only_on_terminal_status() {
    let state = test_state("browser-cleanup-secret");
    {
        let mut consents = state.browser_once_consents.lock().unwrap();
        consents.insert(("run-x".to_string(), "a.test".to_string()));
        consents.insert(("run-x".to_string(), "b.test".to_string()));
        consents.insert(("run-y".to_string(), "a.test".to_string()));
    }
    state
        .run_once_tool_permissions
        .lock()
        .unwrap()
        .insert(("run-x".to_string(), "write".to_string()));
    state
        .run_once_tool_permissions
        .lock()
        .unwrap()
        .insert(("run-y".to_string(), "edit".to_string()));
    // Non-terminal: nothing happens.
    state
        .browser_run_cleanup("run-x", DesktopRunStatus::ReadyReview)
        .await;
    assert_eq!(state.browser_once_consents.lock().unwrap().len(), 3);
    // Terminal: the run's entries are dropped, other runs keep theirs.
    state
        .browser_run_cleanup("run-x", DesktopRunStatus::Completed)
        .await;
    let consents = state.browser_once_consents.lock().unwrap();
    assert_eq!(consents.len(), 1);
    assert!(consents.contains(&("run-y".to_string(), "a.test".to_string())));
    let tool_permissions = state.run_once_tool_permissions.lock().unwrap();
    assert_eq!(tool_permissions.len(), 1);
    assert!(tool_permissions.contains(&("run-y".to_string(), "edit".to_string())));
}

#[tokio::test]
async fn persist_authoritative_run_outcome_clears_once_consents_on_terminal_transition() {
    let state = test_state("browser-finalize-secret");
    let conversation_id = "conversation-browser-finalize";
    seed_plan_conversation(&state, conversation_id);
    state
        .session_store
        .replace_agent_plan_tasks(
            conversation_id,
            &[json!({
                "id": "browser-finalize-task",
                "conversation_id": conversation_id,
                "content": "Exercise browser turn-end cleanup",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let plan = state
        .session_store
        .latest_draft_plan(conversation_id)
        .expect("load plan")
        .expect("plan");
    let outcome = state
        .session_store
        .approve_plan_and_start_in_environment(session_store::ApprovePlanStartInput {
            conversation_id,
            project_id: "local-project",
            plan_version_id: &plan.id,
            expected_plan_version: plan.version,
            idempotency_key: "browser-finalize-run",
            message_id: "browser-finalize-message",
            request_message: "Run with browser consent",
            environment: None,
            requested_environment_kind: DesktopExecutionEnvironmentKind::Local,
            permission_profile: DesktopPermissionProfile::FullAccess,
            now: &now_iso(),
        })
        .expect("approve and start");
    state
        .ensure_authoritative_launch_checkpoint(&outcome.run)
        .await
        .expect("launch checkpoint");
    let run = state
        .session_store
        .prepare_run_for_execution(&outcome.run.id, &now_iso())
        .expect("prepare run")
        .expect("run started");
    state
        .browser_once_consents
        .lock()
        .unwrap()
        .insert((run.id.clone(), "example.com".to_string()));

    state
        .persist_authoritative_run_outcome(
            &run,
            DesktopRunStatus::Failed,
            Some("browser run failed".to_string()),
            &now_iso(),
        )
        .await
        .expect("terminal outcome persisted");

    assert!(
        state.browser_once_consents.lock().unwrap().is_empty(),
        "terminal transition must clear the run's once consents"
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn browser_origin_grant_routes_list_and_revoke() {
    let state = test_state("browser-grant-secret");
    for (host, decision) in [
        ("example.com", BrowserOriginDecision::Site),
        ("*", BrowserOriginDecision::Decline),
    ] {
        state
            .session_store
            .insert_browser_origin_grant(&BrowserOriginGrant {
                id: format!("grant-{host}"),
                host: host.to_string(),
                decision,
                source_hitl_request_id: "hitl-1".to_string(),
                created_at: now_iso(),
                revoked_at: None,
            })
            .expect("insert grant");
    }
    let app = local_router(Arc::clone(&state));

    let list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/browser-bridge/origin-grants")
                .header("authorization", "Bearer browser-grant-secret")
                .body(Body::empty())
                .expect("list request"),
        )
        .await
        .expect("list response");
    assert_eq!(list.status(), StatusCode::OK);
    let body = response_json(list).await;
    let grants = body["grants"].as_array().expect("grants array");
    assert_eq!(grants.len(), 2);
    assert!(grants.iter().all(|grant| grant["id"].is_string()
        && grant["host"].is_string()
        && grant["decision"].is_string()
        && grant["source_hitl_request_id"].is_string()
        && grant["created_at"].is_string()));

    let revoke = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/v1/browser-bridge/origin-grants/grant-example.com")
                .header("authorization", "Bearer browser-grant-secret")
                .body(Body::empty())
                .expect("revoke request"),
        )
        .await
        .expect("revoke response");
    assert_eq!(revoke.status(), StatusCode::OK);
    let body = response_json(revoke).await;
    assert_eq!(body["success"], true);
    assert_eq!(body["grant"]["host"], "example.com");

    let list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/browser-bridge/origin-grants")
                .header("authorization", "Bearer browser-grant-secret")
                .body(Body::empty())
                .expect("list request"),
        )
        .await
        .expect("list response");
    let body = response_json(list).await;
    let grants = body["grants"].as_array().expect("grants array");
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0]["host"], "*");

    let missing = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/v1/browser-bridge/origin-grants/grant-unknown")
                .header("authorization", "Bearer browser-grant-secret")
                .body(Body::empty())
                .expect("revoke request"),
        )
        .await
        .expect("revoke response");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn browser_capability_grant_routes_list_and_revoke() {
    let state = test_state("browser-capability-secret");
    for (host, decision) in [
        ("example.com", BrowserCapabilityDecision::Site),
        ("foo.test", BrowserCapabilityDecision::Decline),
    ] {
        state
            .session_store
            .insert_browser_capability_grant(&BrowserCapabilityGrant {
                id: format!("capability-{host}"),
                host: host.to_string(),
                capability: FULL_CDP_CAPABILITY.to_string(),
                decision,
                source_hitl_request_id: "hitl-1".to_string(),
                created_at: now_iso(),
                revoked_at: None,
            })
            .expect("insert capability grant");
    }
    let app = local_router(Arc::clone(&state));

    let list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/browser-bridge/capability-grants")
                .header("authorization", "Bearer browser-capability-secret")
                .body(Body::empty())
                .expect("list request"),
        )
        .await
        .expect("list response");
    assert_eq!(list.status(), StatusCode::OK);
    let body = response_json(list).await;
    let grants = body["grants"].as_array().expect("grants array");
    assert_eq!(grants.len(), 2);
    assert!(grants.iter().all(|grant| grant["id"].is_string()
        && grant["host"].is_string()
        && grant["capability"] == FULL_CDP_CAPABILITY
        && grant["decision"].is_string()
        && grant["source_hitl_request_id"].is_string()
        && grant["created_at"].is_string()));

    let revoke = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/v1/browser-bridge/capability-grants/capability-example.com")
                .header("authorization", "Bearer browser-capability-secret")
                .body(Body::empty())
                .expect("revoke request"),
        )
        .await
        .expect("revoke response");
    assert_eq!(revoke.status(), StatusCode::OK);
    let body = response_json(revoke).await;
    assert_eq!(body["success"], true);
    assert_eq!(body["grant"]["host"], "example.com");

    let list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/browser-bridge/capability-grants")
                .header("authorization", "Bearer browser-capability-secret")
                .body(Body::empty())
                .expect("list request"),
        )
        .await
        .expect("list response");
    let body = response_json(list).await;
    let grants = body["grants"].as_array().expect("grants array");
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0]["host"], "foo.test");

    let missing = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/v1/browser-bridge/capability-grants/capability-unknown")
                .header("authorization", "Bearer browser-capability-secret")
                .body(Body::empty())
                .expect("revoke request"),
        )
        .await
        .expect("revoke response");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn browser_site_credential_routes_round_trip_without_password_exposure() {
    let state = test_state("browser-credential-secret");
    let app = local_router(Arc::clone(&state));

    let put = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/browser-bridge/site-credentials",
            "browser-credential-secret",
            json!({
                "origin": "Example.COM",
                "username": "alice",
                "password": "s3cret-value",
            }),
        ))
        .await
        .expect("put response");
    assert_eq!(put.status(), StatusCode::OK);
    let body = response_json(put).await;
    assert_eq!(body["success"], true);
    assert_eq!(body["credential"]["origin"], "example.com");
    assert_eq!(body["credential"]["username"], "alice");
    let credential_id = body["credential"]["id"].as_str().expect("id").to_string();
    assert!(
        !body.to_string().contains("s3cret-value"),
        "the PUT response must never carry the password: {body}"
    );

    // The vault holds the password under the metadata row's reference.
    let stored = state
        .session_store
        .list_active_browser_site_credentials()
        .expect("stored credentials");
    assert_eq!(stored.len(), 1);
    let secret = state
        .site_credentials
        .load(&stored[0].credential_ref, "example.com", Some("alice"))
        .expect("vault load")
        .expect("vault record");
    assert_eq!(secret.password, "s3cret-value");

    let list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/browser-bridge/site-credentials")
                .header("authorization", "Bearer browser-credential-secret")
                .body(Body::empty())
                .expect("list request"),
        )
        .await
        .expect("list response");
    assert_eq!(list.status(), StatusCode::OK);
    let body = response_json(list).await;
    let credentials = body["credentials"].as_array().expect("credentials array");
    assert_eq!(credentials.len(), 1);
    assert!(
        !body.to_string().contains("s3cret-value"),
        "the GET response must never carry the password: {body}"
    );
    assert!(credentials[0].get("credential_ref").is_none());

    // Upsert supersedes the previous row.
    let put = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/browser-bridge/site-credentials",
            "browser-credential-secret",
            json!({
                "origin": "example.com",
                "username": "alice",
                "password": "n3w-secret",
            }),
        ))
        .await
        .expect("upsert response");
    assert_eq!(put.status(), StatusCode::OK);
    let stored = state
        .session_store
        .list_active_browser_site_credentials()
        .expect("stored after upsert");
    assert_eq!(stored.len(), 1);
    let secret = state
        .site_credentials
        .load(&stored[0].credential_ref, "example.com", Some("alice"))
        .expect("vault load after upsert")
        .expect("vault record after upsert");
    assert_eq!(secret.password, "n3w-secret");

    // Non-bare-host origins are rejected.
    for bad_origin in ["https://foo.test", "foo.test/path", "foo.test:8080", ""] {
        let put = app
            .clone()
            .oneshot(authenticated_json_request(
                "PUT",
                "/api/v1/browser-bridge/site-credentials",
                "browser-credential-secret",
                json!({
                    "origin": bad_origin,
                    "username": "alice",
                    "password": "x",
                }),
            ))
            .await
            .expect("invalid origin response");
        assert_eq!(
            put.status(),
            StatusCode::BAD_REQUEST,
            "origin must be rejected: {bad_origin:?}"
        );
    }

    // Delete revokes the metadata row and clears the vault record.
    let delete = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!(
                    "/api/v1/browser-bridge/site-credentials/{}",
                    stored[0].id
                ))
                .header("authorization", "Bearer browser-credential-secret")
                .body(Body::empty())
                .expect("delete request"),
        )
        .await
        .expect("delete response");
    assert_eq!(delete.status(), StatusCode::OK);
    assert!(state
        .session_store
        .list_active_browser_site_credentials()
        .expect("stored after delete")
        .is_empty());
    assert!(state
        .site_credentials
        .load(&stored[0].credential_ref, "example.com", Some("alice"))
        .expect("vault load after delete")
        .is_none());

    let missing = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!(
                    "/api/v1/browser-bridge/site-credentials/{credential_id}"
                ))
                .header("authorization", "Bearer browser-credential-secret")
                .body(Body::empty())
                .expect("delete request"),
        )
        .await
        .expect("delete response");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn browser_action_audit_route_lists_newest_first_with_filters() {
    let state = test_state("browser-audit-secret");
    for (tool, origin, outcome, created_at) in [
        ("browser_navigate", Some("example.com"), "ok", 1_000_i64),
        ("browser_click", Some("foo.test"), "consent_required", 2_000),
        ("browser_cdp_raw", Some("example.com"), "error", 3_000),
    ] {
        state
            .session_store
            .insert_browser_action_audit(
                Some("run-1"),
                tool,
                origin,
                "target",
                outcome,
                7,
                created_at,
            )
            .expect("insert audit row");
    }
    let app = local_router(Arc::clone(&state));

    let list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/browser-bridge/audit")
                .header("authorization", "Bearer browser-audit-secret")
                .body(Body::empty())
                .expect("list request"),
        )
        .await
        .expect("list response");
    assert_eq!(list.status(), StatusCode::OK);
    let body = response_json(list).await;
    let entries = body["entries"].as_array().expect("entries array");
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["tool_name"], "browser_cdp_raw");
    assert_eq!(entries[0]["outcome"], "error");
    assert_eq!(entries[0]["latency_ms"], 7);
    assert_eq!(entries[2]["tool_name"], "browser_navigate");

    let filtered = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/browser-bridge/audit?origin=example.com")
                .header("authorization", "Bearer browser-audit-secret")
                .body(Body::empty())
                .expect("filtered request"),
        )
        .await
        .expect("filtered response");
    let body = response_json(filtered).await;
    let entries = body["entries"].as_array().expect("entries array");
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| entry["origin"] == "example.com"));

    let limited = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/browser-bridge/audit?limit=1")
                .header("authorization", "Bearer browser-audit-secret")
                .body(Body::empty())
                .expect("limited request"),
        )
        .await
        .expect("limited response");
    let body = response_json(limited).await;
    let entries = body["entries"].as_array().expect("entries array");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["tool_name"], "browser_cdp_raw");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn conversation_messages_api_paginates_with_exclusive_tuple_cursors() {
    let state = test_state("timeline-secret");
    let conversation_id = "conversation-timeline-pagination";
    seed_plan_conversation(&state, conversation_id);
    for item in [
        timeline_test_item("event-1", 100, 0),
        timeline_test_item("event-2", 200, 0),
        timeline_test_item("event-3", 300, 0),
        timeline_test_item("event-4", 400, 0),
        timeline_test_item("event-5", 400, 1),
    ] {
        state
            .session_store
            .append_timeline(conversation_id, &item)
            .expect("append timeline item");
    }
    let app = local_router(Arc::clone(&state));

    let latest = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/conversations/{conversation_id}/messages?project_id=local-project&limit=2"
                ))
                .header("authorization", "Bearer timeline-secret")
                .body(Body::empty())
                .expect("latest page request"),
        )
        .await
        .expect("latest page response");
    assert_eq!(latest.status(), StatusCode::OK);
    let latest = response_json(latest).await;
    assert_eq!(timeline_response_ids(&latest), vec!["event-4", "event-5"]);
    assert_eq!(latest["total"], 2);
    assert_eq!(latest["has_more"], true);
    assert_eq!(latest["first_time_us"], 400);
    assert_eq!(latest["first_counter"], 0);
    assert_eq!(latest["last_time_us"], 400);
    assert_eq!(latest["last_counter"], 1);

    let middle = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/conversations/{conversation_id}/messages?project_id=local-project&limit=2&before_time_us=400&before_counter=0&from_time_us=100&from_counter=0"
                ))
                .header("authorization", "Bearer timeline-secret")
                .body(Body::empty())
                .expect("middle page request"),
        )
        .await
        .expect("middle page response");
    assert_eq!(middle.status(), StatusCode::OK);
    let middle = response_json(middle).await;
    assert_eq!(timeline_response_ids(&middle), vec!["event-2", "event-3"]);
    assert_eq!(middle["total"], 2);
    assert_eq!(middle["has_more"], true);

    let oldest = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/conversations/{conversation_id}/messages?project_id=local-project&limit=2&before_time_us=200&before_counter=0"
                ))
                .header("authorization", "Bearer timeline-secret")
                .body(Body::empty())
                .expect("oldest page request"),
        )
        .await
        .expect("oldest page response");
    assert_eq!(oldest.status(), StatusCode::OK);
    let oldest = response_json(oldest).await;
    assert_eq!(timeline_response_ids(&oldest), vec!["event-1"]);
    assert_eq!(oldest["total"], 1);
    assert_eq!(oldest["has_more"], false);

    let forward = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/conversations/{conversation_id}/messages?project_id=local-project&limit=2&from_time_us=200&from_counter=0"
                ))
                .header("authorization", "Bearer timeline-secret")
                .body(Body::empty())
                .expect("forward page request"),
        )
        .await
        .expect("forward page response");
    assert_eq!(forward.status(), StatusCode::OK);
    let forward = response_json(forward).await;
    assert_eq!(timeline_response_ids(&forward), vec!["event-3", "event-4"]);
    assert_eq!(forward["has_more"], true);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn conversation_messages_api_validates_project_limit_and_cursors() {
    let state = test_state("timeline-validation-secret");
    let conversation_id = "conversation-timeline-validation";
    seed_plan_conversation(&state, conversation_id);
    let app = local_router(state);
    let invalid_queries = [
        "project_id=local-project&limit=0",
        "project_id=local-project&limit=501",
        "project_id=local-project&from_time_us=-1",
        "project_id=local-project&from_counter=-1",
        "project_id=local-project&before_time_us=-1",
        "project_id=local-project&before_counter=-1",
        "project_id=%20",
    ];
    for query in invalid_queries {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/agent/conversations/{conversation_id}/messages?{query}"
                    ))
                    .header("authorization", "Bearer timeline-validation-secret")
                    .body(Body::empty())
                    .expect("invalid query request"),
            )
            .await
            .expect("invalid query response");
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "query should be rejected: {query}"
        );
    }

    let wrong_project = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/conversations/{conversation_id}/messages?project_id=desktop-client"
                ))
                .header("authorization", "Bearer timeline-validation-secret")
                .body(Body::empty())
                .expect("wrong project request"),
        )
        .await
        .expect("wrong project response");
    assert_eq!(wrong_project.status(), StatusCode::FORBIDDEN);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn identity_catalogs_match_the_cloud_pagination_contract() {
    let app = local_router(test_state("identity-pagination-secret"));

    let tenants = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/tenants?page=2&page_size=2")
                .header("authorization", "Bearer identity-pagination-secret")
                .body(Body::empty())
                .expect("tenant page request"),
        )
        .await
        .expect("tenant page response");
    assert_eq!(tenants.status(), StatusCode::OK);
    let tenants = response_json(tenants).await;
    assert_eq!(tenants["page"], 2);
    assert_eq!(tenants["page_size"], 2);
    assert_eq!(tenants["total"], 4);
    assert_eq!(tenants["tenants"].as_array().map(Vec::len), Some(2));
    assert!(tenants.get("items").is_none());

    let projects = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/projects?tenant_id=northstar&page=2&page_size=2")
                .header("authorization", "Bearer identity-pagination-secret")
                .body(Body::empty())
                .expect("project page request"),
        )
        .await
        .expect("project page response");
    assert_eq!(projects.status(), StatusCode::OK);
    let projects = response_json(projects).await;
    assert_eq!(projects["page"], 2);
    assert_eq!(projects["page_size"], 2);
    assert_eq!(projects["total"], 3);
    assert_eq!(projects["projects"].as_array().map(Vec::len), Some(1));
    assert!(projects.get("items").is_none());

    for path in [
        "/api/v1/tenants?page=0&page_size=20",
        "/api/v1/projects?tenant_id=northstar&page=1&page_size=101",
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("authorization", "Bearer identity-pagination-secret")
                    .body(Body::empty())
                    .expect("invalid identity page request"),
            )
            .await
            .expect("invalid identity page response");
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn conversation_catalog_filters_unbound_sessions_before_pagination() {
    let state = test_state("unbound-catalog-secret");
    seed_plan_conversation(&state, "bound-plan-conversation");
    let app = local_router(state);
    let created = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/agent/conversations",
            "unbound-catalog-secret",
            json!({
                "project_id": "local-project",
                "title": "Unbound task",
                "agent_config": { "capability_mode": "work" }
            }),
        ))
        .await
        .expect("create unbound conversation response");
    assert_eq!(created.status(), StatusCode::OK);
    let created = response_json(created).await;
    let created_id = created["id"].as_str().expect("created conversation id");

    let unbound = app
        .oneshot(
            Request::builder()
                .uri(
                    "/api/v1/agent/conversations?project_id=local-project&status=active&unbound_only=true&limit=100&offset=0",
                )
                .header("authorization", "Bearer unbound-catalog-secret")
                .header("x-agistack-launch", "unbound-catalog-secret")
                .body(Body::empty())
                .expect("unbound catalog request"),
        )
        .await
        .expect("unbound catalog response");
    assert_eq!(unbound.status(), StatusCode::OK);
    let unbound = response_json(unbound).await;
    assert_eq!(unbound["total"], 1);
    assert_eq!(unbound["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(unbound["items"][0]["id"], created_id);
    assert!(unbound["items"][0]["workspace_id"].is_null());
    assert_eq!(unbound["has_more"], false);
    assert_eq!(unbound["next_offset"], Value::Null);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn router_requires_launch_capability_for_http_and_websocket_upgrade() {
    let state = test_state("launch-secret");
    let app = local_router(state);

    let missing = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(missing.status(), axum::http::StatusCode::UNAUTHORIZED);

    let wrong_ws = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/agent/ws?token=wrong")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(wrong_ws.status(), axum::http::StatusCode::UNAUTHORIZED);

    let query_token_ws = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/agent/ws?token=launch-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(
        query_token_ws.status(),
        axum::http::StatusCode::UNAUTHORIZED
    );

    let protocol_ws = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/agent/ws")
                .header("sec-websocket-protocol", "memstack.auth, launch-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_ne!(protocol_ws.status(), axum::http::StatusCode::UNAUTHORIZED);

    let authorized = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("authorization", "Bearer launch-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(authorized.status(), axum::http::StatusCode::OK);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn local_auth_me_exposes_structured_non_superuser_authority() {
    let app = local_router(test_state("launch-secret"));
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("authorization", "Bearer launch-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let body = response_json(response).await;
    assert_eq!(body["is_superuser"], false);
    assert_eq!(body["global_roles"], json!([]));
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn local_session_and_workspace_context_require_two_credentials_and_revoke_cleanly() {
    let state = test_state_without_session("launch-secret");
    let created = state
        .session_store
        .create_local_session(
            "workspace-context-session".to_string(),
            true,
            Utc::now().timestamp_millis(),
        )
        .expect("mint session");
    let credential = created.access_token.clone();
    assert_eq!(created.context.tenant_id, "northstar");
    assert_eq!(created.context.revision, 0);
    let app = local_router(state);

    let capability_only = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("authorization", "Bearer launch-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(
        capability_only.status(),
        axum::http::StatusCode::UNAUTHORIZED
    );

    let authenticated = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", format!("Bearer {credential}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(authenticated.status(), axum::http::StatusCode::OK);

    let switched = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/workspace-context/switch")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", format!("Bearer {credential}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"tenant_id":"northstar","project_id":"desktop-client","expected_revision":0,"idempotency_key":"switch-desktop-client"}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(switched.status(), axum::http::StatusCode::OK);

    let stale_scope = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/projects/local-project/my-work")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", format!("Bearer {credential}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(stale_scope.status(), axum::http::StatusCode::FORBIDDEN);

    let signout = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/signout")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", format!("Bearer {credential}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(signout.status(), axum::http::StatusCode::OK);

    let revoked = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", format!("Bearer {credential}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(revoked.status(), axum::http::StatusCode::UNAUTHORIZED);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn signout_retries_after_response_loss_without_revoking_other_sessions() {
    let state = test_state_without_session("launch-secret");
    let now_ms = Utc::now().timestamp_millis();
    state
        .session_store
        .create_local_session("revoked-session-secret".to_string(), true, now_ms)
        .expect("create revoked session");
    state
        .session_store
        .create_local_session("active-session-secret".to_string(), true, now_ms)
        .expect("create active session");
    state
        .session_store
        .create_local_session("expired-session-secret".to_string(), false, 0)
        .expect("create expired session");
    let app = local_router(state);

    let missing_launch = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/signout")
                .header("authorization", "Bearer revoked-session-secret")
                .body(Body::empty())
                .expect("signout without launch capability"),
        )
        .await
        .expect("missing launch response");
    assert_eq!(
        missing_launch.status(),
        axum::http::StatusCode::UNAUTHORIZED
    );

    let still_active = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", "Bearer revoked-session-secret")
                .body(Body::empty())
                .expect("session after rejected signout request"),
        )
        .await
        .expect("session after rejected signout response");
    assert_eq!(still_active.status(), axum::http::StatusCode::OK);

    let launch_bearer_only = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/signout")
                .header("authorization", "Bearer launch-secret")
                .body(Body::empty())
                .expect("launch bearer signout request"),
        )
        .await
        .expect("launch bearer signout response");
    assert_eq!(
        launch_bearer_only.status(),
        axum::http::StatusCode::UNAUTHORIZED
    );

    let first = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/signout")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", "Bearer revoked-session-secret")
                .body(Body::empty())
                .expect("first signout request"),
        )
        .await
        .expect("first signout response");
    assert_eq!(first.status(), axum::http::StatusCode::OK);

    let retry = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/signout")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", "Bearer revoked-session-secret")
                .body(Body::empty())
                .expect("retry signout request"),
        )
        .await
        .expect("retry signout response");
    assert_eq!(retry.status(), axum::http::StatusCode::OK);

    let expired = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/signout")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", "Bearer expired-session-secret")
                .body(Body::empty())
                .expect("expired session signout request"),
        )
        .await
        .expect("expired session signout response");
    assert_eq!(expired.status(), axum::http::StatusCode::OK);

    for credential in ["unknown-session-secret", ""] {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/api/v1/auth/signout")
            .header("x-agistack-launch", "launch-secret");
        if !credential.is_empty() {
            builder = builder.header("authorization", format!("Bearer {credential}"));
        }
        let response = app
            .clone()
            .oneshot(
                builder
                    .body(Body::empty())
                    .expect("invalid signout request"),
            )
            .await
            .expect("invalid signout response");
        assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
    }

    let revoked = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", "Bearer revoked-session-secret")
                .body(Body::empty())
                .expect("revoked session request"),
        )
        .await
        .expect("revoked session response");
    assert_eq!(revoked.status(), axum::http::StatusCode::UNAUTHORIZED);

    let active = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", "Bearer active-session-secret")
                .body(Body::empty())
                .expect("active session request"),
        )
        .await
        .expect("active session response");
    assert_eq!(active.status(), axum::http::StatusCode::OK);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn local_login_routes_are_not_registered() {
    let app = local_router(test_state_without_session("launch-secret"));
    for uri in [
        "/api/v1/auth/local-session",
        "/api/v1/auth/local-session/resume",
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("x-agistack-launch", "launch-secret")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .expect("retired login request"),
            )
            .await
            .expect("retired login response");
        let status = response.status();
        assert_ne!(status, axum::http::StatusCode::OK, "{uri}");
        assert!(
            status == axum::http::StatusCode::NOT_FOUND
                || status == axum::http::StatusCode::UNAUTHORIZED,
            "{uri} returned {status}"
        );
    }
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn provider_types_declare_supported_local_auth_methods() {
    let state = test_state("provider-types-secret");
    let app = local_router(state);

    let response = app
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/types",
            "provider-types-secret",
            json!({}),
        ))
        .await
        .expect("provider types response");

    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(
        response_json(response).await,
        json!([
            {
                "provider_type": "openai",
                "operation_type": "llm",
                "probe_supported": true,
                "auth_methods": ["api_key", "environment", "none"],
                "unavailable_auth_methods": ["oauth"]
            },
            {
                "provider_type": "anthropic",
                "operation_type": "llm",
                "probe_supported": true,
                "auth_methods": ["api_key", "environment", "none"],
                "unavailable_auth_methods": ["oauth"]
            },
            {
                "provider_type": "openai_compatible",
                "operation_type": "llm",
                "probe_supported": true,
                "auth_methods": ["api_key", "environment", "none"],
                "unavailable_auth_methods": []
            }
        ])
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn provider_auth_requests_reject_unknown_and_mutually_exclusive_fields() {
    let mutation_cases = [
        json!({
            "auth_method": "api_key",
            "api_key": "test-provider-key",
            "environment_variable": "OPENAI_API_KEY",
            "expected_revision": 0,
        }),
        json!({
            "auth_method": "environment",
            "api_key": "test-provider-key",
            "environment_variable": "OPENAI_API_KEY",
            "expected_revision": 0,
        }),
        json!({
            "auth_method": "none",
            "api_key": "test-provider-key",
            "expected_revision": 0,
        }),
        json!({
            "auth_method": "none",
            "environment_variable": "OPENAI_API_KEY",
            "expected_revision": 0,
        }),
        json!({
            "oauth_token": "unexpected-token",
            "expected_revision": 0,
        }),
    ];
    for (index, request) in mutation_cases.into_iter().enumerate() {
        let credential = format!("provider-auth-mutation-{index}");
        let response = local_router(test_state(&credential))
            .oneshot(authenticated_json_request(
                "PUT",
                "/api/v1/llm-providers/local-runtime",
                &credential,
                request,
            ))
            .await
            .expect("provider mutation contract response");
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "mutation case {index} must be rejected"
        );
    }

    let draft_cases = [
        json!({
            "name": "Conflicting API key draft",
            "provider_type": "openai",
            "base_url": "https://api.example.test/v1",
            "auth_method": "api_key",
            "environment_variable": "OPENAI_API_KEY",
        }),
        json!({
            "name": "Conflicting environment draft",
            "provider_type": "openai",
            "base_url": "https://api.example.test/v1",
            "auth_method": "environment",
            "environment_variable": "OPENAI_API_KEY",
            "api_key": "test-provider-key",
        }),
        json!({
            "name": "Conflicting no-auth draft",
            "provider_type": "openai_compatible",
            "base_url": "http://127.0.0.1:9",
            "auth_method": "none",
            "api_key": "test-provider-key",
        }),
        json!({
            "name": "Conflicting no-auth environment draft",
            "provider_type": "openai_compatible",
            "base_url": "http://127.0.0.1:9",
            "auth_method": "none",
            "environment_variable": "OPENAI_API_KEY",
        }),
        json!({
            "name": "Unknown draft field",
            "provider_type": "openai",
            "base_url": "https://api.example.test/v1",
            "auth_method": "api_key",
            "environment_var": "OPENAI_API_KEY",
        }),
    ];
    for (index, request) in draft_cases.into_iter().enumerate() {
        let credential = format!("provider-auth-draft-{index}");
        let response = local_router(test_state(&credential))
            .oneshot(authenticated_json_request(
                "POST",
                "/api/v1/llm-providers/test-connection",
                &credential,
                request,
            ))
            .await
            .expect("provider draft contract response");
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "draft case {index} must be rejected"
        );
    }

    for endpoint in [
        "/api/v1/llm-providers/local-runtime/health-check",
        "/api/v1/llm-providers/local-runtime/models/discover",
    ] {
        let credential = format!("provider-auth-probe-{}", endpoint.len());
        let response = local_router(test_state(&credential))
            .oneshot(authenticated_json_request(
                "POST",
                endpoint,
                &credential,
                json!({
                    "expected_revision": 0,
                    "oauth_token": "unexpected-token",
                }),
            ))
            .await
            .expect("provider probe contract response");
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn no_auth_provider_is_credential_configured_even_while_disabled() {
    let state = test_state("provider-no-auth-status");
    let app = local_router(state);
    let response = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "provider-no-auth-status",
            json!({
                "provider_type": "openai_compatible",
                "base_url": "http://127.0.0.1:9",
                "auth_method": "none",
                "llm_model": "local-model",
                "is_active": false,
                "expected_revision": 0,
            }),
        ))
        .await
        .expect("disabled no-auth provider response");
    assert_eq!(response.status(), StatusCode::OK);
    let provider = response_json(response).await;
    assert_eq!(provider["credential_configured"], true);
    assert_eq!(provider["health_status"], "disabled");

    let response = app
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/",
            "provider-no-auth-status",
            json!({}),
        ))
        .await
        .expect("provider list response");
    assert_eq!(response.status(), StatusCode::OK);
    let providers = response_json(response).await;
    let provider = providers
        .as_array()
        .and_then(|providers| {
            providers
                .iter()
                .find(|provider| provider["id"] == "local-runtime")
        })
        .expect("local runtime provider");
    assert_eq!(provider["credential_configured"], true);
    assert_eq!(provider["health_status"], "disabled");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn missing_provider_credentials_are_not_reported_as_network_probes() {
    let state = test_state("provider-missing-credential-status");
    let app = local_router(state);
    let draft = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/test-connection",
            "provider-missing-credential-status",
            json!({
                "name": "Missing credential draft",
                "provider_type": "openai",
                "base_url": "https://api.example.test/v1",
                "auth_method": "api_key",
            }),
        ))
        .await
        .expect("missing draft credential response");
    assert_eq!(draft.status(), StatusCode::OK);
    let draft = response_json(draft).await;
    assert_eq!(draft["status"], "needs_credentials");
    assert_eq!(draft["probed"], false);
    assert_eq!(draft["error_code"], "credential_unavailable");
    assert_eq!(draft["last_check"], Value::Null);
    assert_eq!(draft["response_time_ms"], Value::Null);
    assert_eq!(draft["catalog"], Value::Null);

    let update = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "provider-missing-credential-status",
            json!({
                "provider_type": "openai",
                "base_url": "https://api.example.test/v1",
                "auth_method": "api_key",
                "llm_model": "model-a",
                "is_active": true,
                "expected_revision": 0,
            }),
        ))
        .await
        .expect("configure missing credential provider");
    assert_eq!(update.status(), StatusCode::OK);

    let health = app
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/local-runtime/health-check",
            "provider-missing-credential-status",
            json!({ "expected_revision": 1 }),
        ))
        .await
        .expect("saved missing credential response");
    assert_eq!(health.status(), StatusCode::OK);
    let health = response_json(health).await;
    assert_eq!(health["status"], "needs_credentials");
    assert_eq!(health["probed"], false);
    assert_eq!(health["error_code"], "credential_unavailable");
    assert_eq!(health["provider"]["health_status"], "needs_credentials");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn environment_provider_references_are_limited_to_provider_credentials() {
    let _environment_lock = PROVIDER_ENVIRONMENT_TEST_LOCK.lock().await;
    let _environment = ScopedEnvironmentVariable::set("OPENAI_API_KEY", " ");
    let _kimi_environment = ScopedEnvironmentVariable::set("KIMI_API_KEY", " ");
    let state = test_state("provider-environment-allowlist");
    let app = local_router(state);
    let arbitrary = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "provider-environment-allowlist",
            json!({
                "provider_type": "openai",
                "base_url": "https://api.openai.com/v1",
                "auth_method": "environment",
                "environment_variable": "PATH",
                "expected_revision": 0,
            }),
        ))
        .await
        .expect("arbitrary environment mutation response");
    assert_eq!(arbitrary.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let custom_origin = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/test-connection",
            "provider-environment-allowlist",
            json!({
                "name": "Custom-origin environment draft",
                "provider_type": "openai",
                "base_url": "https://api.example.test/v1",
                "auth_method": "environment",
                "environment_variable": "OPENAI_API_KEY",
            }),
        ))
        .await
        .expect("custom-origin environment draft response");
    assert_eq!(custom_origin.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let intended = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/test-connection",
            "provider-environment-allowlist",
            json!({
                "name": "Official environment draft",
                "provider_type": "openai",
                "base_url": "https://api.openai.com/v1",
                "auth_method": "environment",
                "environment_variable": "OPENAI_API_KEY",
            }),
        ))
        .await
        .expect("official environment draft response");
    assert_eq!(intended.status(), StatusCode::OK);
    let intended = response_json(intended).await;
    assert_eq!(intended["status"], "needs_credentials");
    assert_eq!(intended["probed"], false);

    let kimi = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/test-connection",
            "provider-environment-allowlist",
            json!({
                "name": "Official Kimi environment draft",
                "provider_type": "openai_compatible",
                "base_url": "https://api.kimi.com/coding/v1",
                "auth_method": "environment",
                "environment_variable": "KIMI_API_KEY",
            }),
        ))
        .await
        .expect("official Kimi environment draft response");
    assert_eq!(kimi.status(), StatusCode::OK);
    let kimi = response_json(kimi).await;
    assert_eq!(kimi["status"], "needs_credentials");
    assert_eq!(kimi["probed"], false);

    for (name, base_url, environment_variable) in [
        (
            "Wrong Kimi variable",
            "https://api.kimi.com/coding/v1",
            "OPENAI_API_KEY",
        ),
        (
            "Custom Kimi origin",
            "https://api.example.test/v1",
            "KIMI_API_KEY",
        ),
    ] {
        let rejected = app
            .clone()
            .oneshot(authenticated_json_request(
                "POST",
                "/api/v1/llm-providers/test-connection",
                "provider-environment-allowlist",
                json!({
                    "name": name,
                    "provider_type": "openai_compatible",
                    "base_url": base_url,
                    "auth_method": "environment",
                    "environment_variable": environment_variable,
                }),
            ))
            .await
            .expect("invalid Kimi environment draft response");
        assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn loopback_environment_provider_probe_sends_resolved_credential() {
    const ENVIRONMENT_VARIABLE: &str = "OPENAI_API_KEY";
    let environment_value = "test-loopback-environment-provider-secret";
    let _environment_lock = PROVIDER_ENVIRONMENT_TEST_LOCK.lock().await;
    let _environment = ScopedEnvironmentVariable::set(ENVIRONMENT_VARIABLE, environment_value);
    let (provider_base_url, observed_authorizations, provider_shutdown) =
        spawn_authorized_provider_model_server(environment_value, &["model-a"]).await;
    let state = test_state("provider-loopback-environment-secret");
    let app = local_router(state);

    let response = app
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/test-connection",
            "provider-loopback-environment-secret",
            json!({
                "name": "Loopback environment draft",
                "provider_type": "openai",
                "base_url": provider_base_url,
                "auth_method": "environment",
                "environment_variable": ENVIRONMENT_VARIABLE,
            }),
        ))
        .await
        .expect("loopback environment draft response");

    assert_eq!(response.status(), StatusCode::OK);
    let response = response_json(response).await;
    assert_eq!(response["status"], "healthy");
    assert_eq!(response["probed"], true);
    assert_eq!(response["catalog"]["models"]["chat"], json!(["model-a"]));
    assert!(!response.to_string().contains(environment_value));
    assert_eq!(
        observed_authorizations
            .lock()
            .expect("observed loopback provider authorizations")
            .as_slice(),
        [format!("Bearer {environment_value}")]
    );
    provider_shutdown.send(()).ok();
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn environment_provider_reference_never_persists_the_resolved_value() {
    const ENVIRONMENT_VARIABLE: &str = "OPENAI_API_KEY";
    let _environment_lock = PROVIDER_ENVIRONMENT_TEST_LOCK.lock().await;
    let environment_value = "test-environment-provider-reference-secret";
    let _environment = ScopedEnvironmentVariable::set(ENVIRONMENT_VARIABLE, environment_value);
    let state = test_state("provider-environment-secret");
    let app = local_router(Arc::clone(&state));

    let response = app
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "provider-environment-secret",
            json!({
                "provider_type": "openai",
                "base_url": "http://127.0.0.1:9/v1",
                "auth_method": "environment",
                "environment_variable": ENVIRONMENT_VARIABLE,
                "llm_model": "model-a",
                "is_active": true,
                "expected_revision": 0
            }),
        ))
        .await
        .expect("environment provider update response");

    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let updated = response_json(response).await;
    assert_eq!(updated["auth_method"], "environment");
    assert_eq!(updated["environment_variable"], ENVIRONMENT_VARIABLE);
    assert_eq!(updated["credential_source"], "environment");
    assert_eq!(updated["credential_configured"], true);
    assert!(!updated.to_string().contains(environment_value));

    let persisted = state
        .session_store
        .managed_resource(
            ManagedResourceKind::Provider,
            "tenant",
            "local",
            "local-runtime",
        )
        .expect("persisted provider")
        .expect("local runtime provider");
    assert_eq!(persisted["environment_variable"], ENVIRONMENT_VARIABLE);
    assert!(!persisted.to_string().contains(environment_value));

    let key = ProviderRuntimeKey {
        tenant_id: "local".to_string(),
        provider_id: "local-runtime".to_string(),
    };
    let runtime = state.provider_runtime.lock().expect("provider runtime");
    assert_eq!(
        runtime.credentials.get(&key).map(String::as_str),
        Some(environment_value)
    );
    assert!(runtime.configured_credentials.contains(&key));
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn environment_provider_can_be_re_enabled_after_disable() {
    const ENVIRONMENT_VARIABLE: &str = "OPENAI_API_KEY";
    let _environment_lock = PROVIDER_ENVIRONMENT_TEST_LOCK.lock().await;
    let environment_value = "test-environment-provider-re-enable-secret";
    let _environment = ScopedEnvironmentVariable::set(ENVIRONMENT_VARIABLE, environment_value);
    let state = test_state("provider-environment-re-enable");
    let app = local_router(Arc::clone(&state));
    let mutation = |expected_revision: u64, is_active: bool| {
        json!({
            "name": "QA OpenAI Environment",
            "provider_type": "openai",
            "base_url": "http://127.0.0.1:9/v1",
            "auth_method": "environment",
            "environment_variable": ENVIRONMENT_VARIABLE,
            "llm_model": "model-a",
            "allowed_models": ["model-a"],
            "is_active": is_active,
            "expected_revision": expected_revision,
        })
    };

    let enable = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "provider-environment-re-enable",
            mutation(0, true),
        ))
        .await
        .expect("enable environment provider response");
    assert_eq!(enable.status(), StatusCode::OK);
    let enabled = response_json(enable).await;
    assert_eq!(enabled["revision"], 1);
    assert_eq!(enabled["is_active"], true);
    assert_eq!(enabled["credential_configured"], true);

    let disable = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "provider-environment-re-enable",
            mutation(1, false),
        ))
        .await
        .expect("disable environment provider response");
    assert_eq!(disable.status(), StatusCode::OK);
    let disabled = response_json(disable).await;
    assert_eq!(disabled["revision"], 2);
    assert_eq!(disabled["is_active"], false);
    assert_eq!(disabled["credential_configured"], true);

    let key = ProviderRuntimeKey {
        tenant_id: "local".to_string(),
        provider_id: "local-runtime".to_string(),
    };
    {
        let runtime = state.provider_runtime.lock().expect("provider runtime");
        assert!(!runtime.credentials.contains_key(&key));
        assert!(runtime.configured_credentials.contains(&key));
    }

    let re_enable = app
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "provider-environment-re-enable",
            mutation(2, true),
        ))
        .await
        .expect("re-enable environment provider response");
    assert_eq!(re_enable.status(), StatusCode::OK);
    let re_enabled = response_json(re_enable).await;
    assert_eq!(re_enabled["revision"], 3);
    assert_eq!(re_enabled["is_active"], true);
    assert_eq!(re_enabled["credential_configured"], true);
    assert!(!re_enabled.to_string().contains(environment_value));

    let runtime = state.provider_runtime.lock().expect("provider runtime");
    assert_eq!(
        runtime.credentials.get(&key).map(String::as_str),
        Some(environment_value)
    );
    assert!(runtime.configured_credentials.contains(&key));
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn environment_provider_reference_survives_restart_without_persisting_the_value() {
    const ENVIRONMENT_VARIABLE: &str = "OPENAI_API_KEY";
    let _environment_lock = PROVIDER_ENVIRONMENT_TEST_LOCK.lock().await;
    let environment_value = "test-environment-provider-restart-secret";
    let _environment = ScopedEnvironmentVariable::set(ENVIRONMENT_VARIABLE, environment_value);
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create environment restart test root");
    let store_path = root.join("sessions.db");
    let workspace_root = root.join("workspace");
    std::fs::create_dir_all(&workspace_root).expect("create environment workspace root");
    let credential = "environment-restart-session";

    {
        let store = DesktopSessionStore::open(&store_path).expect("open session store");
        let provider_credentials = ProviderCredentialBroker::in_memory(store.installation_id())
            .expect("provider credential broker");
        let state = Arc::new(
            LocalRuntimeState::new_with_provider_credentials(
                workspace_root.clone(),
                LocalToolHost::new(&workspace_root).expect("tool host"),
                Arc::new(SqliteCheckpointStore::in_memory().expect("checkpoints")),
                credential.to_string(),
                store,
                provider_credentials,
            )
            .expect("runtime state"),
        );
        state
            .session_store
            .seed_test_session(credential)
            .expect("test session");
        let app = local_router(state);
        let update = app
            .clone()
            .oneshot(authenticated_json_request(
                "PUT",
                "/api/v1/llm-providers/local-runtime",
                credential,
                json!({
                    "provider_type": "openai",
                    "base_url": "https://api.openai.com/v1",
                    "auth_method": "environment",
                    "environment_variable": ENVIRONMENT_VARIABLE,
                    "llm_model": "model-a",
                    "is_active": true,
                    "expected_revision": 0
                }),
            ))
            .await
            .expect("configure environment provider");
        assert_eq!(update.status(), axum::http::StatusCode::OK);

        let select = app
            .oneshot(authenticated_json_request(
                "PUT",
                "/api/v1/llm-providers/local-runtime/runtime-selection",
                credential,
                json!({ "expected_revision": 1, "expected_policy_revision": 0 }),
            ))
            .await
            .expect("select environment provider");
        assert_eq!(select.status(), axum::http::StatusCode::OK);
    }

    let store = DesktopSessionStore::open(&store_path).expect("reopen session store");
    let provider_credentials = ProviderCredentialBroker::in_memory(store.installation_id())
        .expect("restored provider credential broker");
    let state = Arc::new(
        LocalRuntimeState::new_with_provider_credentials(
            workspace_root.clone(),
            LocalToolHost::new(&workspace_root).expect("restored tool host"),
            Arc::new(SqliteCheckpointStore::in_memory().expect("restored checkpoints")),
            credential.to_string(),
            store,
            provider_credentials,
        )
        .expect("restored runtime state"),
    );
    let runtime_key = ProviderRuntimeKey {
        tenant_id: "local".to_string(),
        provider_id: "local-runtime".to_string(),
    };
    let runtime = state.provider_runtime.lock().expect("provider runtime");
    assert_eq!(
        runtime.credentials.get(&runtime_key).map(String::as_str),
        Some(environment_value)
    );
    assert!(runtime.configured_credentials.contains(&runtime_key));
    assert_eq!(
        runtime.selections.get("local"),
        Some(&"local-runtime".to_string())
    );
    drop(runtime);

    let persisted = state
        .session_store
        .managed_resource(
            ManagedResourceKind::Provider,
            "tenant",
            "local",
            "local-runtime",
        )
        .expect("persisted provider")
        .expect("local runtime provider");
    assert_eq!(persisted["environment_variable"], ENVIRONMENT_VARIABLE);
    assert!(!persisted.to_string().contains(environment_value));
    drop(state);

    for path in [
        store_path.clone(),
        store_path.with_extension("db-wal"),
        store_path.with_extension("db-shm"),
    ] {
        if !path.exists() {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read provider database artifact");
        assert!(
            !bytes
                .windows(environment_value.len())
                .any(|window| window == environment_value.as_bytes()),
            "environment credential leaked into {}",
            path.display()
        );
    }
    std::fs::remove_dir_all(root).expect("remove environment restart test root");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn provider_model_catalog_is_static_structured_and_source_attributed() {
    let state = test_state("provider-catalog-secret");
    let app = local_router(state);

    let response = app
        .clone()
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/models/openai",
            "provider-catalog-secret",
            json!({}),
        ))
        .await
        .expect("provider catalog response");

    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(
        response_json(response).await,
        json!({
            "provider_type": "openai",
            "models": {
                "chat": ["gpt-6-astra", "gpt-6.1-sol", "gpt-6-luna", "gpt-4o", "gpt-4o-mini"],
                "embedding": ["text-embedding-3-small", "text-embedding-3-large"],
                "rerank": []
            },
            "source": "static-fallback"
        })
    );

    let compatible = app
        .clone()
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/models/openai_compatible",
            "provider-catalog-secret",
            json!({}),
        ))
        .await
        .expect("OpenAI-compatible catalog response");
    assert_eq!(compatible.status(), axum::http::StatusCode::OK);
    assert_eq!(
        response_json(compatible).await,
        json!({
            "provider_type": "openai_compatible",
            "models": { "chat": [], "embedding": [], "rerank": [] },
            "source": null
        })
    );

    let unsupported = app
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/models/unknown-provider",
            "provider-catalog-secret",
            json!({}),
        ))
        .await
        .expect("unsupported catalog response");
    assert_eq!(
        unsupported.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn provider_put_health_and_usage_routes_match_desktop_client_contract() {
    let (provider_base_url, provider_shutdown) =
        spawn_provider_model_server(&["model-a", "model-b"]).await;
    let state = test_state("provider-contract-secret");
    state
        .session_store
        .put_managed_resource(
            ManagedResourceKind::Provider,
            "tenant",
            "another-tenant",
            "other-tenant-provider",
            "active",
            None,
            json!({
                "id": "other-tenant-provider",
                "tenant_id": "another-tenant",
                "provider_type": "openai",
                "is_active": true,
                "revision": 0
            }),
            Utc::now().timestamp_millis(),
        )
        .expect("seed another tenant provider");
    let app = local_router(state);

    let update = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "provider-contract-secret",
            json!({
                "provider_type": "openai_compatible",
                "base_url": provider_base_url,
                "auth_method": "none",
                "llm_model": "model-a",
                "is_active": true,
                "expected_revision": 0
            }),
        ))
        .await
        .expect("PUT provider response");
    assert_eq!(update.status(), axum::http::StatusCode::OK);
    let updated = response_json(update).await;
    assert_eq!(updated["revision"], 1);
    assert!(!updated.to_string().contains("provider-contract-key"));

    let health = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/local-runtime/health-check",
            "provider-contract-secret",
            json!({ "expected_revision": 1 }),
        ))
        .await
        .expect("provider health response");
    assert_eq!(health.status(), axum::http::StatusCode::OK);
    let health = response_json(health).await;
    assert_eq!(health["status"], "healthy");
    assert_eq!(health["probed"], true);
    assert!(health["last_check"].is_string());
    assert_eq!(health["provider"]["health_status"], "healthy");
    assert_eq!(
        health["catalog"]["models"]["chat"],
        json!(["model-a", "model-b"])
    );

    let discovery = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/local-runtime/models/discover",
            "provider-contract-secret",
            json!({ "expected_revision": 1 }),
        ))
        .await
        .expect("provider model discovery response");
    assert_eq!(discovery.status(), axum::http::StatusCode::OK);
    let discovery = response_json(discovery).await;
    assert_eq!(discovery["source"], "provider-api");
    assert_eq!(discovery["provider_id"], "local-runtime");
    assert_eq!(discovery["models"]["chat"], json!(["model-a", "model-b"]));

    let usage = app
        .clone()
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/local-runtime/usage",
            "provider-contract-secret",
            json!({}),
        ))
        .await
        .expect("provider usage response");
    assert_eq!(usage.status(), axum::http::StatusCode::OK);
    assert_eq!(
        response_json(usage).await,
        json!({
            "provider_id": "local-runtime",
            "tenant_id": "local",
            "availability": "available",
            "statistics": []
        })
    );

    let unknown_usage = app
        .clone()
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/missing-provider/usage",
            "provider-contract-secret",
            json!({}),
        ))
        .await
        .expect("unknown provider usage response");
    assert_eq!(unknown_usage.status(), axum::http::StatusCode::NOT_FOUND);

    let cross_tenant_usage = app
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/other-tenant-provider/usage",
            "provider-contract-secret",
            json!({}),
        ))
        .await
        .expect("cross-tenant provider usage response");
    assert_eq!(
        cross_tenant_usage.status(),
        axum::http::StatusCode::NOT_FOUND
    );
    provider_shutdown.send(()).ok();
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn draft_provider_probe_discovers_models_without_persisting() {
    let _environment_lock = PROVIDER_ENVIRONMENT_TEST_LOCK.lock().await;
    let _missing_environment = ScopedEnvironmentVariable::set("OPENAI_API_KEY", " ");
    let (provider_base_url, provider_shutdown) =
        spawn_provider_model_server(&["draft-model-a", "draft-model-b"]).await;
    let state = test_state("provider-draft-secret");
    let app = local_router(state);

    let valid = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/test-connection",
            "provider-draft-secret",
            json!({
                "name": "Draft provider",
                "provider_type": "openai_compatible",
                "base_url": provider_base_url,
                "auth_method": "none",
                "is_active": true
            }),
        ))
        .await
        .expect("valid draft response");
    assert_eq!(valid.status(), axum::http::StatusCode::OK);
    let validation = response_json(valid).await;
    assert_eq!(validation["provider"], Value::Null);
    assert_eq!(validation["status"], "healthy");
    assert_eq!(validation["probed"], true);
    assert!(!validation.to_string().contains("draft-provider-key"));
    assert!(validation["last_check"].is_string());
    assert_eq!(validation["catalog"]["source"], "provider-api");
    assert_eq!(
        validation["catalog"]["models"]["chat"],
        json!(["draft-model-a", "draft-model-b"])
    );

    let missing_credential = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/test-connection",
            "provider-draft-secret",
            json!({
                "name": "Draft provider",
                "provider_type": "openai",
                "base_url": "https://api.example.test/v1",
                "auth_method": "api_key",
                "is_active": true
            }),
        ))
        .await
        .expect("missing credential draft response");
    assert_eq!(missing_credential.status(), axum::http::StatusCode::OK);
    let missing_credential = response_json(missing_credential).await;
    assert_eq!(missing_credential["status"], "needs_credentials");
    assert_eq!(missing_credential["probed"], false);

    let missing_environment = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/test-connection",
            "provider-draft-secret",
            json!({
                "name": "Environment draft provider",
                "provider_type": "openai",
                "base_url": "https://api.openai.com/v1",
                "auth_method": "environment",
                "environment_variable": "OPENAI_API_KEY",
                "is_active": true
            }),
        ))
        .await
        .expect("missing environment credential response");
    assert_eq!(missing_environment.status(), axum::http::StatusCode::OK);
    let missing_environment = response_json(missing_environment).await;
    assert_eq!(missing_environment["status"], "needs_credentials");
    assert_eq!(missing_environment["probed"], false);
    assert_eq!(missing_environment["error_code"], "credential_unavailable");

    let invalid_environment = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/test-connection",
            "provider-draft-secret",
            json!({
                "name": "Invalid environment draft provider",
                "provider_type": "openai",
                "base_url": "https://api.example.test/v1",
                "auth_method": "environment",
                "environment_variable": "OPENAI_API_KEY;invalid",
                "is_active": true
            }),
        ))
        .await
        .expect("invalid environment reference response");
    assert_eq!(
        invalid_environment.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    );

    let invalid_endpoint = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/test-connection",
            "provider-draft-secret",
            json!({
                "name": "Draft provider",
                "provider_type": "openai",
                "base_url": "file:///tmp/not-an-http-endpoint",
                "auth_method": "api_key",
                "api_key": "draft-provider-key",
                "is_active": true
            }),
        ))
        .await
        .expect("invalid endpoint draft response");
    assert_eq!(
        invalid_endpoint.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    );

    let providers = app
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/",
            "provider-draft-secret",
            json!({}),
        ))
        .await
        .expect("provider list response");
    assert_eq!(providers.status(), axum::http::StatusCode::OK);
    let providers = response_json(providers).await;
    assert_eq!(providers.as_array().map(Vec::len), Some(1));
    assert!(!providers.to_string().contains("Draft provider"));
    provider_shutdown.send(()).ok();
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn unavailable_credential_store_rejects_provider_update_without_mutating_runtime_or_db() {
    let root = test_root();
    let tool_host = LocalToolHost::new(&root).expect("tool host");
    let checkpoints = Arc::new(SqliteCheckpointStore::in_memory().expect("checkpoints"));
    let session_store = DesktopSessionStore::in_memory().expect("session store");
    let provider_credentials = ProviderCredentialBroker::new(
        Arc::new(UnavailableProviderCredentialStore),
        session_store.installation_id(),
    )
    .expect("unavailable credential broker");
    let state = Arc::new(
        LocalRuntimeState::new_with_provider_credentials(
            root,
            tool_host,
            checkpoints,
            "unavailable-vault-session".to_string(),
            session_store,
            provider_credentials,
        )
        .expect("local runtime state"),
    );
    state
        .session_store
        .seed_test_session("unavailable-vault-session")
        .expect("authenticated test session");

    let response = local_router(Arc::clone(&state))
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "unavailable-vault-session",
            json!({
                "provider_type": "openai",
                "base_url": "https://api.example.test/v1",
                "auth_method": "api_key",
                "api_key": "must-never-be-persisted",
                "llm_model": "model-a",
                "is_active": true,
                "expected_revision": 0
            }),
        ))
        .await
        .expect("provider update response");

    assert_eq!(
        response.status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    let error = response_json(response).await;
    assert_eq!(error["code"], "provider_credential_store_unavailable");
    assert!(!error.to_string().contains("must-never-be-persisted"));
    let persisted = state
        .session_store
        .managed_resource(
            ManagedResourceKind::Provider,
            "tenant",
            "local",
            "local-runtime",
        )
        .expect("persisted provider")
        .expect("seeded provider");
    assert_eq!(persisted["revision"], 0);
    assert_eq!(persisted["is_active"], false);
    assert!(!persisted.to_string().contains("must-never-be-persisted"));
    assert!(state
        .provider_runtime
        .lock()
        .expect("provider runtime")
        .credentials
        .is_empty());
}

#[test]
fn provider_credential_store_errors_have_stable_safe_reason_codes() {
    let cases = [
        (
            ProviderCredentialStoreError::Unavailable,
            StatusCode::SERVICE_UNAVAILABLE,
            "provider_credential_store_unavailable",
        ),
        (
            ProviderCredentialStoreError::InvalidRecord,
            StatusCode::INTERNAL_SERVER_ERROR,
            "provider_credential_store_invalid_record",
        ),
        (
            ProviderCredentialStoreError::UnsupportedVersion,
            StatusCode::INTERNAL_SERVER_ERROR,
            "provider_credential_store_unsupported_version",
        ),
        (
            ProviderCredentialStoreError::CorruptRecord,
            StatusCode::INTERNAL_SERVER_ERROR,
            "provider_credential_store_integrity_failure",
        ),
    ];
    for (error, expected_status, expected_code) in cases {
        let (status, Json(payload)) = provider_credential_store_error(error);
        assert_eq!(status, expected_status);
        assert_eq!(payload["code"], expected_code);
        assert!(payload["detail"].as_str().is_some_and(|detail| {
            !detail.contains("credential value") && !detail.contains("secret")
        }));
    }
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn provider_endpoints_reject_invalid_or_unsafe_transport_before_persistence() {
    let state = test_state("provider-endpoint-secret");
    let app = local_router(state);

    for invalid_base_url in [
        "https://",
        "https://user:password@example.test/v1",
        "https://api.example.test/v1?token=secret",
        "https://api.example.test/v1#fragment",
        "http://api.example.test/v1",
    ] {
        let response = app
            .clone()
            .oneshot(authenticated_json_request(
                "POST",
                "/api/v1/llm-providers/test-connection",
                "provider-endpoint-secret",
                json!({
                    "name": "Unsafe draft",
                    "provider_type": "openai",
                    "base_url": invalid_base_url,
                    "auth_method": "api_key",
                    "api_key": "provider-endpoint-key",
                    "is_active": true
                }),
            ))
            .await
            .expect("unsafe draft response");
        assert_eq!(
            response.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "unsafe endpoint should be rejected: {invalid_base_url}"
        );
        assert!(!response_json(response)
            .await
            .to_string()
            .contains("provider-endpoint-key"));
    }

    let local_http = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/test-connection",
            "provider-endpoint-secret",
            json!({
                "name": "Local runtime",
                "provider_type": "openai_compatible",
                "base_url": "http://127.0.0.1:11434/v1",
                "auth_method": "none",
                "is_active": true
            }),
        ))
        .await
        .expect("local HTTP draft response");
    assert_eq!(local_http.status(), axum::http::StatusCode::OK);

    let unsafe_update = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "provider-endpoint-secret",
            json!({
                "base_url": "https://user:password@example.test/v1",
                "auth_method": "api_key",
                "expected_revision": 0
            }),
        ))
        .await
        .expect("unsafe update response");
    assert_eq!(
        unsafe_update.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    );

    let unsafe_create = app
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/",
            "provider-endpoint-secret",
            json!({
                "name": "Unsafe provider",
                "provider_type": "openai_compatible",
                "base_url": "http://api.example.test/v1",
                "auth_method": "none",
                "llm_model": "model-a",
                "is_active": true
            }),
        ))
        .await
        .expect("unsafe create response");
    assert_eq!(
        unsafe_create.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn provider_mutation_is_revision_guarded_and_never_reuses_another_provider_key() {
    let state = test_state("provider-secret");
    let app = local_router(Arc::clone(&state));

    let missing_revision = app
        .clone()
        .oneshot(authenticated_json_request(
            "PATCH",
            "/api/v1/llm-providers/local-runtime",
            "provider-secret",
            json!({
                "provider_type": "openai",
                "base_url": "https://api.example.test/v1",
                "auth_method": "api_key",
                "llm_model": "model-a",
                "is_active": true,
                "api_key": "provider-key-a"
            }),
        ))
        .await
        .expect("missing revision response");
    assert_eq!(
        missing_revision.status(),
        axum::http::StatusCode::PRECONDITION_REQUIRED
    );

    let activate_a = app
        .clone()
        .oneshot(authenticated_json_request(
            "PATCH",
            "/api/v1/llm-providers/local-runtime",
            "provider-secret",
            json!({
                "provider_type": "openai",
                "base_url": "https://api.example.test/v1",
                "auth_method": "api_key",
                "llm_model": "model-a",
                "is_active": true,
                "api_key": "provider-key-a",
                "expected_revision": 0
            }),
        ))
        .await
        .expect("activate provider A");
    assert_eq!(activate_a.status(), axum::http::StatusCode::OK);
    let activated_a = response_json(activate_a).await;
    assert_eq!(activated_a["credential_configured"], true);
    assert_eq!(activated_a["revision"], 1);
    assert!(!activated_a.to_string().contains("provider-key-a"));

    let activate_b = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/",
            "provider-secret",
            json!({
                "name": "Provider B",
                "provider_type": "openai",
                "base_url": "https://api-b.example.test/v1",
                "llm_model": "model-b",
                "is_active": true
            }),
        ))
        .await
        .expect("activate provider B");
    assert_eq!(activate_b.status(), axum::http::StatusCode::OK);
    let activated_b = response_json(activate_b).await;
    assert_eq!(activated_b["credential_configured"], false);
    assert_eq!(activated_b["health_status"], "needs_credentials");
    let provider_b_id = activated_b["id"].as_str().expect("provider B id");
    let select_b = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            &format!("/api/v1/llm-providers/{provider_b_id}/runtime-selection"),
            "provider-secret",
            json!({ "expected_revision": 0, "expected_policy_revision": 0 }),
        ))
        .await
        .expect("select provider B without credentials");
    assert_eq!(
        select_b.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    );

    let select_a = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime/runtime-selection",
            "provider-secret",
            json!({ "expected_revision": 1, "expected_policy_revision": 0 }),
        ))
        .await
        .expect("select provider A");
    assert_eq!(select_a.status(), axum::http::StatusCode::OK);
    assert_eq!(response_json(select_a).await["credential_configured"], true);

    let reactivate_a = app
        .clone()
        .oneshot(authenticated_json_request(
            "PATCH",
            "/api/v1/llm-providers/local-runtime",
            "provider-secret",
            json!({
                "is_active": true,
                "expected_revision": 1
            }),
        ))
        .await
        .expect("reactivate provider A without a new credential");
    assert_eq!(reactivate_a.status(), axum::http::StatusCode::OK);
    let reactivated_a = response_json(reactivate_a).await;
    assert_eq!(reactivated_a["credential_configured"], true);
    assert_eq!(reactivated_a["health_status"], "configuration_valid");
    assert_eq!(reactivated_a["runtime_selected"], true);
    assert_eq!(reactivated_a["revision"], 2);

    let disable_a = app
        .oneshot(authenticated_json_request(
            "PATCH",
            "/api/v1/llm-providers/local-runtime",
            "provider-secret",
            json!({ "is_active": false, "expected_revision": 2 }),
        ))
        .await
        .expect("disable active provider");
    assert_eq!(disable_a.status(), axum::http::StatusCode::OK);
    let disabled_a = response_json(disable_a).await;
    assert_eq!(disabled_a["is_active"], false);
    assert_eq!(disabled_a["runtime_selected"], false);
    assert_eq!(disabled_a["credential_configured"], true);
    assert_eq!(disabled_a["revision"], 3);
    let runtime = state.provider_runtime.lock().expect("provider runtime");
    let key = ProviderRuntimeKey {
        tenant_id: "local".to_string(),
        provider_id: "local-runtime".to_string(),
    };
    assert!(!runtime.bindings.contains_key(&key));
    assert!(!runtime.credentials.contains_key(&key));
    assert!(runtime.configured_credentials.contains(&key));
    assert!(!runtime.selections.contains_key("local"));
    drop(runtime);
    assert_eq!(
        state
            .session_store
            .list_selected_llm_providers()
            .expect("persisted provider selections"),
        Vec::<(String, String)>::new()
    );

    let persisted = state
        .session_store
        .managed_resource(
            ManagedResourceKind::Provider,
            "tenant",
            "local",
            "local-runtime",
        )
        .expect("persisted provider")
        .expect("local runtime provider");
    assert_eq!(persisted["is_active"], false);
    assert_eq!(persisted["revision"], 3);
    assert!(!persisted.to_string().contains("provider-key-a"));
    assert!(persisted.get("api_key").is_none());
}

#[test]
fn local_runtime_config_accepts_only_workspace_root() {
    let workspace_only = serde_json::from_value::<LocalRuntimeConfig>(json!({
        "workspace_root": "/tmp/agistack-workspace"
    }));
    assert!(workspace_only.is_ok());

    for legacy_field in ["provider", "base_url", "model", "api_key"] {
        let mut value = json!({ "workspace_root": "/tmp/agistack-workspace" });
        value[legacy_field] = json!("legacy-runtime-value");
        assert!(
            serde_json::from_value::<LocalRuntimeConfig>(value).is_err(),
            "legacy runtime field must be rejected: {legacy_field}"
        );
    }
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn provider_connection_update_requires_explicit_idempotent_runtime_selection() {
    let state = test_state("explicit-provider-selection-secret");
    let app = local_router(Arc::clone(&state));

    let update = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "explicit-provider-selection-secret",
            json!({
                "provider_type": "openai",
                "base_url": "https://api.example.test/v1",
                "auth_method": "api_key",
                "llm_model": "model-a",
                "is_active": true,
                "api_key": "explicit-provider-key",
                "expected_revision": 0
            }),
        ))
        .await
        .expect("update provider connection");
    assert_eq!(update.status(), axum::http::StatusCode::OK);
    let updated = response_json(update).await;
    assert_eq!(updated["runtime_selected"], false);
    assert_eq!(updated["credential_configured"], true);

    for expected_policy_revision in [0, 1] {
        let selection = app
            .clone()
            .oneshot(authenticated_json_request(
                "PUT",
                "/api/v1/llm-providers/local-runtime/runtime-selection",
                "explicit-provider-selection-secret",
                json!({
                    "expected_revision": 1,
                    "expected_policy_revision": expected_policy_revision
                }),
            ))
            .await
            .expect("select provider runtime");
        assert_eq!(selection.status(), axum::http::StatusCode::OK);
        let selected = response_json(selection).await;
        assert_eq!(selected["id"], "local-runtime");
        assert_eq!(selected["runtime_selected"], true);
        assert_eq!(selected["revision"], 1);
    }
    let stale_selection = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime/runtime-selection",
            "explicit-provider-selection-secret",
            json!({ "expected_revision": 0, "expected_policy_revision": 1 }),
        ))
        .await
        .expect("stale selection response");
    assert_eq!(stale_selection.status(), axum::http::StatusCode::CONFLICT);

    let create_other = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/",
            "explicit-provider-selection-secret",
            json!({
                "name": "Provider B",
                "provider_type": "openai",
                "base_url": "https://api-b.example.test/v1",
                "auth_method": "api_key",
                "api_key": "provider-b-key",
                "llm_model": "model-b",
                "is_active": true
            }),
        ))
        .await
        .expect("create another active connection");
    assert_eq!(create_other.status(), axum::http::StatusCode::OK);
    let other = response_json(create_other).await;
    assert_eq!(other["runtime_selected"], false);

    let providers = app
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/",
            "explicit-provider-selection-secret",
            json!({}),
        ))
        .await
        .expect("list providers");
    let providers = response_json(providers).await;
    let local = providers
        .as_array()
        .expect("provider array")
        .iter()
        .find(|provider| provider["id"] == "local-runtime")
        .expect("selected provider");
    assert_eq!(local["runtime_selected"], true);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn runtime_status_is_sorted_and_never_exposes_provider_transport_or_credentials() {
    let state = test_state("runtime-provider-projection-secret");
    let app = local_router(Arc::clone(&state));

    let local_update = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "runtime-provider-projection-secret",
            json!({
                "provider_type": "openai",
                "base_url": "https://local.example.test/v1",
                "auth_method": "api_key",
                "llm_model": "local-model",
                "is_active": true,
                "api_key": "local-projection-key",
                "expected_revision": 0
            }),
        ))
        .await
        .expect("configure local tenant provider");
    assert_eq!(local_update.status(), axum::http::StatusCode::OK);
    let local_selection = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime/runtime-selection",
            "runtime-provider-projection-secret",
            json!({ "expected_revision": 1, "expected_policy_revision": 0 }),
        ))
        .await
        .expect("select local tenant provider");
    assert_eq!(local_selection.status(), axum::http::StatusCode::OK);

    let authenticated = state
        .session_store
        .validate_session_credential(
            "runtime-provider-projection-secret",
            Utc::now().timestamp_millis(),
        )
        .expect("validate session")
        .expect("authenticated context");
    state
        .session_store
        .switch_workspace_context(
            &authenticated,
            &ContextSwitchRequest {
                tenant_id: "northstar".to_string(),
                project_id: "desktop-client".to_string(),
                expected_revision: 0,
                idempotency_key: "runtime-provider-projection-switch".to_string(),
            },
            Utc::now().timestamp_millis(),
        )
        .expect("switch tenant context");

    let northstar_update = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "runtime-provider-projection-secret",
            json!({
                "provider_type": "anthropic",
                "base_url": "https://northstar.example.test/v1",
                "auth_method": "api_key",
                "llm_model": "northstar-model",
                "is_active": true,
                "api_key": "northstar-projection-key",
                "expected_revision": 0
            }),
        ))
        .await
        .expect("configure northstar provider with the same provider id");
    assert_eq!(northstar_update.status(), axum::http::StatusCode::OK);
    let northstar_selection = app
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime/runtime-selection",
            "runtime-provider-projection-secret",
            json!({ "expected_revision": 1, "expected_policy_revision": 0 }),
        ))
        .await
        .expect("select northstar tenant provider");
    assert_eq!(northstar_selection.status(), axum::http::StatusCode::OK);

    let service = LocalRuntimeService {
        state,
        api_base_url: "http://127.0.0.1:1".to_string(),
    };
    assert_eq!(
        service
            .state
            .session_store
            .list_selected_llm_providers()
            .expect("tenant provider selections"),
        vec![
            ("local".to_string(), "local-runtime".to_string()),
            ("northstar".to_string(), "local-runtime".to_string()),
        ]
    );
    let status = serde_json::to_value(service.status()).expect("serialize runtime status");
    assert_eq!(
        status["runtime_providers"],
        json!([
            {
                "tenant_id": "local",
                "provider_id": "local-runtime",
                "provider_type": "openai",
                "model": "local-model",
                "credential_configured": true
            },
            {
                "tenant_id": "northstar",
                "provider_id": "local-runtime",
                "provider_type": "anthropic",
                "model": "northstar-model",
                "credential_configured": true
            }
        ])
    );
    let serialized = status["runtime_providers"].to_string();
    for forbidden in [
        "base_url",
        "api_key",
        "local-projection-key",
        "northstar-projection-key",
        "local.example.test",
        "northstar.example.test",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "runtime status leaked forbidden provider data: {forbidden}"
        );
    }
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn signout_preserves_runtime_selection_for_the_next_local_session() {
    let state = test_state("selection-signout-secret");
    let app = local_router(Arc::clone(&state));

    let update = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "selection-signout-secret",
            json!({
                "provider_type": "openai_compatible",
                "base_url": "http://127.0.0.1:11434/v1",
                "auth_method": "none",
                "llm_model": "local-model",
                "is_active": true,
                "expected_revision": 0
            }),
        ))
        .await
        .expect("update provider");
    assert_eq!(update.status(), axum::http::StatusCode::OK);
    let select = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime/runtime-selection",
            "selection-signout-secret",
            json!({ "expected_revision": 1, "expected_policy_revision": 0 }),
        ))
        .await
        .expect("select provider");
    assert_eq!(select.status(), axum::http::StatusCode::OK);

    let signout = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/auth/signout",
            "selection-signout-secret",
            json!({}),
        ))
        .await
        .expect("sign out");
    assert_eq!(signout.status(), axum::http::StatusCode::OK);

    let next_credential = state
        .session_store
        .create_local_session(
            "selection-next-session".to_string(),
            false,
            Utc::now().timestamp_millis(),
        )
        .expect("mint next session")
        .access_token;
    let providers = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/llm-providers/")
                .header("x-agistack-launch", "selection-signout-secret")
                .header("authorization", format!("Bearer {next_credential}"))
                .body(Body::empty())
                .expect("list providers request"),
        )
        .await
        .expect("list providers in next session");
    assert_eq!(providers.status(), axum::http::StatusCode::OK);
    let providers = response_json(providers).await;
    assert_eq!(
        providers[0]["runtime_selected"], true,
        "unexpected provider list: {providers}"
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn active_provider_connection_does_not_appear_in_runtime_status_before_selection() {
    let state = test_state("unselected-runtime-status-secret");
    let app = local_router(Arc::clone(&state));
    let update = app
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "unselected-runtime-status-secret",
            json!({
                "provider_type": "openai_compatible",
                "base_url": "http://127.0.0.1:11434/v1",
                "auth_method": "none",
                "llm_model": "local-model",
                "is_active": true,
                "expected_revision": 0
            }),
        ))
        .await
        .expect("enable provider connection");
    assert_eq!(update.status(), axum::http::StatusCode::OK);

    let service = LocalRuntimeService {
        state,
        api_base_url: "http://127.0.0.1:1".to_string(),
    };
    let status = serde_json::to_value(service.status()).expect("serialize runtime status");
    assert_eq!(status["runtime_providers"], json!([]));
    service.state.mock_llm_enabled.store(0, Ordering::Release);
    let Err(error) = service.state.llm("local").await else {
        panic!("Workspace Core policy must be available before model resolution");
    };
    assert_eq!(error, "Workspace Core policy authority is unavailable");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn stale_provider_update_cannot_clear_authoritative_runtime_selection() {
    let state = test_state("stale-provider-selection-secret");
    let app = local_router(Arc::clone(&state));
    let update = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "stale-provider-selection-secret",
            json!({
                "provider_type": "openai_compatible",
                "base_url": "http://127.0.0.1:11434/v1",
                "auth_method": "none",
                "llm_model": "local-model",
                "is_active": true,
                "expected_revision": 0
            }),
        ))
        .await
        .expect("configure provider");
    assert_eq!(update.status(), axum::http::StatusCode::OK);
    let selection = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime/runtime-selection",
            "stale-provider-selection-secret",
            json!({ "expected_revision": 1, "expected_policy_revision": 0 }),
        ))
        .await
        .expect("select provider");
    assert_eq!(selection.status(), axum::http::StatusCode::OK);

    let stale_disable = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "stale-provider-selection-secret",
            json!({ "is_active": false, "expected_revision": 0 }),
        ))
        .await
        .expect("stale disable response");
    assert_eq!(stale_disable.status(), axum::http::StatusCode::CONFLICT);

    assert_eq!(
        state
            .session_store
            .list_selected_llm_providers()
            .expect("persisted selections"),
        vec![("local".to_string(), "local-runtime".to_string())]
    );
    {
        let runtime = state.provider_runtime.lock().expect("provider runtime");
        assert_eq!(
            runtime.selections.get("local").map(String::as_str),
            Some("local-runtime")
        );
    }

    let providers = app
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/",
            "stale-provider-selection-secret",
            json!({}),
        ))
        .await
        .expect("list providers");
    let providers = response_json(providers).await;
    assert_eq!(providers[0]["runtime_selected"], true);
    assert_eq!(providers[0]["is_active"], true);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn routed_endpoint_change_requires_replacement_credential_atomically() {
    let state = test_state("atomic-provider-credential-secret");
    let app = local_router(Arc::clone(&state));
    let update = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "atomic-provider-credential-secret",
            json!({
                "provider_type": "openai",
                "base_url": "https://old.example.test/v1",
                "auth_method": "api_key",
                "api_key": "old-provider-key",
                "llm_model": "model-a",
                "is_active": true,
                "expected_revision": 0
            }),
        ))
        .await
        .expect("configure old endpoint");
    assert_eq!(update.status(), axum::http::StatusCode::OK);
    let selection = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime/runtime-selection",
            "atomic-provider-credential-secret",
            json!({ "expected_revision": 1, "expected_policy_revision": 0 }),
        ))
        .await
        .expect("select provider");
    assert_eq!(selection.status(), axum::http::StatusCode::OK);

    let endpoint_change = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "atomic-provider-credential-secret",
            json!({
                "base_url": "https://new.example.test/v1",
                "expected_revision": 1
            }),
        ))
        .await
        .expect("change endpoint without credential");
    assert_eq!(
        endpoint_change.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    );
    assert!(response_json(endpoint_change).await["detail"]
        .as_str()
        .is_some_and(|detail| detail.contains("replacement credentials")));

    let key = ProviderRuntimeKey {
        tenant_id: "local".to_string(),
        provider_id: "local-runtime".to_string(),
    };
    {
        let runtime = state.provider_runtime.lock().expect("provider runtime");
        assert_eq!(
            runtime
                .bindings
                .get(&key)
                .map(|binding| binding.base_url.as_str()),
            Some("https://old.example.test/v1")
        );
        assert!(runtime.credentials.contains_key(&key));
    }

    let replacement = app
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "atomic-provider-credential-secret",
            json!({
                "base_url": "https://new.example.test/v1",
                "api_key": "new-provider-key",
                "expected_revision": 1
            }),
        ))
        .await
        .expect("replace credential");
    assert_eq!(replacement.status(), axum::http::StatusCode::OK);
    let replacement = response_json(replacement).await;
    assert_eq!(replacement["credential_configured"], true);
    assert_eq!(replacement["health_status"], "configuration_valid");

    let persisted = state
        .session_store
        .managed_resource(
            ManagedResourceKind::Provider,
            "tenant",
            "local",
            "local-runtime",
        )
        .expect("persisted provider")
        .expect("provider");
    assert!(!persisted.to_string().contains("old-provider-key"));
    assert!(!persisted.to_string().contains("new-provider-key"));
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn runtime_selection_route_allows_electron_put_preflight() {
    let response = local_router(test_state("selection-cors-secret"))
        .oneshot(
            Request::builder()
                .method(Method::OPTIONS)
                .uri("/api/v1/llm-providers/local-runtime/runtime-selection")
                .header("origin", "agistack://app")
                .header("access-control-request-method", "PUT")
                .header(
                    "access-control-request-headers",
                    "authorization,content-type,x-agistack-launch",
                )
                .body(Body::empty())
                .expect("selection preflight request"),
        )
        .await
        .expect("selection preflight response");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert!(response
        .headers()
        .get("access-control-allow-methods")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|methods| methods.split(',').any(|method| method.trim() == "PUT")));
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn workspace_reconfigure_preserves_provider_credentials_and_selection_state() {
    let state = test_state("workspace-config-provider-secret");
    let app = local_router(Arc::clone(&state));
    let update = app
        .clone()
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime",
            "workspace-config-provider-secret",
            json!({
                "provider_type": "openai",
                "base_url": "https://api.example.test/v1",
                "auth_method": "api_key",
                "api_key": "workspace-config-provider-key",
                "llm_model": "model-a",
                "is_active": true,
                "expected_revision": 0
            }),
        ))
        .await
        .expect("configure provider connection");
    assert_eq!(update.status(), axum::http::StatusCode::OK);

    let key = ProviderRuntimeKey {
        tenant_id: "local".to_string(),
        provider_id: "local-runtime".to_string(),
    };
    let before = {
        let runtime = state.provider_runtime.lock().expect("provider runtime");
        let binding = runtime.bindings.get(&key).expect("provider binding");
        (
            runtime.bindings.len(),
            binding.provider_type.clone(),
            binding.base_url.clone(),
            binding.model.clone(),
            runtime.credentials.contains_key(&key),
            runtime.selections.clone(),
        )
    };

    let workspace_root = test_root();
    let config = serde_json::from_value::<LocalRuntimeConfig>(json!({
        "workspace_root": workspace_root
    }))
    .expect("workspace-only runtime config");
    state
        .configure(config, "http://127.0.0.1:1")
        .expect("reconfigure workspace");
    let after = {
        let runtime = state.provider_runtime.lock().expect("provider runtime");
        let binding = runtime.bindings.get(&key).expect("provider binding");
        (
            runtime.bindings.len(),
            binding.provider_type.clone(),
            binding.base_url.clone(),
            binding.model.clone(),
            runtime.credentials.contains_key(&key),
            runtime.selections.clone(),
        )
    };
    assert_eq!(after, before);

    let select = app
        .oneshot(authenticated_json_request(
            "PUT",
            "/api/v1/llm-providers/local-runtime/runtime-selection",
            "workspace-config-provider-secret",
            json!({ "expected_revision": 1, "expected_policy_revision": 0 }),
        ))
        .await
        .expect("select provider after workspace reconfigure");
    assert_eq!(select.status(), axum::http::StatusCode::OK);
    let selected = response_json(select).await;
    assert_eq!(selected["credential_configured"], true);
    assert_eq!(selected["runtime_selected"], true);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn runtime_selection_and_provider_credential_survive_restart_without_secret_exposure() {
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create restart test root");
    let store_path = root.join("sessions.db");
    let workspace_root = root.join("workspace");
    std::fs::create_dir_all(&workspace_root).expect("create workspace root");
    let credential = "restart-provider-selection-secret";
    let first_store = DesktopSessionStore::open(&store_path).expect("open session store");
    let provider_credentials = ProviderCredentialBroker::in_memory(first_store.installation_id())
        .expect("provider credential broker");

    {
        let tool_host = LocalToolHost::new(&workspace_root).expect("tool host");
        let checkpoints = Arc::new(SqliteCheckpointStore::in_memory().expect("checkpoints"));
        let state = Arc::new(
            LocalRuntimeState::new_with_provider_credentials(
                workspace_root.clone(),
                tool_host,
                checkpoints,
                credential.to_string(),
                first_store,
                provider_credentials.clone(),
            )
            .expect("runtime state"),
        );
        state
            .session_store
            .seed_test_session(credential)
            .expect("test session");
        let app = local_router(state);
        let update = app
            .clone()
            .oneshot(authenticated_json_request(
                "PUT",
                "/api/v1/llm-providers/local-runtime",
                credential,
                json!({
                    "provider_type": "openai",
                    "base_url": "https://api.example.test/v1",
                    "auth_method": "api_key",
                    "api_key": "ephemeral-restart-key",
                    "llm_model": "model-a",
                    "is_active": true,
                    "expected_revision": 0
                }),
            ))
            .await
            .expect("configure provider");
        assert_eq!(update.status(), axum::http::StatusCode::OK);
        let select = app
            .oneshot(authenticated_json_request(
                "PUT",
                "/api/v1/llm-providers/local-runtime/runtime-selection",
                credential,
                json!({ "expected_revision": 1, "expected_policy_revision": 0 }),
            ))
            .await
            .expect("select provider");
        assert_eq!(select.status(), axum::http::StatusCode::OK);
        let selected = response_json(select).await;
        assert_eq!(selected["credential_configured"], true);
    }

    let binding_digest =
        provider_credential_binding_digest("openai", "https://api.example.test/v1", "api_key");
    provider_credentials
        .save(
            "local",
            "local-runtime",
            2,
            &binding_digest,
            "uncommitted-crash-window-secret",
        )
        .expect("simulate a credential pre-write before a process crash");
    let recovered_provider_credentials = provider_credentials.clone();

    let store = DesktopSessionStore::open(&store_path).expect("reopen session store");
    let tool_host = LocalToolHost::new(&workspace_root).expect("restored tool host");
    let checkpoints = Arc::new(SqliteCheckpointStore::in_memory().expect("checkpoints"));
    let state = Arc::new(
        LocalRuntimeState::new_with_provider_credentials(
            workspace_root,
            tool_host,
            checkpoints,
            credential.to_string(),
            store,
            provider_credentials,
        )
        .expect("restored runtime state"),
    );
    assert_eq!(
        recovered_provider_credentials
            .load("local", "local-runtime", 2, &binding_digest)
            .expect("load uncommitted credential after recovery"),
        None
    );
    assert_eq!(
        recovered_provider_credentials
            .load("local", "local-runtime", 1, &binding_digest)
            .expect("load authoritative credential after recovery")
            .as_deref(),
        Some("ephemeral-restart-key")
    );
    let service = LocalRuntimeService {
        state: Arc::clone(&state),
        api_base_url: "http://127.0.0.1:1".to_string(),
    };
    let status = serde_json::to_value(service.status()).expect("restored status");
    let runtime_key = ProviderRuntimeKey {
        tenant_id: "local".to_string(),
        provider_id: "local-runtime".to_string(),
    };
    assert_eq!(
        state
            .provider_runtime
            .lock()
            .expect("provider runtime")
            .credentials
            .get(&runtime_key)
            .map(String::as_str),
        Some("ephemeral-restart-key")
    );
    assert_eq!(status["runtime_providers"][0]["tenant_id"], "local");
    assert_eq!(
        status["runtime_providers"][0]["provider_id"],
        "local-runtime"
    );
    assert_eq!(
        status["runtime_providers"][0]["credential_configured"],
        true
    );
    assert!(!status.to_string().contains("ephemeral-restart-key"));

    let providers = local_router(state)
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/",
            credential,
            json!({}),
        ))
        .await
        .expect("list restored providers");
    assert_eq!(providers.status(), axum::http::StatusCode::OK);
    let providers = response_json(providers).await;
    assert_eq!(providers[0]["runtime_selected"], true);
    assert_eq!(providers[0]["credential_configured"], true);
    assert_eq!(providers[0]["health_status"], "configuration_valid");
    assert_eq!(providers[0]["credential_source"], "application_vault");
    assert!(!providers.to_string().contains("ephemeral-restart-key"));
    assert!(!providers
        .to_string()
        .contains("uncommitted-crash-window-secret"));

    drop(service);
    for path in [
        store_path.clone(),
        store_path.with_extension("db-wal"),
        store_path.with_extension("db-shm"),
    ] {
        if !path.exists() {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read provider database artifact");
        assert!(
            !bytes
                .windows(b"ephemeral-restart-key".len())
                .any(|window| window == b"ephemeral-restart-key"),
            "provider credential leaked into {}",
            path.display()
        );
    }
    std::fs::remove_dir_all(root).expect("remove restart test root");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn active_provider_without_selection_row_is_not_inferred_as_runtime() {
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create inference test root");
    let store_path = root.join("sessions.db");
    let workspace_root = root.join("workspace");
    std::fs::create_dir_all(&workspace_root).expect("create workspace root");
    let credential = "no-provider-selection-secret";
    let store = DesktopSessionStore::open(&store_path).expect("open session store");
    store
        .put_managed_resource(
            ManagedResourceKind::Provider,
            "tenant",
            "local",
            "local-runtime",
            "active",
            Some(0),
            json!({
                "id": "local-runtime",
                "name": "Active but unselected",
                "provider_type": "openai_compatible",
                "tenant_id": "local",
                "is_active": true,
                "base_url": "http://127.0.0.1:11434/v1",
                "auth_method": "none",
                "credential_source": "none",
                "credential_configured": false,
                "llm_model": "local-model",
                "allowed_models": ["local-model"],
                "secondary_models": [],
                "health_status": "not_checked",
                "revision": 0
            }),
            Utc::now().timestamp_millis(),
        )
        .expect("enable provider directly without selection");
    store
        .seed_test_session(credential)
        .expect("authenticated session");
    drop(store);

    let store = DesktopSessionStore::open(&store_path).expect("reopen session store");
    let tool_host = LocalToolHost::new(&workspace_root).expect("tool host");
    let checkpoints = Arc::new(SqliteCheckpointStore::in_memory().expect("checkpoints"));
    let state = Arc::new(
        LocalRuntimeState::new(
            workspace_root,
            tool_host,
            checkpoints,
            credential.to_string(),
            store,
        )
        .expect("runtime state"),
    );
    let service = LocalRuntimeService {
        state: Arc::clone(&state),
        api_base_url: "http://127.0.0.1:1".to_string(),
    };
    let status = serde_json::to_value(service.status()).expect("runtime status");
    assert_eq!(status["runtime_providers"], json!([]));

    let providers = local_router(state)
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/",
            credential,
            json!({}),
        ))
        .await
        .expect("list providers");
    let providers = response_json(providers).await;
    assert_eq!(providers[0]["runtime_selected"], false);
    assert_eq!(providers[0]["health_status"], "configuration_valid");

    drop(service);
    std::fs::remove_dir_all(root).expect("remove inference test root");
}

#[test]
fn session_store_migrates_current_schema_without_downgrading_future_versions() {
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create schema test root");
    let old_path = root.join("old.db");
    {
        let connection = rusqlite::Connection::open(&old_path).expect("open old database");
        connection
            .execute_batch("PRAGMA user_version = 10;")
            .expect("mark old schema version");
    }
    let migrated = DesktopSessionStore::open(&old_path).expect("migrate old store");
    let installation_id = migrated.installation_id().to_string();
    drop(migrated);
    let connection = rusqlite::Connection::open(&old_path).expect("inspect migrated store");
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("migrated schema version");
    assert_eq!(version, 31);
    let conversation_llm_route_table: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name = 'desktop_conversation_llm_routes'",
            [],
            |row| row.get(0),
        )
        .expect("conversation LLM route table count");
    assert_eq!(conversation_llm_route_table, 1);
    let provider_create_receipt_table: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name = 'desktop_llm_provider_create_receipts'",
            [],
            |row| row.get(0),
        )
        .expect("provider create receipt table count");
    assert_eq!(provider_create_receipt_table, 1);
    let execution_selection_table: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table'
               AND name = 'desktop_conversation_execution_selections'",
            [],
            |row| row.get(0),
        )
        .expect("execution selection table count");
    assert_eq!(execution_selection_table, 1);
    let selection_table: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name = 'desktop_llm_provider_selections'",
            [],
            |row| row.get(0),
        )
        .expect("provider selection table count");
    assert_eq!(selection_table, 1);
    let usage_table: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name = 'desktop_llm_usage'",
            [],
            |row| row.get(0),
        )
        .expect("provider usage table count");
    assert_eq!(usage_table, 1);
    let credential_alias_table: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name = 'desktop_session_credential_aliases'",
            [],
            |row| row.get(0),
        )
        .expect("session credential alias table count");
    assert_eq!(credential_alias_table, 1);
    let task_session_table: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name = 'desktop_new_task_sessions'",
            [],
            |row| row.get(0),
        )
        .expect("task session table count");
    assert_eq!(task_session_table, 1);
    let task_session_response_column: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('desktop_new_task_sessions')
             WHERE name = 'response_json' AND \"notnull\" = 1",
            [],
            |row| row.get(0),
        )
        .expect("task session response column count");
    assert_eq!(task_session_response_column, 1);
    let task_session_primary_key: Vec<(String, i64)> = connection
        .prepare(
            "SELECT name, pk FROM pragma_table_info('desktop_new_task_sessions')
             WHERE pk > 0 ORDER BY pk ASC",
        )
        .expect("prepare task session primary key inspection")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query task session primary key")
        .collect::<Result<_, _>>()
        .expect("collect task session primary key");
    assert_eq!(
        task_session_primary_key,
        vec![
            ("user_id".to_string(), 1),
            ("tenant_id".to_string(), 2),
            ("project_id".to_string(), 3),
            ("idempotency_key".to_string(), 4),
        ]
    );
    let stored_installation_id: String = connection
        .query_row(
            "SELECT value_text FROM desktop_runtime_metadata WHERE key = 'installation_id'",
            [],
            |row| row.get(0),
        )
        .expect("installation id");
    assert_eq!(stored_installation_id, installation_id);
    drop(connection);

    let reopened = DesktopSessionStore::open(&old_path).expect("reopen migrated store");
    assert_eq!(reopened.installation_id(), installation_id);
    drop(reopened);

    let other_path = root.join("other.db");
    let other = DesktopSessionStore::open(&other_path).expect("open another profile store");
    assert_ne!(other.installation_id(), installation_id);
    drop(other);

    let future_path = root.join("future.db");
    {
        let connection = rusqlite::Connection::open(&future_path).expect("open future database");
        connection
            .execute_batch("PRAGMA user_version = 32;")
            .expect("mark future schema version");
    }
    let error = DesktopSessionStore::open(&future_path)
        .err()
        .expect("future schema must be rejected");
    assert!(error.contains("newer than supported schema version 31"));
    let connection = rusqlite::Connection::open(&future_path).expect("inspect future store");
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("future schema version");
    assert_eq!(version, 32);
    drop(connection);

    std::fs::remove_dir_all(root).expect("remove schema test root");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn tenant_members_can_list_but_cannot_mutate_or_validate_providers() {
    let state = test_state("member-provider-secret");
    let authenticated = state
        .session_store
        .validate_session_credential("member-provider-secret", Utc::now().timestamp_millis())
        .expect("validate session")
        .expect("authenticated context");
    state
        .session_store
        .switch_workspace_context(
            &authenticated,
            &ContextSwitchRequest {
                tenant_id: "orbital".to_string(),
                project_id: "agent-evals".to_string(),
                expected_revision: 0,
                idempotency_key: "switch-member-provider-test".to_string(),
            },
            Utc::now().timestamp_millis(),
        )
        .expect("switch to member tenant");
    let app = local_router(state);

    let list = app
        .clone()
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/llm-providers/",
            "member-provider-secret",
            json!({}),
        ))
        .await
        .expect("member list response");
    assert_eq!(list.status(), axum::http::StatusCode::OK);

    let update = app
        .clone()
        .oneshot(authenticated_json_request(
            "PATCH",
            "/api/v1/llm-providers/local-runtime",
            "member-provider-secret",
            json!({ "is_active": false, "expected_revision": 0 }),
        ))
        .await
        .expect("member update response");
    assert_eq!(update.status(), axum::http::StatusCode::FORBIDDEN);

    let validate = app
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/llm-providers/local-runtime/health-check",
            "member-provider-secret",
            json!({ "expected_revision": 0 }),
        ))
        .await
        .expect("member validation response");
    assert_eq!(validate.status(), axum::http::StatusCode::FORBIDDEN);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn opaque_agent_resources_are_rejected_outside_active_workspace_context() {
    let state = test_state_without_session("launch-secret");
    let credential = state
        .session_store
        .create_local_session(
            "opaque-agent-session".to_string(),
            true,
            Utc::now().timestamp_millis(),
        )
        .expect("mint session")
        .access_token;
    let app = local_router(state);

    let conversation = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/conversations")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", format!("Bearer {credential}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"project_id":"desktop-client","title":"Prototype context","agent_config":{"capability_mode":"code"}}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(conversation.status(), axum::http::StatusCode::OK);
    let body = axum::body::to_bytes(conversation.into_body(), usize::MAX)
        .await
        .expect("conversation body");
    let conversation: Value = serde_json::from_slice(&body).expect("conversation json");
    let conversation_id = conversation["id"].as_str().expect("conversation id");

    let switched = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/workspace-context/switch")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", format!("Bearer {credential}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"tenant_id":"local","project_id":"local-project","expected_revision":0,"idempotency_key":"switch-resource-scope"}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(switched.status(), axum::http::StatusCode::OK);

    let stale_list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/agent/conversations?project_id=desktop-client")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", format!("Bearer {credential}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(stale_list.status(), axum::http::StatusCode::FORBIDDEN);

    let stale_create = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/conversations")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", format!("Bearer {credential}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"project_id":"desktop-client"}"#))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(stale_create.status(), axum::http::StatusCode::FORBIDDEN);

    let stale_conversation = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/conversations/{conversation_id}/messages?project_id=desktop-client"
                ))
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", format!("Bearer {credential}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(
        stale_conversation.status(),
        axum::http::StatusCode::FORBIDDEN
    );

    let active_conversation = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/conversations")
                .header("x-agistack-launch", "launch-secret")
                .header("authorization", format!("Bearer {credential}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"project_id":"local-project","title":"Active context"}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(active_conversation.status(), axum::http::StatusCode::OK);
    let body = axum::body::to_bytes(active_conversation.into_body(), usize::MAX)
        .await
        .expect("active conversation body");
    let active_conversation: Value =
        serde_json::from_slice(&body).expect("active conversation json");
    assert_eq!(active_conversation["tenant_id"], "local");
    assert_eq!(active_conversation["project_id"], "local-project");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn cors_allows_electron_origin_and_rejects_web_origin() {
    let app = local_router(test_state("launch-secret"));
    let get_preflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::OPTIONS)
                .uri("/api/v1/auth/me")
                .header("origin", "agistack://app")
                .header("access-control-request-method", "GET")
                .header(
                    "access-control-request-headers",
                    "authorization,x-agistack-launch",
                )
                .body(Body::empty())
                .expect("authenticated GET preflight request"),
        )
        .await
        .expect("authenticated GET preflight response");
    assert_eq!(get_preflight.status(), axum::http::StatusCode::OK);
    assert_eq!(
        get_preflight
            .headers()
            .get("access-control-allow-origin")
            .and_then(|value| value.to_str().ok()),
        Some("agistack://app")
    );
    assert!(get_preflight
        .headers()
        .get("access-control-allow-methods")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|methods| methods.split(',').any(|method| method.trim() == "GET")));

    let provider_put_preflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::OPTIONS)
                .uri("/api/v1/llm-providers/local-runtime")
                .header("origin", "agistack://app")
                .header("access-control-request-method", "PUT")
                .header(
                    "access-control-request-headers",
                    "authorization,content-type,x-agistack-launch",
                )
                .body(Body::empty())
                .expect("provider PUT preflight request"),
        )
        .await
        .expect("provider PUT preflight response");
    assert_eq!(provider_put_preflight.status(), axum::http::StatusCode::OK);
    assert_eq!(
        provider_put_preflight
            .headers()
            .get("access-control-allow-origin")
            .and_then(|value| value.to_str().ok()),
        Some("agistack://app")
    );
    assert!(provider_put_preflight
        .headers()
        .get("access-control-allow-methods")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|methods| methods.split(',').any(|method| method.trim() == "PUT")));
    let allowed_headers = provider_put_preflight
        .headers()
        .get("access-control-allow-headers")
        .and_then(|value| value.to_str().ok())
        .expect("allowed provider PUT headers");
    for expected in ["authorization", "content-type", "x-agistack-launch"] {
        assert!(allowed_headers
            .split(',')
            .any(|header| header.trim().eq_ignore_ascii_case(expected)));
    }

    let tenant_project_post_preflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::OPTIONS)
                .uri("/api/v1/tenant-projects")
                .header("origin", "http://localhost:5173")
                .header("access-control-request-method", "POST")
                .header(
                    "access-control-request-headers",
                    "authorization,content-type,idempotency-key,x-agistack-launch",
                )
                .body(Body::empty())
                .expect("tenant project POST preflight request"),
        )
        .await
        .expect("tenant project POST preflight response");
    assert_eq!(
        tenant_project_post_preflight.status(),
        axum::http::StatusCode::OK
    );
    let allowed_headers = tenant_project_post_preflight
        .headers()
        .get("access-control-allow-headers")
        .and_then(|value| value.to_str().ok())
        .expect("allowed tenant project POST headers");
    for expected in [
        "authorization",
        "content-type",
        "idempotency-key",
        "x-agistack-launch",
    ] {
        assert!(allowed_headers
            .split(',')
            .any(|header| header.trim().eq_ignore_ascii_case(expected)));
    }

    let workspace_mutation_preflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::OPTIONS)
                .uri(
                    "/api/v1/tenants/local/projects/local-project/workspaces/workspace-1/collaboration/mutations",
                )
                .header("origin", "agistack://app")
                .header("access-control-request-method", "POST")
                .header(
                    "access-control-request-headers",
                    "authorization,content-type,idempotency-key,x-agistack-launch,x-expected-revision",
                )
                .body(Body::empty())
                .expect("workspace mutation POST preflight request"),
        )
        .await
        .expect("workspace mutation POST preflight response");
    assert_eq!(
        workspace_mutation_preflight.status(),
        axum::http::StatusCode::OK
    );
    let allowed_headers = workspace_mutation_preflight
        .headers()
        .get("access-control-allow-headers")
        .and_then(|value| value.to_str().ok())
        .expect("allowed workspace mutation POST headers");
    for expected in [
        "authorization",
        "content-type",
        "idempotency-key",
        "x-agistack-launch",
        "x-expected-revision",
    ] {
        assert!(allowed_headers
            .split(',')
            .any(|header| header.trim().eq_ignore_ascii_case(expected)));
    }

    let allowed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("authorization", "Bearer launch-secret")
                .header("origin", "agistack://app")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(
        allowed
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("agistack://app")
    );

    let rejected = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("authorization", "Bearer launch-secret")
                .header("origin", "https://attacker.example")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert!(rejected
        .headers()
        .get("access-control-allow-origin")
        .is_none());

    let rejected_preflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::OPTIONS)
                .uri("/api/v1/auth/me")
                .header("origin", "https://attacker.example")
                .header("access-control-request-method", "GET")
                .header(
                    "access-control-request-headers",
                    "authorization,x-agistack-launch",
                )
                .body(Body::empty())
                .expect("rejected GET preflight request"),
        )
        .await
        .expect("rejected GET preflight response");
    assert!(rejected_preflight
        .headers()
        .get("access-control-allow-origin")
        .is_none());

    let vite = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("authorization", "Bearer launch-secret")
                .header("origin", "http://127.0.0.1:5173")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(
        vite.headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("http://127.0.0.1:5173")
    );
}

#[test]
fn cors_origins_bind_only_the_exact_validated_renderer_origin() {
    let origins = local_cors_origins(Some("http://localhost:5175"));
    let values = origins
        .iter()
        .filter_map(|origin| origin.to_str().ok())
        .collect::<Vec<_>>();
    assert!(values.contains(&"agistack://app"));
    assert!(values.contains(&"http://localhost:5173"));
    assert!(values.contains(&"http://127.0.0.1:5173"));
    assert!(values.contains(&"http://localhost:5175"));

    for rejected in [
        "https://localhost:5175",
        "http://attacker.example:5175",
        "http://127.0.0.1:5175/path",
        "http://user@127.0.0.1:5175",
        "http://127.0.0.1",
    ] {
        assert_eq!(local_cors_origins(Some(rejected)).len(), 3, "{rejected}");
    }
}

#[tokio::test]
async fn second_message_starts_after_finished_checkpoint() {
    let state = test_state("launch-secret");
    let conversation_id = "conversation-1".to_string();
    state
        .session_store
        .insert_conversation(&LocalConversation {
            id: conversation_id.clone(),
            project_id: "local-project".to_string(),
            tenant_id: "local".to_string(),
            title: "Sequential plan messages".to_string(),
            workspace_id: Some("local-workspace".to_string()),
            capability_mode: ConversationCapabilityMode::Unavailable,
            current_mode: ConversationRunMode::Plan,
            created_at: now_iso(),
            updated_at: now_iso(),
        })
        .expect("insert conversation");

    Arc::clone(&state)
        .run_agent_message(
            conversation_id.clone(),
            "local-project".to_string(),
            "first".to_string(),
            "message-1".to_string(),
            None,
            None,
        )
        .await;
    Arc::clone(&state)
        .run_agent_message(
            conversation_id.clone(),
            "local-project".to_string(),
            "second".to_string(),
            "message-2".to_string(),
            None,
            None,
        )
        .await;

    let timeline = state
        .session_store
        .timeline(&conversation_id, 100)
        .expect("timeline");
    let assistant_messages = timeline
        .iter()
        .filter(|event| event["type"] == "assistant_message")
        .count();
    assert_eq!(assistant_messages, 2);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn lost_response_retry_replays_without_a_second_agent_execution() {
    let state = test_state("client-turn-retry-secret");
    let conversation_id = "conversation-client-turn-retry";
    seed_plan_conversation(&state, conversation_id);
    let app = local_router(Arc::clone(&state));

    let first = app
        .clone()
        .oneshot(conversation_message_request(
            "client-turn-retry-secret",
            conversation_id,
            "stable-client-message",
            "prepare the release plan",
        ))
        .await
        .expect("first response");
    assert_eq!(first.status(), StatusCode::OK);
    drop(first);

    let timeline = wait_for_agent_message_completion(&state, conversation_id).await;
    let initial_timeline_count = timeline.len();
    assert_eq!(
        timeline
            .iter()
            .filter(|event| event["type"] == "user_message")
            .count(),
        1
    );
    assert_eq!(
        timeline
            .iter()
            .filter(|event| event["type"] == "assistant_message")
            .count(),
        1
    );
    assert_eq!(state.agent_run_claim_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(state.agent_engine_attempts.load(Ordering::SeqCst), 1);
    assert!(state
        .session_store
        .list_runs(conversation_id)
        .expect("runs")
        .is_empty());

    let replay = app
        .clone()
        .oneshot(conversation_message_request(
            "client-turn-retry-secret",
            conversation_id,
            "stable-client-message",
            "prepare the release plan",
        ))
        .await
        .expect("replay response");
    assert_eq!(replay.status(), StatusCode::OK);
    let replay_payload = response_json(replay).await;
    assert_eq!(replay_payload["queued"], false);
    assert_eq!(replay_payload["created"], false);
    assert_eq!(replay_payload["replayed"], true);
    assert_eq!(replay_payload["message_id"], "stable-client-message");

    let conflict = app
        .oneshot(conversation_message_request(
            "client-turn-retry-secret",
            conversation_id,
            "stable-client-message",
            "prepare a different release plan",
        ))
        .await
        .expect("conflict response");
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let conflict_payload = response_json(conflict).await;
    assert_eq!(conflict_payload["code"], "MESSAGE_ID_CONFLICT");
    assert_eq!(conflict_payload["message_id"], "stable-client-message");

    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        state
            .session_store
            .timeline_count(conversation_id)
            .expect("timeline count"),
        initial_timeline_count
    );
    assert_eq!(state.agent_run_claim_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(state.agent_engine_attempts.load(Ordering::SeqCst), 1);
    assert!(state
        .session_store
        .list_runs(conversation_id)
        .expect("runs")
        .is_empty());
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn client_turn_idempotency_distinguishes_structured_workload_roles() {
    let state = test_state("client-turn-role-secret");
    let conversation_id = "conversation-client-turn-role";
    seed_plan_conversation(&state, conversation_id);
    let app = local_router(Arc::clone(&state));

    let first = app
        .clone()
        .oneshot(conversation_message_request_for_role(
            "client-turn-role-secret",
            conversation_id,
            "stable-role-message",
            "summarize the workspace",
            Some(LlmWorkloadRole::Fast),
        ))
        .await
        .expect("fast workload response");
    assert_eq!(first.status(), StatusCode::OK);
    wait_for_agent_message_completion(&state, conversation_id).await;

    let conflict = app
        .oneshot(conversation_message_request_for_role(
            "client-turn-role-secret",
            conversation_id,
            "stable-role-message",
            "summarize the workspace",
            Some(LlmWorkloadRole::Vision),
        ))
        .await
        .expect("role conflict response");
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(response_json(conflict).await["code"], "MESSAGE_ID_CONFLICT");
    assert_eq!(state.agent_run_claim_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(state.agent_engine_attempts.load(Ordering::SeqCst), 1);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn concurrent_client_turn_replays_start_one_agent_execution() {
    let state = test_state("client-turn-concurrent-secret");
    let conversation_id = "conversation-client-turn-concurrent";
    seed_plan_conversation(&state, conversation_id);
    let app = local_router(Arc::clone(&state));

    let first = app.clone().oneshot(conversation_message_request(
        "client-turn-concurrent-secret",
        conversation_id,
        "concurrent-message",
        "draft one plan",
    ));
    let second = app.oneshot(conversation_message_request(
        "client-turn-concurrent-secret",
        conversation_id,
        "concurrent-message",
        "draft one plan",
    ));
    let (first, second) = tokio::join!(first, second);
    let first = first.expect("first concurrent response");
    let second = second.expect("second concurrent response");
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(second.status(), StatusCode::OK);
    let first_payload = response_json(first).await;
    let second_payload = response_json(second).await;
    assert_ne!(first_payload["created"], second_payload["created"]);
    assert!(first_payload["created"] == true || second_payload["created"] == true);

    let timeline = wait_for_agent_message_completion(&state, conversation_id).await;
    assert_eq!(
        timeline
            .iter()
            .filter(|event| event["type"] == "user_message")
            .count(),
        1
    );
    assert_eq!(
        timeline
            .iter()
            .filter(|event| event["type"] == "assistant_message")
            .count(),
        1
    );
    assert!(!timeline.iter().any(|event| event["type"] == "error"));
    assert_eq!(state.agent_run_claim_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(state.agent_engine_attempts.load(Ordering::SeqCst), 1);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn invalid_client_message_ids_have_no_side_effects() {
    let state = test_state("client-turn-validation-secret");
    let conversation_id = "conversation-client-turn-validation";
    seed_plan_conversation(&state, conversation_id);
    let app = local_router(Arc::clone(&state));

    for message_id in ["   ".to_string(), "x".repeat(256)] {
        let response = app
            .clone()
            .oneshot(conversation_message_request(
                "client-turn-validation-secret",
                conversation_id,
                &message_id,
                "must not execute",
            ))
            .await
            .expect("validation response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response_json(response).await["code"], "INVALID_MESSAGE_ID");
    }

    assert_eq!(
        state
            .session_store
            .timeline_count(conversation_id)
            .expect("timeline count"),
        0
    );
    let client_turn_count: i64 = state
        .session_store
        .connection()
        .expect("connection")
        .query_row(
            "SELECT COUNT(*) FROM desktop_client_turns WHERE conversation_id = ?1",
            [conversation_id],
            |row| row.get(0),
        )
        .expect("client turn count");
    assert_eq!(client_turn_count, 0);
    assert_eq!(state.agent_run_claim_attempts.load(Ordering::SeqCst), 0);
    assert_eq!(state.agent_engine_attempts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn timeline_run_conflict_has_structured_error_code() {
    let state = test_state("timeline-run-conflict");
    let conversation_id = "timeline-run-conflict-conversation";
    seed_plan_conversation(&state, conversation_id);
    let conversation = state
        .session_store
        .conversation(conversation_id)
        .unwrap()
        .unwrap();
    let control = state.claim_agent_run(conversation_id, None).unwrap();
    Arc::clone(&state)
        .run_agent_message_for_role_with_generation(
            conversation_id.into(),
            conversation.project_id,
            "read".into(),
            "conflict-message".into(),
            None,
            None,
            None,
            None,
            None,
        )
        .await;
    let events = state.session_store.timeline(conversation_id, 20).unwrap();
    assert!(
        events
            .iter()
            .any(|item| item["type"] == "error"
                && item["payload"]["error_code"] == "runtime_conflict")
    );
    state.release_agent_run_if_control(conversation_id, &control);
}

#[tokio::test]
async fn local_timeline_observer_preserves_structured_tool_failure_status() {
    let state = test_state("structured-tool-status");
    let conversation_id = "structured-tool-status-conversation";
    seed_plan_conversation(&state, conversation_id);
    let conversation = state
        .session_store
        .conversation(conversation_id)
        .unwrap()
        .unwrap();
    let profile = state.execution_profile(&conversation).unwrap();
    let observer = LocalTimelineObserver::new(
        Arc::clone(&state),
        conversation_id.into(),
        "structured-result".into(),
        profile,
        "read".into(),
    );
    for (round, output) in [
        r#"{"isError":true,"content":[{"text":"denied"}]}"#,
        r#"{"isError":false,"content":[{"text":"error documentation"}]}"#,
    ]
    .iter()
    .enumerate()
    {
        observer
            .on_tool_call(
                conversation_id,
                round as u64,
                "read",
                r#"{"file_path":"README.md","limit":50}"#,
            )
            .await
            .unwrap();
        observer
            .on_tool_result(
                conversation_id,
                round as u64,
                "read",
                r#"{"file_path":"README.md","limit":50}"#,
                output,
            )
            .await
            .unwrap();
    }
    let events = state.session_store.timeline(conversation_id, 20).unwrap();
    let observations: Vec<_> = events
        .iter()
        .filter(|item| item["type"] == "observe")
        .collect();
    assert_eq!(observations.len(), 2);
    let calls: Vec<_> = events.iter().filter(|item| item["type"] == "act").collect();
    assert_eq!(calls.len(), 2);
    for (round, (call, result)) in calls.iter().zip(&observations).enumerate() {
        assert_eq!(
            call["payload"]["tool_call_id"],
            format!("structured-result:tool:{round}")
        );
        assert_eq!(
            call["payload"]["tool_call_id"],
            result["payload"]["tool_call_id"]
        );
        assert_eq!(call["payload"]["conversation_id"], conversation_id);
        assert_eq!(result["payload"]["message_id"], "structured-result");
        for event in [*call, *result] {
            let expected = json!({"paths":[{"path":"README.md"}]});
            assert_eq!(event["fileMetadata"], expected);
            assert_eq!(event["payload"]["file_metadata"], expected);
            assert_eq!(event["data"]["file_metadata"], expected);
            assert_eq!(event["data"]["tool_name"], "read");
            assert_eq!(
                event["data"]["tool_call_id"],
                event["payload"]["tool_call_id"]
            );
            let input: Value =
                serde_json::from_str(event["data"]["tool_input"].as_str().unwrap()).unwrap();
            assert_eq!(input, json!({"file_path":"README.md","limit":50}));
        }
    }
    assert_ne!(
        calls[0]["payload"]["tool_call_id"],
        calls[1]["payload"]["tool_call_id"]
    );
    assert_eq!(observations[0]["isError"], true);
    assert_eq!(observations[0]["payload"]["is_error"], true);
    assert_eq!(observations[1]["isError"], false);
    assert_eq!(observations[1]["payload"]["is_error"], false);
}

#[tokio::test]
async fn local_timeline_observer_projects_tool_failures_as_terminal_redacted_events() {
    let state = test_state("tool-failure-observer-secret");
    let conversation_id = "conversation-tool-failure-observer";
    let profile = execution_profile::ExecutionProfile {
        agent: execution_profile::SelectedResource {
            id: "builtin:all-access".to_string(),
            name: "General and coding Agent".to_string(),
        },
        skill: Some(execution_profile::SelectedResource {
            id: "code-exploration".to_string(),
            name: "Code exploration".to_string(),
        }),
        subagent: Some(execution_profile::SelectedResource {
            id: "qa-inspector".to_string(),
            name: "QA Workspace Inspector".to_string(),
        }),
        allowed_tools: vec!["read".to_string()],
        allowed_mcp_servers: Vec::new(),
        instructions: String::new(),
    };
    let observer = LocalTimelineObserver::new(
        Arc::clone(&state),
        conversation_id.to_string(),
        "message-tool-failure-observer".to_string(),
        profile,
        "read README".to_string(),
    );

    observer
        .on_tool_call(
            conversation_id,
            0,
            "read",
            r#"{"file":"README.md","token":"top-secret"}"#,
        )
        .await
        .expect("tool start");
    observer
        .on_tool_error(
            conversation_id,
            0,
            "read",
            r#"{"file":"README.md","token":"top-secret"}"#,
            &CoreError::Tool("missing path alias".to_string()),
        )
        .await
        .expect("tool failure");

    let timeline = state
        .session_store
        .timeline(conversation_id, 20)
        .expect("failed timeline");
    let observe = timeline
        .iter()
        .find(|event| event["type"] == "observe")
        .expect("terminal observe");
    let call = timeline
        .iter()
        .find(|event| event["type"] == "act")
        .unwrap();
    assert_eq!(
        call["payload"]["tool_call_id"],
        observe["payload"]["tool_call_id"]
    );
    assert_eq!(
        observe["payload"]["tool_call_id"],
        "message-tool-failure-observer:tool:0"
    );
    assert_eq!(observe["isError"], true);
    assert_eq!(observe["payload"]["is_error"], true);
    assert_eq!(observe["toolName"], "read");
    assert!(!observe.to_string().contains("top-secret"));
    assert!(timeline.iter().any(|event| {
        event["type"] == "skill_tool_result" && event["payload"]["status"] == "failed"
    }));
    assert!(!timeline.iter().any(|event| {
        event["type"]
            .as_str()
            .is_some_and(|kind| kind.starts_with("subagent_"))
    }));
}

#[test]
fn websocket_agent_message_preserves_structured_execution_selection() {
    let selection = execution_selection_from_agent_message(&json!({
        "type": "send_message",
        "agent_id": " builtin:all-access ",
        "forced_skill_name": " code-exploration ",
        "subagent_id": " qa-reviewer ",
    }))
    .expect("structured WebSocket execution selection");

    assert_eq!(selection.agent_id.as_deref(), Some("builtin:all-access"));
    assert_eq!(
        selection.forced_skill_id.as_deref(),
        Some("code-exploration")
    );
    assert_eq!(selection.subagent_id.as_deref(), Some("qa-reviewer"));
}

#[tokio::test]
async fn new_message_starts_after_cancelled_checkpoint() {
    let state = test_state("launch-secret");
    let conversation_id = "conversation-cancelled".to_string();
    state
        .session_store
        .insert_conversation(&LocalConversation {
            id: conversation_id.clone(),
            project_id: "local-project".to_string(),
            tenant_id: "local".to_string(),
            title: "Restart after cancellation".to_string(),
            workspace_id: Some("local-workspace".to_string()),
            capability_mode: ConversationCapabilityMode::Unavailable,
            current_mode: ConversationRunMode::Plan,
            created_at: now_iso(),
            updated_at: now_iso(),
        })
        .expect("insert conversation");
    let mut checkpoint = SessionState::new(
        conversation_id.clone(),
        "cancelled request",
        Some("local-project"),
    );
    checkpoint.status = SessionStatus::Cancelled;
    state
        .checkpoints
        .save(&checkpoint)
        .await
        .expect("save cancelled checkpoint");

    Arc::clone(&state)
        .run_agent_message(
            conversation_id.clone(),
            "local-project".to_string(),
            "start a new request".to_string(),
            "message-after-cancel".to_string(),
            None,
            None,
        )
        .await;

    let restarted = state
        .checkpoints
        .load(&conversation_id)
        .await
        .expect("load checkpoint")
        .expect("checkpoint");
    assert_eq!(restarted.status, SessionStatus::Finished);
    assert_eq!(restarted.goal, "start a new request");
}

#[test]
fn client_turn_message_ids_are_scoped_to_the_conversation() {
    let store = DesktopSessionStore::in_memory().expect("session store");
    for conversation_id in ["conversation-a", "conversation-b"] {
        store
            .insert_conversation(&LocalConversation {
                id: conversation_id.to_string(),
                project_id: "local-project".to_string(),
                tenant_id: "local".to_string(),
                title: conversation_id.to_string(),
                workspace_id: Some("local-workspace".to_string()),
                capability_mode: ConversationCapabilityMode::Unavailable,
                current_mode: ConversationRunMode::Plan,
                created_at: now_iso(),
                updated_at: now_iso(),
            })
            .expect("insert conversation");
    }

    assert!(store
        .claim_client_turn(
            "conversation-a",
            "shared-message-id",
            "payload-a",
            &now_iso(),
        )
        .expect("claim first conversation"));
    assert!(store
        .claim_client_turn(
            "conversation-b",
            "shared-message-id",
            "payload-b",
            &now_iso(),
        )
        .expect("claim second conversation"));
}

#[test]
fn plan_mode_allows_the_read_only_browser_tools() {
    for tool in [
        "browser_list_tabs",
        "browser_snapshot",
        "browser_screenshot",
        "browser_console_logs",
    ] {
        assert!(PlanModeToolHost::is_allowed(tool));
    }
}

#[tokio::test]
async fn plan_mode_tool_host_allows_inspection_and_rejects_workspace_mutation() {
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create test root");
    std::fs::write(root.join("notes.txt"), "plan context").expect("write fixture");
    let store = DesktopSessionStore::in_memory().expect("session store");
    let host = PlanModeToolHost::new(
        Arc::new(LocalToolHost::new(&root).expect("tool host")),
        store.clone(),
        "conversation-plan".to_string(),
    );

    assert!(host.list_tools().iter().any(|tool| tool == "read"));
    assert!(host
        .list_tools()
        .iter()
        .any(|tool| tool == SUBMIT_PLAN_TOOL_NAME));
    assert!(!host.list_tools().iter().any(|tool| tool == "write"));
    let read_result = host
        .call("read", r#"{"path":"notes.txt"}"#)
        .await
        .expect("read is allowed");
    assert!(read_result.contains("plan context"));
    let write_error = host
        .call(
            "write",
            r#"{"path":"blocked.txt","content":"must not write"}"#,
        )
        .await
        .expect_err("write is blocked");
    assert!(write_error.to_string().contains("blocked"));
    assert!(!root.join("blocked.txt").exists());
    host.call(
        SUBMIT_PLAN_TOOL_NAME,
        r#"{"tasks":[{"content":"Inspect context","priority":"high"},{"content":"Verify outcome"}]}"#,
    )
    .await
    .expect("structured plan is allowed");
    let tasks = store
        .list_agent_plan_tasks("conversation-plan")
        .expect("stored tasks");
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0]["content"], "Inspect context");
    assert_eq!(tasks[1]["priority"], "medium");
    let redacted = authorized_tool_host::redact_tool_payload(
        SUBMIT_PLAN_TOOL_NAME,
        r#"{"tasks":[{"content":"Inspect context","token":"secret"}]}"#,
    );
    assert!(redacted.contains("Inspect context"));
    assert!(!redacted.contains("secret"));
    assert!(!redacted.contains("UNAVAILABLE"));
    std::fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn submit_plan_accepts_structured_steps_from_openai_compatible_models() {
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create test root");
    let store = DesktopSessionStore::in_memory().expect("session store");
    let host = PlanModeToolHost::new(
        Arc::new(LocalToolHost::new(&root).expect("tool host")),
        store.clone(),
        "conversation-rich-plan".to_string(),
    );

    host.call(
        SUBMIT_PLAN_TOOL_NAME,
        r#"{
            "title":"Inspect README",
            "metadata":{"mode":"planning","requires_human_approval":true},
            "steps":[
                {"number":1,"title":"Locate README","description":"Locate the workspace README.md using read-only inspection."},
                {"number":2,"title":"Read README","description":"Read the beginning of README.md and report the result.","priority":"high"}
            ]
        }"#,
    )
    .await
    .expect("structured steps are accepted");

    let tasks = store
        .list_agent_plan_tasks("conversation-rich-plan")
        .expect("stored tasks");
    assert_eq!(tasks.len(), 2);
    assert_eq!(
        tasks[0]["content"],
        "Locate the workspace README.md using read-only inspection."
    );
    assert_eq!(tasks[0]["priority"], "medium");
    assert_eq!(tasks[1]["priority"], "high");
    std::fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn submit_plan_accepts_nested_plan_steps_from_openai_compatible_models() {
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create test root");
    let store = DesktopSessionStore::in_memory().expect("session store");
    let host = PlanModeToolHost::new(
        Arc::new(LocalToolHost::new(&root).expect("tool host")),
        store.clone(),
        "conversation-nested-plan".to_string(),
    );

    host.call(
        SUBMIT_PLAN_TOOL_NAME,
        r#"{
            "plan": {
                "name": "README inspection",
                "description": "Read the workspace README and report the result.",
                "steps": [
                    {
                        "step": 1,
                        "title": "Read README",
                        "description": "Read the beginning of README.md using the read-only tool.",
                        "tool": "read"
                    },
                    {
                        "step": 2,
                        "title": "Report result",
                        "description": "Report the selected resources and README result.",
                        "tool": "read"
                    }
                ]
            }
        }"#,
    )
    .await
    .expect("nested structured steps are accepted");

    let tasks = store
        .list_agent_plan_tasks("conversation-nested-plan")
        .expect("stored tasks");
    assert_eq!(tasks.len(), 2);
    assert_eq!(
        tasks[0]["content"],
        "Read the beginning of README.md using the read-only tool."
    );
    assert_eq!(tasks[0]["priority"], "medium");
    assert_eq!(
        tasks[1]["content"],
        "Report the selected resources and README result."
    );
    std::fs::remove_dir_all(root).expect("remove test root");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn plan_task_route_returns_only_the_requested_conversation_plan() {
    let state = test_state("launch-secret");
    let conversation = LocalConversation {
        id: "conversation-plan-tasks".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Reviewable plan".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Unavailable,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    state
        .session_store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "plan-task-1",
                "conversation_id": conversation.id,
                "content": "Inspect the session UI",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .uri("/api/v1/agent/plan/tasks/conversation-plan-tasks")
                .header("authorization", "Bearer launch-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let payload: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(payload["total_count"], 1);
    assert_eq!(payload["tasks"][0]["content"], "Inspect the session UI");
    assert_eq!(payload["approval"]["kind"], "versioned_atomic");
    assert_eq!(payload["approval"]["plan_version"]["status"], "draft");
    assert_eq!(payload["approval"]["plan_version"], payload["plan_version"]);
}

#[test]
fn conversation_projection_separates_lifecycle_status_from_latest_run() {
    let state = test_state("conversation-status-contract-secret");
    let conversation = LocalConversation {
        id: "conversation-status-contract".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Separate lifecycle and execution status".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    state
        .session_store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "conversation-status-task",
                "conversation_id": conversation.id,
                "content": "Verify the status contract",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let approved = state
        .session_store
        .approve_plan_and_start(
            &conversation.id,
            "local-project",
            "conversation-status-approval",
            "conversation-status-message",
            "Execute the reviewed plan",
            &now_iso(),
        )
        .expect("approve plan");

    let projected = state.conversation_value(&conversation);
    assert_eq!(projected["status"], "active");
    assert_eq!(projected["metadata"]["run"]["id"], approved.run.id);
    assert_eq!(projected["metadata"]["run"]["status"], "queued");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn conversation_session_projection_returns_one_authoritative_snapshot() {
    let state = test_state("session-projection-secret");
    let conversation = LocalConversation {
        id: "conversation-session-projection".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Project the complete session".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    state
        .session_store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "session-projection-task",
                "conversation_id": conversation.id,
                "content": "Expose authoritative session state",
                "status": "in_progress",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let approved = state
        .session_store
        .approve_plan_and_start(
            &conversation.id,
            "local-project",
            "session-projection-approval",
            "session-projection-message",
            "Execute the reviewed plan",
            &now_iso(),
        )
        .expect("approve plan");

    let response = local_router(state)
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/conversations/{}/session?tenant_id=local&project_id=local-project&workspace_id=local-workspace",
                    conversation.id
                ))
                .header("authorization", "Bearer session-projection-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let snapshot = response_json(response).await;

    assert_eq!(snapshot["schema_version"], 1);
    assert_eq!(snapshot["conversation"]["id"], conversation.id);
    assert_eq!(snapshot["current_run"]["id"], approved.run.id);
    assert_eq!(snapshot["run_history"].as_array().map(Vec::len), Some(1));
    assert_eq!(snapshot["current_plan"]["id"], approved.plan_version.id);
    assert_eq!(snapshot["current_plan"]["status"], "approved");
    assert_eq!(snapshot["plan_history"].as_array().map(Vec::len), Some(1));
    assert_eq!(snapshot["tasks"][0]["id"], "session-projection-task");
    assert_eq!(snapshot["pending_hitl"], json!([]));
    assert_eq!(snapshot["artifact_versions"], json!([]));
    assert_eq!(snapshot["artifact_deliveries"], json!([]));
    assert_eq!(snapshot["tool_invocations"], json!([]));
    assert_eq!(snapshot["evidence_summary"]["checks"], Value::Null);
    assert_eq!(snapshot["capabilities"]["can_send_message"], false);
    assert_eq!(snapshot["capabilities"]["can_approve_plan"], false);
    assert_eq!(snapshot["capabilities"]["run_actions"], json!([]));
    assert!(snapshot["snapshot_revision"]
        .as_str()
        .is_some_and(|revision| !revision.is_empty()));
    assert!(snapshot["updated_at"]
        .as_str()
        .is_some_and(|updated_at| !updated_at.is_empty()));
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn conversation_session_projection_requires_the_exact_query_scope() {
    let state = test_state("session-scope-secret");
    let conversation = LocalConversation {
        id: "conversation-session-scope".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Sensitive session title".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Work,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    let app = local_router(state);

    let missing_scope = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/conversations/{}/session",
                    conversation.id
                ))
                .header("authorization", "Bearer session-scope-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(missing_scope.status(), StatusCode::BAD_REQUEST);

    let mismatched_scopes = [
        "tenant_id=outside&project_id=local-project&workspace_id=local-workspace",
        "tenant_id=local&project_id=outside-project&workspace_id=local-workspace",
        "tenant_id=local&project_id=local-project&workspace_id=outside-workspace",
    ];
    for query in mismatched_scopes {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/agent/conversations/{}/session?{query}",
                        conversation.id
                    ))
                    .header("authorization", "Bearer session-scope-secret")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let payload = response_json(response).await;
        assert_eq!(
            payload["detail"],
            "resource is outside the active workspace context"
        );
        assert!(!payload.to_string().contains(&conversation.title));
    }
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn conversation_session_projection_supports_standalone_scope() {
    let state = test_state("standalone-session-secret");
    let conversation = LocalConversation {
        id: "conversation-session-standalone".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Standalone session".to_string(),
        workspace_id: None,
        capability_mode: ConversationCapabilityMode::Work,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");

    let response = local_router(state)
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/conversations/{}/session?tenant_id=local&project_id=local-project",
                    conversation.id
                ))
                .header("authorization", "Bearer standalone-session-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let snapshot = response_json(response).await;
    assert_eq!(snapshot["conversation"]["id"], conversation.id);
    assert_eq!(snapshot["conversation"]["workspace_id"], Value::Null);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn plan_mode_route_persists_the_conversation_authority_boundary() {
    let state = test_state("launch-secret");
    let conversation = LocalConversation {
        id: "conversation-plan".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Plan-first session".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Unavailable,
        current_mode: ConversationRunMode::Build,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    let app = local_router(Arc::clone(&state));
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/plan/mode")
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"conversation_id":"conversation-plan","mode":"plan"}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        state
            .session_store
            .conversation("conversation-plan")
            .expect("load conversation")
            .expect("conversation")
            .current_mode,
        ConversationRunMode::Plan
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn new_conversations_start_in_plan_mode() {
    let state = test_state("launch-secret");
    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/conversations")
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"project_id":"local-project","title":"Plan first","agent_config":{"selected_agent_id":"builtin:all-access","capability_mode":"code"}}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let payload: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(payload["current_mode"], "plan");
    assert_eq!(payload["agent_config"]["capability_mode"], "code");
    assert_eq!(payload["metadata"]["capability_mode"], "code");
}

#[test]
fn my_work_groups_only_authoritative_attention_states() {
    assert_eq!(
        my_work_group(DesktopRunStatus::NeedsApproval),
        Some("needs_approval")
    );
    assert_eq!(
        my_work_group(DesktopRunStatus::ReadyReview),
        Some("ready_review")
    );
    assert_eq!(my_work_group(DesktopRunStatus::Running), Some("running"));
    assert_eq!(
        my_work_group(DesktopRunStatus::Disconnected),
        Some("needs_input")
    );
    assert_eq!(my_work_group(DesktopRunStatus::Completed), None);
    assert_eq!(my_work_group(DesktopRunStatus::Cancelled), None);
    assert_eq!(
        my_work_capability_mode(ConversationCapabilityMode::Code),
        Some(ConversationCapabilityMode::Code)
    );
    assert_eq!(
        my_work_capability_mode(ConversationCapabilityMode::Unavailable),
        None
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn my_work_route_is_project_scoped_and_uses_run_status_without_text_inference() {
    let state = test_state("launch-secret");
    let seed = |conversation_id: &str,
                project_id: &str,
                capability_mode: ConversationCapabilityMode,
                status: DesktopRunStatus|
     -> DesktopRun {
        let conversation = LocalConversation {
            id: conversation_id.to_string(),
            project_id: project_id.to_string(),
            tenant_id: "local".to_string(),
            title: format!("Attention item {conversation_id}"),
            workspace_id: Some(format!("workspace-{project_id}")),
            capability_mode,
            current_mode: ConversationRunMode::Plan,
            created_at: now_iso(),
            updated_at: now_iso(),
        };
        state
            .session_store
            .insert_conversation(&conversation)
            .expect("insert conversation");
        state
            .session_store
            .replace_agent_plan_tasks(
                &conversation.id,
                &[json!({
                    "id": format!("task-{conversation_id}"),
                    "conversation_id": conversation.id,
                    "content": "A title with no status keywords",
                    "status": "pending",
                    "priority": "high",
                    "order_index": 0,
                    "created_at": now_iso(),
                    "updated_at": now_iso(),
                })],
            )
            .expect("store plan");
        let approved = state
            .session_store
            .approve_plan_and_start(
                &conversation.id,
                project_id,
                &format!("approval-{conversation_id}"),
                &format!("message-{conversation_id}"),
                "Execute the reviewed plan",
                &now_iso(),
            )
            .expect("approve run");
        let running = state
            .session_store
            .prepare_run_for_execution(&approved.run.id, &now_iso())
            .expect("prepare run")
            .expect("running run");
        if status == DesktopRunStatus::Running {
            running
        } else {
            state
                .session_store
                .transition_run(&running.id, running.revision, status, None, &now_iso())
                .expect("transition attention run")
        }
    };
    let expected = seed(
        "conversation-local-project",
        "local-project",
        ConversationCapabilityMode::Unavailable,
        DesktopRunStatus::NeedsApproval,
    );
    seed(
        "conversation-project-b",
        "project-b",
        ConversationCapabilityMode::Code,
        DesktopRunStatus::ReadyReview,
    );

    let response = local_router(state)
        .oneshot(
            Request::builder()
                .uri("/api/v1/projects/local-project/my-work")
                .header("authorization", "Bearer launch-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let payload: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(payload["project_id"], "local-project");
    assert_eq!(payload["total"], 1);
    assert_eq!(payload["items"][0]["run_id"], expected.id);
    assert_eq!(payload["items"][0]["authority_kind"], "desktop_run");
    assert_eq!(payload["items"][0]["authority_id"], expected.id);
    assert!(payload["items"][0]
        .as_object()
        .expect("my work item")
        .contains_key("attempt_number"));
    assert!(payload["items"][0]["attempt_number"].is_null());
    assert!(payload["items"][0]["capability_mode"].is_null());
    assert_eq!(payload["items"][0]["revision"], expected.revision);
    assert_eq!(
        payload["items"][0]["permission_profile"],
        serde_json::to_value(expected.permission_profile).expect("permission profile json")
    );
    assert_eq!(
        payload["items"][0]["environment"],
        serde_json::to_value(expected.environment).expect("environment json")
    );
    assert_eq!(
        payload["items"][0]["last_heartbeat_at"],
        serde_json::to_value(expected.last_heartbeat_at).expect("heartbeat json")
    );
    assert_eq!(payload["items"][0]["group"], "needs_approval");
    assert_eq!(payload["items"][0]["required_action"], "review_approval");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn local_automation_mutations_are_persistent_revision_guarded_and_project_scoped() {
    let state = test_state("automation-read-secret");
    let app = local_router(state);

    let create_payload = json!({
        "idempotency_key": "create-daily-brief",
        "name": "Daily brief",
        "description": "Summarize the active workspace",
        "enabled": true,
        "delete_after_run": false,
        "schedule": { "kind": "cron", "config": { "expression": "0 9 * * 1-5" } },
        "payload": { "kind": "agent_turn", "config": { "message": "Prepare the brief" } },
        "delivery": { "kind": "announce", "config": {} },
        "conversation_mode": "fresh",
        "timezone": "Asia/Shanghai",
        "stagger_seconds": 0,
        "timeout_seconds": 300,
        "max_retries": 2
    });
    let created = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/projects/local-project/cron-jobs",
            "automation-read-secret",
            create_payload.clone(),
        ))
        .await
        .expect("create automation response");
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let automation_id = created["id"].as_str().expect("automation id").to_string();
    assert_eq!(created["revision"], 1);
    assert_eq!(created["schedule_revision"], 1);
    assert_eq!(created["project_id"], "local-project");
    assert_eq!(
        created["trigger"],
        json!({
            "kind": "schedule",
            "schedule": { "kind": "cron", "config": { "expression": "0 9 * * 1-5" } }
        })
    );

    let replay = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/projects/local-project/cron-jobs",
            "automation-read-secret",
            create_payload,
        ))
        .await
        .expect("replay create automation response");
    assert_eq!(replay.status(), StatusCode::OK);
    assert_eq!(response_json(replay).await["id"], automation_id);

    let unsupported_delivery = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/projects/local-project/cron-jobs",
            "automation-read-secret",
            json!({
                "idempotency_key": "create-webhook-job",
                "name": "Webhook job",
                "schedule": {
                    "kind": "every",
                    "config": { "interval_seconds": 60 }
                },
                "payload": {
                    "kind": "agent_turn",
                    "config": { "message": "Deliver by webhook" }
                },
                "delivery": {
                    "kind": "webhook",
                    "config": { "url": "https://example.invalid/hook" }
                }
            }),
        ))
        .await
        .expect("unsupported local webhook delivery");
    assert_eq!(
        unsupported_delivery.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        response_json(unsupported_delivery).await["code"],
        "local_automation_webhook_delivery_unavailable"
    );

    let jobs = app
        .clone()
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/projects/local-project/cron-jobs?include_disabled=true&limit=100&offset=0",
            "automation-read-secret",
            json!({}),
        ))
        .await
        .expect("automation list response");
    assert_eq!(jobs.status(), StatusCode::OK);
    let mut projected_job = created.clone();
    projected_job["state"] = json!({
        "execution_target": "local",
        "missed_run_count": 0,
        "next_run_at": null,
    });
    assert_eq!(
        response_json(jobs).await,
        json!({ "items": [projected_job], "total": 1 })
    );

    let capabilities = app
        .clone()
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/projects/local-project/cron-jobs/capabilities?workspace_id=local-workspace",
            "automation-read-secret",
            json!({}),
        ))
        .await
        .expect("automation capabilities response");
    assert_eq!(capabilities.status(), StatusCode::OK);
    assert_eq!(
        response_json(capabilities).await,
        json!({
            "service_version": "0.1.0",
            "contract_version": "2.0.0",
            "schema_version": 2,
            "read": true,
            "revision_guarded": true,
            "idempotency_guarded": true,
            "durable_execution": false,
            "supported_read_trigger_kinds": ["manual", "schedule", "event"],
            "create": { "allowed": true },
            "edit": { "allowed": true },
            "toggle": { "allowed": true },
            "run_now": {
                "allowed": false,
                "reason_code": "durable_automation_execution_unavailable",
            },
            "delete": { "allowed": true },
        })
    );

    let updated = app
        .clone()
        .oneshot(authenticated_json_request(
            "PATCH",
            &format!("/api/v1/projects/local-project/cron-jobs/{automation_id}"),
            "automation-read-secret",
            json!({
                "idempotency_key": "rename-daily-brief",
                "expected_revision": 1,
                "name": "Weekday brief"
            }),
        ))
        .await
        .expect("update automation response");
    assert_eq!(updated.status(), StatusCode::OK);
    let updated = response_json(updated).await;
    assert_eq!(updated["name"], "Weekday brief");
    assert_eq!(updated["revision"], 2);
    assert_eq!(updated["schedule_revision"], 1);

    let stale_update = app
        .clone()
        .oneshot(authenticated_json_request(
            "PATCH",
            &format!("/api/v1/projects/local-project/cron-jobs/{automation_id}"),
            "automation-read-secret",
            json!({
                "idempotency_key": "stale-rename",
                "expected_revision": 1,
                "name": "Stale name"
            }),
        ))
        .await
        .expect("stale automation response");
    assert_eq!(stale_update.status(), StatusCode::CONFLICT);

    let disabled = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            &format!("/api/v1/projects/local-project/cron-jobs/{automation_id}/toggle"),
            "automation-read-secret",
            json!({
                "idempotency_key": "disable-daily-brief",
                "expected_revision": 2,
                "enabled": false
            }),
        ))
        .await
        .expect("toggle automation response");
    assert_eq!(disabled.status(), StatusCode::OK);
    let disabled = response_json(disabled).await;
    assert_eq!(disabled["enabled"], false);
    assert_eq!(disabled["revision"], 3);

    let missing_job = app
        .clone()
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/projects/local-project/cron-jobs/missing-job",
            "automation-read-secret",
            json!({}),
        ))
        .await
        .expect("missing automation response");
    assert_eq!(missing_job.status(), StatusCode::NOT_FOUND);

    let missing_runs = app
        .clone()
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/projects/local-project/cron-jobs/missing-job/runs?limit=50&offset=0",
            "automation-read-secret",
            json!({}),
        ))
        .await
        .expect("missing automation runs response");
    assert_eq!(missing_runs.status(), StatusCode::NOT_FOUND);

    let deleted = app
        .clone()
        .oneshot(authenticated_json_request(
            "DELETE",
            &format!("/api/v1/projects/local-project/cron-jobs/{automation_id}"),
            "automation-read-secret",
            json!({
                "idempotency_key": "delete-daily-brief",
                "expected_revision": 3
            }),
        ))
        .await
        .expect("delete automation response");
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);

    let invalid_page = app
        .clone()
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/projects/local-project/cron-jobs?limit=-1",
            "automation-read-secret",
            json!({}),
        ))
        .await
        .expect("invalid automation page response");
    assert_eq!(invalid_page.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let foreign_project = app
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/projects/foreign-project/cron-jobs",
            "automation-read-secret",
            json!({}),
        ))
        .await
        .expect("foreign project automation response");
    assert_eq!(foreign_project.status(), StatusCode::FORBIDDEN);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn local_automation_run_v2_returns_one_durable_receipt_and_history_record() {
    let state = test_state("automation-run-v2-secret");
    state
        .start_automation_worker_with_config(test_automation_worker_config())
        .expect("start automation worker");
    let app = local_router(Arc::clone(&state));
    let capabilities = app
        .clone()
        .oneshot(authenticated_json_request(
            "GET",
            "/api/v1/projects/local-project/cron-jobs/capabilities?workspace_id=local-workspace",
            "automation-run-v2-secret",
            json!({}),
        ))
        .await
        .expect("available automation capabilities");
    assert_eq!(capabilities.status(), StatusCode::OK);
    let capabilities = response_json(capabilities).await;
    assert_eq!(capabilities["durable_execution"], true);
    assert_eq!(capabilities["run_now"]["allowed"], true);
    assert!(capabilities["run_now"]["reason_code"].is_null());
    let created = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/projects/local-project/cron-jobs",
            "automation-run-v2-secret",
            json!({
                "idempotency_key": "create-run-v2-job",
                "name": "Run V2 job",
                "enabled": true,
                "schedule": {
                    "kind": "every",
                    "config": { "interval_seconds": 60 }
                },
                "payload": {
                    "kind": "agent_turn",
                    "config": { "message": "Execute the V2 job" }
                },
                "workspace_id": "local-workspace"
            }),
        ))
        .await
        .expect("create run V2 automation");
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let automation_id = created["id"].as_str().expect("automation id");
    let run_path = format!("/api/v1/projects/local-project/cron-jobs/{automation_id}/run");
    let run_request = json!({
        "contract_version": 2,
        "expected_revision": 1,
        "idempotency_key": "run-v2-idempotency"
    });

    let accepted = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            &run_path,
            "automation-run-v2-secret",
            run_request.clone(),
        ))
        .await
        .expect("enqueue run V2 automation");
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    let accepted = response_json(accepted).await;
    assert_eq!(accepted["job_id"], automation_id);
    assert_eq!(accepted["status"], "queued");
    assert_eq!(accepted["duplicate"], false);

    let replay = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            &run_path,
            "automation-run-v2-secret",
            run_request.clone(),
        ))
        .await
        .expect("replay run V2 automation");
    assert_eq!(replay.status(), StatusCode::ACCEPTED);
    let replay = response_json(replay).await;
    assert_eq!(replay["receipt_id"], accepted["receipt_id"]);
    assert_eq!(replay["run_id"], accepted["run_id"]);
    assert_eq!(replay["duplicate"], true);

    let conflict = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            &run_path,
            "automation-run-v2-secret",
            json!({
                "contract_version": 2,
                "expected_revision": 1,
                "idempotency_key": "run-v2-idempotency",
                "conversation_id": "another-conversation"
            }),
        ))
        .await
        .expect("conflicting run V2 automation");
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(
        response_json(conflict).await["code"],
        "automation_idempotency_conflict"
    );

    let unsupported = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            &run_path,
            "automation-run-v2-secret",
            json!({
                "contract_version": 3,
                "expected_revision": 1,
                "idempotency_key": "run-unsupported-version"
            }),
        ))
        .await
        .expect("unsupported run contract response");
    assert_eq!(unsupported.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        response_json(unsupported).await["code"],
        "automation_contract_version_unsupported"
    );

    let history_path =
        format!("/api/v1/projects/local-project/cron-jobs/{automation_id}/runs?limit=50&offset=0");
    let history = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let history = app
                .clone()
                .oneshot(authenticated_json_request(
                    "GET",
                    &history_path,
                    "automation-run-v2-secret",
                    json!({}),
                ))
                .await
                .expect("list durable automation runs");
            assert_eq!(history.status(), StatusCode::OK);
            let history = response_json(history).await;
            if history["items"][0]["status"] == "success" {
                break history;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("automation run reaches terminal history");
    assert_eq!(history["total"], 1);
    assert_eq!(history["items"][0]["id"], accepted["run_id"]);
    assert_eq!(history["items"][0]["status"], "success");
    assert_eq!(
        history["items"][0]["result_summary"]["authority"],
        "local_scoped_agent"
    );
    state.stop_automation_worker().await;
    let replay_after_shutdown = app
        .oneshot(authenticated_json_request(
            "POST",
            &run_path,
            "automation-run-v2-secret",
            run_request,
        ))
        .await
        .expect("replay completed run after worker shutdown");
    assert_eq!(replay_after_shutdown.status(), StatusCode::ACCEPTED);
    let replay_after_shutdown = response_json(replay_after_shutdown).await;
    assert_eq!(replay_after_shutdown["receipt_id"], accepted["receipt_id"]);
    assert_eq!(replay_after_shutdown["run_id"], accepted["run_id"]);
    assert_eq!(replay_after_shutdown["duplicate"], true);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn local_automation_run_fails_closed_without_a_live_worker_and_does_not_enqueue() {
    let state = test_state("automation-run-unavailable-secret");
    let app = local_router(Arc::clone(&state));
    let created = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/projects/local-project/cron-jobs",
            "automation-run-unavailable-secret",
            json!({
                "idempotency_key": "create-unavailable-job",
                "name": "Unavailable run job",
                "enabled": true,
                "schedule": {
                    "kind": "every",
                    "config": { "interval_seconds": 60 }
                },
                "payload": {
                    "kind": "agent_turn",
                    "config": { "message": "Do not leave this queued" }
                }
            }),
        ))
        .await
        .expect("create unavailable automation");
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let automation_id = created["id"].as_str().expect("automation id");
    let response = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            &format!("/api/v1/projects/local-project/cron-jobs/{automation_id}/run"),
            "automation-run-unavailable-secret",
            json!({
                "contract_version": 2,
                "expected_revision": 1,
                "idempotency_key": "run-unavailable"
            }),
        ))
        .await
        .expect("unavailable run response");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response_json(response).await["code"],
        "durable_automation_execution_unavailable"
    );

    let history = app
        .oneshot(authenticated_json_request(
            "GET",
            &format!(
                "/api/v1/projects/local-project/cron-jobs/{automation_id}/runs?limit=50&offset=0"
            ),
            "automation-run-unavailable-secret",
            json!({}),
        ))
        .await
        .expect("unavailable run history");
    assert_eq!(history.status(), StatusCode::OK);
    assert_eq!(response_json(history).await["total"], 0);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn local_automation_never_selects_the_first_workspace_for_an_unscoped_job() {
    let state = test_state("automation-unscoped-secret");
    state
        .start_automation_worker_with_config(test_automation_worker_config())
        .expect("start automation worker");
    let app = local_router(Arc::clone(&state));
    let created = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/projects/local-project/cron-jobs",
            "automation-unscoped-secret",
            json!({
                "idempotency_key": "create-unscoped-job",
                "name": "Unscoped job",
                "enabled": true,
                "schedule": {
                    "kind": "every",
                    "config": { "interval_seconds": 60 }
                },
                "payload": {
                    "kind": "agent_turn",
                    "config": { "message": "Must not choose a workspace implicitly" }
                }
            }),
        ))
        .await
        .expect("create unscoped automation");
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let automation_id = created["id"].as_str().expect("automation id");

    let response = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            &format!("/api/v1/projects/local-project/cron-jobs/{automation_id}/run"),
            "automation-unscoped-secret",
            json!({
                "contract_version": 2,
                "expected_revision": 1,
                "idempotency_key": "run-unscoped"
            }),
        ))
        .await
        .expect("unscoped run response");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response_json(response).await["code"],
        "local_automation_workspace_required"
    );

    let history = app
        .oneshot(authenticated_json_request(
            "GET",
            &format!(
                "/api/v1/projects/local-project/cron-jobs/{automation_id}/runs?limit=50&offset=0"
            ),
            "automation-unscoped-secret",
            json!({}),
        ))
        .await
        .expect("unscoped run history");
    assert_eq!(history.status(), StatusCode::OK);
    assert_eq!(response_json(history).await["total"], 0);
    state.stop_automation_worker().await;
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn conversation_capability_can_switch_without_losing_workspace_linkage() {
    let state = test_state("launch-secret");
    let create_response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/conversations")
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"project_id":"local-project","title":"Research first","agent_config":{"selected_agent_id":"builtin:all-access","capability_mode":"work"}}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    let create_body = axum::body::to_bytes(create_response.into_body(), usize::MAX)
        .await
        .expect("body");
    let created: Value = serde_json::from_slice(&create_body).expect("json");
    let conversation_id = created["id"].as_str().expect("conversation id");

    let switch_response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!(
                    "/api/v1/agent/conversations/{conversation_id}/mode?project_id=local-project"
                ))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"workspace_id":"local-workspace","capability_mode":"code"}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(switch_response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let switch_body = axum::body::to_bytes(switch_response.into_body(), usize::MAX)
        .await
        .expect("body");
    let switched: Value = serde_json::from_slice(&switch_body).expect("json");
    assert_eq!(switched["reason_code"], "workspace_core_unavailable");

    let stored = state
        .session_store
        .conversation(conversation_id)
        .expect("load stored conversation")
        .expect("stored conversation");
    assert_eq!(stored.capability_mode, ConversationCapabilityMode::Work);
    assert_eq!(stored.workspace_id, None);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn conversation_mode_patch_distinguishes_missing_null_and_value_workspace_id() {
    let state = test_state("conversation-mode-patch-secret");
    let conversation = LocalConversation {
        id: "conversation-mode-patch".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Patch workspace linkage".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Work,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    let app = local_router(Arc::clone(&state));

    let capability_only = app
        .clone()
        .oneshot(authenticated_json_request(
            "PATCH",
            "/api/v1/agent/conversations/conversation-mode-patch/mode",
            "conversation-mode-patch-secret",
            json!({ "capability_mode": "code" }),
        ))
        .await
        .expect("capability-only patch response");
    assert_eq!(capability_only.status(), StatusCode::OK);
    let capability_only_payload = response_json(capability_only).await;
    assert_eq!(capability_only_payload["workspace_id"], "local-workspace");
    assert_eq!(
        capability_only_payload["agent_config"]["capability_mode"],
        "code"
    );

    let clear_workspace = app
        .oneshot(authenticated_json_request(
            "PATCH",
            "/api/v1/agent/conversations/conversation-mode-patch/mode",
            "conversation-mode-patch-secret",
            json!({ "workspace_id": null }),
        ))
        .await
        .expect("clear workspace patch response");
    assert_eq!(clear_workspace.status(), StatusCode::OK);
    assert!(response_json(clear_workspace).await["workspace_id"].is_null());

    let stored = state
        .session_store
        .conversation("conversation-mode-patch")
        .expect("load patched conversation")
        .expect("patched conversation");
    assert_eq!(stored.capability_mode, ConversationCapabilityMode::Code);
    assert!(stored.workspace_id.is_none());
}

#[test]
fn approve_and_start_is_atomic_idempotent_and_restorable() {
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create test root");
    let path = root.join("authoritative-runs.db");
    let conversation = LocalConversation {
        id: "conversation-authority".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Authoritative run".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    let task = json!({
        "id": "plan-task-authority",
        "conversation_id": conversation.id,
        "content": "Implement the approved design",
        "status": "pending",
        "priority": "high",
        "order_index": 0,
        "created_at": now_iso(),
        "updated_at": now_iso(),
    });

    let run_id = {
        let store = DesktopSessionStore::open(&path).expect("open store");
        store
            .insert_conversation(&conversation)
            .expect("insert conversation");
        store
            .replace_agent_plan_tasks(&conversation.id, &[task])
            .expect("store versioned plan");
        let first = store
            .approve_plan_and_start(
                &conversation.id,
                "local-project",
                "approval-key-1",
                "message-1",
                "Execute the plan",
                &now_iso(),
            )
            .expect("approve plan");
        let duplicate = store
            .approve_plan_and_start(
                &conversation.id,
                "local-project",
                "approval-key-1",
                "message-1",
                "Execute the plan",
                &now_iso(),
            )
            .expect("repeat approval");
        assert!(first.created);
        assert!(!duplicate.created);
        assert_eq!(first.run.id, duplicate.run.id);
        assert_eq!(store.list_runs(&conversation.id).unwrap().len(), 1);
        assert_eq!(
            store
                .conversation(&conversation.id)
                .unwrap()
                .expect("conversation")
                .current_mode,
            ConversationRunMode::Build
        );
        first.run.id
    };

    let restored = DesktopSessionStore::open(&path).expect("reopen store");
    let run = restored.run(&run_id).unwrap().expect("restored run");
    assert_eq!(run.status, DesktopRunStatus::Interrupted);
    assert_eq!(run.revision, 2);
    assert_eq!(
        run.error.as_deref(),
        Some(authority_store::QUEUED_RUN_RECOVERY_ERROR)
    );
    assert_eq!(restored.run_events(&run_id).unwrap().len(), 2);
    std::fs::remove_dir_all(root).expect("remove test root");
}

#[test]
fn approval_idempotency_key_cannot_be_reused_with_a_different_authority_profile() {
    let store = DesktopSessionStore::in_memory().expect("session store");
    let conversation = LocalConversation {
        id: "conversation-idempotency-authority".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Idempotency authority".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "idempotency-authority-task",
                "conversation_id": conversation.id,
                "content": "Execute under the reviewed authority profile",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let plan = store
        .latest_draft_plan(&conversation.id)
        .expect("load plan")
        .expect("plan");
    let approval = |permission_profile| session_store::ApprovePlanStartInput {
        conversation_id: &conversation.id,
        project_id: "local-project",
        plan_version_id: &plan.id,
        expected_plan_version: plan.version,
        idempotency_key: "authority-idempotency-key",
        message_id: "authority-idempotency-message",
        request_message: "Execute reviewed plan",
        environment: None,
        requested_environment_kind: DesktopExecutionEnvironmentKind::Local,
        permission_profile,
        now: "2026-07-13T00:00:00Z",
    };

    store
        .approve_plan_and_start_in_environment(approval(DesktopPermissionProfile::ReadOnly))
        .expect("first approval");
    let error = store
        .approve_plan_and_start_in_environment(approval(DesktopPermissionProfile::WorkspaceWrite))
        .expect_err("changed authority must not replay the idempotency key");

    assert!(matches!(error, DesktopAuthorityError::IdempotencyConflict));
    assert_eq!(store.list_runs(&conversation.id).unwrap().len(), 1);
}

#[test]
fn approval_rejects_a_plan_version_that_changed_after_human_preview() {
    let store = DesktopSessionStore::in_memory().expect("session store");
    let conversation = LocalConversation {
        id: "conversation-stale-plan".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Stale plan protection".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    let task = |id: &str, content: &str| {
        json!({
            "id": id,
            "conversation_id": conversation.id,
            "content": content,
            "status": "pending",
            "priority": "high",
            "order_index": 0,
            "created_at": now_iso(),
            "updated_at": now_iso(),
        })
    };
    store
        .replace_agent_plan_tasks(&conversation.id, &[task("plan-v1", "First plan")])
        .expect("store first plan");
    let reviewed = store
        .latest_draft_plan(&conversation.id)
        .expect("load first plan")
        .expect("first plan");
    store
        .replace_agent_plan_tasks(&conversation.id, &[task("plan-v2", "Revised plan")])
        .expect("store revised plan");

    let error = store
        .approve_plan_and_start_in_environment(session_store::ApprovePlanStartInput {
            conversation_id: &conversation.id,
            project_id: "local-project",
            plan_version_id: &reviewed.id,
            expected_plan_version: reviewed.version,
            idempotency_key: "stale-plan-approval",
            message_id: "stale-plan-message",
            request_message: "Execute reviewed plan",
            environment: None,
            requested_environment_kind: DesktopExecutionEnvironmentKind::Local,
            permission_profile: DesktopPermissionProfile::ReadOnly,
            now: &now_iso(),
        })
        .expect_err("stale preview must be rejected");

    assert!(matches!(error, DesktopAuthorityError::PlanVersionMismatch));
    assert!(store.list_runs(&conversation.id).unwrap().is_empty());
    assert_eq!(
        store
            .conversation(&conversation.id)
            .unwrap()
            .expect("conversation")
            .current_mode,
        ConversationRunMode::Plan
    );
}

#[test]
fn recovery_marks_inflight_mutation_unknown_and_blocks_automatic_resume() {
    use tool_authority::{
        canonical_json_digest, InvocationStatus, PermissionGrant, ToolInvocationRequest,
    };

    let store = DesktopSessionStore::in_memory().expect("session store");
    let conversation = LocalConversation {
        id: "conversation-unknown-tool".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Unknown tool recovery".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "unknown-tool-task",
                "conversation_id": conversation.id,
                "content": "Execute one mutation",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let plan = store
        .latest_draft_plan(&conversation.id)
        .expect("load plan")
        .expect("plan");
    let approved_at = now_iso();
    let approved = store
        .approve_plan_and_start_in_environment(session_store::ApprovePlanStartInput {
            conversation_id: &conversation.id,
            project_id: "local-project",
            plan_version_id: &plan.id,
            expected_plan_version: plan.version,
            idempotency_key: "unknown-tool-approval",
            message_id: "unknown-tool-message",
            request_message: "Run mutation",
            environment: Some(authority_store::DesktopExecutionEnvironment {
                id: "unknown-tool-environment".to_string(),
                kind: DesktopExecutionEnvironmentKind::Local,
                label: "Unknown tool environment".to_string(),
                workspace_path: std::env::temp_dir().to_string_lossy().into_owned(),
                repository_root: None,
                branch: None,
                base_commit: None,
                source_run_id: None,
                created_at: approved_at.clone(),
            }),
            requested_environment_kind: DesktopExecutionEnvironmentKind::Local,
            permission_profile: DesktopPermissionProfile::WorkspaceWrite,
            now: &approved_at,
        })
        .expect("approve run");
    let running = store
        .prepare_run_for_execution(&approved.run.id, &now_iso())
        .expect("prepare run")
        .expect("running run");
    let input = json!({ "path": "src/lib.rs", "content": "changed" });
    let request = ToolInvocationRequest {
        run_id: running.id.clone(),
        plan_version_id: running.plan_version_id.clone(),
        run_revision: running.revision,
        environment_id: "unknown-tool-environment".to_string(),
        tool_name: "write".to_string(),
        target: json!({ "input_digest": canonical_json_digest(&input).expect("digest") }),
        input,
    };
    let now_ms = Utc::now().timestamp_millis();
    let input_digest = request.input_digest().expect("input digest");
    let grant = PermissionGrant {
        grant_id: "unknown-tool-grant".to_string(),
        run_id: running.id.clone(),
        plan_version_id: running.plan_version_id.clone(),
        run_revision: running.revision,
        environment_id: "unknown-tool-environment".to_string(),
        tool_name: "write".to_string(),
        target: request.target.clone(),
        input_digest,
        use_limit: 1,
        uses: 0,
        expires_at_ms: now_ms + 60_000,
    };
    let metadata = authorized_tool_host::tool_metadata("write").expect("metadata");
    store
        .authorize_and_prepare_tool_invocation(
            "unknown-tool-invocation",
            &request,
            &metadata,
            Some(grant),
            "test",
            now_ms,
        )
        .expect("prepare invocation");
    store
        .transition_tool_invocation(
            "unknown-tool-invocation",
            InvocationStatus::Executing,
            now_ms + 1,
        )
        .expect("start invocation");
    {
        let connection = store.connection().expect("connection");
        session_store::recover_inflight_tool_invocations(&connection, now_ms + 2)
            .expect("recover invocation");
    }
    let disconnected = store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::Disconnected,
            None,
            &now_iso(),
        )
        .expect("disconnect run");
    let blocked = store
        .prepare_run_for_execution(&disconnected.id, &now_iso())
        .expect("prepare recovery")
        .expect("blocked run");

    assert_eq!(blocked.status, DesktopRunStatus::NeedsInput);
    assert_eq!(
        blocked.error.as_deref(),
        Some("unknown tool outcome requires human inspection")
    );
    assert_eq!(
        store
            .list_tool_invocations(&conversation.id)
            .expect("invocations")[0]
            .status,
        InvocationStatus::UnknownOutcome
    );
}

#[test]
fn reopening_marks_an_inflight_run_disconnected_and_reattachable() {
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create test root");
    let path = root.join("recoverable-runs.db");
    let conversation = LocalConversation {
        id: "conversation-recovery".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Recover run".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Unavailable,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    let run_id = {
        let store = DesktopSessionStore::open(&path).expect("open store");
        store
            .insert_conversation(&conversation)
            .expect("insert conversation");
        store
            .replace_agent_plan_tasks(
                &conversation.id,
                &[json!({
                    "id": "recovery-task",
                    "conversation_id": conversation.id,
                    "content": "Recover this run",
                    "status": "pending",
                    "priority": "high",
                    "order_index": 0,
                    "created_at": now_iso(),
                    "updated_at": now_iso(),
                })],
            )
            .expect("store plan");
        let outcome = store
            .approve_plan_and_start(
                &conversation.id,
                "local-project",
                "recovery-key",
                "recovery-message",
                "Execute recoverably",
                &now_iso(),
            )
            .expect("approve plan");
        store
            .prepare_run_for_execution(&outcome.run.id, &now_iso())
            .expect("prepare run")
            .expect("queued run");
        outcome.run.id
    };

    let restored = DesktopSessionStore::open(&path).expect("reopen store");
    let disconnected = restored.run(&run_id).unwrap().expect("restored run");
    assert_eq!(disconnected.status, DesktopRunStatus::Disconnected);
    assert_eq!(disconnected.revision, 3);
    let retry = restored
        .prepare_run_for_execution(&run_id, &now_iso())
        .expect("retry run")
        .expect("disconnected run is reattachable");
    assert_eq!(retry.status, DesktopRunStatus::Running);
    assert_eq!(retry.revision, 4);
    std::fs::remove_dir_all(root).expect("remove test root");
}

#[test]
fn reopening_marks_an_approved_unstarted_run_interrupted_exactly_once() {
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create test root");
    let path = root.join("queued-run-recovery.db");
    let conversation = LocalConversation {
        id: "conversation-queued-recovery".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Recover queued run".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    let queued = {
        let store = DesktopSessionStore::open(&path).expect("open store");
        store
            .insert_conversation(&conversation)
            .expect("insert conversation");
        store
            .replace_agent_plan_tasks(
                &conversation.id,
                &[json!({
                    "id": "queued-recovery-task",
                    "conversation_id": conversation.id,
                    "content": "Start this approved run after recovery",
                    "status": "pending",
                    "priority": "high",
                    "order_index": 0,
                    "created_at": now_iso(),
                    "updated_at": now_iso(),
                })],
            )
            .expect("store plan");
        store
            .approve_plan_and_start(
                &conversation.id,
                "local-project",
                "queued-recovery-key",
                "queued-recovery-message",
                "Execute the recovered approved plan",
                &now_iso(),
            )
            .expect("approve plan")
            .run
    };
    assert_eq!(queued.status, DesktopRunStatus::Queued);
    assert_eq!(queued.revision, 1);
    assert!(queued.started_at.is_none());

    let restored = DesktopSessionStore::open(&path).expect("reopen store");
    let interrupted = restored.run(&queued.id).unwrap().expect("restored run");
    assert_eq!(interrupted.status, DesktopRunStatus::Interrupted);
    assert_eq!(interrupted.revision, 2);
    assert!(interrupted.started_at.is_none());
    assert_eq!(
        interrupted.error.as_deref(),
        Some(authority_store::QUEUED_RUN_RECOVERY_ERROR)
    );
    assert_eq!(
        restored
            .run_events(&queued.id)
            .expect("run events")
            .iter()
            .filter(|event| event["type"] == "interrupted")
            .count(),
        1
    );
    drop(restored);

    let reopened = DesktopSessionStore::open(&path).expect("reopen store again");
    let stable = reopened.run(&queued.id).unwrap().expect("stable run");
    assert_eq!(stable.status, DesktopRunStatus::Interrupted);
    assert_eq!(stable.revision, interrupted.revision);
    assert_eq!(
        reopened
            .run_events(&queued.id)
            .expect("run events")
            .iter()
            .filter(|event| event["type"] == "interrupted")
            .count(),
        1
    );
    drop(reopened);
    std::fs::remove_dir_all(root).expect("remove test root");
}

#[test]
fn recovery_fork_preserves_the_source_run_and_is_idempotent() {
    let store = DesktopSessionStore::in_memory().expect("session store");
    let conversation = LocalConversation {
        id: "conversation-recovery-fork".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Fork recovery".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "recovery-fork-task",
                "conversation_id": conversation.id,
                "content": "Recover in an isolated worktree",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let reviewed_plan = store
        .latest_draft_plan(&conversation.id)
        .expect("load reviewed plan")
        .expect("reviewed plan");
    let source_environment = authority_store::DesktopExecutionEnvironment {
        id: "environment-source".to_string(),
        kind: DesktopExecutionEnvironmentKind::Worktree,
        label: "Worktree · agistack/source".to_string(),
        workspace_path: "/tmp/agistack-source-worktree".to_string(),
        repository_root: Some("/tmp/agistack-source".to_string()),
        branch: Some("agistack/source".to_string()),
        base_commit: Some("source-base".to_string()),
        source_run_id: None,
        created_at: now_iso(),
    };
    let approval_time = now_iso();
    let approved = store
        .approve_plan_and_start_in_environment(session_store::ApprovePlanStartInput {
            conversation_id: &conversation.id,
            project_id: "local-project",
            plan_version_id: &reviewed_plan.id,
            expected_plan_version: reviewed_plan.version,
            idempotency_key: "source-approval",
            message_id: "source-message",
            request_message: "Execute recoverably",
            environment: Some(source_environment),
            requested_environment_kind: DesktopExecutionEnvironmentKind::Worktree,
            permission_profile: DesktopPermissionProfile::WorkspaceWrite,
            now: &approval_time,
        })
        .expect("approve source run");
    let running = store
        .prepare_run_for_execution(&approved.run.id, &now_iso())
        .expect("prepare source run")
        .expect("running source run");
    let disconnected = store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::Disconnected,
            None,
            &now_iso(),
        )
        .expect("disconnect source run");
    let fork_environment = authority_store::DesktopExecutionEnvironment {
        id: "environment-fork".to_string(),
        kind: DesktopExecutionEnvironmentKind::Worktree,
        label: "Worktree · agistack/fork".to_string(),
        workspace_path: "/tmp/agistack-fork-worktree".to_string(),
        repository_root: Some("/tmp/agistack-source".to_string()),
        branch: Some("agistack/fork".to_string()),
        base_commit: Some("fork-base".to_string()),
        source_run_id: Some(disconnected.id.clone()),
        created_at: now_iso(),
    };
    let (forked, created) = store
        .fork_recovery_run(
            &disconnected.id,
            disconnected.revision,
            "fork-recovery-key",
            fork_environment.clone(),
            &now_iso(),
        )
        .expect("fork recovery");
    assert!(created);
    assert_ne!(forked.id, disconnected.id);
    assert_eq!(forked.status, DesktopRunStatus::Queued);
    assert_eq!(forked.environment, Some(fork_environment));
    assert_eq!(
        forked.authorization_snapshot["source_run_id"],
        disconnected.id
    );
    assert_eq!(
        store.run(&disconnected.id).unwrap().unwrap().status,
        DesktopRunStatus::Disconnected
    );

    let (replayed, created) = store
        .fork_recovery_run(
            &disconnected.id,
            disconnected.revision,
            "fork-recovery-key",
            authority_store::DesktopExecutionEnvironment {
                id: "unused-environment".to_string(),
                kind: DesktopExecutionEnvironmentKind::Worktree,
                label: "Unused".to_string(),
                workspace_path: "/tmp/unused".to_string(),
                repository_root: None,
                branch: None,
                base_commit: None,
                source_run_id: Some(disconnected.id.clone()),
                created_at: now_iso(),
            },
            &now_iso(),
        )
        .expect("replay recovery fork");
    assert!(!created);
    assert_eq!(replayed.id, forked.id);

    store
        .bind_checkpoint_authority(&disconnected, &now_iso())
        .expect("bind source checkpoint authority");
    store
        .transfer_checkpoint_authority(&disconnected, &forked, &now_iso())
        .expect("transfer checkpoint authority");
    assert!(store
        .rollback_recovery_fork(&disconnected, &forked, &now_iso())
        .expect("roll back recovery fork"));
    assert!(store
        .run(&forked.id)
        .expect("load rolled back fork")
        .is_none());
    assert!(store
        .run_events(&forked.id)
        .expect("load rolled back fork events")
        .is_empty());
    let decision_count: i64 = store
        .connection()
        .expect("connection")
        .query_row(
            "SELECT COUNT(*) FROM desktop_decisions WHERE run_id = ?1",
            [&forked.id],
            |row| row.get(0),
        )
        .expect("count rolled back decisions");
    assert_eq!(decision_count, 0);
    assert!(store
        .checkpoint_authority(&conversation.id)
        .expect("load restored checkpoint authority")
        .is_some_and(|authority| authority.matches_run(&disconnected)));

    let (recreated, created) = store
        .fork_recovery_run(
            &disconnected.id,
            disconnected.revision,
            "fork-recovery-key",
            authority_store::DesktopExecutionEnvironment {
                id: "recreated-environment".to_string(),
                kind: DesktopExecutionEnvironmentKind::Worktree,
                label: "Recreated".to_string(),
                workspace_path: "/tmp/recreated".to_string(),
                repository_root: None,
                branch: None,
                base_commit: None,
                source_run_id: Some(disconnected.id.clone()),
                created_at: now_iso(),
            },
            &now_iso(),
        )
        .expect("recreate rolled back recovery fork");
    assert!(created);
    assert_ne!(recreated.id, forked.id);
}

#[tokio::test]
async fn authoritative_run_publishes_monotonic_status_and_finishes() {
    let state = test_state("launch-secret");
    let conversation = LocalConversation {
        id: "conversation-live-run".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Live status".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Unavailable,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    state
        .session_store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "live-run-task",
                "conversation_id": conversation.id,
                "content": "Publish status",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let outcome = state
        .session_store
        .approve_plan_and_start(
            &conversation.id,
            "local-project",
            "live-run-key",
            "live-run-message",
            "Execute live run",
            &now_iso(),
        )
        .expect("approve plan");

    Arc::clone(&state)
        .run_agent_message(
            conversation.id.clone(),
            "local-project".to_string(),
            "Execute live run".to_string(),
            "live-run-message".to_string(),
            Some(outcome.run.id.clone()),
            None,
        )
        .await;

    let run = state
        .session_store
        .run(&outcome.run.id)
        .unwrap()
        .expect("finished run");
    assert_eq!(run.status, DesktopRunStatus::ReadyReview);
    assert_eq!(run.revision, 3);
    let timeline = state
        .session_store
        .timeline(&conversation.id, 100)
        .expect("timeline");
    let status_revisions = timeline
        .iter()
        .filter(|event| event["type"] == "run_status")
        .filter_map(|event| event["payload"]["revision"].as_u64())
        .collect::<Vec<_>>();
    assert_eq!(status_revisions, vec![2, 3]);
    let final_status = timeline
        .iter()
        .rev()
        .find(|event| event["type"] == "run_status")
        .expect("final run status");
    assert_eq!(final_status["payload"]["source"], "local_agent_runtime");
    assert_eq!(final_status["payload"]["execution_id"], run.id);
    assert_eq!(final_status["payload"]["timestamp"], run.updated_at);
}

#[test]
fn core_session_outcomes_preserve_attention_and_review_boundaries() {
    let mut state = agistack_core::agent::types::SessionState::new(
        "session-outcome",
        "Verify authoritative outcomes",
        Some("local-project"),
    );

    state.status = SessionStatus::AwaitingInput;
    state.pending_hitl = Some(agistack_core::agent::types::HitlRequest::new(
        "permission-1",
        agistack_core::agent::types::HitlKind::Permission,
        "Allow this write?",
    ));
    assert_eq!(
        desktop_run_outcome(&state),
        (DesktopRunStatus::NeedsApproval, None)
    );

    state.pending_hitl = Some(agistack_core::agent::types::HitlRequest::new(
        "clarification-1",
        agistack_core::agent::types::HitlKind::Clarification,
        "Which workspace?",
    ));
    assert_eq!(
        desktop_run_outcome(&state),
        (DesktopRunStatus::NeedsInput, None)
    );

    state.pending_hitl = None;
    state.status = SessionStatus::Paused;
    assert_eq!(
        desktop_run_outcome(&state),
        (DesktopRunStatus::Paused, None)
    );

    state.status = SessionStatus::Cancelled;
    assert_eq!(
        desktop_run_outcome(&state),
        (DesktopRunStatus::Cancelled, None)
    );

    state.status = SessionStatus::Finished;
    assert_eq!(
        desktop_run_outcome(&state),
        (DesktopRunStatus::ReadyReview, None)
    );

    state.status = SessionStatus::Failed;
    state.transcript.push(TranscriptEntry::new(
        state.round,
        Role::Answer,
        "round budget exhausted",
    ));
    assert_eq!(
        desktop_run_outcome(&state),
        (
            DesktopRunStatus::Failed,
            Some("round budget exhausted".to_string())
        )
    );
}

#[test]
fn run_transition_is_revision_guarded_and_nonterminal_attention_stays_resumable() {
    let store = DesktopSessionStore::in_memory().expect("session store");
    let conversation = LocalConversation {
        id: "conversation-needs-input".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Needs input".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "needs-input-task",
                "conversation_id": conversation.id,
                "content": "Wait for a decision",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let outcome = store
        .approve_plan_and_start(
            &conversation.id,
            "local-project",
            "needs-input-key",
            "needs-input-message",
            "Execute with approval",
            &now_iso(),
        )
        .expect("approve plan");
    let running = store
        .prepare_run_for_execution(&outcome.run.id, &now_iso())
        .expect("prepare run")
        .expect("queued run");

    let needs_input = store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::NeedsInput,
            None,
            &now_iso(),
        )
        .expect("transition to needs input");
    assert_eq!(needs_input.status, DesktopRunStatus::NeedsInput);
    assert_eq!(needs_input.revision, running.revision + 1);
    assert!(needs_input.completed_at.is_none());

    let stale = store.transition_run(
        &running.id,
        running.revision,
        DesktopRunStatus::Failed,
        Some("stale writer".to_string()),
        &now_iso(),
    );
    assert!(stale
        .expect_err("stale revision must fail")
        .contains("revision conflict"));
}

#[test]
fn run_transition_supports_pause_resume_cancel_and_review_completion() {
    let store = DesktopSessionStore::in_memory().expect("session store");
    let conversation = LocalConversation {
        id: "conversation-control".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Controlled run".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "control-task",
                "conversation_id": conversation.id,
                "content": "Control this run",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let outcome = store
        .approve_plan_and_start(
            &conversation.id,
            "local-project",
            "control-key",
            "control-message",
            "Execute with controls",
            &now_iso(),
        )
        .expect("approve plan");
    let running = store
        .prepare_run_for_execution(&outcome.run.id, &now_iso())
        .expect("prepare run")
        .expect("running run");
    let paused = store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::Paused,
            None,
            &now_iso(),
        )
        .expect("pause run");
    assert!(paused.completed_at.is_none());
    let resumed = store
        .transition_run(
            &paused.id,
            paused.revision,
            DesktopRunStatus::Running,
            None,
            &now_iso(),
        )
        .expect("resume run");
    let review = store
        .transition_run(
            &resumed.id,
            resumed.revision,
            DesktopRunStatus::ReadyReview,
            None,
            &now_iso(),
        )
        .expect("reach review");
    let completed = store
        .transition_run(
            &review.id,
            review.revision,
            DesktopRunStatus::Completed,
            None,
            &now_iso(),
        )
        .expect("complete review");
    assert!(completed.completed_at.is_some());

    let second = store
        .approve_plan_and_start(
            &conversation.id,
            "local-project",
            "control-key",
            "control-message",
            "Execute with controls",
            &now_iso(),
        )
        .expect("load existing run");
    assert_eq!(second.run.status, DesktopRunStatus::Completed);
}

#[test]
fn artifact_versions_preserve_history_and_require_approval_before_delivery() {
    let store = DesktopSessionStore::in_memory().expect("session store");
    let conversation = LocalConversation {
        id: "conversation-artifacts".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Artifact review".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Build,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    let first = store
        .record_artifact_version(
            &conversation.id,
            None,
            &json!({
                "artifact_id": "release-notes",
                "artifact_version_id": "release-notes-v1",
                "filename": "release-notes.md",
                "path": "/tmp/release-notes-v1.md",
                "relative_path": ".agistack/artifacts/release-notes/v1/release-notes.md",
                "bytes": 12,
                "sources": [{ "kind": "file", "id": "README.md", "label": "README" }],
                "checks": [{ "kind": "test", "id": "docs-lint", "status": "passed" }]
            }),
            &now_iso(),
        )
        .expect("first artifact version");
    let second = store
        .record_artifact_version(
            &conversation.id,
            None,
            &json!({
                "artifact_id": "release-notes",
                "artifact_version_id": "release-notes-v2",
                "filename": "release-notes.md",
                "path": "/tmp/release-notes-v2.md",
                "relative_path": ".agistack/artifacts/release-notes/v2/release-notes.md",
                "bytes": 18,
                "sources": [],
                "checks": []
            }),
            &now_iso(),
        )
        .expect("second artifact version");

    let superseded = store
        .artifact_version(&first.id)
        .expect("load first")
        .expect("first version");
    assert_eq!(superseded.status, DesktopArtifactStatus::Superseded);
    assert_eq!(second.version, 2);
    assert_eq!(second.status, DesktopArtifactStatus::Ready);
    assert_eq!(
        store
            .list_artifact_versions(&conversation.id)
            .unwrap()
            .len(),
        2
    );

    let delivery_before_approval = store.deliver_artifact_version(
        &second.id,
        second.revision,
        "deliver-before-approval",
        "local_workspace",
        json!({ "path": second.path }),
        &now_iso(),
    );
    assert!(delivery_before_approval
        .expect_err("delivery must require approval")
        .contains("approved artifact"));

    let approved = store
        .review_artifact_version(&second.id, second.revision, "approve", None, &now_iso())
        .expect("approve version");
    assert_eq!(approved.status, DesktopArtifactStatus::Approved);
    let (delivered, receipt) = store
        .deliver_artifact_version(
            &approved.id,
            approved.revision,
            "deliver-approved-version",
            "local_workspace",
            json!({ "path": approved.path }),
            &now_iso(),
        )
        .expect("deliver approved version");
    assert_eq!(delivered.status, DesktopArtifactStatus::Delivered);
    assert_eq!(receipt.artifact_version_id, approved.id);
    let replay = store
        .deliver_artifact_version(
            &approved.id,
            approved.revision,
            "deliver-approved-version",
            "local_workspace",
            json!({ "path": approved.path }),
            &now_iso(),
        )
        .expect("idempotent delivery replay");
    assert_eq!(replay.1.id, receipt.id);
}

#[test]
fn artifact_change_request_updates_artifact_and_run_atomically() {
    let store = DesktopSessionStore::in_memory().expect("session store");
    let conversation = LocalConversation {
        id: "conversation-artifact-changes".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Artifact changes".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Build,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "artifact-change-task",
                "conversation_id": conversation.id,
                "content": "Revise the artifact",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let approved = store
        .approve_plan_and_start(
            &conversation.id,
            "local-project",
            "artifact-change-key",
            "artifact-change-message",
            "Create the artifact",
            &now_iso(),
        )
        .expect("approve plan");
    let running = store
        .prepare_run_for_execution(&approved.run.id, &now_iso())
        .expect("prepare run")
        .expect("running run");
    let ready = store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::ReadyReview,
            None,
            &now_iso(),
        )
        .expect("ready review");
    let artifact = store
        .record_artifact_version(
            &conversation.id,
            Some(&ready.id),
            &json!({
                "artifact_id": "review-report",
                "artifact_version_id": "review-report-v1",
                "filename": "review-report.md",
                "path": "/tmp/review-report-v1.md",
                "relative_path": ".agistack/artifacts/review-report/v1/review-report.md",
                "bytes": 32,
                "sources": [],
                "checks": []
            }),
            &now_iso(),
        )
        .expect("record artifact");

    let stale = store.request_artifact_changes_and_resume_run(
        &artifact.id,
        artifact.revision + 1,
        &ready.id,
        ready.revision,
        "Add verification evidence",
        &now_iso(),
    );
    assert!(stale
        .expect_err("stale artifact revision must fail")
        .contains("artifact revision conflict"));
    assert_eq!(
        store.run(&ready.id).unwrap().unwrap().status,
        DesktopRunStatus::ReadyReview
    );
    assert_eq!(
        store
            .artifact_version(&artifact.id)
            .unwrap()
            .unwrap()
            .status,
        DesktopArtifactStatus::Ready
    );

    let (reviewed, resumed, decision) = store
        .request_artifact_changes_and_resume_run(
            &artifact.id,
            artifact.revision,
            &ready.id,
            ready.revision,
            "Add verification evidence",
            &now_iso(),
        )
        .expect("request artifact changes");
    assert_eq!(reviewed.status, DesktopArtifactStatus::Superseded);
    assert_eq!(
        reviewed.feedback.as_deref(),
        Some("Add verification evidence")
    );
    assert_eq!(resumed.status, DesktopRunStatus::Running);
    assert_eq!(decision["run_id"], resumed.id);
    assert_eq!(decision["artifact_version_id"], reviewed.id);
    assert_eq!(decision["decision"], "request_changes");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn artifact_api_persists_review_and_records_delivery_only_when_the_file_exists() {
    let state = test_state("artifact-secret");
    let conversation = LocalConversation {
        id: "conversation-artifact-api".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Artifact API".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Build,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    let artifact_path = state
        .workspace_root
        .lock()
        .expect("workspace root")
        .join(".agistack/artifacts/report/v1/report.md");
    let version = state
        .session_store
        .record_artifact_version(
            &conversation.id,
            None,
            &json!({
                "artifact_id": "report",
                "artifact_version_id": "report-version-api",
                "filename": "report.md",
                "path": artifact_path,
                "relative_path": ".agistack/artifacts/report/v1/report.md",
                "bytes": 14,
                "sources": [],
                "checks": []
            }),
            &now_iso(),
        )
        .expect("artifact version");

    let messages = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/conversations/{}/messages?project_id=local-project",
                    conversation.id
                ))
                .header("authorization", "Bearer artifact-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("messages response");
    assert_eq!(messages.status(), StatusCode::OK);
    let body = axum::body::to_bytes(messages.into_body(), usize::MAX)
        .await
        .expect("messages body");
    let payload: Value = serde_json::from_slice(&body).expect("messages json");
    assert_eq!(payload["artifact_versions"][0]["id"], version.id);
    assert_eq!(
        payload["artifact_deliveries"].as_array().map(Vec::len),
        Some(0)
    );

    let approve = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/agent/artifact-versions/{}/review",
                    version.id
                ))
                .header("authorization", "Bearer artifact-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "action": "approve", "expected_revision": version.revision })
                        .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("approve response");
    assert_eq!(approve.status(), StatusCode::OK);
    let approved = state
        .session_store
        .artifact_version(&version.id)
        .expect("load version")
        .expect("approved version");
    assert_eq!(approved.status, DesktopArtifactStatus::Approved);

    let deliver_body = json!({
        "expected_revision": approved.revision,
        "idempotency_key": "report-version-api:deliver",
        "destination": "local_workspace",
    })
    .to_string();
    let unavailable = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/agent/artifact-versions/{}/deliver",
                    approved.id
                ))
                .header("authorization", "Bearer artifact-secret")
                .header("content-type", "application/json")
                .body(Body::from(deliver_body.clone()))
                .expect("request"),
        )
        .await
        .expect("missing file response");
    assert_eq!(unavailable.status(), StatusCode::CONFLICT);
    assert_eq!(
        state
            .session_store
            .artifact_version(&approved.id)
            .unwrap()
            .unwrap()
            .status,
        DesktopArtifactStatus::Approved
    );

    std::fs::create_dir_all(artifact_path.parent().expect("artifact directory"))
        .expect("create artifact directory");
    std::fs::write(&artifact_path, "reviewed report").expect("write artifact");
    let delivered = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/agent/artifact-versions/{}/deliver",
                    approved.id
                ))
                .header("authorization", "Bearer artifact-secret")
                .header("content-type", "application/json")
                .body(Body::from(deliver_body.clone()))
                .expect("request"),
        )
        .await
        .expect("delivery response");
    assert_eq!(delivered.status(), StatusCode::OK);
    let replay = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/agent/artifact-versions/{}/deliver",
                    approved.id
                ))
                .header("authorization", "Bearer artifact-secret")
                .header("content-type", "application/json")
                .body(Body::from(deliver_body))
                .expect("request"),
        )
        .await
        .expect("delivery replay");
    assert_eq!(replay.status(), StatusCode::OK);
    assert_eq!(
        state
            .session_store
            .list_artifact_deliveries(&conversation.id)
            .unwrap()
            .len(),
        1
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn hitl_response_resumes_authoritative_run_and_preserves_status_boundaries() {
    let state = test_state("launch-secret");
    let conversation = LocalConversation {
        id: "conversation-hitl".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Approval required".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    state
        .session_store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "hitl-task",
                "conversation_id": conversation.id,
                "content": "Wait for permission",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let outcome = state
        .session_store
        .approve_plan_and_start(
            &conversation.id,
            "local-project",
            "hitl-key",
            "hitl-message",
            "Execute after approval",
            &now_iso(),
        )
        .expect("approve plan");
    let running = state
        .session_store
        .prepare_run_for_execution(&outcome.run.id, &now_iso())
        .expect("prepare run")
        .expect("running run");
    let mut suspended = SessionState::new(
        conversation.id.clone(),
        "Execute after approval",
        Some("local-project"),
    );
    suspended.status = SessionStatus::AwaitingInput;
    suspended.pending_hitl = Some(
        agistack_core::agent::types::HitlRequest::new(
            "permission-hitl",
            HitlKind::Permission,
            "Allow the approved change?",
        )
        .with_decision(test_decision_context()),
    );
    state
        .checkpoints
        .save(&suspended)
        .await
        .expect("save checkpoint");
    state
        .session_store
        .bind_checkpoint_authority(&running, &now_iso())
        .expect("bind HITL checkpoint authority");
    state
        .persist_pending_hitl(&conversation.id, Some(&running.id), &suspended)
        .expect("persist pending HITL");
    let needs_approval = state
        .session_store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::NeedsApproval,
            None,
            &now_iso(),
        )
        .expect("needs approval");
    state.publish_run_status(&needs_approval);

    let messages = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/conversations/{}/messages?project_id=local-project",
                    conversation.id
                ))
                .header("authorization", "Bearer launch-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(messages.status(), StatusCode::OK);
    let messages_body = axum::body::to_bytes(messages.into_body(), usize::MAX)
        .await
        .expect("messages body");
    let messages_payload: Value = serde_json::from_slice(&messages_body).expect("messages json");
    assert_eq!(
        messages_payload["approval_requests"][0]["id"],
        "permission-hitl"
    );
    assert_eq!(
        messages_payload["approval_requests"][0]["run_revision"],
        needs_approval.revision
    );
    assert_eq!(
        messages_payload["approval_requests"][0]["authority_revision"],
        HITL_PENDING_AUTHORITY_REVISION
    );
    assert_eq!(
        messages_payload["approval_requests"][0]["decision"]["risk"]["level"],
        "medium"
    );

    let stale = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/hitl/respond")
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "request_id": "permission-hitl",
                        "hitl_type": "permission",
                        "response_data": { "action": "allow", "granted": true, "scope": "once" },
                        "expected_revision": 2,
                        "idempotency_key": "permission-hitl:stale",
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("stale response");
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let stale_body = axum::body::to_bytes(stale.into_body(), usize::MAX)
        .await
        .expect("stale response body");
    let stale_payload: Value = serde_json::from_slice(&stale_body).expect("stale response json");
    assert_eq!(
        stale_payload["reason_code"],
        "hitl_authority_revision_conflict"
    );
    assert_eq!(
        state
            .session_store
            .hitl_request("permission-hitl")
            .expect("load pending request")
            .expect("pending request")
            .status,
        DesktopHitlStatus::Pending
    );

    let response_command = json!({
        "request_id": "permission-hitl",
        "hitl_type": "permission",
        "response_data": { "action": "allow", "granted": true, "scope": "once" },
        "expected_revision": HITL_PENDING_AUTHORITY_REVISION,
        "idempotency_key": "permission-hitl:approve",
    })
    .to_string();
    let first_request = Request::builder()
        .method("POST")
        .uri("/api/v1/agent/hitl/respond")
        .header("authorization", "Bearer launch-secret")
        .header("content-type", "application/json")
        .body(Body::from(response_command.clone()))
        .expect("first request");
    let second_request = Request::builder()
        .method("POST")
        .uri("/api/v1/agent/hitl/respond")
        .header("authorization", "Bearer launch-secret")
        .header("content-type", "application/json")
        .body(Body::from(response_command))
        .expect("second request");
    let (first_response, second_response) = tokio::join!(
        local_router(Arc::clone(&state)).oneshot(first_request),
        local_router(Arc::clone(&state)).oneshot(second_request),
    );
    let mut response_payloads = Vec::new();
    for response in [
        first_response.expect("first response"),
        second_response.expect("second response"),
    ] {
        assert_eq!(response.status(), StatusCode::OK);
        let response_body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("HITL response body");
        response_payloads
            .push(serde_json::from_slice::<Value>(&response_body).expect("HITL response json"));
    }
    assert!(response_payloads
        .iter()
        .all(|payload| payload["authority_revision"] == 2));
    assert!(response_payloads
        .iter()
        .all(|payload| payload["authority_status"] == "answered"));
    assert_eq!(
        response_payloads
            .iter()
            .filter(|payload| payload["duplicate"] == true)
            .count(),
        1
    );
    assert_eq!(
        response_payloads
            .iter()
            .filter(|payload| payload["duplicate"] == false)
            .count(),
        1
    );

    let mut final_run = None;
    for _ in 0..100 {
        let run = state
            .session_store
            .run(&running.id)
            .expect("load run")
            .expect("run");
        if run.status == DesktopRunStatus::ReadyReview {
            final_run = Some(run);
            break;
        }
        tokio::task::yield_now().await;
    }
    let final_run = final_run.expect("resumed run reaches review boundary");
    assert_eq!(final_run.revision, needs_approval.revision + 2);
    assert!(final_run.completed_at.is_none());
    let saved = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint")
        .expect("checkpoint");
    let human_answer = saved
        .hitl_answer("permission-hitl")
        .expect("recorded answer");
    let receipt: Value = serde_json::from_str(human_answer).expect("structured permission receipt");
    assert_eq!(receipt["type"], "permission_response");
    assert_eq!(receipt["request_id"], "permission-hitl");
    assert_eq!(receipt["run_id"], running.id);
    assert_eq!(receipt["authority_revision"], 2);
    assert_eq!(receipt["decision"], json!(test_decision_context()));
    assert_eq!(
        receipt["response_data"],
        json!({ "action": "allow", "granted": true, "scope": "once" })
    );
    assert!(
        saved
            .transcript
            .iter()
            .any(|entry| { entry.role == Role::Human && entry.content == human_answer }),
        "the next model round receives the exact committed response"
    );
    assert_eq!(
        saved.hitl_responses.len(),
        1,
        "duplicate submission must not duplicate the response"
    );
    let request = state
        .session_store
        .hitl_request("permission-hitl")
        .expect("load HITL")
        .expect("HITL");
    assert_eq!(request.status, DesktopHitlStatus::Responded);
    assert_eq!(request.authority_revision, 2);
    assert_eq!(
        request.response_data,
        Some(json!({ "action": "allow", "granted": true, "scope": "once" }))
    );
    assert_eq!(request.response_actor.as_deref(), Some("local_user"));
    assert_eq!(request.response_revision, None);
    assert_eq!(
        request.idempotency_key.as_deref(),
        Some("permission-hitl:approve")
    );

    let replay = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/hitl/respond")
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "request_id": "permission-hitl",
                        "hitl_type": "permission",
                        "response_data": { "action": "allow", "granted": true, "scope": "once" },
                        "expected_revision": HITL_PENDING_AUTHORITY_REVISION,
                        "idempotency_key": "permission-hitl:approve",
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(replay.status(), StatusCode::OK);
    let replay_body = axum::body::to_bytes(replay.into_body(), usize::MAX)
        .await
        .expect("HITL replay body");
    let replay_payload: Value = serde_json::from_slice(&replay_body).expect("HITL replay json");
    assert_eq!(replay_payload["authority_revision"], 2);
    assert_eq!(replay_payload["duplicate"], true);

    let conflicting_replay = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/hitl/respond")
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "request_id": "permission-hitl",
                        "hitl_type": "permission",
                        "response_data": { "granted": false },
                        "expected_revision": HITL_PENDING_AUTHORITY_REVISION,
                        "idempotency_key": "permission-hitl:deny",
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(conflicting_replay.status(), StatusCode::CONFLICT);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn env_var_hitl_rejects_plaintext_without_mutating_checkpoint() {
    let state = test_state("launch-secret");
    let conversation = LocalConversation {
        id: "conversation-env-hitl".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Secret required".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Work,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    let mut suspended = SessionState::new(
        conversation.id.clone(),
        "Use a protected token",
        Some("local-project"),
    );
    suspended.status = SessionStatus::AwaitingInput;
    suspended.pending_hitl = Some(agistack_core::agent::types::HitlRequest::new(
        "env-hitl",
        HitlKind::EnvVar,
        "Provide API_TOKEN",
    ));
    state
        .checkpoints
        .save(&suspended)
        .await
        .expect("save checkpoint");
    state
        .persist_pending_hitl(&conversation.id, None, &suspended)
        .expect("persist pending HITL");

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/hitl/respond")
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"request_id":"env-hitl","hitl_type":"env_var","response_data":{"value":"must-not-persist"},"expected_revision":1,"idempotency_key":"env-hitl:respond"}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    let saved = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint")
        .expect("checkpoint");
    assert_eq!(saved, suspended);
    let request = state
        .session_store
        .hitl_request("env-hitl")
        .expect("load HITL")
        .expect("HITL");
    assert_eq!(request.status, DesktopHitlStatus::Pending);
    assert!(!serde_json::to_string(&request)
        .expect("serialize request")
        .contains("must-not-persist"));
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn a2ui_hitl_enforces_persisted_surface_action_authority_and_redacts_history() {
    use agistack_core::agent::types::{A2uiActionAuthority, A2uiAllowedAction, HitlRequest};

    let state = test_state("launch-secret");
    let conversation = LocalConversation {
        id: "conversation-a2ui-hitl".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "A2UI approval".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Work,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    let mut suspended = SessionState::new(
        conversation.id.clone(),
        "Choose the release action",
        Some("local-project"),
    );
    suspended.status = SessionStatus::AwaitingInput;
    suspended.pending_hitl = Some(
        HitlRequest::new(
            "a2ui-release-hitl",
            HitlKind::A2uiAction,
            "Choose the release action",
        )
        .with_a2ui_action(A2uiActionAuthority {
            surface_id: "release-surface".to_string(),
            block_id: "release-artifact".to_string(),
            title: Some("Release approval".to_string()),
            timeout_seconds: Some(300),
            allowed_actions: vec![A2uiAllowedAction {
                source_component_id: "approve-button".to_string(),
                action_name: "approve".to_string(),
            }],
        }),
    );
    state
        .checkpoints
        .save(&suspended)
        .await
        .expect("save checkpoint");
    state
        .persist_pending_hitl(&conversation.id, None, &suspended)
        .expect("persist pending A2UI HITL");

    let asked = state
        .session_store
        .timeline(&conversation.id, 20)
        .expect("load timeline")
        .into_iter()
        .find(|item| item["type"] == "a2ui_action_asked")
        .expect("A2UI request timeline item");
    assert_eq!(asked["payload"]["surface_id"], "release-surface");
    assert_eq!(asked["payload"]["block_id"], "release-artifact");
    assert_eq!(
        asked["payload"]["allowed_actions"],
        json!([{
            "source_component_id": "approve-button",
            "action_name": "approve",
        }])
    );
    assert_eq!(
        asked["payload"]["authority_revision"],
        HITL_PENDING_AUTHORITY_REVISION
    );

    let app = local_router(Arc::clone(&state));
    let forbidden = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/agent/hitl/respond",
            "launch-secret",
            json!({
                "request_id": "a2ui-release-hitl",
                "hitl_type": "a2ui_action",
                "response_data": {
                    "surface_id": "release-surface",
                    "source_component_id": "approve-button",
                    "action_name": "delete",
                    "context": {},
                },
                "expected_revision": HITL_PENDING_AUTHORITY_REVISION,
                "idempotency_key": "a2ui-release:delete",
            }),
        ))
        .await
        .expect("forbidden response");
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let unsafe_context = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/agent/hitl/respond",
            "launch-secret",
            json!({
                "request_id": "a2ui-release-hitl",
                "hitl_type": "a2ui_action",
                "response_data": {
                    "surface_id": "release-surface",
                    "source_component_id": "approve-button",
                    "action_name": "approve",
                    "context": {"nested": {"secret": "must-not-persist"}},
                },
                "expected_revision": HITL_PENDING_AUTHORITY_REVISION,
                "idempotency_key": "a2ui-release:unsafe",
            }),
        ))
        .await
        .expect("unsafe context response");
    assert_eq!(unsafe_context.status(), StatusCode::BAD_REQUEST);

    let response_body = json!({
        "request_id": "a2ui-release-hitl",
        "hitl_type": "a2ui_action",
        "response_data": {
            "surface_id": "release-surface",
            "source_component_id": "approve-button",
            "action_name": "approve",
            "context": {"release": "2026.07", "approved": true},
        },
        "expected_revision": HITL_PENDING_AUTHORITY_REVISION,
        "idempotency_key": "a2ui-release:approve",
    });
    let accepted = app
        .clone()
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/agent/hitl/respond",
            "launch-secret",
            response_body.clone(),
        ))
        .await
        .expect("accepted response");
    assert_eq!(accepted.status(), StatusCode::OK);
    let accepted_payload = response_json(accepted).await;
    assert_eq!(accepted_payload["authority_status"], "answered");
    assert_eq!(accepted_payload["duplicate"], false);

    let replay = app
        .oneshot(authenticated_json_request(
            "POST",
            "/api/v1/agent/hitl/respond",
            "launch-secret",
            response_body,
        ))
        .await
        .expect("idempotent replay");
    assert_eq!(replay.status(), StatusCode::OK);
    assert_eq!(response_json(replay).await["duplicate"], true);

    let timeline = state
        .session_store
        .timeline(&conversation.id, 50)
        .expect("load answered timeline");
    let answered = timeline
        .iter()
        .find(|item| item["type"] == "a2ui_action_answered")
        .expect("A2UI answered timeline item");
    assert_eq!(answered["payload"]["action_name"], "approve");
    assert_eq!(answered["payload"]["source_component_id"], "approve-button");
    let history = serde_json::to_string(&timeline).expect("serialize timeline");
    assert!(!history.contains("2026.07"));
    assert!(!history.contains("must-not-persist"));
}

pub(super) fn seed_controlled_run(
    state: &Arc<LocalRuntimeState>,
    suffix: &str,
) -> (LocalConversation, DesktopRun) {
    let conversation = LocalConversation {
        id: format!("conversation-control-{suffix}"),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Controlled run".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    state
        .session_store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": format!("control-task-{suffix}"),
                "conversation_id": conversation.id,
                "content": "Control the run",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let outcome = state
        .session_store
        .approve_plan_and_start(
            &conversation.id,
            "local-project",
            &format!("control-key-{suffix}"),
            &format!("control-message-{suffix}"),
            "Execute under human control",
            &now_iso(),
        )
        .expect("approve plan");
    let running = state
        .session_store
        .prepare_run_for_execution(&outcome.run.id, &now_iso())
        .expect("prepare run")
        .expect("running run");
    (conversation, running)
}

fn seed_queued_authoritative_run(
    state: &Arc<LocalRuntimeState>,
    suffix: &str,
) -> (LocalConversation, DesktopRun) {
    let conversation = LocalConversation {
        id: format!("conversation-queued-{suffix}"),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Queued authoritative run".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    state
        .session_store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": format!("queued-task-{suffix}"),
                "conversation_id": conversation.id,
                "content": "Execute once after recovery",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let queued = state
        .session_store
        .approve_plan_and_start(
            &conversation.id,
            "local-project",
            &format!("queued-key-{suffix}"),
            &format!("queued-message-{suffix}"),
            "Execute the recovered plan once",
            &now_iso(),
        )
        .expect("approve plan")
        .run;
    (conversation, queued)
}

async fn seed_transferred_recovery_fork(
    state: &Arc<LocalRuntimeState>,
    suffix: &str,
) -> (LocalConversation, DesktopRun, DesktopRun) {
    let (conversation, queued_source) = seed_queued_authoritative_run(state, suffix);
    let running_source = state
        .prepare_authoritative_run_for_execution(
            &queued_source.id,
            &conversation.id,
            &conversation.project_id,
            &queued_source.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare recovery source")
        .expect("running recovery source");
    let disconnected_source = state
        .session_store
        .transition_run(
            &running_source.id,
            running_source.revision,
            DesktopRunStatus::Disconnected,
            None,
            &now_iso(),
        )
        .expect("disconnect recovery source");
    let (forked, created) = state
        .session_store
        .fork_recovery_run(
            &disconnected_source.id,
            disconnected_source.revision,
            &format!("transferred-fork-key-{suffix}"),
            DesktopExecutionEnvironment {
                id: format!("transferred-fork-environment-{suffix}"),
                kind: DesktopExecutionEnvironmentKind::Worktree,
                label: format!("Transferred recovery fork {suffix}"),
                workspace_path: format!("/tmp/agistack-transferred-fork-{suffix}"),
                repository_root: None,
                branch: Some(format!("agistack/transferred-fork-{suffix}")),
                base_commit: None,
                source_run_id: Some(disconnected_source.id.clone()),
                created_at: now_iso(),
            },
            &now_iso(),
        )
        .expect("create recovery fork");
    assert!(created);
    state
        .session_store
        .transfer_checkpoint_authority(&disconnected_source, &forked, &now_iso())
        .expect("transfer checkpoint authority");
    assert!(state
        .session_store
        .checkpoint_authority(&conversation.id)
        .expect("load transferred checkpoint authority")
        .is_some_and(|authority| authority.matches_run(&forked)));
    (conversation, disconnected_source, forked)
}

async fn seed_transferred_unstarted_recovery_fork(
    state: &Arc<LocalRuntimeState>,
    suffix: &str,
) -> (LocalConversation, DesktopRun, DesktopRun) {
    let (conversation, queued_source) = seed_queued_authoritative_run(state, suffix);
    assert!(state
        .ensure_authoritative_launch_checkpoint(&queued_source)
        .await
        .expect("seed unstarted recovery checkpoint"));
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover queued source");
    }
    let interrupted_source = state
        .session_store
        .run(&queued_source.id)
        .expect("load interrupted source")
        .expect("interrupted source");
    assert!(authority_store::is_recovered_unstarted_run(
        &interrupted_source
    ));
    let (forked, created) = state
        .session_store
        .fork_recovery_run(
            &interrupted_source.id,
            interrupted_source.revision,
            &format!("transferred-unstarted-fork-key-{suffix}"),
            DesktopExecutionEnvironment {
                id: format!("transferred-unstarted-fork-environment-{suffix}"),
                kind: DesktopExecutionEnvironmentKind::Worktree,
                label: format!("Transferred unstarted recovery fork {suffix}"),
                workspace_path: format!("/tmp/agistack-transferred-unstarted-fork-{suffix}"),
                repository_root: None,
                branch: Some(format!("agistack/transferred-unstarted-fork-{suffix}")),
                base_commit: None,
                source_run_id: Some(interrupted_source.id.clone()),
                created_at: now_iso(),
            },
            &now_iso(),
        )
        .expect("create unstarted recovery fork");
    assert!(created);
    state
        .session_store
        .transfer_checkpoint_authority(&interrupted_source, &forked, &now_iso())
        .expect("transfer unstarted checkpoint authority");
    (conversation, interrupted_source, forked)
}

async fn assert_transferred_source_controls_stop_before_core(
    state: &Arc<LocalRuntimeState>,
    checkpoints: &CountingCheckpointStore,
    conversation: &LocalConversation,
    source: &DesktopRun,
    forked: &DesktopRun,
) {
    let checkpoint_before = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load fork checkpoint")
        .expect("fork checkpoint");
    let authority_before = state
        .session_store
        .checkpoint_authority(&conversation.id)
        .expect("load fork checkpoint authority")
        .expect("fork checkpoint authority");
    assert!(authority_before.matches_run(forked));
    let source_events_before = state
        .session_store
        .run_events(&source.id)
        .expect("load source events")
        .len();
    let fork_events_before = state
        .session_store
        .run_events(&forked.id)
        .expect("load fork events")
        .len();
    let timeline_before = state
        .session_store
        .timeline(&conversation.id, 100)
        .expect("load timeline")
        .len();
    let event_counter_before = state.event_counter.load(Ordering::SeqCst);
    checkpoints.reset();
    state.agent_run_claim_attempts.store(0, Ordering::SeqCst);
    state.agent_engine_attempts.store(0, Ordering::SeqCst);

    for action in ["pause", "resume", "cancel"] {
        let response = local_router(Arc::clone(state))
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/agent/runs/{}/{action}", source.id))
                    .header("authorization", "Bearer launch-secret")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(
                        r#"{{"expected_revision":{}}}"#,
                        source.revision
                    )))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::CONFLICT, "{action}");
        assert_eq!(
            response_json(response).await["detail"],
            CHECKPOINT_CONTROL_AUTHORITY_ERROR,
            "{action}"
        );
    }

    assert_eq!(
        checkpoints.operation_counts(),
        CheckpointOperationCounts {
            loads: 0,
            saves: 0,
            deletes: 0,
        }
    );
    assert_eq!(state.agent_run_claim_attempts.load(Ordering::SeqCst), 0);
    assert_eq!(state.agent_engine_attempts.load(Ordering::SeqCst), 0);
    assert_eq!(
        state.event_counter.load(Ordering::SeqCst),
        event_counter_before
    );
    assert!(state
        .agent_runs
        .lock()
        .expect("local agent runs")
        .is_empty());
    assert_eq!(
        state
            .session_store
            .run_events(&source.id)
            .expect("reload source events")
            .len(),
        source_events_before
    );
    assert_eq!(
        state
            .session_store
            .run_events(&forked.id)
            .expect("reload fork events")
            .len(),
        fork_events_before
    );
    assert_eq!(
        state
            .session_store
            .timeline(&conversation.id, 100)
            .expect("reload timeline")
            .len(),
        timeline_before
    );
    let stored_source = state
        .session_store
        .run(&source.id)
        .expect("load source")
        .expect("source");
    assert_eq!(stored_source.status, source.status);
    assert_eq!(stored_source.revision, source.revision);
    assert_eq!(stored_source.error, source.error);
    let stored_fork = state
        .session_store
        .run(&forked.id)
        .expect("load fork")
        .expect("fork");
    assert_eq!(stored_fork.status, forked.status);
    assert_eq!(stored_fork.revision, forked.revision);
    assert_eq!(stored_fork.error, forked.error);
    assert_eq!(
        state
            .session_store
            .checkpoint_authority(&conversation.id)
            .expect("reload fork checkpoint authority")
            .expect("fork checkpoint authority"),
        authority_before
    );
    assert_eq!(
        state
            .checkpoints
            .load(&conversation.id)
            .await
            .expect("reload fork checkpoint")
            .expect("fork checkpoint"),
        checkpoint_before
    );
}

fn queue_next_input(
    state: &Arc<LocalRuntimeState>,
    run: &DesktopRun,
    suffix: &str,
) -> steering::DesktopRunInput {
    state
        .session_store
        .create_run_input(session_store::CreateRunInput {
            run_id: &run.id,
            expected_run_revision: run.revision,
            message_id: &format!("queue-message-{suffix}"),
            idempotency_key: &format!("queue-key-{suffix}"),
            delivery: RunInputDelivery::QueueNext,
            content: "Run this after the authoritative execution settles",
            references: Vec::new(),
            context_items: Vec::new(),
            now: &now_iso(),
        })
        .expect("queue next input")
        .0
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn review_approval_completes_the_same_authoritative_run() {
    let state = test_state("launch-secret");
    let (_conversation, running) = seed_controlled_run(&state, "approve-review");
    let ready = state
        .session_store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::ReadyReview,
            None,
            &now_iso(),
        )
        .expect("ready review");
    state
        .browser_once_consents
        .lock()
        .unwrap()
        .insert((ready.id.clone(), "example.com".to_string()));

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/review", ready.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"action":"approve","expected_revision":{}}}"#,
                    ready.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let completed = state
        .session_store
        .run(&ready.id)
        .expect("load run")
        .expect("run");
    assert_eq!(completed.status, DesktopRunStatus::Completed);
    assert_eq!(completed.id, ready.id);
    assert_eq!(completed.revision, ready.revision + 1);
    assert!(
        state.browser_once_consents.lock().unwrap().is_empty(),
        "review approval must clear the run's once consents"
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn paused_run_can_cancel_without_restarting_execution() {
    let state = test_state("launch-secret");
    let (conversation, running) = seed_controlled_run(&state, "cancel-paused");
    let paused = state
        .session_store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::Paused,
            None,
            &now_iso(),
        )
        .expect("pause run");
    let mut checkpoint = SessionState::new(
        conversation.id,
        "Execute under human control",
        Some("local-project"),
    );
    checkpoint.status = SessionStatus::Paused;
    state
        .checkpoints
        .save(&checkpoint)
        .await
        .expect("save paused checkpoint");
    state
        .session_store
        .bind_checkpoint_authority(&paused, &now_iso())
        .expect("bind paused checkpoint authority");
    state
        .browser_once_consents
        .lock()
        .unwrap()
        .insert((paused.id.clone(), "example.com".to_string()));

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/cancel", paused.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    paused.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let cancelled = state
        .session_store
        .run(&paused.id)
        .expect("load run")
        .expect("run");
    assert_eq!(cancelled.status, DesktopRunStatus::Cancelled);
    assert!(cancelled.completed_at.is_some());
    assert!(
        state.browser_once_consents.lock().unwrap().is_empty(),
        "cancel must clear the run's once consents"
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn pause_rejects_a_running_record_without_an_attached_execution() {
    let state = test_state("launch-secret");
    let (_conversation, running) = seed_controlled_run(&state, "pause-detached");
    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/pause", running.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    running.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::CONFLICT);
    let stored = state
        .session_store
        .run(&running.id)
        .expect("load run")
        .expect("run");
    assert_eq!(stored.status, DesktopRunStatus::Running);
    assert_eq!(stored.revision, running.revision);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn steer_now_persists_before_ack_and_applies_without_advancing_run_revision() {
    let state = test_state("launch-secret");
    let (conversation, running) = seed_controlled_run(&state, "steer-now");
    let control = state
        .claim_agent_run(&conversation.id, Some(&running.id))
        .expect("attach execution");
    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/inputs", running.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "expected_run_revision": running.revision,
                        "message": "Keep the public API stable",
                        "message_id": "steer-now-message",
                        "idempotency_key": "steer-now-key",
                        "delivery": "steer_now",
                        "references": [],
                        "context_items": [{
                            "kind": "command",
                            "resource_id": "/verify",
                            "label": "/verify"
                        }],
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let payload: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(payload["delivery_mode"], "steer_now");
    assert_eq!(payload["input"]["status"], "pending_boundary");
    assert_eq!(
        payload["input"]["context_items"][0]["resource_id"],
        "/verify"
    );
    assert_eq!(payload["run_revision"], running.revision);
    let directive = control
        .directive(&conversation.id, 4)
        .await
        .expect("steering directive");
    let RunDirective::Steer(instruction) = directive else {
        panic!("expected steering directive");
    };
    assert_eq!(
        instruction.content,
        "Keep the public API stable\n\nStructured composer context:\n- Command: /verify (/verify)"
    );
    control
        .acknowledge_steering(&conversation.id, &instruction.id, 4)
        .await
        .expect("acknowledge steering");
    let inputs = state
        .session_store
        .list_run_inputs(&running.id)
        .expect("list inputs");
    assert_eq!(inputs[0].status, steering::RunInputStatus::Applied);
    assert_eq!(inputs[0].applied_round, Some(4));
    let stored = state
        .session_store
        .run(&running.id)
        .expect("load run")
        .expect("run");
    assert_eq!(stored.revision, running.revision);
    state.release_agent_run(&conversation.id);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn queue_next_waits_through_review_then_promotes_once_to_a_plan_turn() {
    let state = test_state("launch-secret");
    let (conversation, running) = seed_controlled_run(&state, "queue-next");
    let control = state
        .claim_agent_run(&conversation.id, Some(&running.id))
        .expect("attach execution");
    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/inputs", running.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "expected_run_revision": running.revision,
                        "message": "Run the compatibility matrix next",
                        "message_id": "queue-next-message",
                        "idempotency_key": "queue-next-key",
                        "delivery": "queue_next",
                        "references": [],
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let payload: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(payload["delivery_mode"], "queue_next");
    assert_eq!(payload["queue_position"], 1);
    assert_eq!(
        control
            .directive(&conversation.id, 0)
            .await
            .expect("control directive"),
        RunDirective::Continue
    );
    let ready = state
        .session_store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::ReadyReview,
            None,
            &now_iso(),
        )
        .expect("review boundary");
    state
        .session_store
        .settle_queued_run_inputs(&ready.id, ready.status, &ready.updated_at)
        .expect("settle queue");
    let reviewing_inputs = state
        .session_store
        .list_run_inputs(&running.id)
        .expect("list inputs");
    assert_eq!(reviewing_inputs[0].status, steering::RunInputStatus::Queued);
    let input_id = reviewing_inputs[0].id.clone();
    state.release_agent_run(&conversation.id);
    let premature = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/agent/run-inputs/{input_id}/promote-to-plan"
                ))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "expected_source_run_revision": ready.revision,
                        "idempotency_key": "promote-queue-next",
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(premature.status(), StatusCode::CONFLICT);
    let completed = state
        .session_store
        .transition_run(
            &ready.id,
            ready.revision,
            DesktopRunStatus::Completed,
            None,
            &now_iso(),
        )
        .expect("complete source run");
    state
        .session_store
        .settle_queued_run_inputs(&completed.id, completed.status, &completed.updated_at)
        .expect("settle completed queue");
    let completed_inputs = state
        .session_store
        .list_run_inputs(&running.id)
        .expect("list completed inputs");
    assert_eq!(completed_inputs[0].status, steering::RunInputStatus::Ready);
    assert_eq!(completed_inputs[0].queue_position, Some(1));

    let promote = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/agent/run-inputs/{input_id}/promote-to-plan"
                ))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "expected_source_run_revision": completed.revision,
                        "idempotency_key": "promote-queue-next",
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(promote.status(), StatusCode::OK);
    let body = axum::body::to_bytes(promote.into_body(), usize::MAX)
        .await
        .expect("body");
    let payload: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(payload["created"], true);
    assert_eq!(payload["action"], "start_plan_turn");
    assert_eq!(payload["input"]["status"], "promoted_to_plan");
    assert_eq!(payload["conversation"]["current_mode"], "plan");

    let replay = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/agent/run-inputs/{input_id}/promote-to-plan"
                ))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "expected_source_run_revision": completed.revision,
                        "idempotency_key": "promote-queue-next",
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(replay.status(), StatusCode::OK);
    let body = axum::body::to_bytes(replay.into_body(), usize::MAX)
        .await
        .expect("body");
    let payload: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(payload["created"], false);

    let conflict = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/agent/run-inputs/{input_id}/promote-to-plan"
                ))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "expected_source_run_revision": completed.revision,
                        "idempotency_key": "different-promotion-key",
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn pause_route_signals_the_attached_execution_without_faking_run_state() {
    let state = test_state("launch-secret");
    let (conversation, running) = seed_controlled_run(&state, "pause-attached");
    state
        .checkpoints
        .save(&SessionState::new(
            conversation.id.clone(),
            running.request_message.clone(),
            Some(running.project_id.as_str()),
        ))
        .await
        .expect("save running checkpoint");
    state
        .session_store
        .bind_checkpoint_authority(&running, &now_iso())
        .expect("bind running checkpoint authority");
    let control = state
        .claim_agent_run(&conversation.id, Some(&running.id))
        .expect("attach execution");
    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/pause", running.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    running.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        control
            .directive(&conversation.id, 0)
            .await
            .expect("control directive"),
        RunDirective::Pause
    );
    let stored = state
        .session_store
        .run(&running.id)
        .expect("load run")
        .expect("run");
    assert_eq!(stored.status, DesktopRunStatus::Running);
    assert_eq!(stored.revision, running.revision);
    state.release_agent_run(&conversation.id);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn resume_continues_the_same_paused_run_from_its_checkpoint() {
    let state = test_state("launch-secret");
    let (conversation, running) = seed_controlled_run(&state, "resume-paused");
    let paused = state
        .session_store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::Paused,
            None,
            &now_iso(),
        )
        .expect("pause run");
    let mut checkpoint = SessionState::new(
        conversation.id.clone(),
        "Execute under human control",
        Some("local-project"),
    );
    checkpoint.status = SessionStatus::Paused;
    state
        .checkpoints
        .save(&checkpoint)
        .await
        .expect("save paused checkpoint");

    state
        .session_store
        .bind_checkpoint_authority(&paused, &now_iso())
        .expect("bind resume checkpoint authority");
    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/resume", paused.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    paused.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let payload: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(payload["run"]["id"], paused.id);
    assert_eq!(payload["run"]["status"], "running");
    assert_eq!(payload["run"]["revision"], paused.revision + 1);

    let mut final_run = None;
    for _ in 0..100 {
        let run = state
            .session_store
            .run(&paused.id)
            .expect("load run")
            .expect("run");
        if run.status == DesktopRunStatus::ReadyReview {
            final_run = Some(run);
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(final_run.expect("resumed run reaches review").id, paused.id);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn reconnect_starts_a_recovered_unstarted_run_once_with_the_original_authority() {
    let state = test_state("launch-secret");
    let (conversation, queued) = seed_queued_authoritative_run(&state, "reconnect");
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover queued run");
    }
    let interrupted = state
        .session_store
        .run(&queued.id)
        .expect("load run")
        .expect("recovered run");
    assert_eq!(interrupted.status, DesktopRunStatus::Interrupted);
    assert!(interrupted.started_at.is_none());

    let recovery_projection = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/conversations/{}/session?tenant_id=local&project_id=local-project&workspace_id=local-workspace",
                    conversation.id
                ))
                .header("authorization", "Bearer launch-secret")
                .body(Body::empty())
                .expect("projection request"),
        )
        .await
        .expect("projection response");
    assert_eq!(recovery_projection.status(), StatusCode::OK);
    let recovery_projection = response_json(recovery_projection).await;
    assert_eq!(
        recovery_projection["capabilities"]["run_actions"],
        json!(["reconnect", "fork", "cancel"])
    );
    assert!(recovery_projection["capabilities"]["allowed_actions"]
        .as_array()
        .is_some_and(|actions| actions.iter().any(|action| action == "reconnect")));

    let held_control = state
        .claim_agent_run(&conversation.id, Some(&interrupted.id))
        .expect("hold conversation execution claim");
    Arc::clone(&state)
        .run_agent_message(
            conversation.id.clone(),
            conversation.project_id.clone(),
            interrupted.request_message.clone(),
            interrupted.message_id.clone(),
            Some(interrupted.id.clone()),
            None,
        )
        .await;
    let still_interrupted = state
        .session_store
        .run(&interrupted.id)
        .expect("load run after rejected concurrent start")
        .expect("run after rejected concurrent start");
    assert_eq!(still_interrupted.status, DesktopRunStatus::Interrupted);
    assert_eq!(still_interrupted.revision, interrupted.revision);
    assert!(Arc::ptr_eq(
        &held_control,
        &state
            .control_for_run(&interrupted)
            .expect("original control remains attached")
    ));
    state.release_agent_run(&conversation.id);

    let app = local_router(Arc::clone(&state));
    let first = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/resume", interrupted.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    interrupted.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(first.status(), StatusCode::OK);
    let payload = response_json(first).await;
    assert_eq!(payload["accepted"], true);
    assert_eq!(payload["status"], "restart_requested");
    assert_eq!(payload["run"]["id"], interrupted.id);

    let replay = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/resume", interrupted.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    interrupted.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(replay.status(), StatusCode::CONFLICT);

    let mut final_run = None;
    for _ in 0..100 {
        let run = state
            .session_store
            .run(&interrupted.id)
            .expect("load run")
            .expect("run");
        if run.status == DesktopRunStatus::ReadyReview {
            final_run = Some(run);
            break;
        }
        tokio::task::yield_now().await;
    }
    let completed = final_run.expect("restarted run reaches review");
    assert_eq!(completed.id, interrupted.id);
    assert_eq!(completed.plan_version_id, interrupted.plan_version_id);
    assert_eq!(completed.idempotency_key, interrupted.idempotency_key);
    let run_events = state
        .session_store
        .run_events(&interrupted.id)
        .expect("run events");
    let restarted = run_events
        .iter()
        .find(|event| event["type"] == "running")
        .expect("running event after reconnect");
    assert!(restarted["error"].is_null());
    assert_eq!(
        state
            .session_store
            .timeline(&conversation.id, 100)
            .expect("timeline")
            .iter()
            .filter(|item| {
                item["type"] == "user_message" && item["message_id"] == interrupted.message_id
            })
            .count(),
        1
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn recovered_unstarted_run_cancels_without_a_core_checkpoint() {
    let state = test_state("launch-secret");
    let (conversation, queued) = seed_queued_authoritative_run(&state, "cancel");
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover queued run");
    }
    let interrupted = state
        .session_store
        .run(&queued.id)
        .expect("load run")
        .expect("recovered run");
    assert_eq!(interrupted.status, DesktopRunStatus::Interrupted);
    assert!(state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint")
        .is_none());

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/cancel", interrupted.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    interrupted.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let payload = response_json(response).await;
    assert_eq!(payload["status"], "cancelled");
    assert_eq!(payload["run"]["id"], interrupted.id);
    assert_eq!(payload["run"]["status"], "cancelled");
    assert_eq!(payload["run"]["revision"], interrupted.revision + 1);
    assert!(payload["run"]["error"].is_null());
    let checkpoint = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint")
        .expect("cancel checkpoint was seeded before the desktop commit");
    assert_eq!(checkpoint.status, SessionStatus::Cancelled);
    assert_eq!(checkpoint.goal, interrupted.request_message);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn recovered_unstarted_run_cancels_a_seeded_launch_checkpoint() {
    let state = test_state("launch-secret");
    let (conversation, queued) = seed_queued_authoritative_run(&state, "cancel-seeded");
    assert!(state
        .ensure_authoritative_launch_checkpoint(&queued)
        .await
        .expect("seed launch checkpoint"));
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover queued run");
    }
    let interrupted = state
        .session_store
        .run(&queued.id)
        .expect("load run")
        .expect("recovered run");
    assert_eq!(interrupted.status, DesktopRunStatus::Interrupted);

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/cancel", interrupted.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    interrupted.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let payload = response_json(response).await;
    assert_eq!(payload["run"]["status"], "cancelled");
    let checkpoint = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint")
        .expect("cancelled checkpoint");
    assert_eq!(checkpoint.status, SessionStatus::Cancelled);
    assert_eq!(checkpoint.goal, interrupted.request_message);
}

#[tokio::test]
async fn environment_validation_failure_terminalizes_the_seeded_launch_checkpoint() {
    let state = test_state("launch-secret");
    let conversation = LocalConversation {
        id: "conversation-invalid-launch-environment".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Invalid launch environment".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    state
        .session_store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "invalid-launch-environment-task",
                "conversation_id": conversation.id,
                "content": "Validate the launch environment",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let plan = state
        .session_store
        .latest_draft_plan(&conversation.id)
        .expect("load plan")
        .expect("plan");
    let queued = state
        .session_store
        .approve_plan_and_start_in_environment(session_store::ApprovePlanStartInput {
            conversation_id: &conversation.id,
            project_id: "local-project",
            plan_version_id: &plan.id,
            expected_plan_version: plan.version,
            idempotency_key: "invalid-launch-environment-key",
            message_id: "invalid-launch-environment-message",
            request_message: "Execute with an invalid environment",
            environment: Some(authority_store::DesktopExecutionEnvironment {
                id: "invalid-launch-environment".to_string(),
                kind: DesktopExecutionEnvironmentKind::Local,
                label: "Missing local workspace".to_string(),
                workspace_path: test_root().join("missing").to_string_lossy().into_owned(),
                repository_root: None,
                branch: None,
                base_commit: None,
                source_run_id: None,
                created_at: now_iso(),
            }),
            requested_environment_kind: DesktopExecutionEnvironmentKind::Local,
            permission_profile: DesktopPermissionProfile::WorkspaceWrite,
            now: &now_iso(),
        })
        .expect("approve run")
        .run;

    Arc::clone(&state)
        .run_agent_message(
            conversation.id.clone(),
            conversation.project_id.clone(),
            queued.request_message.clone(),
            queued.message_id.clone(),
            Some(queued.id.clone()),
            None,
        )
        .await;

    let failed = state
        .session_store
        .run(&queued.id)
        .expect("load run")
        .expect("failed run");
    assert_eq!(failed.status, DesktopRunStatus::Failed);
    let checkpoint = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint")
        .expect("failed checkpoint");
    assert_eq!(checkpoint.status, SessionStatus::Failed);
    assert_eq!(checkpoint.goal, queued.request_message);
}

#[tokio::test]
async fn preclaimed_control_is_released_when_agent_message_fails_authority_preflight() {
    let state = test_state("launch-secret");
    let missing_conversation_id = "missing-preclaimed-conversation";
    let missing_control = state
        .claim_agent_run(missing_conversation_id, Some("missing-run"))
        .expect("claim missing conversation");
    Arc::clone(&state)
        .run_agent_message(
            missing_conversation_id.to_string(),
            "local-project".to_string(),
            "Execute".to_string(),
            "missing-message".to_string(),
            Some("missing-run".to_string()),
            Some(missing_control),
        )
        .await;
    let reclaimed = state
        .claim_agent_run(missing_conversation_id, Some("missing-run"))
        .expect("missing conversation claim was released");
    state.release_agent_run_if_control(missing_conversation_id, &reclaimed);

    let conversation = LocalConversation {
        id: "conversation-preflight-project-mismatch".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Project mismatch".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    let mismatched_control = state
        .claim_agent_run(&conversation.id, None)
        .expect("claim mismatched conversation");
    Arc::clone(&state)
        .run_agent_message(
            conversation.id.clone(),
            "another-project".to_string(),
            "Execute".to_string(),
            "mismatched-message".to_string(),
            None,
            Some(mismatched_control),
        )
        .await;
    let reclaimed = state
        .claim_agent_run(&conversation.id, None)
        .expect("project mismatch claim was released");
    state.release_agent_run_if_control(&conversation.id, &reclaimed);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn disconnect_after_running_commit_reconnects_from_seeded_launch_checkpoint() {
    let state = test_state("launch-secret");
    let (conversation, queued) = seed_queued_authoritative_run(&state, "launch-checkpoint");
    let running = state
        .prepare_authoritative_run_for_execution(
            &queued.id,
            &conversation.id,
            &conversation.project_id,
            &queued.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare authoritative run")
        .expect("running run");
    assert_eq!(running.status, DesktopRunStatus::Running);
    let initial_checkpoint = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load launch checkpoint")
        .expect("launch checkpoint");
    assert_eq!(initial_checkpoint.status, SessionStatus::Running);
    assert_eq!(initial_checkpoint.round, 0);
    assert_eq!(initial_checkpoint.goal, queued.request_message);

    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover running launch");
    }
    let disconnected = state
        .session_store
        .run(&running.id)
        .expect("load disconnected run")
        .expect("disconnected run");
    assert_eq!(disconnected.status, DesktopRunStatus::Disconnected);

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/resume", disconnected.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    disconnected.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let payload = response_json(response).await;
    assert_eq!(payload["run"]["id"], disconnected.id);
    assert_eq!(payload["run"]["status"], "running");

    let mut final_run = None;
    for _ in 0..100 {
        let run = state
            .session_store
            .run(&disconnected.id)
            .expect("load run")
            .expect("run");
        if run.status == DesktopRunStatus::ReadyReview {
            final_run = Some(run);
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        final_run.expect("reconnected launch reaches review").id,
        disconnected.id
    );
}

#[tokio::test]
async fn startup_reconciles_terminal_core_checkpoints_into_desktop_runs() {
    let state = test_state("launch-secret");
    let cases = [
        (
            "terminal-failed",
            SessionStatus::Failed,
            DesktopRunStatus::Failed,
        ),
        (
            "terminal-finished",
            SessionStatus::Finished,
            DesktopRunStatus::ReadyReview,
        ),
        (
            "terminal-cancelled",
            SessionStatus::Cancelled,
            DesktopRunStatus::Cancelled,
        ),
    ];
    let mut runs = Vec::with_capacity(cases.len());
    for (suffix, checkpoint_status, expected_status) in cases {
        let (conversation, queued) = seed_queued_authoritative_run(&state, suffix);
        let running = state
            .prepare_authoritative_run_for_execution(
                &queued.id,
                &conversation.id,
                &conversation.project_id,
                &queued.request_message,
                &now_iso(),
            )
            .await
            .expect("prepare authoritative run")
            .expect("running run");
        let mut checkpoint = state
            .checkpoints
            .load(&conversation.id)
            .await
            .expect("load checkpoint")
            .expect("launch checkpoint");
        checkpoint.status = checkpoint_status;
        checkpoint.answer = (checkpoint_status == SessionStatus::Failed)
            .then(|| "checkpoint failed before desktop settlement".to_string());
        state
            .checkpoints
            .save(&checkpoint)
            .await
            .expect("save terminal checkpoint");
        runs.push((running, expected_status));
    }
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover running records");
    }
    for (run, _) in &runs {
        assert_eq!(
            state
                .session_store
                .run(&run.id)
                .expect("load disconnected run")
                .expect("disconnected run")
                .status,
            DesktopRunStatus::Disconnected
        );
    }

    state
        .reconcile_recovered_runs_from_checkpoints()
        .await
        .expect("reconcile recovered runs");

    for (run, expected_status) in runs {
        let reconciled = state
            .session_store
            .run(&run.id)
            .expect("load reconciled run")
            .expect("reconciled run");
        assert_eq!(reconciled.status, expected_status);
        assert_eq!(reconciled.revision, run.revision + 2);
        if expected_status == DesktopRunStatus::Failed {
            assert_eq!(
                reconciled.error.as_deref(),
                Some("checkpoint failed before desktop settlement")
            );
        }
    }
}

#[tokio::test]
async fn startup_reconciles_only_the_current_recovery_fork() {
    let state = test_state("launch-secret");
    let (conversation, queued_source) =
        seed_queued_authoritative_run(&state, "current-recovery-fork");
    let running_source = state
        .prepare_authoritative_run_for_execution(
            &queued_source.id,
            &conversation.id,
            &conversation.project_id,
            &queued_source.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare source run")
        .expect("running source run");
    let disconnected_source = state
        .session_store
        .transition_run(
            &running_source.id,
            running_source.revision,
            DesktopRunStatus::Disconnected,
            None,
            &now_iso(),
        )
        .expect("disconnect source run");
    let (queued_fork, created) = state
        .session_store
        .fork_recovery_run(
            &disconnected_source.id,
            disconnected_source.revision,
            "current-recovery-fork-key",
            authority_store::DesktopExecutionEnvironment {
                id: "current-recovery-fork-environment".to_string(),
                kind: DesktopExecutionEnvironmentKind::Worktree,
                label: "Current recovery fork".to_string(),
                workspace_path: "/tmp/agistack-current-recovery-fork".to_string(),
                repository_root: Some("/tmp/agistack-current-recovery-source".to_string()),
                branch: Some("agistack/current-recovery-fork".to_string()),
                base_commit: Some("current-recovery-base".to_string()),
                source_run_id: Some(disconnected_source.id.clone()),
                created_at: now_iso(),
            },
            &now_iso(),
        )
        .expect("fork recovery run");
    assert!(created);
    state
        .session_store
        .transfer_checkpoint_authority(&disconnected_source, &queued_fork, &now_iso())
        .expect("transfer checkpoint authority to recovery fork");
    let running_fork = state
        .prepare_authoritative_run_for_execution(
            &queued_fork.id,
            &conversation.id,
            &conversation.project_id,
            &queued_fork.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare recovery fork")
        .expect("running recovery fork");
    let mut checkpoint = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load recovery checkpoint")
        .expect("recovery checkpoint");
    checkpoint.status = SessionStatus::Finished;
    checkpoint.answer = Some("recovery fork completed".to_string());
    state
        .checkpoints
        .save(&checkpoint)
        .await
        .expect("save finished recovery checkpoint");
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover running fork");
    }

    state
        .reconcile_recovered_runs_from_checkpoints()
        .await
        .expect("reconcile current recovery fork");

    let stored_source = state
        .session_store
        .run(&disconnected_source.id)
        .expect("load source run")
        .expect("source run");
    assert_eq!(stored_source.status, DesktopRunStatus::Disconnected);
    assert_eq!(stored_source.revision, disconnected_source.revision);
    let stored_fork = state
        .session_store
        .run(&running_fork.id)
        .expect("load recovery fork")
        .expect("recovery fork");
    assert_eq!(stored_fork.status, DesktopRunStatus::ReadyReview);
    assert_eq!(stored_fork.revision, running_fork.revision + 2);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn startup_quarantines_checkpoint_authority_mismatch_before_reconnect() {
    let state = test_state("launch-secret");
    let (conversation, queued) =
        seed_queued_authoritative_run(&state, "checkpoint-authority-mismatch");
    let running = state
        .prepare_authoritative_run_for_execution(
            &queued.id,
            &conversation.id,
            &conversation.project_id,
            &queued.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare authoritative run")
        .expect("running authoritative run");
    let mut mismatched_checkpoint = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load launch checkpoint")
        .expect("launch checkpoint");
    mismatched_checkpoint.goal = "execute an unrelated stale checkpoint".to_string();
    state
        .checkpoints
        .save(&mismatched_checkpoint)
        .await
        .expect("save mismatched checkpoint");
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover running record");
    }

    state
        .reconcile_recovered_runs_from_checkpoints()
        .await
        .expect("quarantine mismatched checkpoint");

    let failed = state
        .session_store
        .run(&running.id)
        .expect("load quarantined run")
        .expect("quarantined run");
    assert_eq!(failed.status, DesktopRunStatus::Failed);
    assert_eq!(
        failed.error.as_deref(),
        Some("recovered checkpoint authority does not match the current run")
    );
    assert!(state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load quarantined checkpoint")
        .is_none());

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/resume", failed.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    failed.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn startup_retries_checkpoint_cleanup_after_quarantine_commit() {
    let state = test_state("launch-secret");
    let (conversation, queued) =
        seed_queued_authoritative_run(&state, "checkpoint-quarantine-retry");
    let running = state
        .prepare_authoritative_run_for_execution(
            &queued.id,
            &conversation.id,
            &conversation.project_id,
            &queued.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare authoritative run")
        .expect("running authoritative run");
    let mut mismatched_checkpoint = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load launch checkpoint")
        .expect("launch checkpoint");
    mismatched_checkpoint.project_id = Some("unrelated-project".to_string());
    state
        .checkpoints
        .save(&mismatched_checkpoint)
        .await
        .expect("save mismatched checkpoint");
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover running record");
    }
    let disconnected = state
        .session_store
        .run(&running.id)
        .expect("load recovered run")
        .expect("recovered run");
    let quarantined = state
        .session_store
        .reconcile_recovered_run(
            &disconnected.id,
            disconnected.revision,
            DesktopRunStatus::Failed,
            Some(RECOVERED_CHECKPOINT_AUTHORITY_ERROR.to_string()),
            &now_iso(),
        )
        .expect("commit quarantine before simulated crash");
    assert!(state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint before retry")
        .is_some());

    state
        .reconcile_recovered_runs_from_checkpoints()
        .await
        .expect("retry checkpoint quarantine cleanup");

    assert!(state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint after retry")
        .is_none());
    let stored = state
        .session_store
        .run(&quarantined.id)
        .expect("load quarantined run")
        .expect("quarantined run");
    assert_eq!(stored.status, DesktopRunStatus::Failed);
    assert_eq!(stored.revision, quarantined.revision);
    assert_eq!(stored.error, quarantined.error);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn review_changes_reopens_the_same_run_with_human_feedback() {
    let state = test_state("launch-secret");
    let (conversation, running) = seed_controlled_run(&state, "review-changes");
    let ready = state
        .session_store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::ReadyReview,
            None,
            &now_iso(),
        )
        .expect("ready review");
    let mut checkpoint = SessionState::new(
        conversation.id.clone(),
        "Execute under human control",
        Some("local-project"),
    );
    checkpoint.status = SessionStatus::Finished;
    checkpoint.answer = Some("initial result".to_string());
    state
        .checkpoints
        .save(&checkpoint)
        .await
        .expect("save review checkpoint");
    state
        .session_store
        .bind_checkpoint_authority(&ready, &now_iso())
        .expect("bind review checkpoint authority");

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/review", ready.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"action":"request_changes","expected_revision":{},"feedback":"Add the missing verification evidence"}}"#,
                    ready.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let payload: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(payload["run"]["id"], ready.id);
    assert_eq!(payload["run"]["status"], "running");

    let saved = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint")
        .expect("checkpoint");
    assert!(saved.transcript.iter().any(|entry| {
        entry.role == Role::Human && entry.content == "Add the missing verification evidence"
    }));
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn terminal_grant_is_single_use_and_rechecks_authoritative_run_identity() {
    let state = test_state("launch-secret");
    let conversation = LocalConversation {
        id: "conversation-terminal-environment".to_string(),
        project_id: "local-project".to_string(),
        tenant_id: "local".to_string(),
        title: "Run-scoped terminal".to_string(),
        workspace_id: Some("local-workspace".to_string()),
        capability_mode: ConversationCapabilityMode::Code,
        current_mode: ConversationRunMode::Plan,
        created_at: now_iso(),
        updated_at: now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .expect("insert conversation");
    state
        .session_store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "terminal-environment-task",
                "conversation_id": conversation.id,
                "content": "Open a terminal in the approved environment",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("store plan");
    let reviewed_plan = state
        .session_store
        .latest_draft_plan(&conversation.id)
        .expect("load reviewed plan")
        .expect("reviewed plan");
    let approved_at = now_iso();
    let prepared = state
        .worktree_manager()
        .prepare(
            DesktopExecutionEnvironmentKind::Local,
            "terminal-environment",
            &approved_at,
        )
        .expect("prepare environment");
    let expected_cwd = prepared.environment.workspace_path.clone();
    let approved = state
        .session_store
        .approve_plan_and_start_in_environment(session_store::ApprovePlanStartInput {
            conversation_id: &conversation.id,
            project_id: "local-project",
            plan_version_id: &reviewed_plan.id,
            expected_plan_version: reviewed_plan.version,
            idempotency_key: "terminal-environment-approval",
            message_id: "terminal-environment-message",
            request_message: "Run in the approved environment",
            environment: Some(prepared.environment),
            requested_environment_kind: DesktopExecutionEnvironmentKind::Local,
            permission_profile: DesktopPermissionProfile::FullAccess,
            now: &approved_at,
        })
        .expect("approve run");
    let running = state
        .session_store
        .prepare_run_for_execution(&approved.run.id, &now_iso())
        .expect("prepare run")
        .expect("running run");

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/projects/local-project/sandbox/terminal")
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"run_id":"{}","expected_run_revision":{}}}"#,
                    running.id, running.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let payload: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(payload["run_id"], approved.run.id);
    assert_eq!(payload["run_revision"], running.revision);
    assert_eq!(payload["conversation_id"], conversation.id);
    assert_eq!(payload["project_id"], "local-project");
    assert_eq!(payload["cwd"], expected_cwd);
    assert_eq!(payload["environment"]["id"], "terminal-environment");
    assert_eq!(payload["environment_id"], "terminal-environment");
    assert_eq!(payload["resumable"], false);
    let session_id = payload["session_id"].as_str().expect("session id");
    let uuid = session_id
        .strip_prefix("local-terminal-")
        .expect("terminal prefix");
    Uuid::parse_str(uuid).expect("high entropy terminal identifier");
    let lease = state
        .take_terminal_session(session_id)
        .expect("single-use terminal lease");
    assert_eq!(lease.cwd, PathBuf::from(&expected_cwd));
    assert_eq!(lease.run_id, running.id);
    assert_eq!(lease.run_revision, running.revision);
    assert_eq!(lease.environment_id, "terminal-environment");
    assert!(state.take_terminal_session(session_id).is_none());
    assert!(state.take_terminal_session("missing").is_none());

    let authenticated = state
        .session_store
        .validate_session_credential("launch-secret", Utc::now().timestamp_millis())
        .expect("validate session")
        .expect("authenticated context");
    assert!(
        validate_terminal_session_lease(&state, &authenticated, "local-project", &lease,).is_ok()
    );
    let mut expired = lease.clone();
    expired.expires_at = (Utc::now() - ChronoDuration::seconds(1)).to_rfc3339();
    assert_eq!(
        validate_terminal_session_lease(&state, &authenticated, "local-project", &expired,)
            .expect_err("expired attach lease must fail")
            .0,
        StatusCode::CONFLICT,
    );
    assert!(
        validate_terminal_session_authority(&state, &authenticated, "local-project", &expired,)
            .is_ok()
    );
    let ready = state
        .session_store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::ReadyReview,
            None,
            &now_iso(),
        )
        .expect("advance source run revision");
    assert_eq!(ready.revision, running.revision + 1);
    let stale = validate_terminal_session_lease(&state, &authenticated, "local-project", &lease)
        .expect_err("stale terminal lease must be rejected");
    assert_eq!(stale.0, StatusCode::CONFLICT);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn mcp_tool_call_rejects_requests_without_an_authoritative_run_scope() {
    let state = test_state("launch-secret");
    let response = local_router(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp/tools/call")
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"name":"read_file","arguments":{"path":"README.md"}}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn websocket_events_are_filtered_by_conversation_subscription() {
    let conversations = HashSet::from(["conversation-1".to_string()]);
    assert!(is_subscribed_event(
        &json!({ "conversation_id": "conversation-1" }),
        &conversations,
    ));
    assert!(!is_subscribed_event(
        &json!({ "conversation_id": "conversation-2" }),
        &conversations,
    ));
    assert!(!is_subscribed_event(
        &json!({ "type": "status" }),
        &conversations,
    ));
}

#[test]
fn status_redacts_llm_key_and_returns_unique_high_entropy_token() {
    let first = generate_capability_token();
    let second = generate_capability_token();
    assert_ne!(first, second);
    assert!(first.len() >= 64);

    let state = test_state(&first);
    let key = ProviderRuntimeKey {
        tenant_id: "local".to_string(),
        provider_id: "provider-a".to_string(),
    };
    {
        let mut runtime = state.provider_runtime.lock().expect("provider runtime");
        runtime.bindings.insert(
            key.clone(),
            ProviderRuntimeBinding {
                provider_type: "openai".to_string(),
                base_url: "https://secret-endpoint.example.test/v1".to_string(),
                model: "model-a".to_string(),
                auth_method: "api_key".to_string(),
                audio_input_models: BTreeSet::new(),
                request_timeout: std::time::Duration::from_millis(45_000),
            },
        );
        runtime.credentials.insert(key, "llm-secret".to_string());
        runtime
            .selections
            .insert("local".to_string(), "provider-a".to_string());
    }
    let service = LocalRuntimeService {
        state,
        api_base_url: "http://127.0.0.1:1".to_string(),
    };
    let status = service.status();
    assert_eq!(status.api_token, first);
    assert_eq!(status.runtime_providers.len(), 1);
    assert!(status.runtime_providers[0].credential_configured);
    assert!(!status
        .tools
        .iter()
        .any(|name| name.starts_with("mcp_server_")));
    assert!(!status.tools.iter().any(|name| name == "plugin_tool_exec"));
    let serialized = serde_json::to_value(status).expect("serialized status");
    assert!(serialized["config"].get("api_key").is_none());
    assert!(!serialized.to_string().contains("llm-secret"));
    assert!(!serialized.to_string().contains("secret-endpoint"));
}

#[tokio::test]
async fn mock_llm_never_routes_text_to_shell() {
    let action = MockLocalLlm
        .decide("bash: touch should-not-run", 0, &[], &["bash".to_string()])
        .await
        .expect("mock decision");
    assert!(matches!(action, AgentAction::Finish { .. }));
}

#[tokio::test]
async fn unconfigured_runtime_never_fabricates_a_plan() {
    assert!(LocalRuntimeConfig::default().workspace_root.is_empty());
    let error = UnconfiguredLocalLlm
        .decide(
            "Implement an ambiguous product objective",
            0,
            &[],
            &[SUBMIT_PLAN_TOOL_NAME.to_string()],
        )
        .await
        .expect_err("an unconfigured model must not invent a plan");
    assert!(error.to_string().contains("model_unconfigured"));
}

#[tokio::test]
async fn workspace_policy_without_targets_falls_back_to_sole_tenant_binding() {
    let state = test_state("launch-secret");
    state.mock_llm_enabled.store(0, Ordering::Release);
    {
        let mut runtime = state.provider_runtime.lock().expect("runtime");
        let key = ProviderRuntimeKey {
            tenant_id: "local".to_string(),
            provider_id: "provider-a".to_string(),
        };
        runtime.bindings.insert(
            key.clone(),
            ProviderRuntimeBinding {
                provider_type: "openai".to_string(),
                base_url: "http://127.0.0.1:1/v1".to_string(),
                model: "model-a".to_string(),
                auth_method: "api_key".to_string(),
                audio_input_models: BTreeSet::new(),
                request_timeout: std::time::Duration::from_millis(45_000),
            },
        );
        runtime.credentials.insert(key, "llm-secret".to_string());
    }
    let empty_policy = json!({
        "roles": {"default": null, "fast": null, "coding": null, "vision": null},
        "fallbacks": [],
    });
    let llm = state.llm_for_policy("local", &empty_policy, LlmWorkloadRole::Default);
    let error = llm
        .decide("goal", 0, &[], &[])
        .await
        .expect_err("the unreachable test endpoint must fail");
    assert!(
        !error.to_string().contains("model_unconfigured"),
        "sole tenant binding must serve a workspace policy without targets: {error}"
    );
}

#[tokio::test]
async fn workspace_policy_without_targets_stays_unconfigured_without_binding() {
    let state = test_state("launch-secret");
    state.mock_llm_enabled.store(0, Ordering::Release);
    let empty_policy = json!({
        "roles": {"default": null, "fast": null, "coding": null, "vision": null},
        "fallbacks": [],
    });
    let llm = state.llm_for_policy("local", &empty_policy, LlmWorkloadRole::Default);
    let error = llm
        .decide("goal", 0, &[], &[])
        .await
        .expect_err("no binding anywhere must stay unconfigured");
    assert!(error.to_string().contains("model_unconfigured"));
}

#[tokio::test]
async fn stale_policy_targets_fall_back_to_the_tenant_default_binding() {
    // A committed workspace policy referencing a provider that no longer
    // exists must not disable a healthy tenant-level provider.
    let state = test_state("launch-secret");
    state.mock_llm_enabled.store(0, Ordering::Release);
    {
        let mut runtime = state.provider_runtime.lock().expect("runtime");
        let key = ProviderRuntimeKey {
            tenant_id: "local".to_string(),
            provider_id: "provider-a".to_string(),
        };
        runtime.bindings.insert(
            key.clone(),
            ProviderRuntimeBinding {
                provider_type: "openai".to_string(),
                base_url: "http://127.0.0.1:1/v1".to_string(),
                model: "model-a".to_string(),
                auth_method: "api_key".to_string(),
                audio_input_models: BTreeSet::new(),
                request_timeout: std::time::Duration::from_millis(45_000),
            },
        );
        runtime.credentials.insert(key, "llm-secret".to_string());
    }
    let stale_policy = json!({
        "roles": {
            "default": {"provider_id": "deleted-provider", "model_id": "gone-model"},
            "fast": null,
            "coding": {"provider_id": "deleted-provider", "model_id": "gone-model"},
            "vision": null,
        },
        "fallbacks": [],
    });
    let llm = state.llm_for_policy("local", &stale_policy, LlmWorkloadRole::Coding);
    let error = llm
        .decide("goal", 0, &[], &[])
        .await
        .expect_err("the unreachable test endpoint must fail");
    assert!(
        !error.to_string().contains("model_unconfigured"),
        "stale workspace targets must not disable the configured tenant default: {error}"
    );
}

#[tokio::test]
async fn stale_policy_targets_stay_unconfigured_without_binding() {
    let state = test_state("launch-secret");
    state.mock_llm_enabled.store(0, Ordering::Release);
    let stale_policy = json!({
        "roles": {
            "default": {"provider_id": "deleted-provider", "model_id": "gone-model"},
            "fast": null,
            "coding": null,
            "vision": null,
        },
        "fallbacks": [],
    });
    let llm = state.llm_for_policy("local", &stale_policy, LlmWorkloadRole::Default);
    let error = llm
        .decide("goal", 0, &[], &[])
        .await
        .expect_err("no binding anywhere must stay unconfigured");
    assert!(error.to_string().contains("model_unconfigured"));
}

#[tokio::test]
async fn unpinned_multi_provider_tenant_resolves_deterministic_default() {
    // Multiple active bindings without an explicit runtime selection
    // (credentials attached after creation never trigger auto-select)
    // must resolve deterministically instead of failing every turn.
    let state = test_state("launch-secret");
    state.mock_llm_enabled.store(0, Ordering::Release);
    {
        let mut runtime = state.provider_runtime.lock().expect("runtime");
        for (provider_id, model) in [("provider-b", "model-b"), ("provider-a", "model-a")] {
            let key = ProviderRuntimeKey {
                tenant_id: "local".to_string(),
                provider_id: provider_id.to_string(),
            };
            runtime.bindings.insert(
                key.clone(),
                ProviderRuntimeBinding {
                    provider_type: "openai".to_string(),
                    base_url: "http://127.0.0.1:1/v1".to_string(),
                    model: model.to_string(),
                    auth_method: "api_key".to_string(),
                    audio_input_models: BTreeSet::new(),
                    request_timeout: std::time::Duration::from_millis(45_000),
                },
            );
            runtime.credentials.insert(key, "llm-secret".to_string());
        }
    }
    let route = state
        .selected_provider_route("local")
        .expect("unpinned multi-provider tenant must resolve");
    assert_eq!(route.provider_id, "provider-a");
    assert_eq!(route.model_id, "model-a");
    let llm = state.llm_for_policy(
        "local",
        &json!({"roles": {}, "fallbacks": []}),
        LlmWorkloadRole::Default,
    );
    let error = llm
        .decide("goal", 0, &[], &[])
        .await
        .expect_err("the unreachable test endpoint must fail");
    assert!(
        !error.to_string().contains("model_unconfigured"),
        "an unpinned multi-provider tenant must still run: {error}"
    );
}

#[tokio::test]
async fn unparseable_policy_falls_back_to_the_tenant_default_binding() {
    let state = test_state("launch-secret");
    state.mock_llm_enabled.store(0, Ordering::Release);
    {
        let mut runtime = state.provider_runtime.lock().expect("runtime");
        let key = ProviderRuntimeKey {
            tenant_id: "local".to_string(),
            provider_id: "provider-a".to_string(),
        };
        runtime.bindings.insert(
            key.clone(),
            ProviderRuntimeBinding {
                provider_type: "openai".to_string(),
                base_url: "http://127.0.0.1:1/v1".to_string(),
                model: "model-a".to_string(),
                auth_method: "api_key".to_string(),
                audio_input_models: BTreeSet::new(),
                request_timeout: std::time::Duration::from_millis(45_000),
            },
        );
        runtime.credentials.insert(key, "llm-secret".to_string());
    }
    let broken_policy = json!({ "roles": "not-an-object", "fallbacks": [] });
    let llm = state.llm_for_policy("local", &broken_policy, LlmWorkloadRole::Default);
    let error = llm
        .decide("goal", 0, &[], &[])
        .await
        .expect_err("the unreachable test endpoint must fail");
    assert!(
        !error.to_string().contains("model_unconfigured"),
        "an unparseable policy must not disable the configured tenant default: {error}"
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn sandbox_execute_never_falls_back_to_the_host_shell() {
    let state = test_state("launch-secret");
    let result = sandbox_execute(
        State(Arc::clone(&state)),
        Json(json!({ "command": "touch must-not-exist", "timeout_ms": 5000 })),
    )
    .await;
    let (status, Json(payload)) = result.expect_err("host shell fallback must be disabled");
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(payload["detail"].as_str().unwrap().contains("disabled"));
    assert!(!state
        .workspace_root
        .lock()
        .unwrap()
        .join("must-not-exist")
        .exists());
}

#[test]
fn desktop_session_store_rejects_a_second_same_file_owner() {
    let root = test_root();
    std::fs::create_dir_all(&root).expect("create store root");
    let path = root.join("exclusive-sessions.db");
    let first = DesktopSessionStore::open(&path).expect("first store owner");

    let error = match DesktopSessionStore::open(&path) {
        Ok(_) => panic!("a second store owner must not open the same authority database"),
        Err(error) => error,
    };
    assert!(error.contains("already owned"), "unexpected error: {error}");

    drop(first);
    let reopened = DesktopSessionStore::open(&path).expect("ownership released on drop");
    drop(reopened);
    std::fs::remove_dir_all(root).expect("remove store root");
}

#[test]
fn terminal_run_transition_and_queued_input_settlement_are_atomic() {
    let state = test_state("launch-secret");
    let (_conversation, running) = seed_controlled_run(&state, "atomic-transition");
    let input = queue_next_input(&state, &running, "atomic-transition");
    {
        let connection = state.session_store.connection().expect("connection");
        connection
            .execute_batch(
                "CREATE TEMP TRIGGER fail_terminal_input_settlement
                 BEFORE UPDATE OF status ON desktop_run_inputs
                 WHEN NEW.status = 'blocked'
                 BEGIN
                   SELECT RAISE(ABORT, 'forced queued input settlement failure');
                 END;",
            )
            .expect("install settlement failure");
    }

    let error = state
        .session_store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::Failed,
            Some("forced run failure".to_string()),
            &now_iso(),
        )
        .expect_err("terminal transaction must roll back when input settlement fails");
    assert!(error.contains("forced queued input settlement failure"));
    let unchanged = state
        .session_store
        .run(&running.id)
        .expect("load run")
        .expect("run");
    assert_eq!(unchanged.status, DesktopRunStatus::Running);
    assert_eq!(unchanged.revision, running.revision);
    assert_eq!(
        state
            .session_store
            .run_input(&input.id)
            .expect("load queued input")
            .expect("queued input")
            .status,
        RunInputStatus::Queued
    );
    assert!(!state
        .session_store
        .run_events(&running.id)
        .expect("run events")
        .iter()
        .any(|event| event["type"] == "failed"));

    {
        let connection = state.session_store.connection().expect("connection");
        connection
            .execute_batch("DROP TRIGGER fail_terminal_input_settlement;")
            .expect("remove settlement failure");
    }
    let failed = state
        .session_store
        .transition_run(
            &running.id,
            running.revision,
            DesktopRunStatus::Failed,
            Some("forced run failure".to_string()),
            &now_iso(),
        )
        .expect("terminal transaction");
    assert_eq!(failed.status, DesktopRunStatus::Failed);
    assert_eq!(
        state
            .session_store
            .run_input(&input.id)
            .expect("load settled input")
            .expect("settled input")
            .status,
        RunInputStatus::Blocked
    );
}

#[tokio::test]
async fn startup_reconcile_rolls_back_run_when_input_settlement_fails() {
    let state = test_state("launch-secret");
    let (conversation, queued) = seed_queued_authoritative_run(&state, "atomic-reconcile");
    let running = state
        .prepare_authoritative_run_for_execution(
            &queued.id,
            &conversation.id,
            &conversation.project_id,
            &queued.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare run")
        .expect("running run");
    let input = queue_next_input(&state, &running, "atomic-reconcile");
    let mut checkpoint = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint")
        .expect("checkpoint");
    checkpoint.status = SessionStatus::Failed;
    checkpoint.answer = Some("checkpoint failed".to_string());
    state
        .checkpoints
        .save(&checkpoint)
        .await
        .expect("save failed checkpoint");
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover running run");
        connection
            .execute_batch(
                "CREATE TEMP TRIGGER fail_recovered_input_settlement
                 BEFORE UPDATE OF status ON desktop_run_inputs
                 WHEN NEW.status = 'blocked'
                 BEGIN
                   SELECT RAISE(ABORT, 'forced recovered input settlement failure');
                 END;",
            )
            .expect("install recovered settlement failure");
    }
    let disconnected = state
        .session_store
        .run(&running.id)
        .expect("load disconnected run")
        .expect("disconnected run");

    let error = state
        .reconcile_recovered_runs_from_checkpoints()
        .await
        .expect_err("reconciliation must roll back as one transaction");
    assert!(error.contains("forced recovered input settlement failure"));
    let unchanged = state
        .session_store
        .run(&running.id)
        .expect("load unchanged run")
        .expect("unchanged run");
    assert_eq!(unchanged.status, DesktopRunStatus::Disconnected);
    assert_eq!(unchanged.revision, disconnected.revision);
    assert_eq!(
        state
            .session_store
            .run_input(&input.id)
            .expect("load unchanged input")
            .expect("unchanged input")
            .status,
        RunInputStatus::Queued
    );

    {
        let connection = state.session_store.connection().expect("connection");
        connection
            .execute_batch("DROP TRIGGER fail_recovered_input_settlement;")
            .expect("remove recovered settlement failure");
    }
    state
        .reconcile_recovered_runs_from_checkpoints()
        .await
        .expect("retry reconciliation");
    assert_eq!(
        state
            .session_store
            .run(&running.id)
            .expect("load reconciled run")
            .expect("reconciled run")
            .status,
        DesktopRunStatus::Failed
    );
    assert_eq!(
        state
            .session_store
            .run_input(&input.id)
            .expect("load reconciled input")
            .expect("reconciled input")
            .status,
        RunInputStatus::Blocked
    );
}

#[tokio::test]
async fn checkpoint_terminalization_failure_keeps_run_recoverable_and_input_queued() {
    let (state, checkpoint_path, root) = test_state_with_file_checkpoint("launch-secret");
    let (conversation, queued) = seed_queued_authoritative_run(&state, "checkpoint-save-failure");
    let running = state
        .prepare_authoritative_run_for_execution(
            &queued.id,
            &conversation.id,
            &conversation.project_id,
            &queued.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare run")
        .expect("running run");
    let input = queue_next_input(&state, &running, "checkpoint-save-failure");
    let checkpoint_connection =
        rusqlite::Connection::open(&checkpoint_path).expect("checkpoint failure connection");
    checkpoint_connection
        .execute_batch(
            "CREATE TRIGGER fail_checkpoint_terminalization
             BEFORE INSERT ON checkpoints
             BEGIN
               SELECT RAISE(ABORT, 'forced checkpoint terminalization failure');
             END;",
        )
        .expect("install checkpoint failure");

    let error = state
        .persist_authoritative_run_outcome(
            &running,
            DesktopRunStatus::Failed,
            Some("engine failed".to_string()),
            &now_iso(),
        )
        .await
        .expect_err("desktop run must not terminal-commit");
    assert!(error.contains(CHECKPOINT_TERMINALIZATION_RECOVERY_ERROR_PREFIX));
    let recovered = state
        .session_store
        .run(&running.id)
        .expect("load recoverable run")
        .expect("recoverable run");
    assert_eq!(recovered.status, DesktopRunStatus::Disconnected);
    assert!(recovered.completed_at.is_none());
    assert!(has_checkpoint_terminalization_recovery_error(&recovered));
    assert_eq!(
        state
            .session_store
            .run_input(&input.id)
            .expect("load queued input")
            .expect("queued input")
            .status,
        RunInputStatus::Queued
    );
    assert!(state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load quarantined checkpoint")
        .is_none());
    assert!(!state
        .session_store
        .run_events(&running.id)
        .expect("run events")
        .iter()
        .any(|event| event["type"] == "failed"));

    drop(checkpoint_connection);
    drop(state);
    std::fs::remove_dir_all(root).expect("remove checkpoint failure root");
}

#[tokio::test]
async fn startup_finishes_cancel_after_checkpoint_commit_before_run_commit() {
    let state = test_state("launch-secret");
    let (conversation, queued) = seed_queued_authoritative_run(&state, "cancel-crash-window");
    assert!(state
        .ensure_authoritative_launch_checkpoint(&queued)
        .await
        .expect("seed launch checkpoint"));
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover queued run");
    }
    let interrupted = state
        .session_store
        .run(&queued.id)
        .expect("load interrupted run")
        .expect("interrupted run");
    state
        .terminalize_authoritative_checkpoint(&interrupted, SessionStatus::Cancelled)
        .await
        .expect("commit cancelled checkpoint before simulated crash");

    state
        .reconcile_recovered_runs_from_checkpoints()
        .await
        .expect("finish cancellation during startup");
    let cancelled = state
        .session_store
        .run(&queued.id)
        .expect("load cancelled run")
        .expect("cancelled run");
    assert_eq!(cancelled.status, DesktopRunStatus::Cancelled);
    assert!(cancelled.started_at.is_none());
    assert!(cancelled.completed_at.is_some());
    assert_eq!(cancelled.revision, interrupted.revision + 1);
    assert_eq!(
        state
            .checkpoints
            .load(&conversation.id)
            .await
            .expect("load cancelled checkpoint")
            .expect("cancelled checkpoint")
            .status,
        SessionStatus::Cancelled
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn reconnect_never_restarts_a_terminalized_launch_checkpoint() {
    let state = test_state("launch-secret");
    let (conversation, queued) = seed_queued_authoritative_run(&state, "terminalized-reconnect");
    assert!(state
        .ensure_authoritative_launch_checkpoint(&queued)
        .await
        .expect("seed launch checkpoint"));
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover queued run");
    }
    let interrupted = state
        .session_store
        .run(&queued.id)
        .expect("load interrupted run")
        .expect("interrupted run");
    state
        .terminalize_authoritative_checkpoint(&interrupted, SessionStatus::Cancelled)
        .await
        .expect("terminalize launch checkpoint");

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/resume", interrupted.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    interrupted.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let stored = state
        .session_store
        .run(&interrupted.id)
        .expect("load stored run")
        .expect("stored run");
    assert_eq!(stored.status, DesktopRunStatus::Interrupted);
    assert_eq!(stored.revision, interrupted.revision);
    assert!(!state
        .session_store
        .run_events(&stored.id)
        .expect("run events")
        .iter()
        .any(|event| event["type"] == "running"));
    assert_eq!(
        state
            .checkpoints
            .load(&conversation.id)
            .await
            .expect("load checkpoint")
            .expect("checkpoint")
            .status,
        SessionStatus::Cancelled
    );
}

#[tokio::test]
async fn startup_reconciles_latest_inserted_fork_when_clock_moves_backwards() {
    let state = test_state("launch-secret");
    let (conversation, queued_source) =
        seed_queued_authoritative_run(&state, "clock-rollback-fork");
    let running_source = state
        .prepare_authoritative_run_for_execution(
            &queued_source.id,
            &conversation.id,
            &conversation.project_id,
            &queued_source.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare source")
        .expect("running source");
    let disconnected_source = state
        .session_store
        .transition_run(
            &running_source.id,
            running_source.revision,
            DesktopRunStatus::Disconnected,
            None,
            &now_iso(),
        )
        .expect("disconnect source");
    let clock_moved_back = "2000-01-01T00:00:00Z";
    let (queued_fork, created) = state
        .session_store
        .fork_recovery_run(
            &disconnected_source.id,
            disconnected_source.revision,
            "clock-rollback-fork-key",
            authority_store::DesktopExecutionEnvironment {
                id: "clock-rollback-environment".to_string(),
                kind: DesktopExecutionEnvironmentKind::Worktree,
                label: "Clock rollback fork".to_string(),
                workspace_path: "/tmp/agistack-clock-rollback-fork".to_string(),
                repository_root: Some("/tmp/agistack-clock-rollback-source".to_string()),
                branch: Some("agistack/clock-rollback-fork".to_string()),
                base_commit: Some("clock-rollback-base".to_string()),
                source_run_id: Some(disconnected_source.id.clone()),
                created_at: clock_moved_back.to_string(),
            },
            clock_moved_back,
        )
        .expect("fork recovery run");
    assert!(created);
    state
        .session_store
        .transfer_checkpoint_authority(&disconnected_source, &queued_fork, clock_moved_back)
        .expect("transfer checkpoint authority to recovery fork");
    assert!(queued_fork.created_at < disconnected_source.created_at);
    let running_fork = state
        .prepare_authoritative_run_for_execution(
            &queued_fork.id,
            &conversation.id,
            &conversation.project_id,
            &queued_fork.request_message,
            clock_moved_back,
        )
        .await
        .expect("prepare fork")
        .expect("running fork");
    let mut checkpoint = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load fork checkpoint")
        .expect("fork checkpoint");
    checkpoint.status = SessionStatus::Finished;
    state
        .checkpoints
        .save(&checkpoint)
        .await
        .expect("finish fork checkpoint");
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, "2000-01-01T00:00:01Z")
            .expect("recover running fork");
    }

    state
        .reconcile_recovered_runs_from_checkpoints()
        .await
        .expect("reconcile latest inserted fork");
    let stored_source = state
        .session_store
        .run(&disconnected_source.id)
        .expect("load source")
        .expect("source");
    assert_eq!(stored_source.status, DesktopRunStatus::Disconnected);
    assert_eq!(stored_source.revision, disconnected_source.revision);
    let stored_fork = state
        .session_store
        .run(&running_fork.id)
        .expect("load fork")
        .expect("fork");
    assert_eq!(stored_fork.status, DesktopRunStatus::ReadyReview);
    assert_eq!(stored_fork.revision, running_fork.revision + 2);
}

#[tokio::test]
async fn startup_retry_settles_legacy_quarantine_before_checkpoint_cleanup() {
    let state = test_state("launch-secret");
    let (conversation, queued) =
        seed_queued_authoritative_run(&state, "legacy-quarantine-settlement");
    let running = state
        .prepare_authoritative_run_for_execution(
            &queued.id,
            &conversation.id,
            &conversation.project_id,
            &queued.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare run")
        .expect("running run");
    let input = queue_next_input(&state, &running, "legacy-quarantine-settlement");
    let mut checkpoint = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint")
        .expect("checkpoint");
    checkpoint.goal = "mismatched checkpoint goal".to_string();
    state
        .checkpoints
        .save(&checkpoint)
        .await
        .expect("save mismatched checkpoint");
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover running run");
    }
    let disconnected = state
        .session_store
        .run(&running.id)
        .expect("load disconnected run")
        .expect("disconnected run");
    let quarantined = state
        .session_store
        .reconcile_recovered_run(
            &disconnected.id,
            disconnected.revision,
            DesktopRunStatus::Failed,
            Some(RECOVERED_CHECKPOINT_AUTHORITY_ERROR.to_string()),
            &now_iso(),
        )
        .expect("commit quarantine");
    let mut legacy_input = state
        .session_store
        .run_input(&input.id)
        .expect("load settled input")
        .expect("settled input");
    assert_eq!(legacy_input.status, RunInputStatus::Blocked);
    legacy_input.status = RunInputStatus::Queued;
    legacy_input.updated_at = now_iso();
    {
        let connection = state.session_store.connection().expect("connection");
        connection
            .execute(
                "UPDATE desktop_run_inputs
                 SET status = 'queued', updated_at = ?2, value_json = ?3 WHERE id = ?1",
                rusqlite::params![
                    legacy_input.id,
                    legacy_input.updated_at,
                    serde_json::to_string(&legacy_input).expect("serialize legacy input")
                ],
            )
            .expect("simulate pre-atomic quarantine database");
    }

    state
        .reconcile_recovered_runs_from_checkpoints()
        .await
        .expect("retry quarantine cleanup");
    assert_eq!(
        state
            .session_store
            .run_input(&input.id)
            .expect("load repaired input")
            .expect("repaired input")
            .status,
        RunInputStatus::Blocked
    );
    assert!(state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load cleaned checkpoint")
        .is_none());
    let stored = state
        .session_store
        .run(&quarantined.id)
        .expect("load quarantined run")
        .expect("quarantined run");
    assert_eq!(stored.status, DesktopRunStatus::Failed);
    assert_eq!(stored.revision, quarantined.revision);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn transferred_started_source_controls_never_cross_the_core_checkpoint_boundary() {
    let (state, checkpoints) = test_state_with_counting_checkpoints("launch-secret");
    let (conversation, source, forked) =
        seed_transferred_recovery_fork(&state, "started-control-preflight").await;

    assert_transferred_source_controls_stop_before_core(
        &state,
        &checkpoints,
        &conversation,
        &source,
        &forked,
    )
    .await;
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn transferred_unstarted_source_controls_never_cross_the_core_checkpoint_boundary() {
    let (state, checkpoints) = test_state_with_counting_checkpoints("launch-secret");
    let (conversation, source, forked) =
        seed_transferred_unstarted_recovery_fork(&state, "unstarted-control-preflight").await;

    assert_transferred_source_controls_stop_before_core(
        &state,
        &checkpoints,
        &conversation,
        &source,
        &forked,
    )
    .await;
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn transferred_source_new_recovery_key_has_zero_prepare_db_or_event_side_effects() {
    let (state, checkpoints) = test_state_with_counting_checkpoints("launch-secret");
    let (conversation, source, forked) =
        seed_transferred_recovery_fork(&state, "different-key-preflight").await;
    let idempotency_key = "different-key-after-authority-transfer";
    let run_ids_before: Vec<String> = state
        .session_store
        .list_runs(&conversation.id)
        .expect("list runs before rejected fork")
        .into_iter()
        .map(|run| run.id)
        .collect();
    let source_events_before = state
        .session_store
        .run_events(&source.id)
        .expect("source events before rejected fork")
        .len();
    let fork_events_before = state
        .session_store
        .run_events(&forked.id)
        .expect("fork events before rejected fork")
        .len();
    let timeline_before = state
        .session_store
        .timeline_count(&conversation.id)
        .expect("timeline count before rejected fork");
    let decision_count_before: i64 = state
        .session_store
        .connection()
        .expect("connection")
        .query_row(
            "SELECT COUNT(*) FROM desktop_decisions WHERE conversation_id = ?1",
            [&conversation.id],
            |row| row.get(0),
        )
        .expect("decision count before rejected fork");
    let authority_before = state
        .session_store
        .checkpoint_authority(&conversation.id)
        .expect("load authority before rejected fork")
        .expect("checkpoint authority");
    let checkpoint_before = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint before rejected fork")
        .expect("checkpoint");
    let event_counter_before = state.event_counter.load(Ordering::SeqCst);
    checkpoints.reset();
    state.agent_run_claim_attempts.store(0, Ordering::SeqCst);
    state.agent_engine_attempts.store(0, Ordering::SeqCst);
    state
        .recovery_fork_prepare_attempts
        .store(0, Ordering::SeqCst);

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/fork", source.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{},"idempotency_key":"{idempotency_key}"}}"#,
                    source.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        response_json(response).await["detail"],
        CHECKPOINT_CONTROL_AUTHORITY_ERROR
    );
    assert_eq!(
        checkpoints.operation_counts(),
        CheckpointOperationCounts {
            loads: 0,
            saves: 0,
            deletes: 0,
        }
    );
    assert_eq!(state.agent_run_claim_attempts.load(Ordering::SeqCst), 0);
    assert_eq!(state.agent_engine_attempts.load(Ordering::SeqCst), 0);
    assert_eq!(
        state.recovery_fork_prepare_attempts.load(Ordering::SeqCst),
        0
    );
    assert!(state
        .agent_runs
        .lock()
        .expect("local agent runs")
        .is_empty());
    assert!(state
        .session_store
        .run_by_idempotency_key(idempotency_key)
        .expect("load rejected fork key")
        .is_none());
    assert_eq!(
        state
            .session_store
            .list_runs(&conversation.id)
            .expect("list runs after rejected fork")
            .into_iter()
            .map(|run| run.id)
            .collect::<Vec<_>>(),
        run_ids_before
    );
    assert_eq!(
        state
            .session_store
            .run_events(&source.id)
            .expect("source events after rejected fork")
            .len(),
        source_events_before
    );
    assert_eq!(
        state
            .session_store
            .run_events(&forked.id)
            .expect("fork events after rejected fork")
            .len(),
        fork_events_before
    );
    assert_eq!(
        state
            .session_store
            .timeline_count(&conversation.id)
            .expect("timeline count after rejected fork"),
        timeline_before
    );
    let decision_count_after: i64 = state
        .session_store
        .connection()
        .expect("connection")
        .query_row(
            "SELECT COUNT(*) FROM desktop_decisions WHERE conversation_id = ?1",
            [&conversation.id],
            |row| row.get(0),
        )
        .expect("decision count after rejected fork");
    assert_eq!(decision_count_after, decision_count_before);
    assert_eq!(
        state.event_counter.load(Ordering::SeqCst),
        event_counter_before
    );
    assert_eq!(
        state
            .session_store
            .checkpoint_authority(&conversation.id)
            .expect("load authority after rejected fork")
            .expect("checkpoint authority"),
        authority_before
    );
    assert_eq!(
        state
            .checkpoints
            .load(&conversation.id)
            .await
            .expect("load checkpoint after rejected fork")
            .expect("checkpoint"),
        checkpoint_before
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn busy_conversation_recovery_fork_claim_fails_before_prepare_or_insert() {
    let (state, checkpoints) = test_state_with_counting_checkpoints("launch-secret");
    let (conversation, queued_source) =
        seed_queued_authoritative_run(&state, "busy-recovery-claim");
    let running_source = state
        .prepare_authoritative_run_for_execution(
            &queued_source.id,
            &conversation.id,
            &conversation.project_id,
            &queued_source.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare source")
        .expect("running source");
    let source = state
        .session_store
        .transition_run(
            &running_source.id,
            running_source.revision,
            DesktopRunStatus::Disconnected,
            None,
            &now_iso(),
        )
        .expect("disconnect source");
    let blocker = state
        .claim_agent_run(&conversation.id, Some("blocking-run"))
        .expect("claim blocking run");
    let idempotency_key = "busy-conversation-recovery-key";
    let runs_before = state
        .session_store
        .list_runs(&conversation.id)
        .expect("list runs before busy fork")
        .len();
    let source_events_before = state
        .session_store
        .run_events(&source.id)
        .expect("source events before busy fork")
        .len();
    let timeline_before = state
        .session_store
        .timeline_count(&conversation.id)
        .expect("timeline before busy fork");
    let decision_count_before: i64 = state
        .session_store
        .connection()
        .expect("connection")
        .query_row(
            "SELECT COUNT(*) FROM desktop_decisions WHERE conversation_id = ?1",
            [&conversation.id],
            |row| row.get(0),
        )
        .expect("decisions before busy fork");
    let event_counter_before = state.event_counter.load(Ordering::SeqCst);
    checkpoints.reset();
    state.agent_run_claim_attempts.store(0, Ordering::SeqCst);
    state.agent_engine_attempts.store(0, Ordering::SeqCst);
    state
        .recovery_fork_prepare_attempts
        .store(0, Ordering::SeqCst);

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/fork", source.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{},"idempotency_key":"{idempotency_key}"}}"#,
                    source.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        response_json(response).await["detail"],
        "conversation already running"
    );
    assert_eq!(
        checkpoints.operation_counts(),
        CheckpointOperationCounts {
            loads: 1,
            saves: 0,
            deletes: 0,
        }
    );
    assert_eq!(state.agent_run_claim_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(state.agent_engine_attempts.load(Ordering::SeqCst), 0);
    assert_eq!(
        state.recovery_fork_prepare_attempts.load(Ordering::SeqCst),
        0
    );
    assert!(state
        .session_store
        .run_by_idempotency_key(idempotency_key)
        .expect("load busy fork key")
        .is_none());
    assert_eq!(
        state
            .session_store
            .list_runs(&conversation.id)
            .expect("list runs after busy fork")
            .len(),
        runs_before
    );
    assert_eq!(
        state
            .session_store
            .run_events(&source.id)
            .expect("source events after busy fork")
            .len(),
        source_events_before
    );
    assert_eq!(
        state
            .session_store
            .timeline_count(&conversation.id)
            .expect("timeline after busy fork"),
        timeline_before
    );
    let decision_count_after: i64 = state
        .session_store
        .connection()
        .expect("connection")
        .query_row(
            "SELECT COUNT(*) FROM desktop_decisions WHERE conversation_id = ?1",
            [&conversation.id],
            |row| row.get(0),
        )
        .expect("decisions after busy fork");
    assert_eq!(decision_count_after, decision_count_before);
    assert_eq!(
        state.event_counter.load(Ordering::SeqCst),
        event_counter_before
    );
    state.release_agent_run_if_control(&conversation.id, &blocker);
}

#[tokio::test]
async fn recovery_fork_rollback_restores_source_authority_and_preserves_core_checkpoint() {
    let state = test_state("launch-secret");
    let (conversation, source, forked) =
        seed_transferred_recovery_fork(&state, "rollback-authority").await;
    let checkpoint_before = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint before rollback")
        .expect("checkpoint");
    assert!(state
        .session_store
        .checkpoint_authority(&conversation.id)
        .expect("load fork authority")
        .is_some_and(|authority| authority.matches_run(&forked)));

    assert!(state
        .session_store
        .rollback_recovery_fork(&source, &forked, &now_iso())
        .expect("roll back recovery fork"));

    assert!(state
        .session_store
        .run(&forked.id)
        .expect("load rolled back fork")
        .is_none());
    assert!(state
        .session_store
        .run_events(&forked.id)
        .expect("load rolled back events")
        .is_empty());
    assert!(state
        .session_store
        .checkpoint_authority(&conversation.id)
        .expect("load restored authority")
        .is_some_and(|authority| authority.matches_run(&source)));
    assert_eq!(
        state
            .checkpoints
            .load(&conversation.id)
            .await
            .expect("load checkpoint after rollback")
            .expect("checkpoint"),
        checkpoint_before
    );
    let stored_source = state
        .session_store
        .run(&source.id)
        .expect("load source after rollback")
        .expect("source");
    assert_eq!(stored_source.status, source.status);
    assert_eq!(stored_source.revision, source.revision);
}

#[tokio::test]
async fn recovery_fork_cleanup_failure_is_reported_after_database_rollback() {
    let state = test_state("launch-secret");
    let (conversation, source, forked) =
        seed_transferred_recovery_fork(&state, "rollback-cleanup-error").await;
    let checkpoint_before = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load checkpoint before failed cleanup")
        .expect("checkpoint");
    let environment = forked.environment.as_ref().expect("fork environment");

    let (status, detail) =
        run_control::rollback_created_recovery_fork(&state, &source, &forked, Some(environment))
            .expect_err("missing repository root must report cleanup failure");

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        detail.0["detail"],
        "recovery fork rolled back but its worktree cleanup failed"
    );
    assert!(state
        .session_store
        .run(&forked.id)
        .expect("load rolled back fork")
        .is_none());
    assert!(state
        .session_store
        .checkpoint_authority(&conversation.id)
        .expect("load restored authority")
        .is_some_and(|authority| authority.matches_run(&source)));
    assert_eq!(
        state
            .checkpoints
            .load(&conversation.id)
            .await
            .expect("load checkpoint after failed cleanup")
            .expect("checkpoint"),
        checkpoint_before
    );
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn post_transfer_resume_failure_removes_created_worktree_run_and_events() {
    let state = test_state("launch-secret");
    let root = state.workspace_root.lock().expect("workspace root").clone();
    run_test_git(&root, &["init"]);
    run_test_git(
        &root,
        &["config", "user.email", "desktop-tests@example.invalid"],
    );
    run_test_git(&root, &["config", "user.name", "Desktop Tests"]);
    std::fs::write(root.join("README.md"), "recovery rollback fixture\n")
        .expect("write rollback fixture");
    run_test_git(&root, &["add", "README.md"]);
    run_test_git(&root, &["commit", "-m", "recovery rollback fixture"]);

    let (conversation, queued_source) =
        seed_queued_authoritative_run(&state, "post-transfer-rollback");
    let running_source = state
        .prepare_authoritative_run_for_execution(
            &queued_source.id,
            &conversation.id,
            &conversation.project_id,
            &queued_source.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare source")
        .expect("running source");
    let source = state
        .session_store
        .transition_run(
            &running_source.id,
            running_source.revision,
            DesktopRunStatus::Disconnected,
            None,
            &now_iso(),
        )
        .expect("disconnect source");
    let mut checkpoint_before = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load source checkpoint")
        .expect("source checkpoint");
    checkpoint_before.status = SessionStatus::AwaitingInput;
    state
        .checkpoints
        .save(&checkpoint_before)
        .await
        .expect("save non-resumable checkpoint");
    let idempotency_key = "post-transfer-resume-failure";
    let run_ids_before: Vec<String> = state
        .session_store
        .list_runs(&conversation.id)
        .expect("list runs before failed recovery")
        .into_iter()
        .map(|run| run.id)
        .collect();
    let source_events_before = state
        .session_store
        .run_events(&source.id)
        .expect("source events before failed recovery")
        .len();
    let timeline_before = state
        .session_store
        .timeline_count(&conversation.id)
        .expect("timeline before failed recovery");
    let decision_count_before: i64 = state
        .session_store
        .connection()
        .expect("connection")
        .query_row(
            "SELECT COUNT(*) FROM desktop_decisions WHERE conversation_id = ?1",
            [&conversation.id],
            |row| row.get(0),
        )
        .expect("decisions before failed recovery");
    let event_counter_before = state.event_counter.load(Ordering::SeqCst);
    state.agent_run_claim_attempts.store(0, Ordering::SeqCst);
    state.agent_engine_attempts.store(0, Ordering::SeqCst);
    state
        .recovery_fork_prepare_attempts
        .store(0, Ordering::SeqCst);

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/fork", source.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{},"idempotency_key":"{idempotency_key}"}}"#,
                    source.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(response_json(response).await["detail"]
        .as_str()
        .is_some_and(|detail| detail.contains("AwaitingInput")));
    assert_eq!(state.agent_run_claim_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(state.agent_engine_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        state.recovery_fork_prepare_attempts.load(Ordering::SeqCst),
        2
    );
    assert!(state
        .agent_runs
        .lock()
        .expect("local agent runs")
        .is_empty());
    assert!(state
        .session_store
        .run_by_idempotency_key(idempotency_key)
        .expect("load failed recovery key")
        .is_none());
    assert_eq!(
        state
            .session_store
            .list_runs(&conversation.id)
            .expect("list runs after failed recovery")
            .into_iter()
            .map(|run| run.id)
            .collect::<Vec<_>>(),
        run_ids_before
    );
    assert_eq!(
        state
            .session_store
            .run_events(&source.id)
            .expect("source events after failed recovery")
            .len(),
        source_events_before
    );
    assert_eq!(
        state
            .session_store
            .timeline_count(&conversation.id)
            .expect("timeline after failed recovery"),
        timeline_before
    );
    let decision_count_after: i64 = state
        .session_store
        .connection()
        .expect("connection")
        .query_row(
            "SELECT COUNT(*) FROM desktop_decisions WHERE conversation_id = ?1",
            [&conversation.id],
            |row| row.get(0),
        )
        .expect("decisions after failed recovery");
    assert_eq!(decision_count_after, decision_count_before);
    assert_eq!(
        state.event_counter.load(Ordering::SeqCst),
        event_counter_before
    );
    assert!(state
        .session_store
        .checkpoint_authority(&conversation.id)
        .expect("load restored authority")
        .is_some_and(|authority| authority.matches_run(&source)));
    assert_eq!(
        state
            .checkpoints
            .load(&conversation.id)
            .await
            .expect("load checkpoint after failed recovery")
            .expect("checkpoint"),
        checkpoint_before
    );
    let worktree_list = run_test_git(&root, &["worktree", "list", "--porcelain"]);
    assert_eq!(
        worktree_list
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count(),
        1
    );
    assert!(
        !run_test_git(&root, &["branch", "--list", "agistack/local-environment-*"])
            .lines()
            .any(|line| !line.trim().is_empty())
    );

    let worktrees_root = root
        .parent()
        .expect("repository parent")
        .join(".agistack-worktrees")
        .join(root.file_name().expect("repository name"));
    std::fs::remove_dir_all(worktrees_root).unwrap_or(());
    std::fs::remove_dir_all(root).expect("remove rollback fixture");
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn transferred_source_same_queued_recovery_key_replays_without_source_preflight() {
    let (state, checkpoints) = test_state_with_counting_checkpoints("launch-secret");
    let (conversation, queued_source) =
        seed_queued_authoritative_run(&state, "same-queued-key-replay");
    let running_source = state
        .prepare_authoritative_run_for_execution(
            &queued_source.id,
            &conversation.id,
            &conversation.project_id,
            &queued_source.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare source")
        .expect("running source");
    let source = state
        .session_store
        .transition_run(
            &running_source.id,
            running_source.revision,
            DesktopRunStatus::Disconnected,
            None,
            &now_iso(),
        )
        .expect("disconnect source");
    let workspace_path = state
        .workspace_root
        .lock()
        .expect("workspace root")
        .to_string_lossy()
        .into_owned();
    let idempotency_key = "same-queued-recovery-key";
    let (forked, created) = state
        .session_store
        .fork_recovery_run(
            &source.id,
            source.revision,
            idempotency_key,
            DesktopExecutionEnvironment {
                id: "same-queued-recovery-environment".to_string(),
                kind: DesktopExecutionEnvironmentKind::Local,
                label: "Same queued recovery environment".to_string(),
                workspace_path,
                repository_root: None,
                branch: None,
                base_commit: None,
                source_run_id: Some(source.id.clone()),
                created_at: now_iso(),
            },
            &now_iso(),
        )
        .expect("create queued recovery fork");
    assert!(created);
    state
        .session_store
        .transfer_checkpoint_authority(&source, &forked, &now_iso())
        .expect("transfer checkpoint authority");
    checkpoints.reset();
    state.agent_run_claim_attempts.store(0, Ordering::SeqCst);
    state.agent_engine_attempts.store(0, Ordering::SeqCst);
    state
        .recovery_fork_prepare_attempts
        .store(0, Ordering::SeqCst);

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/fork", source.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{},"idempotency_key":"{idempotency_key}"}}"#,
                    source.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let payload = response_json(response).await;
    assert_eq!(payload["created"], false);
    assert_eq!(payload["run"]["id"], forked.id);
    assert_eq!(payload["run"]["status"], "running");
    assert_eq!(state.agent_run_claim_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(state.agent_engine_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        state.recovery_fork_prepare_attempts.load(Ordering::SeqCst),
        0
    );
    assert!(state
        .session_store
        .checkpoint_authority(&conversation.id)
        .expect("load replay checkpoint authority")
        .is_some_and(|authority| authority.matches_run(&forked)));
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn old_source_cancel_never_terminalizes_fork_checkpoint_after_authority_transfer() {
    let state = test_state("launch-secret");
    let (conversation, source, forked) =
        seed_transferred_recovery_fork(&state, "old-source-cancel").await;
    let checkpoint_before = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load fork checkpoint")
        .expect("fork checkpoint");
    let authority_before = state
        .session_store
        .checkpoint_authority(&conversation.id)
        .expect("load fork checkpoint authority")
        .expect("fork checkpoint authority");

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/cancel", source.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    source.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        response_json(response).await["detail"],
        CHECKPOINT_CONTROL_AUTHORITY_ERROR
    );
    let stored_source = state
        .session_store
        .run(&source.id)
        .expect("load source")
        .expect("source");
    assert_eq!(stored_source.status, DesktopRunStatus::Disconnected);
    assert_eq!(stored_source.revision, source.revision);
    let stored_fork = state
        .session_store
        .run(&forked.id)
        .expect("load fork")
        .expect("fork");
    assert_eq!(stored_fork.status, DesktopRunStatus::Queued);
    assert_eq!(stored_fork.revision, forked.revision);
    assert_eq!(
        state
            .checkpoints
            .load(&conversation.id)
            .await
            .expect("reload fork checkpoint")
            .expect("fork checkpoint"),
        checkpoint_before
    );
    assert_eq!(
        state
            .session_store
            .checkpoint_authority(&conversation.id)
            .expect("reload fork checkpoint authority")
            .expect("fork checkpoint authority"),
        authority_before
    );
    let control = state
        .claim_agent_run(&conversation.id, Some(&forked.id))
        .expect("failed cancel released the conversation claim");
    state.release_agent_run_if_control(&conversation.id, &control);
}

#[cfg(feature = "legacy-business")]
#[tokio::test]
async fn old_source_resume_never_reopens_fork_checkpoint_after_authority_transfer() {
    let state = test_state("launch-secret");
    let (conversation, source, forked) =
        seed_transferred_recovery_fork(&state, "old-source-resume").await;
    let checkpoint_before = state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load fork checkpoint")
        .expect("fork checkpoint");
    let authority_before = state
        .session_store
        .checkpoint_authority(&conversation.id)
        .expect("load fork checkpoint authority")
        .expect("fork checkpoint authority");
    let source_events_before = state
        .session_store
        .run_events(&source.id)
        .expect("load source events")
        .len();

    let response = local_router(Arc::clone(&state))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/agent/runs/{}/resume", source.id))
                .header("authorization", "Bearer launch-secret")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_revision":{}}}"#,
                    source.revision
                )))
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        response_json(response).await["detail"],
        CHECKPOINT_CONTROL_AUTHORITY_ERROR
    );
    let stored_source = state
        .session_store
        .run(&source.id)
        .expect("load source")
        .expect("source");
    assert_eq!(stored_source.status, DesktopRunStatus::Disconnected);
    assert_eq!(stored_source.revision, source.revision);
    assert_eq!(
        state
            .session_store
            .run_events(&source.id)
            .expect("reload source events")
            .len(),
        source_events_before
    );
    let stored_fork = state
        .session_store
        .run(&forked.id)
        .expect("load fork")
        .expect("fork");
    assert_eq!(stored_fork.status, DesktopRunStatus::Queued);
    assert_eq!(stored_fork.revision, forked.revision);
    assert_eq!(
        state
            .checkpoints
            .load(&conversation.id)
            .await
            .expect("reload fork checkpoint")
            .expect("fork checkpoint"),
        checkpoint_before
    );
    assert_eq!(
        state
            .session_store
            .checkpoint_authority(&conversation.id)
            .expect("reload fork checkpoint authority")
            .expect("fork checkpoint authority"),
        authority_before
    );
    let control = state
        .claim_agent_run(&conversation.id, Some(&forked.id))
        .expect("failed resume released the conversation claim");
    state.release_agent_run_if_control(&conversation.id, &control);
}

#[tokio::test]
async fn fresh_queued_run_never_reuses_a_running_checkpoint() {
    let state = test_state("launch-secret");
    let (conversation, first_queued) =
        seed_queued_authoritative_run(&state, "stale-running-checkpoint");
    let first_running = state
        .prepare_authoritative_run_for_execution(
            &first_queued.id,
            &conversation.id,
            &conversation.project_id,
            &first_queued.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare first run")
        .expect("first run");
    let disconnected = state
        .session_store
        .transition_run(
            &first_running.id,
            first_running.revision,
            DesktopRunStatus::Disconnected,
            Some("checkpoint requires inspection".to_string()),
            &now_iso(),
        )
        .expect("disconnect first run");
    state
        .session_store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "stale-running-checkpoint-second-task",
                "conversation_id": conversation.id,
                "content": "Repeat the same request under new authority",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("create second plan");
    let second = state
        .session_store
        .approve_plan_and_start(
            &conversation.id,
            &conversation.project_id,
            "stale-running-checkpoint-second-key",
            "stale-running-checkpoint-second-message",
            &first_running.request_message,
            &now_iso(),
        )
        .expect("approve second plan")
        .run;

    let error = state
        .prepare_authoritative_run_for_execution(
            &second.id,
            &conversation.id,
            &conversation.project_id,
            &second.request_message,
            &now_iso(),
        )
        .await
        .expect_err("a fresh run must not inherit a prior running checkpoint");
    assert!(error.contains("conflicts with Running session state"));
    let unchanged = state
        .session_store
        .run(&second.id)
        .expect("load second run")
        .expect("second run");
    assert_eq!(unchanged.status, DesktopRunStatus::Queued);
    assert_eq!(unchanged.revision, second.revision);
    assert_eq!(
        state
            .checkpoints
            .load(&conversation.id)
            .await
            .expect("load prior checkpoint")
            .expect("prior checkpoint")
            .status,
        SessionStatus::Running
    );
    assert_eq!(disconnected.status, DesktopRunStatus::Disconnected);
    let authority = state
        .session_store
        .checkpoint_authority(&conversation.id)
        .expect("load checkpoint authority")
        .expect("checkpoint authority");
    assert_eq!(authority.run_id, disconnected.id);
}

#[tokio::test]
async fn recovered_fresh_run_never_reuses_prior_running_checkpoint() {
    let state = test_state("launch-secret");
    let (conversation, first_queued) =
        seed_queued_authoritative_run(&state, "recovered-fresh-checkpoint");
    let first_running = state
        .prepare_authoritative_run_for_execution(
            &first_queued.id,
            &conversation.id,
            &conversation.project_id,
            &first_queued.request_message,
            &now_iso(),
        )
        .await
        .expect("prepare first run")
        .expect("first run");
    let disconnected = state
        .session_store
        .transition_run(
            &first_running.id,
            first_running.revision,
            DesktopRunStatus::Disconnected,
            Some("checkpoint requires inspection".to_string()),
            &now_iso(),
        )
        .expect("disconnect first run");
    state
        .session_store
        .replace_agent_plan_tasks(
            &conversation.id,
            &[json!({
                "id": "recovered-fresh-checkpoint-second-task",
                "conversation_id": conversation.id,
                "content": "Repeat the same request under new authority",
                "status": "pending",
                "priority": "high",
                "order_index": 0,
                "created_at": now_iso(),
                "updated_at": now_iso(),
            })],
        )
        .expect("create second plan");
    let second = state
        .session_store
        .approve_plan_and_start(
            &conversation.id,
            &conversation.project_id,
            "recovered-fresh-checkpoint-second-key",
            "recovered-fresh-checkpoint-second-message",
            &first_running.request_message,
            &now_iso(),
        )
        .expect("approve second plan")
        .run;
    {
        let connection = state.session_store.connection().expect("connection");
        authority_store::recover_interrupted_runs(&connection, &now_iso())
            .expect("recover second queued run");
    }
    let interrupted = state
        .session_store
        .run(&second.id)
        .expect("load recovered second run")
        .expect("recovered second run");
    assert_eq!(interrupted.status, DesktopRunStatus::Interrupted);

    state
        .reconcile_recovered_runs_from_checkpoints()
        .await
        .expect("quarantine stale checkpoint attribution");

    let failed = state
        .session_store
        .run(&second.id)
        .expect("load quarantined second run")
        .expect("quarantined second run");
    assert_eq!(failed.status, DesktopRunStatus::Failed);
    assert_eq!(
        failed.error.as_deref(),
        Some(RECOVERED_CHECKPOINT_AUTHORITY_ERROR)
    );
    assert!(!state
        .session_store
        .run_events(&second.id)
        .expect("second run events")
        .iter()
        .any(|event| event["type"] == "running"));
    assert_eq!(
        state
            .session_store
            .run(&disconnected.id)
            .expect("load first run")
            .expect("first run")
            .status,
        DesktopRunStatus::Disconnected
    );
    assert!(state
        .checkpoints
        .load(&conversation.id)
        .await
        .expect("load quarantined checkpoint")
        .is_none());
    assert!(state
        .session_store
        .checkpoint_authority(&conversation.id)
        .expect("load quarantined authority")
        .is_none());
}
