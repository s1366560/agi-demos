use super::{boot_packaged_profile, call_plugin_json, HostProfile};
use agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID;
use agistack_runtime::{
    scoped_api::service::GuestServiceGate, PluginManifestV2, PrincipalContext, RuntimeResult,
    ScopedHostApi, ZeroPrivilegePlugin,
};
use serde_json::json;
use std::sync::Arc;

struct LocalAgent(PluginManifestV2);

const DISPATCH: &str = "event:request:agent.execution.dispatch";
const CONTROL: &str = "event:request:agent.execution.control";

pub(super) fn local_agent_manifest() -> PluginManifestV2 {
    let mut agent = agistack_agent_runtime::manifest();
    agent.routes.retain(|r| r.path != "/operations/{id}/resume");
    agent
        .permissions
        .required
        .retain(|c| c != "route:register:/operations/{id}/resume");
    agent.version = "0.2.5".into();
    agent.runtime.parallel = false;
    agent
        .permissions
        .required
        .retain(|cap| cap != DISPATCH && cap != CONTROL);
    agent
}

#[async_trait::async_trait]
impl GuestServiceGate for LocalAgent {
    async fn select(&self, _: PrincipalContext, op: &str) -> RuntimeResult<String> {
        assert!(self.0.permissions.required.iter().any(|cap| cap == op));
        Ok("agent-runtime".into())
    }
}

#[async_trait::async_trait]
impl ZeroPrivilegePlugin for LocalAgent {
    fn manifest(&self) -> PluginManifestV2 {
        self.0.clone()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.activate_guest_service(Arc::new(Self(self.manifest())))
            .await
    }
}

#[tokio::test]
async fn desktop_upgrade_keeps_local_chat_without_granting_execution_routing() {
    let temp = tempfile::tempdir().unwrap();
    let manager = boot_packaged_profile(HostProfile::Desktop, temp.path()).await;
    let kernel = manager.kernel();
    let mut agent = agistack_agent_runtime::manifest();
    agent.version = "0.2.5".into();
    agent.permissions.required.retain(|cap| cap != DISPATCH);
    assert!(kernel.preflight_guest_service(&agent).is_err());
    let mut agent = local_agent_manifest();
    kernel.preflight_guest_service(&agent).unwrap();
    let mut previous = agistack_agent_runtime::manifest();
    let current = previous.clone();
    previous.version = "0.2.6".into();
    previous.runtime.parallel = false;
    previous
        .routes
        .retain(|r| r.path != "/operations/{id}/resume");
    previous
        .permissions
        .required
        .retain(|c| c != "route:register:/operations/{id}/resume");
    assert_eq!(previous.permissions, current.permissions);
    assert_eq!(previous.routes, current.routes);
    kernel.preflight_guest_service(&previous).unwrap();
    previous.runtime.parallel = true;
    for version in ["0.3.0", "0.3.1", "0.3.2", "0.3.3", "0.3.4", "0.3.5"] {
        previous.version = version.into();
        kernel.preflight_guest_service(&previous).unwrap();
    }
    previous.permissions.required.push("sandbox:exec".into());
    assert!(kernel.preflight_guest_service(&previous).is_err());
    let mut invalid = agent.clone();
    invalid.runtime.parallel = true;
    assert!(kernel.preflight_guest_service(&invalid).is_err());
    invalid = agent.clone();
    invalid.routes[0].permission = None;
    assert!(kernel.preflight_guest_service(&invalid).is_err());
    invalid = agent.clone();
    invalid.permissions.required.push("sandbox:exec".into());
    assert!(kernel.preflight_guest_service(&invalid).is_err());
    invalid = agent.clone();
    invalid.version = "0.2.6".into();
    assert!(kernel.preflight_guest_service(&invalid).is_err());

    agent.version = "0.2.4-local.1".into();
    let _fiber = kernel
        .mount_plugin(Arc::new(LocalAgent(agent)), None, None)
        .await
        .unwrap();
    for cap in [DISPATCH, CONTROL] {
        assert!(kernel
            .permissions()
            .check_plugin_capability(AGENT_RUNTIME_PLUGIN_ID, "default", cap)
            .is_err());
    }
    let (status, session) = call_plugin_json(
        kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200);
    let sid = session["session_id"].as_str().unwrap();
    for (action, body) in [
        ("messages", json!({"message":"hello"})),
        ("cancel", json!({})),
    ] {
        let (status, _) = call_plugin_json(
            kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            &format!("/sessions/{sid}/{action}"),
            Some(body),
        )
        .await;
        assert_eq!(status, 200, "{action}");
    }
    kernel.dispose().await;
}

