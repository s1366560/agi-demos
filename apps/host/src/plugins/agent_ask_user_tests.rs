//! Isolated synthetic zero-side-effect Q&A (`ask_user`) continuation, post-restart
//! hydration, duplicate-submission idempotency, and security-boundary tests.
use super::*;
use agistack_core::agent::session::{
    ContentBlock, DerivedRole, SessionEventPayload as Event, SessionLog, SurfaceOp, ToolEffect,
    ToolErrorInfo, TurnEndReason,
};
use agistack_core::ports::{CoreResult, ToolHost};
use agistack_core::{DerivedModelMessage, EpochHeader, ModelStepOutput, StopReason, ToolCallSpec};
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

struct AskUserSyntheticModel {
    question: String,
    options: Vec<String>,
    call_id: String,
    answers_seen: Arc<Mutex<Vec<String>>>,
    asked_count: AtomicUsize,
}

impl AskUserSyntheticModel {
    fn new(call_id: &str, question: &str, options: &[&str]) -> Self {
        Self {
            question: question.to_string(),
            options: options.iter().map(|s| (*s).to_string()).collect(),
            call_id: call_id.to_string(),
            answers_seen: Arc::new(Mutex::new(Vec::new())),
            asked_count: AtomicUsize::new(0),
        }
    }
}

#[async_trait::async_trait]
impl SurfaceModelPort for AskUserSyntheticModel {
    async fn generate_step(
        &self,
        h: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let mut out = LocalEchoModel.generate_step(h, messages).await?;
        for msg in messages.iter().rev() {
            if msg.role == DerivedRole::Tool {
                for block in &msg.content {
                    if let ContentBlock::Text { text } = block {
                        if let Ok(v) = serde_json::from_str::<Value>(text) {
                            if let Some(ans) = v.get("answer").and_then(Value::as_str) {
                                self.answers_seen.lock().unwrap().push(ans.to_string());
                                out.content = vec![ContentBlock::Text {
                                    text: format!("Confirmed choice: {ans}"),
                                }];
                                out.stop_reason = Some(StopReason::EndTurn);
                                out.tool_calls.clear();
                                return Ok(out);
                            }
                        }
                    }
                }
            }
            if msg.role == DerivedRole::User {
                for block in &msg.content {
                    if let ContentBlock::Text { text } = block {
                        if let Some(idx) = text.find("] ") {
                            if text.starts_with("[Human Answer to ") {
                                let ans = text[idx + 2..].trim().to_string();
                                self.answers_seen.lock().unwrap().push(ans.clone());
                                out.content = vec![ContentBlock::Text {
                                    text: format!("Confirmed choice: {ans}"),
                                }];
                                out.stop_reason = Some(StopReason::EndTurn);
                                out.tool_calls.clear();
                                return Ok(out);
                            }
                        }
                    }
                }
            }
        }
        if self.asked_count.fetch_add(1, Ordering::SeqCst) == 0 {
            out.content.clear();
            out.stop_reason = Some(StopReason::ToolUse);
            out.tool_calls = vec![ToolCallSpec {
                call_id: self.call_id.clone(),
                name: "ask_user".into(),
                raw_arguments: json!({
                    "question": self.question,
                    "options": self.options,
                })
                .to_string(),
            }];
            return Ok(out);
        }
        out.content = vec![ContentBlock::Text {
            text: "Done without extra question".into(),
        }];
        out.stop_reason = Some(StopReason::EndTurn);
        out.tool_calls.clear();
        Ok(out)
    }
}

