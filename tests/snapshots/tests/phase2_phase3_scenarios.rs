//! Phase 2 & 3 recorded end-to-end snapshot scenarios 10–20:
//! - Plan Mode read-only guard, submission, approval, resume and the TodoWrite / TodoRead lifecycle
//! - Progressive SKILL.md discovery, change-only reminder, load_skill, containment
//! - Workspace Git diff, safe single-file revert, and present_deliverable
//! - Strictly local content-addressed AttachmentStore + Stage-1 ImageOffload compaction
//! - SQLite FTS5 cross-session search, session fork lineage, and MD/JSONL export
//! - Unified agistack-execd stdio MCP end-to-end tool call
//! - Unix PTY lifecycle, Git worktree listing and isolated branch creation
//! - Declarative Workflow (Parallel + QuickJS-NG PTC + ApprovalGate)
//! - Multimodal attachment turn persistence & replay

#[path = "common/event_bus_helpers.rs"]
mod event_bus_helpers;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agistack_core::agent::compaction_seam::CompactionPolicy;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, SessionEventPayload, StopReason, ToolCallSpec,
    TurnEndReason,
};
use agistack_core::ports::{CoreResult, ToolHost};
use agistack_harness::{
    AttachmentMeta, AttachmentStorePort, HarnessConfig, HarnessRuntime, TerminalManager,
    WorktreeService,
};
use agistack_mcp::McpManager;
use agistack_mcp_plugin::{build_execd_mcp_config, ExecdMountSpec, ExecdTransportMode};
use agistack_plan_todo_contracts::{ExecutionMode, PlanStatus, TodoStatus};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_skills_rules_plugin::SkillsRulesPlugin;
use agistack_storage_sqlite::{SqliteAttachmentStore, SqliteStore, StoredAttachment};
use agistack_tools_builtin::BuiltinToolsHost;
use agistack_workflows_contracts::{WorkflowDefinition, WorkflowStep};
use agistack_workflows_plugin::WorkflowService;
use async_trait::async_trait;
use serde_json::json;
use tempfile::tempdir;

struct ScriptedModel {
    steps: Vec<ModelStepOutput>,
    cursor: AtomicUsize,
    seen_messages: Mutex<Vec<Vec<DerivedModelMessage>>>,
}

impl ScriptedModel {
    fn new(steps: Vec<ModelStepOutput>) -> Self {
        Self {
            steps,
            cursor: AtomicUsize::new(0),
            seen_messages: Mutex::new(Vec::new()),
        }
    }

    fn captured_messages(&self) -> Vec<Vec<DerivedModelMessage>> {
        self.seen_messages.lock().unwrap().clone()
    }
}

#[async_trait]
impl SurfaceModelPort for ScriptedModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        self.seen_messages.lock().unwrap().push(messages.to_vec());
        let idx = self.cursor.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .steps
            .get(idx)
            .cloned()
            .unwrap_or_else(|| text_step("done")))
    }
}

fn tool_step(call_id: &str, name: &str, args: serde_json::Value) -> ModelStepOutput {
    ModelStepOutput {
        content: vec![],
        tool_calls: vec![ToolCallSpec {
            call_id: call_id.into(),
            name: name.into(),
            raw_arguments: args.to_string(),
        }],
        stream: vec![],
        usage: None,
        stop_reason: Some(StopReason::ToolUse),
        resolved_route: None,
    }
}

fn text_step(text: &str) -> ModelStepOutput {
    ModelStepOutput {
        content: vec![ContentBlock::Text { text: text.into() }],
        tool_calls: vec![],
        stream: vec![],
        usage: None,
        stop_reason: Some(StopReason::EndTurn),
        resolved_route: None,
    }
}

struct SqliteAttachmentPortAdapter(SqliteAttachmentStore);