#[tokio::test]
async fn desktop_upgrade_accepts_only_the_original_polling_bot_contracts() {
    let temp = tempfile::tempdir().unwrap();
    let manager = boot_packaged_profile(HostProfile::Desktop, temp.path()).await;
    let kernel = manager.kernel();
    let v0_4_0_routes = [
        "/bootstrap",
        "/sections",
        "/privacy/release",
        "/rooms/stop",
        "/rooms/todos",
        "/rooms/tasks",
        "/rooms/goal",
        "/memories/journal",
        "/memories/undo",
        "/search",
        "/side",
        "/side/{id}",
        "/usage",
        "/bots/batch-model",
    ];
    let mut bot_v0_3 = agistack_bot::manifest();
    bot_v0_3
        .routes
        .retain(|route| !v0_4_0_routes.contains(&route.path.as_str()));
    bot_v0_3.permissions.required.retain(|cap| {
        cap.strip_prefix("route:register:")
            .is_none_or(|path| !v0_4_0_routes.contains(&path))
    });
    for version in [
        "0.3.0", "0.3.1", "0.3.2", "0.3.3", "0.3.4", "0.3.5", "0.3.6", "0.3.7",
    ] {
        bot_v0_3.version = version.into();
        kernel.preflight_guest_service(&bot_v0_3).unwrap();
        let mut invalid = bot_v0_3.clone();
        invalid.permissions.required.push("sandbox:exec".into());
        assert!(kernel.preflight_guest_service(&invalid).is_err());
    }
    let mut mutated_0_3_7 = bot_v0_3.clone();
    mutated_0_3_7.version = "0.3.7".into();
    let bootstrap_route = agistack_bot::manifest()
        .routes
        .into_iter()
        .find(|route| route.path == "/bootstrap")
        .unwrap();
    mutated_0_3_7.routes.push(bootstrap_route);
    mutated_0_3_7
        .permissions
        .required
        .push("route:register:/bootstrap".into());
    assert!(kernel.preflight_guest_service(&mutated_0_3_7).is_err());
    for unknown in ["0.3.8", "0.3.9"] {
        bot_v0_3.version = unknown.into();
        assert!(kernel.preflight_guest_service(&bot_v0_3).is_err());
    }

    // 0.2.4 is the signed non-parallel V2 release: same 29 routes and V2 events as 0.3.x, parallel = false.
    let mut bot_v0_2_4 = bot_v0_3.clone();
    bot_v0_2_4.version = "0.2.4".into();
    bot_v0_2_4.runtime.parallel = false;
    kernel.preflight_guest_service(&bot_v0_2_4).unwrap();
    let mut invalid_v0_2_4 = bot_v0_2_4.clone();
    invalid_v0_2_4.runtime.parallel = true;
    assert!(kernel.preflight_guest_service(&invalid_v0_2_4).is_err());
    invalid_v0_2_4 = bot_v0_2_4.clone();
    invalid_v0_2_4
        .permissions
        .required
        .push("sandbox:exec".into());
    assert!(kernel.preflight_guest_service(&invalid_v0_2_4).is_err());
    bot_v0_2_4.version = "0.2.5".into();
    assert!(kernel.preflight_guest_service(&bot_v0_2_4).is_err());

    let mut bot = bot_v0_3;
    bot.routes.retain(|route| route.path != "/stream");
    bot.events
        .publishes
        .retain(|event| event.topic == "bot.v1.changed");
    bot.events
        .subscribes
        .retain(|event| event.topic == "host.plugin.activated");
    let mut agent = agistack_bot_agent_bridge::manifest();
    agent
        .permissions
        .required
        .retain(|cap| cap != "storage:journal:self");
    agent.events.publishes.clear();
    let mut acp = agistack_bot_acp::manifest();
    acp.events.publishes.clear();

    // The old Agent bridge used KV only. The ACP bridge already required a journal.
    for (mut package, last_patch) in [(bot, 3), (agent, 2), (acp, 2)] {
        package.runtime.parallel = false;
        package
            .permissions
            .required
            .retain(|cap| !cap.contains("bot.v2.") && cap != "route:register:/stream");
        for patch in 1..=last_patch {
            package.version = format!("0.2.{patch}");
            kernel.preflight_guest_service(&package).unwrap();
            let mut invalid = package.clone();
            invalid.runtime.parallel = true;
            assert!(kernel.preflight_guest_service(&invalid).is_err());
            invalid = package.clone();
            invalid.permissions.required.push("sandbox:exec".into());
            assert!(kernel.preflight_guest_service(&invalid).is_err());
        }
        for patch in [0, last_patch + 1] {
            package.version = format!("0.2.{patch}");
            assert!(kernel.preflight_guest_service(&package).is_err());
        }
    }
    kernel.dispose().await;
}

