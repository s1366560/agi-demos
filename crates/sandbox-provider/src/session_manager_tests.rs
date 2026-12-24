use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_runtime::{
    SandboxExecRequest, SandboxExecResult, SandboxFsOp, SandboxFsRequest, SandboxFsResult,
};
use async_trait::async_trait;

use super::*;
use crate::mock_provider::MockCloudSandboxProvider;
use crate::provider::SandboxInstance;

#[derive(Clone, Copy)]
enum FaultKind {
    None,
    Unavailable,
    Transport,
    Execution,
    SlowExec,
}

struct FaultyProvider {
    id: String,
    fault: StdMutex<FaultKind>,
    create_calls: AtomicUsize,
    destroy_calls: AtomicUsize,
    seen_templates: StdMutex<Vec<Option<String>>>,
    exec_started: Arc<tokio::sync::Notify>,
    exec_entered: AtomicBool,
}

impl FaultyProvider {
    fn new(id: &str, fault: FaultKind) -> Self {
        Self {
            id: id.into(),
            fault: StdMutex::new(fault),
            create_calls: AtomicUsize::new(0),
            destroy_calls: AtomicUsize::new(0),
            seen_templates: StdMutex::new(Vec::new()),
            exec_started: Arc::new(tokio::sync::Notify::new()),
            exec_entered: AtomicBool::new(false),
        }
    }

    fn set_fault(&self, fault: FaultKind) {
        *self.fault.lock().unwrap() = fault;
    }

    fn fault(&self) -> FaultKind {
        *self.fault.lock().unwrap()
    }
}

#[async_trait]
impl CloudSandboxProvider for FaultyProvider {
    fn provider_id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        "Faulty Test Provider"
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
            healthy: matches!(self.fault(), FaultKind::None),
            latency_ms: 1,
            message: "test".into(),
        })
    }

    async fn create_sandbox(
        &self,
        spec: SandboxCreateSpec,
    ) -> SandboxProviderResult<SandboxInstance> {
        self.create_calls.fetch_add(1, Ordering::SeqCst);
        self.seen_templates
            .lock()
            .unwrap()
            .push(spec.template_id.clone());
        match self.fault() {
            FaultKind::Unavailable => Err(SandboxProviderError::Unavailable(
                self.id.clone(),
                "simulated outage".into(),
            )),
            FaultKind::Transport => {
                Err(SandboxProviderError::Transport("connection refused".into()))
            }
            FaultKind::Execution => Err(SandboxProviderError::Execution("command error".into())),
            FaultKind::None | FaultKind::SlowExec => {
                let id = format!("{}-{}", self.id, self.create_calls.load(Ordering::SeqCst));
                let now = now_ms();
                Ok(SandboxInstance {
                    sandbox_id: id,
                    provider_id: self.id.clone(),
                    tenant_id: spec.tenant_id,
                    session_id: spec.session_id,
                    template_id: spec.template_id.unwrap_or_else(|| "default".into()),
                    state: SandboxState::Running,
                    workdir: "/workspace".into(),
                    access_token: None,
                    endpoint: None,
                    created_at_ms: now,
                    last_used_at_ms: now,
                    volume_mounts: Vec::new(),
                    backend: None,
                    pause_snapshot_id: None,
                    pause_remote_status: None,
                    metadata: std::collections::BTreeMap::new(),
                })
            }
        }
    }

    async fn get_sandbox(
        &self,
        sandbox_id: &str,
    ) -> SandboxProviderResult<Option<SandboxInstance>> {
        let now = now_ms();
        Ok(Some(SandboxInstance {
            sandbox_id: sandbox_id.to_string(),
            provider_id: self.id.clone(),
            tenant_id: "t1".into(),
            session_id: "s1".into(),
            template_id: "default".into(),
            state: SandboxState::Running,
            workdir: "/workspace".into(),
            access_token: None,
            endpoint: None,
            created_at_ms: now,
            last_used_at_ms: now,
            volume_mounts: Vec::new(),
            backend: None,
            pause_snapshot_id: None,
            pause_remote_status: None,
            metadata: std::collections::BTreeMap::new(),
        }))
    }

    async fn destroy_sandbox(&self, _sandbox_id: &str) -> SandboxProviderResult<()> {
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
        match self.fault() {
            FaultKind::SlowExec => {
                self.exec_entered.store(true, Ordering::SeqCst);
                self.exec_started.notify_waiters();
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(SandboxExecResult {
                    backend: Some(self.id.clone()),
                    ..Default::default()
                })
            }
            FaultKind::Transport => {
                Err(SandboxProviderError::Transport("exec socket reset".into()))
            }
            FaultKind::Execution => Err(SandboxProviderError::Execution("bad command".into())),
            FaultKind::Unavailable => Err(SandboxProviderError::Unavailable(
                self.id.clone(),
                "gone".into(),
            )),
            FaultKind::None => Ok(SandboxExecResult {
                exit_code: 0,
                stdout: format!("ok-from-{}", self.id),
                backend: Some(self.id.clone()),
                ..Default::default()
            }),
        }
    }

    async fn fs_op(
        &self,
        _sandbox_id: &str,
        _req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult> {
        match self.fault() {
            FaultKind::Transport => Err(SandboxProviderError::Transport("fs socket reset".into())),
            FaultKind::Unavailable => Err(SandboxProviderError::Unavailable(
                self.id.clone(),
                "gone".into(),
            )),
            FaultKind::Execution => Err(SandboxProviderError::Execution("fs failed".into())),
            FaultKind::None | FaultKind::SlowExec => Ok(SandboxFsResult {
                ok: true,
                exists: true,
                ..Default::default()
            }),
        }
    }
}