fn map_att(a: StoredAttachment) -> AttachmentMeta {
    AttachmentMeta {
        id: a.id,
        session_id: a.session_id,
        filename: a.filename,
        mime_type: a.mime_type,
        byte_size: a.byte_size,
        sha256: a.sha256,
        created_at_ms: a.created_at_ms,
    }
}

impl AttachmentStorePort for SqliteAttachmentPortAdapter {
    fn save_bytes(
        &self,
        session_id: &str,
        filename: &str,
        mime_type: &str,
        bytes: &[u8],
    ) -> CoreResult<AttachmentMeta> {
        self.0
            .save_bytes(
                session_id,
                filename,
                mime_type,
                bytes,
                chrono::Utc::now().timestamp_millis(),
            )
            .map(map_att)
    }

    fn get_meta(&self, id: &str) -> CoreResult<Option<AttachmentMeta>> {
        Ok(self.0.get_meta(id)?.map(map_att))
    }

    fn read_bytes(&self, id: &str) -> CoreResult<Option<(AttachmentMeta, Vec<u8>)>> {
        Ok(self.0.read_bytes(id)?.map(|(m, b)| (map_att(m), b)))
    }

    fn list_for_session(&self, session_id: &str) -> CoreResult<Vec<AttachmentMeta>> {
        Ok(self
            .0
            .list_for_session(session_id)?
            .into_iter()
            .map(map_att)
            .collect())
    }

    fn exists_for_session(&self, session_id: &str, media_id: &str) -> CoreResult<bool> {
        self.0.exists_for_session(session_id, media_id)
    }
}

fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@agistack.dev"]);
    run(&["config", "user.name", "AGI Stack Test"]);
    std::fs::write(dir.join("hello.txt"), "initial line\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-m", "initial commit"]);
}

fn harness_cfg() -> HarnessConfig {
    HarnessConfig {
        use_llm_compaction_summarizer: false,
        ..HarnessConfig::default()
    }
}

#[tokio::test]
async fn snapshot_10_plan_mode_blocks_writes_until_plan_approved() {
    let tmp = tempdir().unwrap();
    let sqlite = SqliteStore::open(&tmp.path().join("agistack.db")).unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let model = Arc::new(ScriptedModel::new(vec![
        // Turn 1 (Plan mode): attempts write -> denied by PLAN_MODE_READ_ONLY, then submits plan.
        tool_step(
            "c-write-1",
            "write",
            json!({"path": "out.txt", "content": "hi"}),
        ),
        tool_step(
            "c-plan-1",
            "submit_plan",
            json!({
                "title": "Create out.txt",
                "content_markdown": "1. Write greeting to `out.txt`"
            }),
        ),
        text_step("Plan submitted for review."),
        // Turn 2 (after approve_plan_and_resume switches to Execute mode): write succeeds.
        tool_step(
            "c-write-2",
            "write",
            json!({"path": "out.txt", "content": "approved!"}),
        ),
        text_step("File written cleanly."),
    ]));

    let bus = agistack_runtime::HostEventBus::new();
    let effects = agistack_runtime::EffectStack::new();
    let plans = agistack_plan_todo::PlanService::new();
    let todos = agistack_plan_todo::TodoService::new();
    agistack_harness::event_bridge::mount_tool_host_on_bus(
        &bus,
        "test.plan-todo",
        Arc::new(agistack_plan_todo::PlanTodoTools::new(
            "s-plan",
            plans.clone(),
            todos,
        )),
        &effects,
    );
    agistack_harness::event_bridge::mount_tool_host_on_bus(
        &bus,
        "test.builtin",
        Arc::new(BuiltinToolsHost::new(&ws, "default")),
        &effects,
    );
    event_bus_helpers::mount_plan_mode_policy(&bus, plans.clone(), &effects);

    let harness = HarnessRuntime::new(harness_cfg(), Arc::new(sqlite.sessions()), model)
        .with_event_bus(bus)
        .into_arc();
    harness
        .create_session_header("s-plan", None, None, None)
        .await
        .unwrap();

    plans.set_mode("s-plan", ExecutionMode::Plan);
    let t1 = harness
        .send_message("s-plan", "Draft a plan to create out.txt", None)
        .await
        .unwrap();
    assert_eq!(t1.reason, TurnEndReason::Completed);
    assert!(
        !ws.join("out.txt").exists(),
        "write must be blocked in Plan Mode"
    );

    let snap1 = harness.snapshot("s-plan").await.unwrap();
    assert!(snap1
        .tool_cards
        .iter()
        .any(|c| c.call_id == "c-write-1" && c.is_error));
    let plan = plans.get_plan("s-plan").expect("plan submitted");
    assert_eq!(plan.status, PlanStatus::PendingApproval);

    let approved = plans.settle_plan("s-plan", true).expect("plan settled");
    assert_eq!(approved.status, PlanStatus::Approved);
    assert_eq!(plans.mode("s-plan"), ExecutionMode::Execute);
    let t2 = harness
        .send_message(
            "s-plan",
            "[Plan Approved] Looks good. Proceed with implementation now.",
            None,
        )
        .await
        .unwrap();
    assert_eq!(t2.final_text.as_deref(), Some("File written cleanly."));
    assert_eq!(
        std::fs::read_to_string(ws.join("out.txt")).unwrap(),
        "approved!"
    );
}

