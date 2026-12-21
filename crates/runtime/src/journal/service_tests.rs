use super::*;
use crate::{
    DeclaredPermission, EventEnvelope, PluginManifestV2, PluginRuntimeKind, ScopePath,
    ZeroPrivilegePlugin,
};
use serde_json::json;
use std::sync::OnceLock;

const RUNNER: &str = "demo.runner";
const WRITE: &str = "demo.runner:write";
const COMMAND: &str = "agent.command.send";
struct Runner(OnceLock<ScopedHostApi>);

#[async_trait]
impl ZeroPrivilegePlugin for Runner {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m =
            PluginManifestV2::new(RUNNER, "Runner", "1.0.0", PluginRuntimeKind::NativeModule);
        m.permissions.required = vec![
            JOURNAL_CAPABILITY.into(),
            format!("event:request:{COMMAND}"),
        ];
        m.permissions.declares.push(DeclaredPermission {
            id: WRITE.into(),
            description: "submit".into(),
            default_roles: vec!["member".into()],
        });
        m
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        assert!(self.0.set(host.clone()).is_ok());
        Ok(())
    }
}

// Binding an invocation must never read or write any journal.
struct NoIo;
#[async_trait]
impl ScopedJournalPort for NoIo {
    async fn load(&self, _: JournalScope) -> RuntimeResult<Option<(i64, String)>> {
        panic!()
    }
    async fn page(&self, _: JournalScope, _: JournalQuery) -> RuntimeResult<Vec<JournalEntry>> {
        panic!()
    }
    async fn due(&self, _: &str, _: i64, _: Option<DueKey>) -> RuntimeResult<Vec<DueKey>> {
        panic!()
    }
    async fn compare_and_append(&self, _: JournalScope, _: JournalBatch) -> RuntimeResult<bool> {
        panic!()
    }
}

#[test]
fn scheduled_tool_has_no_human_journal_and_rechecks_service_authority() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("test");
        kernel.attach_journal_port(Arc::new(NoIo));
        let runner = Arc::new(Runner(OnceLock::new()));
        kernel
            .mount_plugin(runner.clone(), None, None)
            .await
            .unwrap();
        let mut actor = PrincipalContext::anonymous("acme");
        actor.role = "member".into();
        actor.auth_method = "schedule".into();
        actor.user_id = "scheduler".into();
        let command = EventEnvelope::new(COMMAND, RUNNER, &actor, json!({}));
        let service = runner
            .0
            .get()
            .unwrap()
            .journal(WRITE)
            .unwrap()
            .for_service(&command)
            .unwrap();
        assert!(service.bound_principal().is_err());
        actor.auth_method = "session_tool".into();
        actor.user_id = "session:a".into();
        let call = EventEnvelope::new(
            "tools.invoke.run",
            RUNNER,
            &actor,
            json!({"session_id":"a"}),
        );
        let check = |tenant| {
            service.tool_principal(&call, &ScopePath::for_session(tenant, "a"), kernel.events())
        };
        assert_eq!(check("acme").unwrap(), None);
        assert!(check("other").is_err());
        kernel.permissions().revoke_plugin_grants(RUNNER);
        assert!(check("acme").is_err());
    });
}
