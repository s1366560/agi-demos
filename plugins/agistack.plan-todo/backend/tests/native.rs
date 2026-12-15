#![cfg(feature = "in-host")]

use agistack_agent_runtime_contracts::{tool_invoke_topic, TOPIC_AGENT_CMD_AUTHORIZE};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_plan_todo::{
    PersistedPlanState, PlanPersistencePort, PlanTodoFactory, TodoItem, TODO_READ_TOOL,
};
use agistack_runtime::{
    EventEnvelope, HostKernel, PluginFactory, PluginManifestV2, PluginRuntimeKind,
    PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;

struct Agent(&'static str);

#[async_trait]
impl ZeroPrivilegePlugin for Agent {
    fn manifest(&self) -> PluginManifestV2 {
        let mut manifest =
            PluginManifestV2::new(self.0, "Agent", "1.0.0", PluginRuntimeKind::NativeModule);
        manifest.provides.push("capability:agent-runtime".into());
        manifest
            .permissions
            .required
            .push(format!("event:handle:{TOPIC_AGENT_CMD_AUTHORIZE}"));
        manifest
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_handle(
            TOPIC_AGENT_CMD_AUTHORIZE,
            Arc::new(|event| {
                Box::pin(async move {
                    if event.payload["session_id"] == "unknown" {
                        return Ok(json!({}));
                    }
                    if event.payload["session_id"] == "valid" {
                        return Ok(json!({"session_id":"valid", "tenant_id":event.tenant_id}));
                    }
                    assert_eq!(
                        event.payload,
                        json!({"session_id":"private","create_if_missing":false})
                    );
                    assert_eq!(event.tenant_id, "other");
                    assert!(!event.caller_superadmin);
                    Err(RuntimeError::PermissionDenied {
                        plugin: "test.agent".into(),
                        capability: "session:tenant_isolation".into(),
                        reason: "denied".into(),
                    })
                })
            }),
        )
    }
}

struct BrokenStore;

impl PlanPersistencePort for BrokenStore {
    fn load_plan_states(&self) -> CoreResult<Vec<PersistedPlanState>> {
        Ok(vec![])
    }
    fn load_todos(&self) -> CoreResult<Vec<(String, Vec<TodoItem>)>> {
        Err(CoreError::Storage("unavailable".into()))
    }
    fn save_plan_state(&self, _: &PersistedPlanState) -> CoreResult<()> {
        unreachable!()
    }
    fn save_plan_state_for_tenant(&self, _: &PersistedPlanState, _: &str) -> CoreResult<bool> {
        unreachable!()
    }
    fn delete_plan_state(&self, _: &str) -> CoreResult<()> {
        unreachable!()
    }
    fn save_todos(&self, _: &str, _: &[TodoItem]) -> CoreResult<()> {
        unreachable!()
    }
    fn save_todos_for_tenant(&self, _: &str, _: &str, _: &[TodoItem]) -> CoreResult<bool> {
        unreachable!()
    }
    fn delete_todos(&self, _: &str) -> CoreResult<()> {
        unreachable!()
    }
}

#[tokio::test]
async fn partial_restore_cannot_publish_a_writable_memory_only_plugin() {
    let kernel = HostKernel::new("cloud");
    kernel
        .mount_plugin(Arc::new(Agent("agistack.agent-runtime")), None, None)
        .await
        .unwrap();
    let factory = PlanTodoFactory::new(Some(Arc::new(BrokenStore)));
    assert!(kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .is_err());
    assert!(!kernel
        .events()
        .has_handler(&tool_invoke_topic(TODO_READ_TOOL)));
    kernel.dispose().await;
}

#[tokio::test]
async fn memory_only_tools_still_require_the_agent_to_authorize_the_session() {
    let kernel = HostKernel::new("cloud");
    kernel
        .mount_plugin(Arc::new(Agent("agistack.agent-runtime")), None, None)
        .await
        .unwrap();
    kernel
        .mount_plugin(PlanTodoFactory::new(None).build(), None, None)
        .await
        .unwrap();
    for tool in ["todo_read", "todo_write", "submit_plan"] {
        let request = EventEnvelope::new(
            tool_invoke_topic(tool),
            "test",
            &PrincipalContext::anonymous("other"),
            json!({"session_id":"private"}),
        );
        assert!(matches!(
            kernel.events().request(request).await,
            Err(RuntimeError::PermissionDenied { .. })
        ));
    }
    kernel.dispose().await;
}

#[tokio::test]
async fn invalid_or_misdirected_approval_never_authorizes_a_tool() {
    for (provider, session) in [
        ("agistack.agent-runtime", "unknown"),
        ("test.agent", "valid"),
    ] {
        let kernel = HostKernel::new("cloud");
        kernel
            .mount_plugin(Arc::new(Agent(provider)), None, None)
            .await
            .unwrap();
        kernel
            .mount_plugin(PlanTodoFactory::new(None).build(), None, None)
            .await
            .unwrap();
        let request = EventEnvelope::new(
            tool_invoke_topic(TODO_READ_TOOL),
            "test",
            &PrincipalContext::anonymous("other"),
            json!({"session_id":session}),
        );
        assert!(
            kernel.events().request(request).await.is_err(),
            "{provider} {session}"
        );
        kernel.dispose().await;
    }
}