#[tokio::test]
async fn snapshot_11_todo_write_and_read_checklist_lifecycle() {
    let tmp = tempdir().unwrap();
    let sqlite = SqliteStore::open(&tmp.path().join("agistack.db")).unwrap();

    let model = Arc::new(ScriptedModel::new(vec![
        tool_step(
            "c-todo-1",
            "todo_write",
            json!({
                "items": [
                    {"id": "1", "content": "Inspect schema", "status": "completed"},
                    {"id": "2", "content": "Add unit tests", "status": "in_progress"}
                ]
            }),
        ),
        tool_step("c-todo-2", "todo_read", json!({})),
        text_step("Checklist synced."),
    ]));

    let plans = agistack_plan_todo::PlanService::new();
    let todos = agistack_plan_todo::TodoService::new();
    let harness = HarnessRuntime::new(harness_cfg(), Arc::new(sqlite.sessions()), model)
        .with_tool_provider(Arc::new(agistack_plan_todo::PlanTodoTools::new(
            "s-todo",
            plans,
            todos.clone(),
        )))
        .into_arc();
    let res = harness
        .send_message("s-todo", "Track my tasks", None)
        .await
        .unwrap();
    assert_eq!(res.final_text.as_deref(), Some("Checklist synced."));

    let items = todos.list("s-todo");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].status, TodoStatus::Completed);
    assert_eq!(items[1].status, TodoStatus::InProgress);
}