#[tokio::test]
async fn primary_unavailable_degrades_to_fallback_and_emits_hook() {
    let primary = Arc::new(FaultyProvider::new("cubesandbox", FaultKind::Unavailable));
    let fallback = Arc::new(FaultyProvider::new("docker", FaultKind::None));
    let registry = SandboxProviderRegistry::new();
    registry.register(Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>);
    registry.register(Arc::clone(&fallback) as Arc<dyn CloudSandboxProvider>);

    let manager = SessionSandboxManager::new(
        registry,
        Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>,
        SessionSandboxConfig {
            default_template_id: Some("base".into()),
            fallback_provider: Some("docker".into()),
            fallback_enabled: true,
            ..Default::default()
        },
    );

    let events: Arc<StdMutex<Vec<DegradationEvent>>> = Arc::new(StdMutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    manager.set_degradation_hook(Arc::new(move |ev| {
        events_cb.lock().unwrap().push(ev);
    }));

    let res = manager
        .exec_for_session(
            "t1",
            Some("s1"),
            SandboxExecRequest {
                command: "echo".into(),
                args: vec!["hi".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res.backend.as_deref(), Some("docker"));

    let status = manager.fallback_status();
    assert_eq!(status.configured_provider, "cubesandbox");
    assert_eq!(status.effective_provider, "docker");
    assert!(status.degraded);
    assert!(status.fallback_reason.is_some());

    // Verify primary's `"base"` default_template_id was NOT leaked into Docker fallback!
    assert_eq!(fallback.seen_templates.lock().unwrap().as_slice(), &[None]);

    let recorded = events.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].primary_provider, "cubesandbox");
    assert_eq!(recorded[0].fallback_provider, "docker");
}

#[tokio::test]
async fn primary_transport_error_degrades_to_fallback() {
    let primary = Arc::new(FaultyProvider::new("cubesandbox", FaultKind::Transport));
    let fallback = Arc::new(FaultyProvider::new("docker", FaultKind::None));
    let registry = SandboxProviderRegistry::new();
    registry.register(Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>);
    registry.register(Arc::clone(&fallback) as Arc<dyn CloudSandboxProvider>);

    let manager = SessionSandboxManager::new(
        registry,
        Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>,
        SessionSandboxConfig::default(),
    );

    let exec_res = manager
        .exec_for_session(
            "t1",
            Some("s1"),
            SandboxExecRequest {
                command: "true".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exec_res.backend.as_deref(), Some("docker"));

    let fs_res = manager
        .fs_op_for_session(
            "t1",
            Some("s2"),
            SandboxFsRequest {
                op: SandboxFsOp::Exists,
                path: "/workspace".into(),
                session_id: Some("s2".into()),
                sandbox_id: None,
                provider: None,
                content_base64: None,
                recursive: false,
            },
        )
        .await
        .unwrap();
    assert!(fs_res.ok);
    assert!(manager.fallback_status().degraded);
}

#[tokio::test]
async fn execution_error_never_degrades() {
    let primary = Arc::new(FaultyProvider::new("cubesandbox", FaultKind::Execution));
    let fallback = Arc::new(FaultyProvider::new("docker", FaultKind::None));
    let registry = SandboxProviderRegistry::new();
    registry.register(Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>);
    registry.register(Arc::clone(&fallback) as Arc<dyn CloudSandboxProvider>);

    let manager = SessionSandboxManager::new(
        registry,
        Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>,
        SessionSandboxConfig::default(),
    );

    let err = manager
        .exec_for_session(
            "t1",
            Some("s1"),
            SandboxExecRequest {
                command: "bad".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, SandboxProviderError::Execution(_)));
    assert!(!manager.fallback_status().degraded);
    assert_eq!(fallback.create_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn explicit_provider_override_never_degrades() {
    let primary = Arc::new(FaultyProvider::new("cubesandbox", FaultKind::Unavailable));
    let fallback = Arc::new(FaultyProvider::new("docker", FaultKind::None));
    let registry = SandboxProviderRegistry::new();
    registry.register(Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>);
    registry.register(Arc::clone(&fallback) as Arc<dyn CloudSandboxProvider>);

    let manager = SessionSandboxManager::new(
        registry,
        Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>,
        SessionSandboxConfig::default(),
    );

    let err = manager
        .exec_for_session(
            "t1",
            Some("s1"),
            SandboxExecRequest {
                command: "echo".into(),
                provider: Some("cubesandbox".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, SandboxProviderError::Unavailable(_, _)));
    assert!(!manager.fallback_status().degraded);
    assert_eq!(fallback.create_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn os_local_fallback_is_rejected_fail_closed() {
    for forbidden in ["os_local", "local", "OS_LOCAL"] {
        let primary = Arc::new(FaultyProvider::new("cubesandbox", FaultKind::Unavailable));
        let bogus_local = Arc::new(FaultyProvider::new(forbidden, FaultKind::None));
        let registry = SandboxProviderRegistry::new();
        registry.register(Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>);
        registry.register(Arc::clone(&bogus_local) as Arc<dyn CloudSandboxProvider>);

        let manager = SessionSandboxManager::new(
            registry,
            Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>,
            SessionSandboxConfig {
                fallback_provider: Some(forbidden.into()),
                fallback_enabled: true,
                ..Default::default()
            },
        );
        let err = manager
            .exec_for_session(
                "t1",
                Some("s1"),
                SandboxExecRequest {
                    command: "id".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, SandboxProviderError::Unavailable(_, _)));
        assert_eq!(bogus_local.create_calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn both_primary_and_fallback_unavailable_fails_closed() {
    let primary = Arc::new(FaultyProvider::new("cubesandbox", FaultKind::Unavailable));
    let fallback = Arc::new(FaultyProvider::new("docker", FaultKind::Unavailable));
    let registry = SandboxProviderRegistry::new();
    registry.register(Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>);
    registry.register(Arc::clone(&fallback) as Arc<dyn CloudSandboxProvider>);

    let manager = SessionSandboxManager::new(
        registry,
        Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>,
        SessionSandboxConfig::default(),
    );

    let err = manager
        .exec_for_session(
            "t1",
            Some("s1"),
            SandboxExecRequest {
                command: "echo".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("cubesandbox"), "msg={msg}");
    assert!(msg.contains("docker"), "msg={msg}");
}

#[tokio::test]
async fn circuit_cooldown_fast_paths_then_half_open_recovers_primary() {
    let primary = Arc::new(FaultyProvider::new("cubesandbox", FaultKind::Unavailable));
    let fallback = Arc::new(FaultyProvider::new("docker", FaultKind::None));
    let registry = SandboxProviderRegistry::new();
    registry.register(Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>);
    registry.register(Arc::clone(&fallback) as Arc<dyn CloudSandboxProvider>);

    let manager = SessionSandboxManager::new(
        registry,
        Arc::clone(&primary) as Arc<dyn CloudSandboxProvider>,
        SessionSandboxConfig {
            fallback_provider: Some("docker".into()),
            fallback_enabled: true,
            fallback_cooldown_ms: 80,
            ..Default::default()
        },
    );

    // 1. First call tries primary -> fails -> degrades to docker.
    let r1 = manager
        .exec_for_session(
            "t1",
            Some("s1"),
            SandboxExecRequest {
                command: "echo".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(r1.backend.as_deref(), Some("docker"));
    assert_eq!(primary.create_calls.load(Ordering::SeqCst), 1);

    // 2. Second call within cooldown skips primary (fast-path).
    let r2 = manager
        .exec_for_session(
            "t1",
            Some("s1"),
            SandboxExecRequest {
                command: "echo".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(r2.backend.as_deref(), Some("docker"));
    assert_eq!(primary.create_calls.load(Ordering::SeqCst), 1);

    // 3. Primary recovers; wait past cooldown -> half-open probe succeeds and destroys superseded fallback!
    primary.set_fault(FaultKind::None);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let r3 = manager
        .exec_for_session(
            "t1",
            Some("s1"),
            SandboxExecRequest {
                command: "echo".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(r3.backend.as_deref(), Some("cubesandbox"));
    assert!(!manager.fallback_status().degraded);
    assert_eq!(manager.fallback_status().effective_provider, "cubesandbox");
    assert_eq!(
        fallback.destroy_calls.load(Ordering::SeqCst),
        1,
        "superseded fallback sandbox must be destroyed on primary recovery"
    );
}

#[tokio::test]
async fn ephemeral_drop_guard_destroys_sandbox_on_cancel() {
    let slow = Arc::new(FaultyProvider::new("cubesandbox", FaultKind::SlowExec));
    let registry = SandboxProviderRegistry::new();
    let manager = Arc::new(SessionSandboxManager::new(
        registry,
        Arc::clone(&slow) as Arc<dyn CloudSandboxProvider>,
        SessionSandboxConfig {
            lifecycle: SandboxLifecycleMode::Ephemeral,
            fallback_enabled: false,
            ..Default::default()
        },
    ));

    let mgr_task = Arc::clone(&manager);
    let notified = slow.exec_started.notified();
    let handle = tokio::spawn(async move {
        let _ = mgr_task
            .exec_for_session(
                "t1",
                None,
                SandboxExecRequest {
                    command: "sleep".into(),
                    args: vec!["30".into()],
                    ..Default::default()
                },
            )
            .await;
    });
    if !slow.exec_entered.load(Ordering::SeqCst) {
        tokio::time::timeout(Duration::from_secs(2), notified)
            .await
            .expect("ephemeral exec must start");
    }
    handle.abort();
    let _ = handle.await;

    // Wait briefly for the Drop-spawned destroy_sandbox task to finish.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while slow.destroy_calls.load(Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "ephemeral drop guard must invoke destroy_sandbox on cancellation"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(slow.destroy_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn session_locks_pruned_on_destroy_and_reap_idle() {
    let provider = Arc::new(FaultyProvider::new("docker", FaultKind::None));
    let registry = SandboxProviderRegistry::new();
    let manager = SessionSandboxManager::new(
        registry,
        Arc::clone(&provider) as Arc<dyn CloudSandboxProvider>,
        SessionSandboxConfig {
            idle_timeout_secs: 1,
            fallback_enabled: false,
            ..Default::default()
        },
    );

    let (_, lease1) = manager
        .ensure_session_sandbox("t1", "s1", None, None)
        .await
        .unwrap();
    let (_, _lease2) = manager
        .ensure_session_sandbox("t1", "s2", None, None)
        .await
        .unwrap();
    assert_eq!(manager.session_lock_count().await, 2);

    manager
        .destroy_sandbox_by_id("t1", &lease1.sandbox_id)
        .await
        .unwrap();
    assert_eq!(manager.session_lock_count().await, 1);

    manager.set_lease_last_used_for_test("t1", "s2", 1);
    let reaped = manager.reap_idle().await;
    assert_eq!(reaped, 1);
    assert_eq!(manager.session_lock_count().await, 0);
}

#[tokio::test]
async fn destroy_all_sandboxes_cleans_up_leases_and_locks() {
    let dir = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockCloudSandboxProvider::with_id(
        "mock",
        "Mock",
        dir.path().to_path_buf(),
    ));
    let registry = SandboxProviderRegistry::new();
    let manager = SessionSandboxManager::new(
        registry,
        Arc::clone(&mock) as Arc<dyn CloudSandboxProvider>,
        SessionSandboxConfig {
            fallback_enabled: false,
            ..Default::default()
        },
    );

    manager
        .ensure_session_sandbox("t1", "s1", None, None)
        .await
        .unwrap();
    manager
        .ensure_session_sandbox("t1", "s2", None, None)
        .await
        .unwrap();
    assert_eq!(manager.list_leases(None).len(), 2);

    let destroyed = manager.destroy_all_sandboxes().await;
    assert_eq!(destroyed, 2);
    assert!(manager.list_leases(None).is_empty());
    assert_eq!(manager.session_lock_count().await, 0);
    assert!(mock.list_sandboxes(None).await.unwrap().is_empty());
}