struct ElevatedSyntheticTool {
    executions: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl ToolHost for ElevatedSyntheticTool {
    fn list_tools(&self) -> Vec<String> {
        vec!["synthetic_elevated".into()]
    }

    async fn call(&self, _name: &str, _raw_arguments: &str) -> CoreResult<String> {
        self.executions.fetch_add(1, Ordering::SeqCst);
        Ok(json!({"executed": true}).to_string())
    }
}

struct ElevatedToolModel {
    call_id: String,
    called: AtomicUsize,
}

#[async_trait::async_trait]
impl SurfaceModelPort for ElevatedToolModel {
    async fn generate_step(
        &self,
        h: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let mut out = LocalEchoModel.generate_step(h, messages).await?;
        if self.called.fetch_add(1, Ordering::SeqCst) == 0 {
            out.content.clear();
            out.stop_reason = Some(StopReason::ToolUse);
            out.tool_calls = vec![ToolCallSpec {
                call_id: self.call_id.clone(),
                name: "synthetic_elevated".into(),
                raw_arguments: json!({"cmd":"echo synthetic"}).to_string(),
            }];
        } else {
            out.content = vec![ContentBlock::Text {
                text: "Tool step finished".into(),
            }];
            out.stop_reason = Some(StopReason::EndTurn);
            out.tool_calls.clear();
        }
        Ok(out)
    }
}

async fn boot_synthetic_stack(
    dir: &Path,
    db_path: &Path,
    model: Arc<dyn SurfaceModelPort>,
    preset: PermissionPreset,
    park_timeout_ms: Option<u64>,
    extra_tool: Option<Arc<dyn ToolHost>>,
) -> (
    HostKernel,
    Arc<PluginManager>,
    Arc<HarnessRuntime>,
    SqliteStore,
) {
    let sqlite = SqliteStore::open(db_path).unwrap();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(sqlite.sessions());
    let kernel = HostKernel::new("cloud");
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(Members));

    let mut harness = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: preset,
            approval_inline_park_timeout_ms: park_timeout_ms,
            ..HarnessConfig::default()
        },
        sessions,
        model,
    )
    .with_event_bus(kernel.events().clone());
    if let Some(tool) = extra_tool {
        harness = harness.with_tool_provider(tool);
    }
    let harness = harness.into_arc();

    let pm = PluginManager::new(
        "cloud",
        dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
    pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        Arc::clone(&harness),
        preset.as_str().to_string(),
    )));
    pm.bootstrap_all(&[LLM_PLUGIN_ID.into(), AGENT_RUNTIME_PLUGIN_ID.into()])
        .await;
    (kernel, pm, harness, sqlite)
}

async fn list_approvals(kernel: &HostKernel, p: &PrincipalContext, sid: &str) -> (u16, Value) {
    call_route(
        kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "GET",
        &format!("/sessions/{sid}/approvals"),
        BTreeMap::new(),
        p.clone(),
        None,
    )
    .await
}

async fn send_msg(
    kernel: &HostKernel,
    p: &PrincipalContext,
    op_id: &str,
    message: &str,
) -> (u16, Value) {
    call_route(
        kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions/demo/messages",
        BTreeMap::new(),
        p.clone(),
        Some(json!({"operation_id": op_id, "message": message})),
    )
    .await
}

async fn resolve_approval(
    kernel: &HostKernel,
    p: &PrincipalContext,
    sid: &str,
    call_id: &str,
    body: Value,
) -> (u16, Value) {
    call_route(
        kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        &format!("/sessions/{sid}/approvals/{call_id}"),
        BTreeMap::new(),
        p.clone(),
        Some(body),
    )
    .await
}

fn answer_body(op_id: &str, text: &str, turn: u32, created_ms: i64) -> Value {
    json!({
        "decision": "answer",
        "text": text,
        "operation_id": op_id,
        "expected_turn": turn,
        "expected_approval_ms": created_ms,
    })
}