#[tokio::test]
async fn snapshot_12_progressive_skill_md_discovery_load_and_containment() {
    let tmp = tempdir().unwrap();
    let sqlite = SqliteStore::open(&tmp.path().join("agistack.db")).unwrap();
    let ws = tmp.path().join("ws");
    let skill_dir = ws.join(".agents/skills/db-tuning");
    let manual_dir = ws.join(".agents/skills/prod-deploy");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::create_dir_all(&manual_dir).unwrap();
    let db_md = "---\nname: db-tuning\ndescription: Tune SQLite WAL & FTS5 safely\n---\n# DB Tuning\nAlways benchmark queries.";
    let deploy_md = "---\nname: prod-deploy\ndescription: Deploy to production\ndisable-model-invocation: true\n---\nManual deploy steps.";
    std::fs::write(skill_dir.join("SKILL.md"), db_md).unwrap();
    std::fs::write(manual_dir.join("SKILL.md"), deploy_md).unwrap();

    let model = Arc::new(ScriptedModel::new(vec![
        tool_step("c-sk-1", "skill", json!({"name": "db-tuning"})),
        tool_step("c-sk-2", "skill", json!({"name": "prod-deploy"})),
        tool_step("c-sk-3", "skill", json!({"name": "nonexistent-skill"})),
        text_step("Skill loaded and invocation policy enforced."),
    ]));

    let kernel = agistack_runtime::HostKernel::new("desktop");
    let ws = ws.canonicalize().unwrap();
    let plugin = SkillsRulesPlugin::new(
        ws.clone(),
        Arc::new(agistack_guest_adapters::workspace_sync::WorkspaceAdapter),
    );
    let _skills = kernel
        .mount_plugin(Arc::new(plugin), None, None)
        .await
        .unwrap();

    let harness = HarnessRuntime::new(
        HarnessConfig {
            default_workspace_root: Some(ws),
            ..harness_cfg()
        },
        Arc::new(sqlite.sessions()),
        Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();
    harness
        .create_session_header("s-skill", None, None, None)
        .await
        .unwrap();
    let res = harness
        .send_message("s-skill", "Tune our database", None)
        .await
        .unwrap();
    assert_eq!(
        res.final_text.as_deref(),
        Some("Skill loaded and invocation policy enforced.")
    );

    // Durable KV-cache-safe `skill-catalog` carries `db-tuning` (NOT `messages[0]`, NOT `prod-deploy`).
    let captured = model.captured_messages();
    let msg_has = |content: &[ContentBlock], needle: &str| {
        content
            .iter()
            .any(|b| matches!(b, ContentBlock::Text { text } if text.contains(needle)))
    };
    assert!(!msg_has(&captured[0][0].content, "db-tuning"));
    assert!(captured[0]
        .iter()
        .skip(1)
        .any(|m| msg_has(&m.content, "db-tuning") && !msg_has(&m.content, "prod-deploy")));

    let snap = harness.snapshot("s-skill").await.unwrap();
    let has_card = |id, err| {
        snap.tool_cards
            .iter()
            .any(|c| c.call_id == id && c.is_error == err)
    };
    assert!(has_card("c-sk-1", false) && has_card("c-sk-2", true) && has_card("c-sk-3", true));
    let log = harness.load_session("s-skill").await.unwrap();
    assert!(log.iter_events().any(|ev| {
        serde_json::to_string(&ev.payload).is_ok_and(|s| {
            s.contains("c-sk-1") && s.contains("<skill_content name=\\\"db-tuning\\\">")
        })
    }));
}

#[tokio::test]
async fn snapshot_13_workspace_git_diff_revert_and_present_deliverable() {
    let tmp = tempdir().unwrap();
    let ws = tmp.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    init_git_repo(&ws);
    std::fs::write(ws.join("hello.txt"), "initial line\nmodified line\n").unwrap();

    let changes_svc = agistack_dev_workspace::WorkspaceChangesService::new(&ws);
    let changes = changes_svc.list_changes().unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, "hello.txt");
    assert_eq!(changes[0].added_lines, 1);
    assert!(changes[0].diff.contains("+modified line"));

    // Revert restores exact HEAD state.
    let request = serde_json::from_value(json!(&changes[0])).unwrap();
    assert!(matches!(
        changes_svc.review(Some(&request), || true),
        agistack_dev_workspace::ReviewResponse::Reverted { reverted: true, .. }
    ));
    assert!(changes_svc.list_changes().unwrap().is_empty());

    // Deliverable tool produces structured session deliverable.
    let sqlite = SqliteStore::open(&tmp.path().join("agistack.db")).unwrap();
    let model = Arc::new(ScriptedModel::new(vec![
        tool_step(
            "c-deliv-1",
            "present_deliverable",
            json!({
                "title": "Benchmark Report",
                "kind": "markdown",
                "content": "# Results\nLatency p95: 4ms"
            }),
        ),
        text_step("Deliverable published."),
    ]));
    let deliverables = agistack_deliverables::DeliverablesService::new();
    let harness = HarnessRuntime::new(harness_cfg(), Arc::new(sqlite.sessions()), model)
        .with_tool_provider(Arc::new(agistack_deliverables::DeliverablesTools::new(
            "s-deliv",
            deliverables.clone(),
        )))
        .into_arc();
    harness
        .send_message("s-deliv", "Publish report", None)
        .await
        .unwrap();

    let items = deliverables.list("s-deliv");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "Benchmark Report");
    assert_eq!(items[0].kind, "markdown");
}

