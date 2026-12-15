//! Host integration tests for Items #2, #3, and #9:
//! - HTTP `workspace_root` hardening (`POST /sessions`, `PUT /sessions/{id}/meta`),
//! - `FsObservationPolicy` zero-oracle workspace authorization on pre-seeded unauthorized sessions,
//! - Dynamic `TOPIC_WORKSPACE_SWITCHED` host-default sync on `AgentRuntimePlugin` (superadmin-only).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, SessionEventPayload, StopReason, ToolCallSpec,
};
use agistack_core::ports::CoreResult;
use agistack_core::SandboxMode;
use agistack_harness::event_contracts::TOPIC_WORKSPACE_SWITCHED;
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset};
use agistack_runtime::{EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext};
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::{LocalFileSystemAdapter, DEFAULT_DOCKER_SANDBOX_IMAGE};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::mock_model::LocalEchoModel;
use crate::plugins::agent_runtime::{test_agent, AGENT_RUNTIME_PLUGIN_ID};
use crate::plugins::test_support::TestLlmCapabilityFactory;
use agistack_tools_workspace::WorkspaceToolsPlugin;
use agistack_workspace_policy::dev_workspace_auth::{
    authorize_workspace_root_for_execution_with_env, validate_session_workspace_root_http_with_env,
};

struct ScriptedModel {
    steps: Mutex<VecDeque<ModelStepOutput>>,
}

impl ScriptedModel {
    fn new(steps: Vec<ModelStepOutput>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
        }
    }
}

#[async_trait]
impl SurfaceModelPort for ScriptedModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        _messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let next = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "done".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            });
        Ok(next)
    }
}

fn member_principal(tenant_id: &str) -> PrincipalContext {
    PrincipalContext {
        tenant_id: tenant_id.into(),
        user_id: format!("user-{tenant_id}"),
        email: format!("{tenant_id}@example.test"),
        role: "member".into(),
        permissions: BTreeSet::from(["*".to_string()]),
        auth_method: "bearer".into(),
    }
}

fn superadmin_principal() -> PrincipalContext {
    PrincipalContext {
        tenant_id: "default".into(),
        user_id: "admin-1".into(),
        email: "admin@example.test".into(),
        role: "superadmin".into(),
        permissions: BTreeSet::from(["*".to_string()]),
        auth_method: "bearer".into(),
    }
}

async fn call_route(
    kernel: &HostKernel,
    plugin_id: &str,
    method: &str,
    path: &str,
    principal: PrincipalContext,
    body: Option<Value>,
) -> (u16, Value) {
    let matched = kernel
        .routes()
        .match_route(plugin_id, method, path)
        .unwrap_or_else(|| panic!("route {plugin_id} {method} {path} not registered"));
    let req = PluginHttpRequest {
        method: method.to_string(),
        plugin_id: plugin_id.to_string(),
        relative_path: path.to_string(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default(),
        principal,
        trace_id: "test-trace".into(),
    };
    let resp = (matched.handler)(req).await;
    let parsed = serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null);
    (resp.status, parsed)
}

