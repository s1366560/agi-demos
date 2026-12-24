//! M1B Iteration 2 regression tests for `SessionSandboxManager` & `EphemeralSandboxGuard`:
//! - Defect 4: mid-session dual failure combined error & zero-cooldown direct fallback
//! - Defect 5: cancelling mid-`EphemeralSandboxGuard::destroy_now().await` still triggers `Drop` cleanup

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::{
    SandboxExecRequest, SandboxExecResult, SandboxFsOp, SandboxFsRequest, SandboxFsResult,
};
use async_trait::async_trait;
use tokio::sync::Notify;

use super::*;
use crate::provider::{
    CloudSandboxProvider, ProviderHealth, SandboxCreateSpec, SandboxInstance,
    SandboxProviderCapabilities, SandboxProviderError, SandboxProviderRegistry,
    SandboxProviderResult, SandboxState,
};

struct ScriptedProvider {
    id: String,
    create_calls: AtomicUsize,
    destroy_calls: AtomicUsize,
    fail_create: AtomicBool,
    fail_exec_transport: AtomicBool,
    fail_fs_transport: AtomicBool,
    slow_destroy_gate: Option<(Arc<Notify>, Duration)>,
}

impl ScriptedProvider {
    fn new(id: &str) -> Self {
        Self {
            id: id.into(),
            create_calls: AtomicUsize::new(0),
            destroy_calls: AtomicUsize::new(0),
            fail_create: AtomicBool::new(false),
            fail_exec_transport: AtomicBool::new(false),
            fail_fs_transport: AtomicBool::new(false),
            slow_destroy_gate: None,
        }
    }
}