#[tokio::test]
async fn snapshot_14_local_attachment_store_and_stage1_image_offload_compaction() {
    let tmp = tempdir().unwrap();
    let sqlite = SqliteStore::open(&tmp.path().join("agistack.db")).unwrap();
    let att_port: Arc<dyn AttachmentStorePort> =
        Arc::new(SqliteAttachmentPortAdapter(sqlite.attachments()));

    let saved = att_port
        .save_bytes(
            "s-img",
            "diagram.png",
            "image/png",
            b"\x89PNG\r\n\x1a\nFAKEPNGDATA",
        )
        .unwrap();
    assert!(tmp.path().join("blobs").join(&saved.sha256).is_file());
    assert!(att_port.exists_for_session("s-img", &saved.id).unwrap());

    // Configure aggressive Stage-1 image offload compaction threshold so the
    // historical ImageRef gets verified against LocalImageOffloadAuthority and offloaded.
    let mut cfg = harness_cfg();
    cfg.compaction = CompactionPolicy {
        max_context_tokens: 1_500,
        pressure_threshold_tokens: 900,
        target_tokens: 500,
        protect_recent_nodes: 1,
        stage1_inline_bytes: 1024,
        ..CompactionPolicy::default()
    };

    let model = Arc::new(ScriptedModel::new(vec![
        text_step("I see the diagram."),
        text_step("Continuing after image offload."),
    ]));
    let harness = HarnessRuntime::new(cfg, Arc::new(sqlite.sessions()), model)
        .with_attachments(att_port)
        .into_arc();

    harness
        .send_message_with_attachments(
            "s-img",
            "Inspect this image",
            None,
            std::slice::from_ref(&saved.id),
        )
        .await
        .unwrap();
    harness
        .send_message("s-img", "Now summarize next steps in detail", None)
        .await
        .unwrap();

    let log = harness.load_session("s-img").await.unwrap();
    let saw_offload = log
        .iter_events()
        .any(|ev| matches!(ev.payload, SessionEventPayload::ImageOffload { .. }));
    assert!(
        saw_offload,
        "expected LocalImageOffloadAuthority to permit Stage-1 ImageOffload event"
    );
}

#[tokio::test]
async fn snapshot_15_session_fts5_search_lineage_and_md_jsonl_export() {
    let tmp = tempdir().unwrap();
    let sqlite = SqliteStore::open(&tmp.path().join("agistack.db")).unwrap();
    let model = Arc::new(ScriptedModel::new(vec![
        text_step("Configured quantum_flux_capacitor pipeline."),
        text_step("Child branch verification complete."),
    ]));
    let harness = HarnessRuntime::new(harness_cfg(), Arc::new(sqlite.sessions()), model).into_arc();

    harness
        .send_message("s-root", "Initialize quantum_flux_capacitor module", None)
        .await
        .unwrap();
    harness.fork_session("s-root", "s-branch").await.unwrap();
    harness
        .send_message("s-branch", "Run child verification", None)
        .await
        .unwrap();

    // Cross-session FTS5 search finds the unique token cleanly.
    let hits = harness
        .search_sessions("quantum_flux_capacitor", 10)
        .await
        .unwrap();
    assert!(hits.iter().any(|h| h.session_id == "s-root"));

    // Session lineage accurately tracks parent <-> child relationship.
    let root_lin = harness.session_lineage("s-root").await.unwrap();
    assert_eq!(root_lin.children, vec!["s-branch".to_string()]);
    let branch_lin = harness.session_lineage("s-branch").await.unwrap();
    assert_eq!(branch_lin.parent_session_id.as_deref(), Some("s-root"));
    assert_eq!(branch_lin.ancestors, vec!["s-root".to_string()]);

    // Export Markdown & JSONL.
    let (ct_md, md) = harness.export_session("s-root", "md").await.unwrap();
    assert!(ct_md.contains("text/markdown"));
    assert!(md.contains("quantum_flux_capacitor"));
    let (ct_jsonl, jsonl) = harness.export_session("s-root", "jsonl").await.unwrap();
    assert!(ct_jsonl.contains("ndjson"));
    assert!(jsonl.lines().count() >= 4);
}