#[tokio::test]
async fn http_workspace_root_hardening_rejects_symlinks_allowlist_and_cloud_escapes() {
    let tmp = tempfile::tempdir().unwrap();
    let ws_default = tmp.path().join("default_ws");
    let ws_sub = ws_default.join("project_a");
    let ws_outside = tmp.path().join("outside_ws");
    let ws_allowed = tmp.path().join("allowed_root");
    let ws_allowed_child = ws_allowed.join("ok_proj");
    let regular_file = ws_default.join("not_a_dir.txt");
    fs::create_dir_all(&ws_sub).unwrap();
    fs::create_dir_all(&ws_outside).unwrap();
    fs::create_dir_all(&ws_allowed_child).unwrap();
    fs::write(&regular_file, "hello").unwrap();

    // Unit-level verification of `_with_env` allowlist + blocked-root + Cloud semantics.
    let allow_env = ws_allowed.to_string_lossy().into_owned();
    assert_eq!(
        validate_session_workspace_root_http_with_env(
            ws_outside.to_str().unwrap(),
            Some(&ws_default),
            false,
            false,
            Some(&allow_env),
        )
        .unwrap_err()
        .0,
        403
    );
    assert!(validate_session_workspace_root_http_with_env(
        ws_allowed_child.to_str().unwrap(),
        Some(&ws_default),
        false,
        false,
        Some(&allow_env),
    )
    .is_ok());
    assert_eq!(
        validate_session_workspace_root_http_with_env(
            "~/.ssh",
            Some(&ws_default),
            false,
            false,
            None,
        )
        .unwrap_err()
        .0,
        400
    );
    assert_eq!(
        validate_session_workspace_root_http_with_env(
            regular_file.to_str().unwrap(),
            Some(&ws_default),
            false,
            false,
            None,
        )
        .unwrap_err()
        .0,
        400
    );

    #[cfg(unix)]
    let (sym_etc, sym_dangling, sym_escape) = {
        let sym_etc = ws_default.join("sym_etc");
        let sym_dangling = ws_default.join("sym_dangling");
        let sym_escape = ws_default.join("sym_escape");
        std::os::unix::fs::symlink("/etc", &sym_etc).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("does_not_exist"), &sym_dangling).unwrap();
        std::os::unix::fs::symlink(&ws_outside, &sym_escape).unwrap();
        (sym_etc, sym_dangling, sym_escape)
    };

    // Live Cloud AgentRuntimePlugin routes with default_workspace_root = Some(ws_default).
    let sqlite = SqliteStore::open_in_memory().unwrap();
    let sessions: Arc<dyn agistack_core::agent::session::SessionPersistencePort> =
        Arc::new(sqlite.sessions());
    let model: Arc<dyn SurfaceModelPort> = Arc::new(LocalEchoModel);
    let kernel = HostKernel::new("cloud");
    let cfg = HarnessConfig {
        default_workspace_root: Some(ws_default.clone()),
        ..HarnessConfig::default()
    };
    let harness = HarnessRuntime::new(cfg, sessions, Arc::clone(&model))
        .with_event_bus(kernel.events().clone())
        .into_arc();
    kernel
        .mount_plugin(TestLlmCapabilityFactory::passthrough().build(), None, None)
        .await
        .unwrap();
    kernel
        .mount_plugin(
            Arc::new(test_agent(Arc::clone(&harness), "full_access".into())),
            None,
            None,
        )
        .await
        .unwrap();

    let member = member_principal("tenant-a");
    let admin = superadmin_principal();

    // 1. Literal ~/.ssh and regular file rejected with 400 on POST /sessions.
    for bad in ["~/.ssh", regular_file.to_str().unwrap()] {
        let (st, _) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/sessions",
            member.clone(),
            Some(json!({ "workspace_root": bad })),
        )
        .await;
        assert_eq!(st, 400, "expected 400 for workspace_root={bad}");
    }

    // 2. Unix symlinks (sym_etc, sym_etc/sub, sym_dangling) -> 400; sym_escape -> 403 for member.
    #[cfg(unix)]
    {
        for bad in [
            sym_etc.to_string_lossy().into_owned(),
            sym_etc.join("sub").to_string_lossy().into_owned(),
            sym_dangling.to_string_lossy().into_owned(),
        ] {
            let (st, _) = call_route(
                &kernel,
                AGENT_RUNTIME_PLUGIN_ID,
                "POST",
                "/sessions",
                member.clone(),
                Some(json!({ "workspace_root": bad })),
            )
            .await;
            assert_eq!(st, 400, "expected 400 for symlink workspace_root={bad}");
        }
        let (st_esc, _) = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/sessions",
            member.clone(),
            Some(json!({ "workspace_root": sym_escape.to_string_lossy() })),
        )
        .await;
        assert_eq!(st_esc, 403);
    }

    // 3. Cloud member outside ws_default -> 403; inside ws_default -> 200; superadmin outside -> 200.
    let (st_out, _) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions",
        member.clone(),
        Some(json!({ "workspace_root": ws_outside.to_string_lossy() })),
    )
    .await;
    assert_eq!(st_out, 403);

    let (st_in, body_in) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions",
        member.clone(),
        Some(json!({ "session_id": "s-cloud-in", "workspace_root": ws_sub.to_string_lossy() })),
    )
    .await;
    assert_eq!(
        st_in, 200,
        "member subdir inside default_ws must succeed: {body_in}"
    );

    // PUT /sessions/{id}/meta also enforces Cloud containment (403) and symlink blocks (400).
    let (st_meta_out, _) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "PUT",
        "/sessions/s-cloud-in/meta",
        member.clone(),
        Some(json!({ "workspace_root": ws_outside.to_string_lossy() })),
    )
    .await;
    assert_eq!(st_meta_out, 403);

    let (st_admin_out, _) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions",
        admin,
        Some(json!({ "session_id": "s-cloud-admin", "workspace_root": ws_outside.to_string_lossy() })),
    )
    .await;
    assert_eq!(st_admin_out, 200);

    // 4. Synthetic non-existent path when default_workspace_root == None stays 200 (concurrency test parity).
    assert!(
        validate_session_workspace_root_http_with_env("/ws/a", None, true, false, None).is_ok()
    );
}

