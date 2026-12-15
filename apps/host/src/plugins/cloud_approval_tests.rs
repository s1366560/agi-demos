//! Cloud half of T3-COMB-08. Serve the production router and inject model
//! responses in process so that Cloud's outbound network policy stays in force.
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use agistack_api::{build_router, ApiState};
use agistack_core::agent::loop_driver::ModelStepOutput;
use agistack_core::agent::session::{ContentBlock, StopReason, ToolCallSpec};
use agistack_core::SandboxMode;
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::HostKernel;
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::DEFAULT_DOCKER_SANDBOX_IMAGE;
use agistack_vault_auth::{TenantRole, TenantUserStore};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

use super::ScriptedModel;
use crate::plugins::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID};
use crate::plugins::test_support::TestLlmCapabilityFactory;
use agistack_tools_workspace::WorkspaceToolsFactory;

const TENANT: &str = "hitl-tenant";
const CALL: &str = "hitl_cloud_bash";

struct Actor {
    addr: SocketAddr,
    key: String,
}

impl Actor {
    fn new(identity: &TenantUserStore, addr: SocketAddr, role: TenantRole) -> Self {
        let user = identity
            .create_user(
                &format!("{role:?}@cloud.test"),
                "Cloud test",
                &Uuid::new_v4().to_string(),
                TENANT,
                role,
            )
            .unwrap()
            .0;
        let key = identity
            .mint_tenant_api_key(TENANT, &user.id, "approval test", role)
            .unwrap()
            .1
            .plaintext_once;
        Self { addr, key }
    }

    async fn request(&self, path: &str, data: Option<Value>, expected: u16) -> Value {
        let method = if data.is_some() { "POST" } else { "GET" };
        let body = data.map(|body| body.to_string()).unwrap_or_default();
        let mut stream = TcpStream::connect(self.addr).await.unwrap();
        let request = format!(
            "{method} /api/v1/p/{AGENT_RUNTIME_PLUGIN_ID}/sessions{path} HTTP/1.1\r\n\
             Host: {}\r\nX-Api-Key: {}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.addr,
            self.key,
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        assert_eq!(status, expected, "{method} /sessions{path}");
        serde_json::from_str(body).unwrap()
    }
}

#[tokio::test]
async fn cloud_viewer_cannot_approve_and_member_deny_finishes_the_original_turn() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteStore::open_in_memory().unwrap();
    let kernel = HostKernel::new("cloud");
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    identity.ensure_tenant(TENANT, "Approval tenant").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let member = Actor::new(&identity, addr, TenantRole::Member);
    let viewer = Actor::new(&identity, addr, TenantRole::Viewer);
    kernel.attach_identity_port(Arc::new(crate::HostIdentity {
        desktop: false,
        identity: identity.clone(),
    }));
    kernel.attach_journal_port(Arc::new(db.journal()));
    let model = ScriptedModel::new(vec![
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: CALL.into(),
                name: "bash".into(),
                raw_arguments: json!({"command":"echo denied"}).to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        },
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "Command denied cleanly".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
    ]);
    let harness = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: PermissionPreset::WorkspaceWrite,
            default_workspace_root: Some(dir.path().to_owned()),
            ..Default::default()
        },
        Arc::new(db.sessions()),
        Arc::new(model),
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();
    let manager = PluginManager::new(
        "cloud",
        dir.path(),
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    manager.register_native_plugin(TestLlmCapabilityFactory::passthrough());
    manager.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        harness,
        "workspace_write".into(),
    )));
    manager.register_native_plugin(Arc::new(
        WorkspaceToolsFactory::new(
            std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
            dir.path().into(),
            "docker".into(),
            SandboxMode::WorkspaceWrite,
            false,
            30_000,
            DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
        )
        .with_enforce_docker(true),
    ));
    manager.bootstrap_all(&[]).await;

    let state = ApiState::new("cloud", kernel.clone(), manager, identity)
        .with_require_auth(true)
        .with_jwt_secret(Uuid::new_v4().simple().to_string().into_bytes());
    let server = tokio::spawn(async move {
        axum::serve(listener, build_router(state, None))
            .await
            .unwrap();
    });
    let outcome =
        tokio::time::timeout(Duration::from_secs(10), run_approval(&member, &viewer)).await;
    server.abort();
    kernel.dispose().await;
    outcome.expect("pending approval should resume the original Cloud turn");
}

async fn run_approval(member: &Actor, viewer: &Actor) {
    let created = member
        .request("", Some(json!({"title":"HITL RBAC"})), 200)
        .await;
    let sid = created["session_id"].as_str().unwrap();
    let messages = format!("/{sid}/messages");
    let pending = format!("/{sid}/approvals");
    let resolve = format!("{pending}/{CALL}");
    let turn = member.request(
        &messages,
        Some(json!({"message":"Attempt bash in Cloud"})),
        200,
    );
    let decisions = async {
        loop {
            let list = member.request(&pending, None, 200).await;
            if !list.as_array().unwrap().is_empty() {
                assert_eq!(list[0]["tool_name"], "bash");
                assert_eq!(list[0]["call_id"], CALL);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        viewer
            .request(&resolve, Some(json!({"decision":"approve_once"})), 403)
            .await;
        assert_eq!(
            member.request(&pending, None, 200).await[0]["call_id"],
            CALL
        );
        member
            .request(&resolve, Some(json!({"decision":"deny"})), 200)
            .await;
    };
    let (result, ()) = tokio::join!(turn, decisions);
    assert_eq!(result["reason"], "completed");
    assert_eq!(result["final_text"], "Command denied cleanly");
    assert_eq!(member.request(&pending, None, 200).await, json!([]));
    let events = member.request(&format!("/{sid}/events"), None, 200).await;
    let events = events.as_array().unwrap();
    let mut results = events.iter().filter(|event| {
        event["event_type"] == "tool_result" && event["payload"]["data"]["call_id"] == CALL
    });
    let tool = &results.next().unwrap()["payload"]["data"];
    assert_eq!(tool["is_error"], true);
    assert_eq!(tool["error"]["code"], "APPROVAL_DENIED");
    assert!(results.next().is_none());
    let end = events
        .iter()
        .rfind(|event| event["event_type"] == "turn_end")
        .unwrap();
    assert_eq!(end["payload"]["data"]["reason"], "completed");
}