#[tokio::test]
async fn snapshot_16_unified_execd_stdio_mcp_end_to_end_tool_call() {
    let tmp = tempdir().unwrap();
    let ws = tmp.path().join("execd-ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("README.txt"), "HELLO_FROM_EXECD_DAEMON\n").unwrap();

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let execd_bin = repo_root.join("target/debug/agistack-execd");
    if !execd_bin.is_file() {
        let built = Command::new("cargo")
            .args(["build", "-p", "agistack-execd", "--quiet"])
            .current_dir(&repo_root)
            .status()
            .expect("build agistack-execd");
        assert!(built.success(), "agistack-execd failed to build");
    }

    let cfg = build_execd_mcp_config(&ExecdMountSpec {
        name: "local-execd".into(),
        mode: ExecdTransportMode::Local,
        target: None,
        workspace_root: ws.to_string_lossy().to_string(),
        binary_path: Some(execd_bin.to_string_lossy().to_string()),
        call_timeout_ms: 15_000,
    })
    .unwrap();

    let mcp = McpManager::new();
    let tools = mcp.connect_server(cfg).await.expect("connect local execd");
    assert!(
        tools.iter().any(|t| t.name == "read"),
        "expected agistack-execd to expose builtin 'read' tool"
    );

    let out = mcp
        .call("mcp__local-execd__read", r#"{"path":"README.txt"}"#)
        .await
        .expect("execd read call");
    assert!(
        out.contains("HELLO_FROM_EXECD_DAEMON"),
        "unexpected execd output: {out}"
    );
    mcp.disconnect_server("local-execd").await;
}

#[tokio::test]
async fn snapshot_17_native_pty_terminal_interactive_session() {
    let tmp = tempdir().unwrap();
    let mgr = TerminalManager::new(tmp.path());
    let term = mgr.spawn(None, 90, 30).expect("spawn local PTY");
    let (_, mut rx) = mgr.subscribe(&term.terminal_id).expect("subscribe PTY");

    mgr.write_input(&term.terminal_id, b"printf 'SNAP17_PTY_READY\\n'\n")
        .expect("write command");

    let mut output = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(chunk)) =
            tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await
        {
            output.push_str(&String::from_utf8_lossy(&chunk));
            if output.contains("SNAP17_PTY_READY") {
                break;
            }
        }
    }
    assert!(
        output.contains("SNAP17_PTY_READY"),
        "got PTY output: {output:?}"
    );
    mgr.resize(&term.terminal_id, 120, 40).unwrap();
    assert!(mgr.close(&term.terminal_id));
}

#[tokio::test]
async fn snapshot_18_git_worktree_list_and_isolated_branch_creation() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("main-repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);

    let svc = WorktreeService::new(&repo);
    let before = svc.list().unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].branch.as_deref(), Some("main"));

    let created = svc.create("feat-isolated-wt", "wt-isolated").unwrap();
    assert_eq!(created.branch.as_deref(), Some("feat-isolated-wt"));
    assert!(Path::new(&created.path).join("hello.txt").is_file());

    let after = svc.list().unwrap();
    assert_eq!(after.len(), 2);
}