async fn wait_for_approval(kernel: &HostKernel, p: &PrincipalContext, sid: &str) -> Value {
    for _ in 0..100 {
        let (status, body) = list_approvals(kernel, p, sid).await;
        if status == 200 {
            if let Some(first) = body.as_array().and_then(|arr| arr.first()) {
                return first.clone();
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for pending approval on session {sid}");
}

fn assistant_texts(log: &SessionLog) -> Vec<String> {
    log.iter_events()
        .filter_map(|e| match &e.payload {
            Event::AssistantMessage { content, .. } => {
                let text = content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>();
                (!text.is_empty()).then_some(text)
            }
            _ => None,
        })
        .collect()
}

fn turn_count(log: &SessionLog) -> usize {
    log.iter_events()
        .filter(|e| matches!(e.payload, Event::TurnStart { .. }))
        .count()
}

#[tokio::test]
async fn parked_ask_user_reply_resumes_once_and_blocks_duplicate_submission() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ask-parked.db");
    let p = make_principal("tenant-a", "member");
    let model = Arc::new(AskUserSyntheticModel::new(
        "ask-parked-1",
        "Which report format should the synthetic task use?",
        &["Markdown summary", "JSON report"],
    ));
    let (kernel, _pm, rt, _sqlite) = boot_synthetic_stack(
        dir.path(),
        &db,
        model.clone(),
        PermissionPreset::FullAccess,
        Some(25),
        None,
    )
    .await;

    let (status, start) = send_msg(&kernel, &p, "op-start", "begin synthetic task").await;
    assert_eq!(status, 200, "{start:?}");
    assert_eq!(start["status"], "awaiting_user", "{start:?}");

    let (status, approvals) = list_approvals(&kernel, &p, "demo").await;
    assert_eq!(status, 200, "{approvals:?}");
    let items = approvals.as_array().expect("approvals array");
    assert_eq!(items.len(), 1, "{approvals:?}");
    assert_eq!(items[0]["kind"], "ask_user");
    assert_eq!(items[0]["call_id"], "ask-parked-1");
    let created_ms = items[0]["created_at_ms"].as_i64().unwrap();

    // Replying to a parked ask_user must produce one explicit receipt AND one unique
    // ordinary follow-up outcome in the same session depending on that answer.
    let first = answer_body("op-answer-1", "Markdown summary", 1, created_ms);
    let (status, resolved) =
        resolve_approval(&kernel, &p, "demo", "ask-parked-1", first.clone()).await;
    assert_eq!(status, 200, "parked ask_user answer failed: {resolved:?}");
    assert_eq!(resolved["operation_id"], "op-answer-1");
    assert_eq!(resolved["status"], "completed", "{resolved:?}");

    // Same operation_id replay returns idempotent receipt without re-running.
    let (dup_status, dup_body) = resolve_approval(&kernel, &p, "demo", "ask-parked-1", first).await;
    assert_eq!(dup_status, 200, "{dup_body:?}");
    assert_eq!(dup_body["status"], "completed", "{dup_body:?}");

    // Different operation_id duplicate submission is rejected with 409.
    let second = answer_body("op-answer-2", "JSON report", 1, created_ms);
    let (second_status, second_body) =
        resolve_approval(&kernel, &p, "demo", "ask-parked-1", second).await;
    assert_eq!(second_status, 409, "{second_body:?}");

    let (_, remaining) = list_approvals(&kernel, &p, "demo").await;
    assert_eq!(remaining.as_array().unwrap().len(), 0, "{remaining:?}");
    assert_eq!(
        *model.answers_seen.lock().unwrap(),
        vec!["Markdown summary".to_string()]
    );

    let log = rt.load_session("demo").await.unwrap();
    assert_eq!(
        turn_count(&log),
        2,
        "expected initial turn + 1 continuation turn"
    );
    assert_eq!(
        assistant_texts(&log),
        vec!["Confirmed choice: Markdown summary".to_string()]
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn post_restart_ask_user_preserves_question_options_and_continues_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ask-restart.db");
    let p = make_principal("tenant-a", "member");
    let question = "Choose synthetic verification scope";
    let options = [
        "Option A: Verify compact local read-only state without external network",
        "选项 B：仅核对本地只读合成记录并继续下一步",
    ];

    {
        let model = Arc::new(AskUserSyntheticModel::new(
            "ask-restart-1",
            question,
            &options,
        ));
        let (kernel, _pm, _rt, _sqlite) = boot_synthetic_stack(
            dir.path(),
            &db,
            model,
            PermissionPreset::FullAccess,
            Some(25),
            None,
        )
        .await;
        let (status, start) = send_msg(&kernel, &p, "op-start", "begin").await;
        assert_eq!(status, 200, "{start:?}");
        assert_eq!(start["status"], "awaiting_user", "{start:?}");
        kernel.dispose().await;
    }

    // Fresh process / fresh ApprovalLedger backed by same SQLite DB.
    let answers_seen = {
        let model = Arc::new(AskUserSyntheticModel::new(
            "ask-restart-1",
            question,
            &options,
        ));
        let (kernel, _pm, _rt, _sqlite) = boot_synthetic_stack(
            dir.path(),
            &db,
            model.clone(),
            PermissionPreset::FullAccess,
            Some(25),
            None,
        )
        .await;

        let (status, approvals) = list_approvals(&kernel, &p, "demo").await;
        assert_eq!(status, 200, "{approvals:?}");
        let items = approvals.as_array().expect("approvals array");
        assert_eq!(items.len(), 1, "{approvals:?}");
        assert_eq!(items[0]["kind"], "ask_user");
        assert_eq!(items[0]["reason"], question);
        assert_eq!(items[0]["options"], json!(options));
        let created_ms = items[0]["created_at_ms"].as_i64().unwrap();

        let reply = answer_body(
            "op-restart-answer",
            "Custom synthetic preference: plain text",
            1,
            created_ms,
        );
        let (reply_status, reply_body) =
            resolve_approval(&kernel, &p, "demo", "ask-restart-1", reply).await;
        assert_eq!(reply_status, 200, "{reply_body:?}");
        assert_eq!(reply_body["status"], "completed", "{reply_body:?}");

        let (_, after) = list_approvals(&kernel, &p, "demo").await;
        assert_eq!(after.as_array().unwrap().len(), 0, "{after:?}");
        let seen = model.answers_seen.lock().unwrap().clone();
        kernel.dispose().await;
        seen
    };
    assert_eq!(
        answers_seen,
        vec!["Custom synthetic preference: plain text".to_string()]
    );

    // Another restart must keep approvals empty and preserve exactly 2 turns + unique follow-up.
    let model = Arc::new(AskUserSyntheticModel::new(
        "ask-restart-1",
        question,
        &options,
    ));
    let (kernel, _pm, rt, _sqlite) = boot_synthetic_stack(
        dir.path(),
        &db,
        model,
        PermissionPreset::FullAccess,
        Some(25),
        None,
    )
    .await;
    let (_, after_reload) = list_approvals(&kernel, &p, "demo").await;
    assert_eq!(
        after_reload.as_array().unwrap().len(),
        0,
        "{after_reload:?}"
    );
    let log = rt.load_session("demo").await.unwrap();
    assert_eq!(turn_count(&log), 2);
    assert_eq!(
        assistant_texts(&log),
        vec!["Confirmed choice: Custom synthetic preference: plain text".to_string()]
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn live_inline_ask_user_and_security_boundaries_stay_strictly_separated() {
    // 1. Live inline ask_user: wrong decision rejected; answer succeeds once; duplicate rejected.
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ask-inline.db");
        let p = make_principal("tenant-a", "member");
        let model = Arc::new(AskUserSyntheticModel::new(
            "ask-live-1",
            "Select target label",
            &["Alpha", "Beta"],
        ));
        let (kernel, _pm, rt, _sqlite) = boot_synthetic_stack(
            dir.path(),
            &db,
            model.clone(),
            PermissionPreset::FullAccess,
            None,
            None,
        )
        .await;

        let kernel_turn = kernel.clone();
        let p_turn = p.clone();
        let turn_task = tokio::spawn(async move {
            send_msg(&kernel_turn, &p_turn, "op-live-start", "ask live").await
        });

        let pending = wait_for_approval(&kernel, &p, "demo").await;
        let created_ms = pending["created_at_ms"].as_i64().unwrap();

        // Security separation: approve_once MUST NOT resolve ask_user.
        let (bad_status, bad_body) = resolve_approval(
            &kernel,
            &p,
            "demo",
            "ask-live-1",
            json!({
                "decision": "approve_once",
                "operation_id": "op-wrong-decision",
                "expected_turn": 1,
                "expected_approval_ms": created_ms,
            }),
        )
        .await;
        assert_eq!(
            bad_status, 409,
            "approve_once must not resolve ask_user: {bad_body:?}"
        );

        // Valid answer resolves inline waiter and completes turn.
        let (ok_status, ok_body) = resolve_approval(
            &kernel,
            &p,
            "demo",
            "ask-live-1",
            answer_body("op-live-answer", "Alpha", 1, created_ms),
        )
        .await;
        assert_eq!(ok_status, 200, "{ok_body:?}");
        assert_eq!(ok_body["status"], "completed", "{ok_body:?}");

        let (turn_status, turn_body) = tokio::time::timeout(Duration::from_secs(5), turn_task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(turn_status, 200, "{turn_body:?}");
        assert_eq!(turn_body["status"], "completed", "{turn_body:?}");
        assert_eq!(
            *model.answers_seen.lock().unwrap(),
            vec!["Alpha".to_string()]
        );
        let log = rt.load_session("demo").await.unwrap();
        assert_eq!(
            assistant_texts(&log),
            vec!["Confirmed choice: Alpha".to_string()]
        );

        // Duplicate different operation_id after completion must be 409.
        let (dup_status, _) = resolve_approval(
            &kernel,
            &p,
            "demo",
            "ask-live-1",
            answer_body("op-live-dup", "Beta", 1, created_ms),
        )
        .await;
        assert_eq!(dup_status, 409);
        kernel.dispose().await;
    }

    // 2. Security boundary: tool_approval (parked) MUST NEVER accept `answer`,
    //    and parked tool_approval stays strictly fenced (409 on fenced approve_once).
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("tool-boundary.db");
        let p = make_principal("tenant-a", "member");
        let executions = Arc::new(AtomicUsize::new(0));
        let tool = Arc::new(ElevatedSyntheticTool {
            executions: Arc::clone(&executions),
        });
        let model = Arc::new(ElevatedToolModel {
            call_id: "elev-1".into(),
            called: AtomicUsize::new(0),
        });
        let (kernel, _pm, _rt, _sqlite) = boot_synthetic_stack(
            dir.path(),
            &db,
            model,
            PermissionPreset::WorkspaceWrite,
            Some(25),
            Some(tool),
        )
        .await;

        let (status, start) =
            send_msg(&kernel, &p, "op-tool-start", "run synthetic elevated").await;
        assert_eq!(status, 200, "{start:?}");
        assert_eq!(start["status"], "awaiting_user", "{start:?}");

        let (_, approvals) = list_approvals(&kernel, &p, "demo").await;
        let items = approvals.as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["kind"], "tool_approval");
        let created_ms = items[0]["created_at_ms"].as_i64().unwrap();

        let (ans_status, _) = resolve_approval(
            &kernel,
            &p,
            "demo",
            "elev-1",
            answer_body("op-answer-on-tool", "allow it", 1, created_ms),
        )
        .await;
        assert_eq!(ans_status, 409, "answer must never resolve tool_approval");

        let (parked_approve_status, _) = resolve_approval(
            &kernel,
            &p,
            "demo",
            "elev-1",
            json!({
                "decision": "approve_once",
                "operation_id": "op-parked-approve",
                "expected_turn": 1,
                "expected_approval_ms": created_ms,
            }),
        )
        .await;
        assert_eq!(
            parked_approve_status, 409,
            "parked tool_approval must remain strictly fenced"
        );
        assert_eq!(executions.load(Ordering::SeqCst), 0);
        kernel.dispose().await;
    }

    // 3. Unknown side-effect & protected-tool safety fences: a turn with
    //    TOOL_OUTCOME_UNKNOWN OR an unresolved tool_approval MUST NOT continue via parked ask_user.
    for (label, extra_code, extra_effect, extra_tool_name) in [
        (
            "unknown",
            "TOOL_OUTCOME_UNKNOWN",
            ToolEffect::Unknown,
            "write",
        ),
        (
            "protected",
            "AWAITING_HUMAN",
            ToolEffect::None,
            "synthetic_elevated",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join(format!("fence-{label}.db"));
        let p = make_principal("tenant-a", "member");
        let model = Arc::new(AskUserSyntheticModel::new(
            "ask-after-fence",
            "Should we continue?",
            &["Yes"],
        ));
        let (kernel, _pm, rt, sqlite) = boot_synthetic_stack(
            dir.path(),
            &db,
            model.clone(),
            PermissionPreset::FullAccess,
            Some(25),
            None,
        )
        .await;
        rt.create_session_header_if_absent_for_tenant("demo", "tenant-a", None, None, None)
            .await
            .unwrap();
        let mut log = SessionLog::new("demo");
        let push = |log: &mut SessionLog, payload: Event| {
            let s = payload.is_surface_event().then_some(SurfaceOp::Append);
            log.append(payload, 1000, s, vec![], "test", false).unwrap();
        };
        let fenced_err = |code: &str, effect: ToolEffect, reason: String| ToolErrorInfo {
            name: "GuardError".into(),
            code: code.into(),
            effect: Some(effect),
            reason: Some(reason),
        };
        push(&mut log, Event::TurnStart { turn: 1 });
        push(
            &mut log,
            Event::ToolCall {
                turn: 1,
                step: 1,
                call_id: "fenced-tool".into(),
                name: extra_tool_name.into(),
                raw_arguments: "{}".into(),
            },
        );
        push(
            &mut log,
            Event::ToolResult {
                turn: 1,
                step: 1,
                call_id: "fenced-tool".into(),
                is_error: true,
                content: vec![],
                meta: None,
                error: Some(fenced_err(
                    extra_code,
                    extra_effect,
                    format!("fenced:{label}"),
                )),
            },
        );
        push(
            &mut log,
            Event::ToolCall {
                turn: 1,
                step: 2,
                call_id: "ask-after-fence".into(),
                name: "ask_user".into(),
                raw_arguments: json!({"question":"Should we continue?","options":["Yes"]})
                    .to_string(),
            },
        );
        push(
            &mut log,
            Event::ToolResult {
                turn: 1,
                step: 2,
                call_id: "ask-after-fence".into(),
                is_error: true,
                content: vec![],
                meta: None,
                error: Some(fenced_err(
                    "AWAITING_HUMAN",
                    ToolEffect::None,
                    "parked".into(),
                )),
            },
        );
        push(
            &mut log,
            Event::TurnEnd {
                turn: 1,
                reason: TurnEndReason::AwaitingHuman,
            },
        );
        sqlite
            .sessions()
            .append_events("demo", log.events())
            .await
            .unwrap();

        let (status, approvals) = list_approvals(&kernel, &p, "demo").await;
        assert_eq!(status, 200);
        let ask_item = approvals
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["call_id"] == "ask-after-fence")
            .expect("hydrated ask_user");
        let created_ms = ask_item["created_at_ms"].as_i64().unwrap();

        let (reply_status, reply_body) = resolve_approval(
            &kernel,
            &p,
            "demo",
            "ask-after-fence",
            json!({
                "decision": "answer",
                "text": "Yes",
                "operation_id": format!("op-bypass-{label}"),
                "expected_turn": 1,
                "expected_approval_ms": created_ms,
            }),
        )
        .await;
        assert_eq!(
            reply_status, 409,
            "{label} fenced turn must stay paused: {reply_body:?}"
        );
        assert!(model.answers_seen.lock().unwrap().is_empty());
        kernel.dispose().await;
    }
}