#[tokio::test]
async fn fs_observation_policy_closes_file_existence_oracle_even_on_preseeded_unauthorized_workspace(
) {
    let tmp = tempfile::tempdir().unwrap();
    let ws_default = tmp.path().join("default_ws");
    let ws_forbidden = tmp.path().join("forbidden_ws");
    fs::create_dir_all(&ws_default).unwrap();
    fs::create_dir_all(&ws_forbidden).unwrap();
    fs::write(ws_forbidden.join("existing.txt"), "SENSITIVE_DATA").unwrap();

    #[cfg(unix)]
    let sym_etc = {
        let p = ws_default.join("sym_etc");
        std::os::unix::fs::symlink("/etc", &p).unwrap();
        p
    };

    let run_probe = |ws_root: PathBuf, allow_env: Option<String>, is_cloud: bool| {
        let ws_default = ws_default.clone();
        async move {
            let sqlite = SqliteStore::open_in_memory().unwrap();
            let sessions: Arc<dyn agistack_core::agent::session::SessionPersistencePort> =
                Arc::new(sqlite.sessions());
            let kernel = HostKernel::new(if is_cloud { "cloud" } else { "desktop" });
            kernel
                .mount_plugin(
                    Arc::new(WorkspaceToolsPlugin::from_config(
                        std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
                        ws_default.clone(),
                        "local".into(),
                        SandboxMode::WorkspaceWrite,
                        false,
                        30_000,
                        DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
                    )),
                    None,
                    None,
                )
                .await
                .unwrap();

            let model = Arc::new(ScriptedModel::new(vec![
                ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![
                        ToolCallSpec {
                            call_id: "c-exist".into(),
                            name: "write".into(),
                            raw_arguments: json!({ "path": "existing.txt", "content": "x" })
                                .to_string(),
                        },
                        ToolCallSpec {
                            call_id: "c-missing".into(),
                            name: "write".into(),
                            raw_arguments: json!({ "path": "missing.txt", "content": "x" })
                                .to_string(),
                        },
                    ],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                },
                ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "finished".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                },
            ]));

            let cfg = HarnessConfig {
                default_permission_preset: PermissionPreset::FullAccess,
                default_workspace_root: Some(ws_default.clone()),
                ..HarnessConfig::default()
            };
            let rt = HarnessRuntime::new(cfg, sessions, model)
                .with_event_bus(kernel.events().clone())
                .with_fs_factory(Arc::new(|ws| Arc::new(LocalFileSystemAdapter::new(ws))))
                .with_workspace_validator(Arc::new(move |ws, default_ws, is_superadmin| {
                    authorize_workspace_root_for_execution_with_env(
                        ws,
                        default_ws,
                        is_cloud,
                        is_superadmin,
                        allow_env.as_deref(),
                    )
                }))
                .into_arc();

            // Pre-seed header directly in SQLite bypassing HTTP routes.
            rt.create_session_header_if_absent_for_tenant(
                "s-preseed",
                "tenant-a",
                None,
                None,
                Some(ws_root.to_string_lossy().into_owned()),
            )
            .await
            .unwrap();

            rt.send_message("s-preseed", "try writes", None)
                .await
                .unwrap();
            let log = rt.load_session("s-preseed").await.unwrap();
            let mut results: BTreeMap<String, (bool, String)> = BTreeMap::new();
            for ev in log.events() {
                if let SessionEventPayload::ToolResult {
                    call_id,
                    is_error,
                    content,
                    ..
                } = &ev.payload
                {
                    let text = content
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    results.insert(call_id.clone(), (*is_error, text));
                }
            }
            results
        }
    };

    // Case A: Cloud non-superadmin pre-seeded with outside directory.
    let res_cloud = run_probe(ws_forbidden.clone(), None, true).await;
    assert_eq!(res_cloud["c-exist"], res_cloud["c-missing"]);
    assert!(res_cloud["c-exist"].0);
    assert!(res_cloud["c-exist"].1.contains("WORKSPACE_ROOT_DENIED"));
    assert!(!res_cloud["c-exist"].1.contains("FS_NOT_OBSERVED"));

    // Case B: Desktop pre-seeded outside explicit allowlist.
    let res_allow = run_probe(
        ws_forbidden.clone(),
        Some(ws_default.to_string_lossy().into_owned()),
        false,
    )
    .await;
    assert_eq!(res_allow["c-exist"], res_allow["c-missing"]);
    assert!(res_allow["c-exist"].0);
    assert!(res_allow["c-exist"].1.contains("WORKSPACE_ROOT_DENIED"));

    // Case C: Pre-seeded symlink to /etc.
    #[cfg(unix)]
    {
        let res_etc = run_probe(sym_etc, None, false).await;
        assert_eq!(res_etc["c-exist"], res_etc["c-missing"]);
        assert!(res_etc["c-exist"].0);
        assert!(res_etc["c-exist"].1.contains("WORKSPACE_ROOT_DENIED"));
    }

    assert_eq!(
        fs::read_to_string(ws_forbidden.join("existing.txt")).unwrap(),
        "SENSITIVE_DATA"
    );
}