#[tokio::test]
async fn snapshot_19_declarative_workflow_parallel_ptc_and_approval_gate() {
    let tmp = tempdir().unwrap();
    let sqlite = SqliteStore::open(&tmp.path().join("agistack.db")).unwrap();
    let model = Arc::new(ScriptedModel::new(vec![text_step("Changelog drafted.")]));

    let workflows = WorkflowService::new();
    workflows.register(WorkflowDefinition {
        id: "pre-release".into(),
        name: "Pre-Release Gate".into(),
        description:
            "Runs QuickJS-NG PTC check and agent summary in parallel, then pauses for approval"
                .into(),
        steps: vec![
            WorkflowStep::Parallel {
                id: "checks".into(),
                branches: vec![
                    WorkflowStep::PtcScript {
                        id: "wasm-check".into(),
                        source: "return { score: 40 + 2 };".into(),
                        allowed_tools: vec![],
                    },
                    WorkflowStep::AgentPrompt {
                        id: "draft-notes".into(),
                        prompt: "Draft release notes".into(),
                        preset_id: None,
                    },
                ],
            },
            WorkflowStep::ApprovalGate {
                id: "human-signoff".into(),
                prompt: "Approve production publish?".into(),
            },
        ],
    });

    let harness = HarnessRuntime::new(harness_cfg(), Arc::new(sqlite.sessions()), model)
        .with_ptc(Arc::new(WasmtimePtcRuntime::new()))
        .into_arc();

    let run = workflows
        .run("pre-release", "s-wf", harness.as_ref())
        .await
        .unwrap();
    assert_eq!(run.status, "awaiting_approval");
    assert!(run
        .steps
        .iter()
        .any(|s| s.step_id == "wasm-check" && s.output.contains("42")));
    assert!(run
        .steps
        .iter()
        .any(|s| s.step_id == "draft-notes" && s.output.contains("Changelog drafted.")));
    assert_eq!(harness.list_pending_approvals("s-wf").len(), 1);
}

#[tokio::test]
async fn snapshot_20_multimodal_attachment_turn_persistence_and_replay() {
    let tmp = tempdir().unwrap();
    let sqlite = SqliteStore::open(&tmp.path().join("agistack.db")).unwrap();
    let att_port: Arc<dyn AttachmentStorePort> =
        Arc::new(SqliteAttachmentPortAdapter(sqlite.attachments()));

    let img = att_port
        .save_bytes("s-mm", "ui.png", "image/png", b"\x89PNG\r\n\x1a\nUI")
        .unwrap();
    let note = att_port
        .save_bytes("s-mm", "notes.txt", "text/plain", b"LOCAL_NOTE_CONTEXT_99")
        .unwrap();

    let model = Arc::new(ScriptedModel::new(vec![text_step(
        "Analyzed image + note.",
    )]));
    let harness = HarnessRuntime::new(
        harness_cfg(),
        Arc::new(sqlite.sessions()),
        Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
    )
    .with_attachments(Arc::clone(&att_port))
    .into_arc();

    let res = harness
        .send_message_with_attachments(
            "s-mm",
            "Review both attachments",
            None,
            &[img.id.clone(), note.id.clone()],
        )
        .await
        .unwrap();
    assert_eq!(res.final_text.as_deref(), Some("Analyzed image + note."));

    // Reload from SQLite and confirm both ImageRef and text preview were persisted durably.
    let replayed = harness.load_session("s-mm").await.unwrap();
    let mut saw_img = false;
    let mut saw_note = false;
    for ev in replayed.iter_events() {
        if let SessionEventPayload::UserMessage { content, .. } = &ev.payload {
            for block in content {
                match block {
                    ContentBlock::ImageRef { media_id, .. } if media_id == &img.id => {
                        saw_img = true;
                    }
                    ContentBlock::Text { text } if text.contains("LOCAL_NOTE_CONTEXT_99") => {
                        saw_note = true;
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(
        saw_img,
        "persisted UserMessage should contain local ImageRef"
    );
    assert!(
        saw_note,
        "persisted UserMessage should contain text attachment preview"
    );
}
