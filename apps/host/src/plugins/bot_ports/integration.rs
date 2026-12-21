//! Exercise the provider handlers through the actual zero-privilege kernel.
//! There is deliberately no Agent runtime mounted in this fixture.
mod acp;
use super::*;
use agistack_core::SandboxMode;
use agistack_runtime::{HostKernel, PluginRuntimeKind, ZeroPrivilegePlugin};
use async_trait::async_trait;
use serde_json::json;
use std::sync::{Arc, OnceLock};

use crate::adapters::{HostScopedSandboxAdapter, VaultScopedSecretAdapter};
use agistack_tools_workspace::WorkspaceToolsPlugin;

#[derive(Default)]
struct Caller(OnceLock<ScopedHostApi>);

#[async_trait]
impl ZeroPrivilegePlugin for Caller {
    fn manifest(&self) -> PluginManifestV2 {
        let mut manifest = PluginManifestV2::new(
            "agistack.bot",
            "Bot",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        // Exercise provider discovery before and after each independent mount.
        manifest.dependencies = agistack_bot::manifest().dependencies;
        for dep in &mut manifest.dependencies {
            dep.optional = true;
        }
        manifest.permissions.required = [
            "bot.acp.v1",
            "tools.catalog",
            "tools.pipeline",
            ROOT,
            WORKSPACE,
            REFERENCE,
            MCP,
            GENERATE,
        ]
        .iter()
        .map(|topic| format!("event:request:{topic}"))
        .collect();
        manifest
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.0.get_or_init(|| host.clone());
        Ok(())
    }
}

async fn fixture() -> (HostKernel, ScopedHostApi) {
    fixture_for_profile("bot-test").await
}

async fn fixture_for_profile(profile: &str) -> (HostKernel, ScopedHostApi) {
    let kernel = HostKernel::new(profile);
    let caller = Arc::new(Caller::default());
    kernel
        .mount_plugin(caller.clone(), None, None)
        .await
        .unwrap();
    (kernel, caller.0.get().unwrap().clone())
}

mod policy;

#[tokio::test]
async fn catalog_invoke_cancel_deny_and_unmount_without_agent() {
    let (kernel, host) = fixture().await;
    let owner = PrincipalContext::local_desktop();
    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let plugin = WorkspaceToolsPlugin::from_config(
        std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
        root.clone(),
        "local".into(),
        SandboxMode::WorkspaceWrite,
        false,
        30000,
        "alpine".into(),
    );
    let tools = plugin.test_tools();
    kernel
        .mount_plugin(Arc::new(plugin), None, None)
        .await
        .unwrap();
    let blocked = host
        .events_request_to(
            &owner,
            "agistack.tools-workspace",
            REFERENCE,
            json!({"url":"https://127.0.0.1/private"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        blocked.contains("Public HTTPS text import failed"),
        "{blocked}"
    );
    assert!(!blocked.contains("127.0.0.1"));
    let mut forged = owner.clone();
    forged.user_id = "different".into();
    let mismatch = host
        .events_request_to(
            &owner,
            "agistack.tools-workspace",
            REFERENCE,
            json!({"url":"https://127.0.0.1/private","principal":forged}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        mismatch.contains("Invalid Bot event source or principal"),
        "{mismatch}"
    );
    let wrong_source = EventEnvelope::new(
        REFERENCE,
        "other",
        &owner,
        json!({"url":"https://example.org"}),
    );
    assert!(kernel.events().request(wrong_source).await.is_err());
    std::fs::create_dir(root.join("nested")).unwrap();
    std::fs::create_dir(root.join("nested/child")).unwrap();
    assert_eq!(
        directories(&host, &owner, "").await.unwrap(),
        vec!["nested"]
    );
    assert_eq!(
        directories(&host, &owner, "nested").await.unwrap(),
        vec!["nested/child"]
    );
    assert!(directories(&host, &owner, "../").await.is_err());
    let data = catalog(&host, &owner).await.unwrap();
    assert_eq!(data["root"], json!(root));
    let entries = data["tools"].as_array().unwrap();
    assert_eq!(entries.len(), agistack_bot_protocol::WORKSPACE_TOOLS.len());
    let scan = policy::independent_listing(&kernel, &host, &owner, entries).await;
    let binding = &entries.iter().find(|t| t["name"] == "write").unwrap()["binding"];
    let mut req = json!({
        "tool":"write","workspace":".","binding":binding,
        "arguments":{"path":"saved","content":"bot"}
    });
    tools.set_workspace_root(root.parent().unwrap());
    req["cancelled"] = json!(true);
    assert_eq!(
        execute(&host, &owner, req.clone()).await.unwrap()["denied"],
        true
    );
    assert!(!root.join("saved").exists());
    req["cancelled"] = json!(false);
    tools.set_sandbox_mode(SandboxMode::ReadOnly);
    assert_eq!(
        execute(&host, &owner, req.clone()).await.unwrap()["denied"],
        true
    );
    assert!(!root.join("saved").exists());
    tools.set_sandbox_mode(SandboxMode::WorkspaceWrite);
    let mut proposal = req.clone();
    proposal["endpoint"] =
        json!({"target":"acp:unmounted","transport":"docker_stdio","workspace":"changes"});
    let rejected = execute(&host, &owner, proposal).await.unwrap();
    assert_eq!(rejected["denied"], true);
    assert!(rejected["presentation"].is_object());
    assert!(!root.join("saved").exists());
    let receipt = execute(&host, &owner, req.clone()).await.unwrap();
    assert!(receipt["presentation"].is_object());
    assert_eq!(std::fs::read_to_string(root.join("saved")).unwrap(), "bot");
    let read = &entries.iter().find(|t| t["name"] == "read").unwrap()["binding"];
    let proof = execute(
        &host,
        &owner,
        json!({
            "tool":"read","workspace":".","binding":read,"call_id":"call-1",
            "arguments":{"path":"saved","limit_lines":10}
        }),
    )
    .await
    .unwrap();
    assert_eq!(proof["read_receipt"]["call_id"], "call-1");
    assert_eq!(proof["read_receipt"]["delivered_lines"], 1);
    assert_eq!(proof["read_receipt"]["model_lines"], 0);
    assert_eq!(
        proof["read_receipt"]["version"],
        receipt["observation"]["version"]
    );
    assert!(!proof["output"].as_str().unwrap().contains("resolved"));
    let original = receipt["observation"].clone();
    assert!(original["version"].is_string());
    std::fs::write(root.join("saved"), "parallel change").unwrap();
    req["arguments"]["content"] = json!("after approval");
    assert_eq!(
        execute(&host, &owner, req.clone()).await.unwrap()["denied"],
        true
    );
    assert_eq!(
        std::fs::read_to_string(root.join("saved")).unwrap(),
        "parallel change"
    );
    req["observation"] = original;
    for (tool, args) in [
        ("write", req["arguments"].clone()),
        (
            "edit",
            json!({"path":"saved","old_text":"parallel","new_text":"race"}),
        ),
        (
            "patch",
            json!({"path":"saved","unified_diff":"@@ -1 +1 @@\n-parallel change\n+race\n"}),
        ),
    ] {
        let item = entries.iter().find(|t| t["name"] == tool).unwrap();
        let stale = json!({"tool":tool,"workspace":".","binding":item["binding"],"arguments":args,"observation":req["observation"]});
        let outcome = execute(&host, &owner, stale).await.unwrap();
        assert_eq!(outcome["denied"], true);
        assert_eq!(outcome["code"], "FS_STALE_VERSION", "{outcome}");
        assert!(outcome["presentation"].is_object());
        assert_eq!(
            std::fs::read_to_string(root.join("saved")).unwrap(),
            "parallel change"
        );
    }
    req["observation"] = Value::Null;
    std::fs::write(root.join("saved"), "bot").unwrap();
    let mut unauthorized = owner.clone();
    unauthorized.tenant_id = "another".into();
    assert_eq!(
        execute(&host, &unauthorized, req.clone()).await.unwrap()["denied"],
        true
    );
    let effects = agistack_runtime::EffectStack::new();
    kernel.events().intercept(
        "tools.pipeline",
        0,
        Arc::new(|mut env, _| {
            Box::pin(async move {
                assert_eq!(env.payload["mutating"], true);
                assert_eq!(env.payload["elevated"], false);
                env.payload["denied_reason"] = json!("restricted");
                Ok(env.payload)
            })
        }),
        &effects,
    );
    req["arguments"]["content"] = json!("denied");
    let blocked = execute(&host, &owner, req.clone()).await.unwrap();
    assert_eq!(blocked["denied"], true);
    assert_eq!(blocked["code"], "PLUGIN_POLICY_DENIED");
    assert_eq!(blocked["execution"], "not_started");
    assert_eq!(blocked["policy"], "deny");
    assert_eq!(std::fs::read_to_string(root.join("saved")).unwrap(), "bot");
    effects.dispose().await;
    policy::policy_challenge_checks(&kernel, &host, &owner, scan).await;
    kernel
        .unload_plugin("agistack.tools-workspace", false)
        .await
        .unwrap();
    assert_eq!(execute(&host, &owner, req).await.unwrap()["denied"], true);
    kernel.dispose().await;
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn mounted_llm_routes_structured_calls_without_rebinding() {
    use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
    use agistack_core::agent::session::{DerivedModelMessage, EpochHeader, ToolCallSpec};
    use agistack_core::ports::CoreResult;
    use agistack_llm::ModelsDevRegistry;
    use agistack_llm_router::{LlmRouterPlugin, LLM_PLUGIN_ID};
    use agistack_llm_router_contracts::BoundModelHandle;

    struct StructuredModel;
    #[async_trait]
    impl SurfaceModelPort for StructuredModel {
        async fn generate_step(
            &self,
            header: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            assert_eq!(header.tool_names, ["bot_decide"]);
            assert_eq!(messages.len(), 2);
            Ok(ModelStepOutput {
                tool_calls: vec![ToolCallSpec {
                    call_id: "id".into(),
                    name: "bot_decide".into(),
                    raw_arguments: r#"{"action":"answer"}"#.into(),
                }],
                ..Default::default()
            })
        }
    }
    let (kernel, host) = fixture().await;
    let owner = PrincipalContext::local_desktop();
    struct TestRouter(LlmRouterPlugin);
    #[async_trait]
    impl ZeroPrivilegePlugin for TestRouter {
        fn manifest(&self) -> PluginManifestV2 {
            self.0.manifest()
        }
        async fn activate(&self, h: &ScopedHostApi) -> RuntimeResult<()> {
            self.0.activate(h).await?;
            h.model_bind(
                "test",
                "decision",
                true,
                None,
                Arc::new(BoundModelHandle(Arc::new(StructuredModel))),
            )
        }
    }
    let router = TestRouter(LlmRouterPlugin::new(
        Arc::new(ModelsDevRegistry::new(None, None)),
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    ));
    kernel
        .mount_plugin(
            Arc::new(router),
            Some(json!({"auto_sync_catalog":false})),
            None,
        )
        .await
        .unwrap();
    let mut body = json!({
        "system":"Use the tool","prompt":"Test",
        "tool":{"name":"bot_decide","parameters":{"type":"object","required":["action"]}}
    });
    let output = host
        .events_request_to(&owner, LLM_PLUGIN_ID, GENERATE, body.clone())
        .await
        .unwrap();
    assert_eq!(output["arguments"]["action"], "answer");
    body["provider"] = json!("local");
    assert!(host
        .events_request_to(&owner, LLM_PLUGIN_ID, GENERATE, body)
        .await
        .is_err());
    assert_eq!(kernel.active_model_metadata().unwrap().model, "decision");
    kernel.permissions().revoke_plugin_grants(LLM_PLUGIN_ID);
    let revoked = host
        .events_request_to(&owner, LLM_PLUGIN_ID, GENERATE, json!({}))
        .await;
    assert!(matches!(
        revoked,
        Err(RuntimeError::PermissionDenied { .. })
    ));
    kernel.dispose().await;
}

#[tokio::test]
async fn existing_explicit_grants_preserve_workspace_without_bot_access() {
    let (kernel, host) = fixture().await;
    let root = std::env::current_dir().unwrap().canonicalize().unwrap();
    let plugin = WorkspaceToolsPlugin::from_config(
        std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
        root,
        "local".into(),
        SandboxMode::WorkspaceWrite,
        false,
        30000,
        "alpine".into(),
    );
    let mut previous = plugin.manifest().permissions.required;
    previous.retain(|g| !g.contains("bot"));
    kernel
        .mount_plugin(Arc::new(plugin), None, Some(previous))
        .await
        .unwrap();
    assert!(kernel.events().has_handler("tools.invoke.read"));
    assert!(!kernel.events().has_handler(ROOT));
    let data = catalog(&host, &PrincipalContext::local_desktop())
        .await
        .unwrap();
    assert_eq!(data["tools"], json!([]));
    kernel.dispose().await;
}

// This test executable doubles as an isolated subprocess, so the JSON-RPC
// smoke test does not require a separately installed interpreter or MCP CLI.
#[test]
fn stdio_fixture() {
    if std::env::var_os("AGISTACK_STDIO_TEST").is_none() {
        return;
    }
    use std::io::BufRead;
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let request: Value = serde_json::from_str(&line).unwrap();
        let Some(id) = request.get("id") else {
            continue;
        };
        let result = match request["method"].as_str().unwrap() {
            "initialize" => json!({"capabilities":{"tools":{}}}),
            "tools/list" => {
                json!({"tools":[{"name":"answer","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}]})
            }
            "tools/call" => json!({"content":[{"type":"text","text":"Hello from MCP"}]}),
            _ => panic!("unexpected method"),
        };
        println!("\n{}", json!({"id":id,"jsonrpc":"2.0","result":result}));
    }
}

#[tokio::test]
async fn stdio_grants_are_pinned_and_revoked_on_unmount() {
    use agistack_mcp_plugin::{McpClientPlugin, MCP_PLUGIN_ID};
    let (kernel, host) = fixture().await;
    let owner = PrincipalContext::local_desktop();
    let dir = tempfile::tempdir().unwrap();
    let vault =
        Arc::new(agistack_vault_auth::ApplicationCredentialVault::open(dir.path()).unwrap());
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(vault)));
    let path = dir.path().join("mcp_servers.json");
    let config = json!([{
        "name":"fixture",
        "transport":{
            "transport":"stdio",
            "command":std::env::current_exe().unwrap(),
            "args":["--exact","plugins::bot_ports::integration::stdio_fixture","--nocapture"],
            "env":{"AGISTACK_STDIO_TEST":"1"}
        },
        "call_timeout_ms":5000
    }]);
    std::fs::write(&path, config.to_string()).unwrap();
    kernel
        .mount_plugin(Arc::new(McpClientPlugin::new(path.clone())), None, None)
        .await
        .unwrap();
    let data = catalog(&host, &owner).await.unwrap();
    let item = &data["tools"][0];
    assert_eq!(item["name"], "mcp__fixture__answer");
    assert_eq!(item["risk"]["read_only"], true);
    let mut request = json!({"tool":item["name"],"arguments":{},"binding":"stale"});
    assert_eq!(
        execute(&host, &owner, request.clone()).await.unwrap()["denied"],
        true
    );
    request["binding"] = item["binding"].clone();
    let reply = execute(&host, &owner, request.clone()).await.unwrap();
    assert!(reply["output"].as_str().unwrap().contains("Hello from MCP"));
    let mut other = owner.clone();
    other.tenant_id = "other".into();
    assert!(catalog(&host, &other).await.unwrap()["tools"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        execute(&host, &other, request.clone()).await.unwrap()["denied"],
        true
    );
    kernel.unload_plugin(MCP_PLUGIN_ID, false).await.unwrap();
    assert_eq!(
        execute(&host, &owner, request).await.unwrap()["denied"],
        true
    );
    kernel
        .mount_plugin(Arc::new(McpClientPlugin::new(path.clone())), None, None)
        .await
        .unwrap();
    let restored = catalog(&host, &owner).await.unwrap();
    assert_eq!(restored["tools"][0], *item);
    kernel.dispose().await;
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn terminal_unavailable_preserves_bindings_and_never_launches() {
    let (kernel, host) = fixture().await;
    let owner = PrincipalContext::local_desktop();
    let root = tempfile::tempdir().unwrap();
    let plugin = WorkspaceToolsPlugin::from_config(
        std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
        root.path().canonicalize().unwrap(),
        "local".into(),
        SandboxMode::WorkspaceWrite,
        false,
        30000,
        "missing:latest".into(),
    );
    kernel
        .mount_plugin(Arc::new(plugin), None, None)
        .await
        .unwrap();
    let data = catalog(&host, &owner).await.unwrap();
    let tools = data["tools"].as_array().unwrap();
    let shell = tools.iter().find(|t| t["name"] == "bash").unwrap();
    assert!(shell["binding"].is_string());
    assert!(tools.iter().any(|t| t["name"] == "read"));
    let live = checked_catalog(&host, &owner, ".", true).await.unwrap();
    let terminal = live["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "bash")
        .unwrap();
    assert_eq!(terminal["binding"], shell["binding"]);
    assert_eq!(terminal["available"], false);
    let result = execute(
        &host,
        &owner,
        json!({"tool":"bash","workspace":".",
        "binding":shell["binding"],"arguments":{"command":"echo test"}}),
    )
    .await
    .unwrap();
    assert_eq!(result["denied"], true);
    assert_eq!(result["code"], "SANDBOX_UNAVAILABLE");
    assert_eq!(result["execution"], "not_started");
    let changed = execute(
        &host,
        &owner,
        json!({"tool":"bash","workspace":".",
        "binding":"changed","arguments":{"command":"echo test"}}),
    )
    .await
    .unwrap();
    assert_eq!(changed["code"], "BOT_GRANT");
    assert_eq!(changed["execution"], "not_started");
    assert_eq!(changed["policy"], "deny");
    kernel.dispose().await;
}

#[tokio::test]
#[ignore = "requires a local Docker engine and AGISTACK_TEST_DOCKER_IMAGE"]
async fn terminal_uses_docker_even_when_global_backend_is_local() {
    let image = std::env::var("AGISTACK_TEST_DOCKER_IMAGE").unwrap();
    let (kernel, host) = fixture().await;
    let owner = PrincipalContext::local_desktop();
    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    kernel.attach_sandbox_port(Arc::new(HostScopedSandboxAdapter::new(root.clone())));
    let plugin = WorkspaceToolsPlugin::from_config(
        std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
        root.clone(),
        "local".into(),
        SandboxMode::WorkspaceWrite,
        false,
        30000,
        image,
    );
    kernel
        .mount_plugin(Arc::new(plugin), None, None)
        .await
        .unwrap();
    let data = catalog(&host, &owner).await.unwrap();
    let binding = &data["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "bash")
        .unwrap()["binding"];
    let mut req = json!({"tool":"bash","workspace":".","binding":binding,
        "arguments":{"command":"test ! -e /sys/class/net/eth0 && pwd && echo ok > result"}});
    let executed = execute(&host, &owner, req.clone()).await.unwrap();
    let status: Value = serde_json::from_str(executed["output"].as_str().unwrap()).unwrap();
    assert_eq!(status["exit_code"], 0);
    assert_eq!(status["stdout"], "/workspace\n");
    assert_eq!(
        std::fs::read_to_string(root.join("result")).unwrap(),
        "ok\n"
    );
    req["arguments"]["command"] = json!("sleep 3; echo unexpected > after");
    req["timeout_ms"] = json!(900);
    let _ = execute(&host, &owner, req).await;
    tokio::time::sleep(std::time::Duration::from_millis(3600)).await;
    assert!(!root.join("after").exists());
    kernel.dispose().await;
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn member_access_requires_a_matching_bot_workspace_grant() {
    // Isolate the environment configuration from other tests in this process.
    const CHILD: &str = "AGISTACK_TEST_BOT_MEMBER";
    if std::env::var_os(CHILD).is_none() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("allowed"), "scoped").unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact","plugins::bot_ports::integration::member_access_requires_a_matching_bot_workspace_grant"])
            .env(CHILD,&root)
            .env("AGISTACK_BOT_WORKSPACES",json!([{"tenant_id":"project","user_id":"alice","root":root}]).to_string())
            .output().unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        return;
    }
    let root = std::env::var(CHILD).unwrap();
    let (kernel, host) = fixture().await;
    let startup = std::env::current_dir().unwrap().canonicalize().unwrap();
    let plugin = WorkspaceToolsPlugin::from_config(
        std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
        startup.clone(),
        "local".into(),
        SandboxMode::WorkspaceWrite,
        false,
        30000,
        "alpine".into(),
    );
    let tools = plugin.test_tools();
    kernel
        .mount_plugin(Arc::new(plugin), None, None)
        .await
        .unwrap();
    let mut member = PrincipalContext {
        tenant_id: "project".into(),
        user_id: "alice".into(),
        auth_method: "jwt".into(),
        role: "member".into(),
        email: String::new(),
        permissions: Default::default(),
    };
    let data = catalog(&host, &member).await.unwrap();
    assert_eq!(data["root"], root);
    let read = data["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "read")
        .unwrap();
    let request = json!({"tool":"read","workspace":".","binding":read["binding"],"arguments":{"path":"allowed"}});
    let output = execute(&host, &member, request.clone()).await.unwrap();
    assert!(output["output"].as_str().unwrap().contains("scoped"));
    assert_eq!(tools.workspace_root(), startup);
    let forged = EventEnvelope::new(WORKSPACE, "agistack.agent-runtime", &member, json!({}));
    assert!(kernel.events().request(forged).await.is_err());
    for (tenant, user) in [
        ("project", "bob"),
        ("another", "alice"),
        ("default", "alice"),
    ] {
        member.tenant_id = tenant.into();
        member.user_id = user.into();
        assert_eq!(catalog(&host, &member).await.unwrap()["root"], "");
        assert_eq!(
            execute(&host, &member, request.clone()).await.unwrap()["denied"],
            true
        );
    }
    kernel.dispose().await;
}

#[tokio::test]
async fn cloud_tenant_roles_do_not_inherit_startup_directory_or_mcp() {
    let (kernel, host) = fixture_for_profile("cloud").await;
    let root = tempfile::tempdir().unwrap();
    let plugin = WorkspaceToolsPlugin::from_config(
        std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
        root.path().canonicalize().unwrap(),
        "docker".into(),
        SandboxMode::WorkspaceWrite,
        false,
        30000,
        "alpine".into(),
    );
    kernel
        .mount_plugin(Arc::new(plugin), None, None)
        .await
        .unwrap();
    let mut tenant_user = PrincipalContext::local_desktop();
    let external = root.path().canonicalize().unwrap();
    let path = external.to_str().unwrap();
    assert!(system_folder(&host, &tenant_user, path, true)
        .await
        .is_err());
    assert_eq!(
        catalog_for(&host, &tenant_user, path).await.unwrap()["root"],
        ""
    );
    tenant_user.auth_method = "jwt".into();
    tenant_user.user_id = uuid::Uuid::new_v4().to_string();
    for role in ["owner", "admin", "member"] {
        tenant_user.role = role.to_string();
        let view = catalog(&host, &tenant_user).await.unwrap();
        assert_eq!(view["root"], "");
        assert_eq!(view["tools"], json!([]));
        assert!(directories(&host, &tenant_user, ".").await.is_err());
        assert!(!mcp_enabled(&host, &tenant_user));
    }
    kernel.dispose().await;
}

#[tokio::test]
async fn desktop_can_bind_an_independent_folder_without_moving_agent_roots() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let startup = base.join("agent");
    let selected = base.join("Bot 项目 + 1");
    std::fs::create_dir(&startup).unwrap();
    std::fs::create_dir(&selected).unwrap();
    std::fs::write(selected.join("result"), "independent").unwrap();
    let (kernel, host) = fixture_for_profile("desktop").await;
    let owner = PrincipalContext::local_desktop();
    let plugin = WorkspaceToolsPlugin::from_config(
        std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
        startup.clone(),
        "local".into(),
        SandboxMode::WorkspaceWrite,
        false,
        30000,
        "alpine".into(),
    );
    let tools = plugin.test_tools();
    kernel
        .mount_plugin(Arc::new(plugin), None, None)
        .await
        .unwrap();
    let path = selected.to_str().unwrap();
    let chosen = system_folder(&host, &owner, path, true).await.unwrap();
    assert_eq!(chosen.path, path);
    assert!(chosen.directories.is_empty());
    let siblings = system_folder(&host, &owner, chosen.parent.as_deref().unwrap(), false)
        .await
        .unwrap();
    assert!(siblings.directories.contains(&chosen.path));
    let data = catalog_for(&host, &owner, path).await.unwrap();
    assert_eq!(data["root"], json!(selected));
    assert_eq!(
        catalog(&host, &owner).await.unwrap()["system_folders"],
        true
    );
    let read = data["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "read")
        .unwrap();
    let request = json!({"tool":"read","workspace":path,"binding":read["binding"],"arguments":{"path":"result"}});
    let output = execute(&host, &owner, request.clone()).await.unwrap();
    assert!(output["output"].as_str().unwrap().contains("independent"));
    assert_eq!(tools.workspace_root(), startup);
    assert!(directories(&host, &owner, path).await.is_err());
    let snapshot = host
        .events_request_to(
            &owner,
            "agistack.tools-workspace",
            ROOT,
            json!({"workspace":path,"snapshot":true}),
        )
        .await
        .unwrap();
    assert_eq!(snapshot["files"][0]["path"], "result");
    let mut remote = owner.clone();
    remote.auth_method = "jwt".into();
    assert_eq!(catalog_for(&host, &remote, path).await.unwrap()["root"], "");
    assert!(system_folder(&host, &remote, path, true).await.is_err());
    assert_eq!(
        execute(&host, &remote, request).await.unwrap()["denied"],
        true
    );
    // The startup root becoming unavailable cannot retarget or break the selected folder.
    std::fs::remove_dir(&startup).unwrap();
    assert_eq!(
        catalog(&host, &owner).await.unwrap()["system_folders"],
        true
    );
    assert_eq!(
        catalog_for(&host, &owner, path).await.unwrap()["root"],
        json!(selected)
    );
    #[cfg(unix)]
    {
        std::fs::rename(&selected, &startup).unwrap();
        std::os::unix::fs::symlink(&startup, &selected).unwrap();
        assert_eq!(catalog_for(&host, &owner, path).await.unwrap()["root"], "");
    }
    kernel.dispose().await;
}

#[path = "inventory_acceptance.rs"]
mod inventory_acceptance;