#[tokio::test]
async fn agent_runtime_follows_superadmin_workspace_switched_event_for_new_sessions_only() {
    let tmp = tempfile::tempdir().unwrap();
    let ws1 = tmp.path().join("ws1");
    let ws2 = tmp.path().join("ws2");
    let ws_a = tmp.path().join("ws_a");
    fs::create_dir_all(&ws1).unwrap();
    fs::create_dir_all(&ws2).unwrap();
    fs::create_dir_all(&ws_a).unwrap();
    fs::write(ws1.join("which.txt"), "WS1").unwrap();
    fs::write(ws2.join("which.txt"), "WS2").unwrap();
    fs::write(ws_a.join("which.txt"), "WSA").unwrap();

    let sqlite = SqliteStore::open_in_memory().unwrap();
    let sessions: Arc<dyn agistack_core::agent::session::SessionPersistencePort> =
        Arc::new(sqlite.sessions());
    let kernel = HostKernel::new("desktop");
    kernel
        .mount_plugin(
            Arc::new(WorkspaceToolsPlugin::from_config(
                std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
                ws1.clone(),
                "local".into(),
                SandboxMode::WorkspaceWrite,
                false,
                30_000,
                DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
            )),
            None,
            None,
        )
        .await
        .unwrap();

    let model: Arc<dyn SurfaceModelPort> = Arc::new(ScriptedModel::new(vec![
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-read-b".into(),
                name: "read".into(),
                raw_arguments: json!({ "path": "which.txt" }).to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        },
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "b-ok".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-read-a".into(),
                name: "read".into(),
                raw_arguments: json!({ "path": "which.txt" }).to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        },
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "a-ok".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
    ]));

    let cfg = HarnessConfig {
        default_permission_preset: PermissionPreset::FullAccess,
        default_workspace_root: Some(ws1.clone()),
        ..HarnessConfig::default()
    };
    let harness = HarnessRuntime::new(cfg, sessions, Arc::clone(&model))
        .with_event_bus(kernel.events().clone())
        .with_fs_factory(Arc::new(|ws| Arc::new(LocalFileSystemAdapter::new(ws))))
        .into_arc();

    kernel
        .mount_plugin(TestLlmCapabilityFactory::passthrough().build(), None, None)
        .await
        .unwrap();
    kernel
        .mount_plugin(
            Arc::new(test_agent(Arc::clone(&harness), "full_access".into())),
            None,
            None,
        )
        .await
        .unwrap();

    // Session A explicitly pinned to ws_a.
    harness
        .create_session_header_if_absent_for_tenant(
            "sess-a",
            "default",
            None,
            None,
            Some(ws_a.to_string_lossy().into_owned()),
        )
        .await
        .unwrap();

    // Non-superadmin TOPIC_WORKSPACE_SWITCHED must be ignored!
    let member = member_principal("tenant-a");
    kernel
        .events()
        .publish(EventEnvelope::new(
            TOPIC_WORKSPACE_SWITCHED,
            "agistack.dev-workspace",
            &member,
            json!({ "root": ws2.to_string_lossy() }),
        ))
        .await;
    assert_eq!(
        harness.default_workspace_root().as_deref(),
        Some(ws1.canonicalize().unwrap().as_path())
    );

    // Even a privileged caller cannot substitute a different workspace publisher.
    kernel
        .events()
        .publish(EventEnvelope::new(
            TOPIC_WORKSPACE_SWITCHED,
            "plugin.other",
            &superadmin_principal(),
            json!({ "root": ws2.to_string_lossy() }),
        ))
        .await;
    assert_eq!(
        harness.default_workspace_root().as_deref(),
        Some(ws1.canonicalize().unwrap().as_path())
    );

    // Superadmin TOPIC_WORKSPACE_SWITCHED updates HarnessRuntime default workspace to ws2!
    let admin = superadmin_principal();
    kernel
        .events()
        .publish(EventEnvelope::new(
            TOPIC_WORKSPACE_SWITCHED,
            "agistack.dev-workspace",
            &admin,
            json!({ "root": ws2.to_string_lossy() }),
        ))
        .await;
    assert_eq!(
        harness.default_workspace_root().as_deref(),
        Some(ws2.canonicalize().unwrap().as_path())
    );

    // Brand-new Session B (no explicit workspace_root) reads from ws2 ("WS2").
    harness
        .create_session_header_if_absent_for_tenant("sess-b", "default", None, None, None)
        .await
        .unwrap();
    harness
        .send_message("sess-b", "read which.txt", None)
        .await
        .unwrap();
    let log_b = harness.load_session("sess-b").await.unwrap();
    let b_output: String = log_b
        .events()
        .iter()
        .filter_map(|ev| match &ev.payload {
            SessionEventPayload::ToolResult { content, .. } => Some(
                content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .collect();
    assert!(
        b_output.contains("WS2"),
        "new session after superadmin switch must read from ws2, got: {b_output}"
    );

    // Session A (explicitly pinned to ws_a) remains isolated and still reads "WSA"!
    harness
        .send_message("sess-a", "read which.txt", None)
        .await
        .unwrap();
    let log_a = harness.load_session("sess-a").await.unwrap();
    let a_output: String = log_a
        .events()
        .iter()
        .filter_map(|ev| match &ev.payload {
            SessionEventPayload::ToolResult { content, .. } => Some(
                content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .collect();
    assert!(
        a_output.contains("WSA"),
        "explicit session A must stay pinned to ws_a, got: {a_output}"
    );
}

#[path = "agent_turn_workspace_tests.rs"]
mod turn_workspace;

#[path = "cloud_approval_tests.rs"]
mod cloud_approval;
