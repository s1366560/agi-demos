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

struct SwitchableIdentity {
    live_role: RwLock<String>,
    live_auth_method: RwLock<String>,
}

#[test]
fn only_a_live_desktop_tunnel_can_share_receipts_without_delegating() {
    struct Desktop;
    impl ScopedIdentityPort for Desktop {
        fn principal_for(&self, tenant: &str, user: &str) -> Option<PrincipalContext> {
            let local = PrincipalContext::local_desktop();
            (tenant == local.tenant_id && user == local.user_id).then_some(local)
        }
    }
    futures::executor::block_on(async {
        for profile in ["desktop", "cloud"] {
            let kernel = HostKernel::new(profile);
            kernel.attach_journal_port(Arc::new(NoIo));
            kernel.attach_identity_port(Arc::new(Desktop));
            let runner = Arc::new(Runner(OnceLock::new()));
            kernel
                .mount_plugin(runner.clone(), None, None)
                .await
                .unwrap();
            let host = runner.0.get().unwrap();
            let owner = PrincipalContext::local_desktop();
            let mut actor = owner.clone();
            actor.permissions.clear();
            actor.role = "member".into();
            let bind = |p: &PrincipalContext| {
                let env = EventEnvelope::new(COMMAND, RUNNER, p, json!({}));
                host.journal(WRITE)?
                    .for_service(&env)?
                    .for_device_receipts()
            };
            assert!(bind(&owner).is_err());
            for method in ["schedule", "local_ipc", "event_bus"] {
                actor.auth_method = method.into();
                assert!(bind(&actor).is_err());
            }
            actor.auth_method = "device_tunnel".into();
            let mut other = actor.clone();
            other.user_id = "other".into();
            assert!(bind(&other).is_err());
            if profile == "cloud" {
                assert!(bind(&actor).is_err());
                continue;
            }
            let receipts = bind(&actor).unwrap();
            assert_eq!(receipts.plugin, host.journal(WRITE).unwrap().plugin);
            assert!(receipts.bound_principal().is_err());
            assert!(receipts.with_permission(WRITE).is_err());
            assert!(receipts.check(&actor.tenant_id, &other.user_id).is_err());
            let mut tool = actor.clone();
            tool.user_id = "session:test".into();
            tool.auth_method = "session_tool".into();
            let call = EventEnvelope::new(
                "tools.invoke.run",
                RUNNER,
                &tool,
                json!({"session_id":"test"}),
            );
            let scope = ScopePath::for_session(&actor.tenant_id, "test");
            assert_eq!(
                receipts
                    .tool_principal(&call, &scope, kernel.events())
                    .unwrap(),
                None
            );
            kernel.permissions().revoke_plugin_grants(RUNNER);
            assert!(receipts.check(&actor.tenant_id, &actor.user_id).is_err());
        }
    });
}

impl SwitchableIdentity {
    fn new(role: &str, auth_method: &str) -> Self {
        Self {
            live_role: RwLock::new(role.into()),
            live_auth_method: RwLock::new(auth_method.into()),
        }
    }

    fn set(&self, role: &str, auth_method: &str) {
        *self.live_role.write().unwrap() = role.into();
        *self.live_auth_method.write().unwrap() = auth_method.into();
    }
}

impl ScopedIdentityPort for SwitchableIdentity {
    fn principal_for(&self, tenant: &str, user: &str) -> Option<PrincipalContext> {
        if tenant != "acme" || user != "usr-1" {
            return None;
        }
        Some(PrincipalContext {
            tenant_id: tenant.into(),
            user_id: user.into(),
            email: "alice@acme.io".into(),
            role: self.live_role.read().unwrap().clone(),
            permissions: Default::default(),
            auth_method: self.live_auth_method.read().unwrap().clone(),
        })
    }
}

#[test]
fn verify_live_member_supports_device_token_and_superadmin_restricted_keys_fail_closed() {
    futures::executor::block_on(async {
        let kernel = HostKernel::new("cloud");
        kernel.attach_journal_port(Arc::new(NoIo));
        let identity = Arc::new(SwitchableIdentity::new("member", "jwt"));
        kernel.attach_identity_port(identity.clone());
        let runner = Arc::new(Runner(OnceLock::new()));
        kernel
            .mount_plugin(runner.clone(), None, None)
            .await
            .unwrap();
        let host = runner.0.get().unwrap().clone();
        let journal = host.journal(WRITE).unwrap();

        let make_principal = |role: &str, auth_method: &str| PrincipalContext {
            tenant_id: "acme".into(),
            user_id: "usr-1".into(),
            email: "alice@acme.io".into(),
            role: role.into(),
            permissions: Default::default(),
            auth_method: auth_method.into(),
        };

        // 1. device_token (role = "member") succeeds when live membership is member/admin/owner/superadmin.
        for live_role in ["member", "admin", "owner", "superadmin"] {
            identity.set(live_role, "jwt");
            let dev_p = make_principal("member", "device_token");
            assert!(
                host.verify_identity(&dev_p).is_ok(),
                "device_token(member) must pass when live role is {live_role}"
            );
            assert!(
                journal.for_principal(&dev_p).is_ok(),
                "journal.for_principal must bind device_token(member) when live role is {live_role}"
            );
        }

        // 2. event_bus (role = "member") succeeds when live membership is superadmin (cloud WS proxy turn).
        identity.set("superadmin", "jwt");
        let eb_member = make_principal("member", "event_bus");
        assert!(host.verify_identity(&eb_member).is_ok());
        assert!(journal.for_principal(&eb_member).is_ok());

        // 3. Demotion to viewer fails closed for both device_token and event_bus member principals.
        identity.set("viewer", "jwt");
        assert!(host
            .verify_identity(&make_principal("member", "device_token"))
            .is_err());
        assert!(host
            .verify_identity(&make_principal("member", "event_bus"))
            .is_err());

        // 4. Privilege escalation blocked: device_token claiming admin/owner/superadmin on live member.
        identity.set("member", "jwt");
        for elevated in ["admin", "owner", "superadmin"] {
            assert!(
                host.verify_identity(&make_principal(elevated, "device_token"))
                    .is_err(),
                "device_token claiming {elevated} must be rejected"
            );
        }

        // 5. Local IPC isolation preserved: device_token must never validate against local_ipc identity.
        identity.set("owner", "local_ipc");
        assert!(host
            .verify_identity(&make_principal("member", "device_token"))
            .is_err());

        // 6. device_tunnel remains unprivileged / rejected for journal identity verification.
        identity.set("member", "jwt");
        assert!(host
            .verify_identity(&make_principal("member", "device_tunnel"))
            .is_err());
    });
}