#[async_trait]
impl CloudSandboxProvider for ScriptedProvider {
    fn provider_id(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.id
    }
    fn capabilities(&self) -> SandboxProviderCapabilities {
        SandboxProviderCapabilities {
            supports_remote_fs: true,
            supports_persistent_session: true,
            ..Default::default()
        }
    }
    async fn health_check(&self) -> SandboxProviderResult<ProviderHealth> {
        Ok(ProviderHealth {
            provider_id: self.id.clone(),
            healthy: true,
            latency_ms: 1,
            message: "ok".into(),
        })
    }
    async fn create_sandbox(
        &self,
        spec: SandboxCreateSpec,
    ) -> SandboxProviderResult<SandboxInstance> {
        let n = self.create_calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail_create.load(Ordering::SeqCst) {
            return Err(SandboxProviderError::Unavailable(
                self.id.clone(),
                format!("{}-create-unavail", self.id),
            ));
        }
        Ok(SandboxInstance {
            sandbox_id: format!("{}-sbx-{n}", self.id),
            provider_id: self.id.clone(),
            tenant_id: spec.tenant_id,
            session_id: spec.session_id,
            template_id: spec.template_id.unwrap_or_else(|| "default".into()),
            state: SandboxState::Running,
            workdir: "/workspace".into(),
            access_token: None,
            endpoint: None,
            created_at_ms: 1,
            last_used_at_ms: 1,
            volume_mounts: Vec::new(),
            backend: None,
            pause_snapshot_id: None,
            pause_remote_status: None,
            metadata: std::collections::BTreeMap::new(),
        })
    }
    async fn get_sandbox(
        &self,
        sandbox_id: &str,
    ) -> SandboxProviderResult<Option<SandboxInstance>> {
        Ok(Some(SandboxInstance {
            sandbox_id: sandbox_id.into(),
            provider_id: self.id.clone(),
            tenant_id: "t1".into(),
            session_id: "s1".into(),
            template_id: "default".into(),
            state: SandboxState::Running,
            workdir: "/workspace".into(),
            access_token: None,
            endpoint: None,
            created_at_ms: 1,
            last_used_at_ms: 1,
            volume_mounts: Vec::new(),
            backend: None,
            pause_snapshot_id: None,
            pause_remote_status: None,
            metadata: std::collections::BTreeMap::new(),
        }))
    }
    async fn destroy_sandbox(&self, _sandbox_id: &str) -> SandboxProviderResult<()> {
        if let Some((notify, delay)) = &self.slow_destroy_gate {
            notify.notify_waiters();
            tokio::time::sleep(*delay).await;
        }
        self.destroy_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn list_sandboxes(
        &self,
        _tenant_id: Option<&str>,
    ) -> SandboxProviderResult<Vec<SandboxInstance>> {
        Ok(Vec::new())
    }
    async fn exec(
        &self,
        _sandbox_id: &str,
        _req: SandboxExecRequest,
    ) -> SandboxProviderResult<SandboxExecResult> {
        if self.fail_exec_transport.load(Ordering::SeqCst) {
            return Err(SandboxProviderError::Transport("exec socket reset".into()));
        }
        Ok(SandboxExecResult {
            exit_code: 0,
            stdout: format!("ok-from-{}", self.id),
            backend: Some(self.id.clone()),
            ..Default::default()
        })
    }
    async fn fs_op(
        &self,
        _sandbox_id: &str,
        _req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult> {
        if self.fail_fs_transport.load(Ordering::SeqCst) {
            return Err(SandboxProviderError::Transport("fs socket reset".into()));
        }
        Ok(SandboxFsResult {
            ok: true,
            exists: true,
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn mid_session_dual_failure_on_exec_and_fs_op_combines_primary_and_fallback_errors() {
    let primary = Arc::new(ScriptedProvider::new("cubesandbox"));
    let fallback = Arc::new(ScriptedProvider::new("docker"));
    let reg = SandboxProviderRegistry::new();
    reg.register(Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>);
    reg.register(Arc::clone(&fallback) as Arc<dyn CloudSandboxProvider>);

    let mgr = SessionSandboxManager::new(
        reg,
        Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>,
        SessionSandboxConfig {
            fallback_provider: Some("docker".into()),
            fallback_enabled: true,
            fallback_cooldown_ms: 30_000,
            ..Default::default()
        },
    );

    // Establish primary leases on s-exec and s-fs.
    mgr.exec_for_session(
        "t1",
        Some("s-exec"),
        SandboxExecRequest {
            command: "echo".into(),
            args: vec!["init".into()],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    mgr.fs_op_for_session(
        "t1",
        Some("s-fs"),
        SandboxFsRequest {
            op: SandboxFsOp::Exists,
            path: "/workspace".into(),
            session_id: Some("s-fs".into()),
            sandbox_id: None,
            provider: None,
            content_base64: None,
            recursive: false,
        },
    )
    .await
    .unwrap();

    // Fail primary mid-session AND fail fallback create_sandbox.
    primary.fail_exec_transport.store(true, Ordering::SeqCst);
    primary.fail_fs_transport.store(true, Ordering::SeqCst);
    fallback.fail_create.store(true, Ordering::SeqCst);

    let exec_err = mgr
        .exec_for_session(
            "t1",
            Some("s-exec"),
            SandboxExecRequest {
                command: "echo".into(),
                args: vec!["boom".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(exec_err.contains("cubesandbox"), "err={exec_err}");
    assert!(exec_err.contains("exec socket reset"), "err={exec_err}");
    assert!(exec_err.contains("docker"), "err={exec_err}");
    assert!(exec_err.contains("docker-create-unavail"), "err={exec_err}");

    mgr.reset_circuit();
    let fs_err = mgr
        .fs_op_for_session(
            "t1",
            Some("s-fs"),
            SandboxFsRequest {
                op: SandboxFsOp::Exists,
                path: "/workspace".into(),
                session_id: Some("s-fs".into()),
                sandbox_id: None,
                provider: None,
                content_base64: None,
                recursive: false,
            },
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(fs_err.contains("cubesandbox"), "err={fs_err}");
    assert!(fs_err.contains("fs socket reset"), "err={fs_err}");
    assert!(fs_err.contains("docker"), "err={fs_err}");
    assert!(fs_err.contains("docker-create-unavail"), "err={fs_err}");
}

#[tokio::test]
async fn mid_session_fallback_works_with_zero_cooldown_without_retrying_primary() {
    let primary = Arc::new(ScriptedProvider::new("cubesandbox"));
    let fallback = Arc::new(ScriptedProvider::new("docker"));
    let reg = SandboxProviderRegistry::new();
    reg.register(Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>);
    reg.register(Arc::clone(&fallback) as Arc<dyn CloudSandboxProvider>);

    let mgr = SessionSandboxManager::new(
        reg,
        Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>,
        SessionSandboxConfig {
            fallback_provider: Some("docker".into()),
            fallback_enabled: true,
            fallback_cooldown_ms: 0,
            ..Default::default()
        },
    );

    mgr.exec_for_session(
        "t1",
        Some("s-zero"),
        SandboxExecRequest {
            command: "echo".into(),
            args: vec!["turn1".into()],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(primary.create_calls.load(Ordering::SeqCst), 1);

    primary.fail_exec_transport.store(true, Ordering::SeqCst);
    let res = mgr
        .exec_for_session(
            "t1",
            Some("s-zero"),
            SandboxExecRequest {
                command: "echo".into(),
                args: vec!["turn2".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res.backend.as_deref(), Some("docker"));
    assert_eq!(
        primary.create_calls.load(Ordering::SeqCst),
        1,
        "mid-session fallback with cooldown=0 must go directly to fallback without retrying primary"
    );
    assert_eq!(fallback.create_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn ephemeral_cancel_mid_destroy_now_still_triggers_drop_cleanup() {
    let destroy_started = Arc::new(Notify::new());
    let mut provider = ScriptedProvider::new("cubesandbox");
    provider.slow_destroy_gate = Some((Arc::clone(&destroy_started), Duration::from_millis(250)));
    let provider = Arc::new(provider);

    let reg = SandboxProviderRegistry::new();
    reg.register(Arc::clone(&provider) as Arc<dyn CloudSandboxProvider>);
    let mgr = Arc::new(SessionSandboxManager::new(
        reg,
        Arc::clone(&provider) as Arc<dyn CloudSandboxProvider>,
        SessionSandboxConfig {
            lifecycle: SandboxLifecycleMode::Ephemeral,
            fallback_enabled: false,
            ..Default::default()
        },
    ));

    let mgr_task = Arc::clone(&mgr);
    let task = tokio::spawn(async move {
        let _ = mgr_task
            .exec_for_session(
                "t1",
                None,
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["fast".into()],
                    ..Default::default()
                },
            )
            .await;
    });

    // Wait until the task has entered destroy_now().await, then abort it mid-await.
    tokio::time::timeout(Duration::from_secs(2), destroy_started.notified())
        .await
        .expect("destroy_now must begin");
    task.abort();
    let _ = task.await;

    // Drop must have spawned background destroy_sandbox because disarmed was set AFTER .await.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while provider.destroy_calls.load(Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "Drop fallback must complete destroy_sandbox after mid-destroy_now abort"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(provider.destroy_calls.load(Ordering::SeqCst) >= 1);
}