#[tokio::test]
async fn desktop_upgrade_accepts_only_the_old_empty_workspace_schema() {
    let temp = tempfile::tempdir().unwrap();
    let manager = boot_packaged_profile(HostProfile::Desktop, temp.path()).await;
    let kernel = manager.kernel();
    let mut workspace = agistack_dev_workspace::build_manifest();
    workspace.version = "0.2.3-local.1".into();
    workspace.settings.schema = Some(json!({"type":"object","properties":{}}));
    assert!(kernel.preflight_guest_service(&workspace).is_err());
    workspace.runtime.parallel = false;
    kernel.preflight_guest_service(&workspace).unwrap();
    workspace.settings.schema =
        Some(json!({"type":"object","properties":{"path":{"type":"string"}}}));
    assert!(kernel.preflight_guest_service(&workspace).is_err());
    kernel.dispose().await;
}

#[tokio::test]
async fn pre_journal_workflow_and_orchestration_contracts_do_not_gain_new_grants() {
    let temp = tempfile::tempdir().unwrap();
    let manager = boot_packaged_profile(HostProfile::Desktop, temp.path()).await;
    let kernel = manager.kernel();
    for mut manifest in [
        agistack_workflows_plugin::manifest(),
        agistack_orchestration_plugin::manifest(),
    ] {
        // Removing a capability is compatible only with the exact old contract.
        manifest
            .permissions
            .required
            .retain(|cap| cap != "storage:journal:self");
        assert!(kernel.preflight_guest_service(&manifest).is_err());
        manifest.version = "0.3.1".into();
        kernel.preflight_guest_service(&manifest).unwrap();
        manifest.version = "0.3.0".into();
        kernel.preflight_guest_service(&manifest).unwrap();
        manifest.permissions.required.push("sandbox:exec".into());
        assert!(kernel.preflight_guest_service(&manifest).is_err());
    }
}

#[tokio::test]
async fn pre_journal_edge_keeps_its_original_capabilities_only() {
    let temp = tempfile::tempdir().unwrap();
    let manager = boot_packaged_profile(HostProfile::Desktop, temp.path()).await;
    let kernel = manager.kernel();
    let mut old: PluginManifestV2 = toml::from_str(include_str!(
        "../../../../../plugins/agistack.cloud-edge/agistack-plugin.toml"
    ))
    .unwrap();
    assert!(old
        .permissions
        .required
        .iter()
        .any(|p| p == "storage:journal:self"));
    old.permissions
        .required
        .retain(|p| p != "storage:journal:self");
    assert!(kernel.preflight_guest_service(&old).is_err());
    for version in ["0.2.0", "0.2.1"] {
        let mut previous = old.clone();
        previous.version = version.into();
        kernel.preflight_guest_service(&previous).unwrap();
        previous.permissions.required.push("sandbox:exec".into());
        assert!(kernel.preflight_guest_service(&previous).is_err());
    }
}
