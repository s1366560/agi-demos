//! Unit tests for `OperatorRunConfig` CLI/env parsing, `Lease` leader election,
//! renewal-loop lease loss handling, and controller action/error mapping.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use k8s_openapi::api::coordination::v1::Lease;
use kube::runtime::controller::Action;
use tokio_util::sync::CancellationToken;

use crate::controllers::{ControllerError, ReconcileDecision, DEFAULT_BACKUP_TOOLS_IMAGE};
use crate::metrics::OperatorMetrics;

use super::leader::{
    LeaderLoopExit, LeaseConfig, LeaseElector, LeaseError, LeaseOutcome, LeasePort,
};
use super::{
    decision_to_action, error_requeue_action, parse_run_args_with_lookup, RunParseOutcome,
    DEFAULT_LEASE_NAME, DEFAULT_LEASE_NAMESPACE, DEFAULT_METRICS_BIND,
};

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 22, 6, 0, 0).unwrap()
}

fn s(v: &str) -> String {
    v.to_string()
}

/// In-memory Kubernetes Lease store enforcing `resourceVersion` optimistic concurrency.
#[derive(Default)]
struct FakeLeasePort {
    state: Mutex<FakeLeaseState>,
}

#[derive(Default)]
struct FakeLeaseState {
    leases: BTreeMap<(String, String), Lease>,
    next_rv: u64,
}

impl FakeLeasePort {
    fn new() -> Self {
        Self::default()
    }

    fn stored(&self, ns: &str, name: &str) -> Option<Lease> {
        self.state
            .lock()
            .unwrap()
            .leases
            .get(&(ns.to_string(), name.to_string()))
            .cloned()
    }
}

#[async_trait]
impl LeasePort for FakeLeasePort {
    async fn get_lease(&self, ns: &str, name: &str) -> Result<Option<Lease>, LeaseError> {
        Ok(self.stored(ns, name))
    }

    async fn create_lease(&self, ns: &str, lease: &Lease) -> Result<Lease, LeaseError> {
        let mut st = self.state.lock().unwrap();
        let name = lease
            .metadata
            .name
            .clone()
            .ok_or_else(|| LeaseError::Api("lease missing metadata.name".into()))?;
        let key = (ns.to_string(), name.clone());
        if st.leases.contains_key(&key) {
            return Err(LeaseError::Conflict(format!(
                "lease '{name}' already exists"
            )));
        }
        st.next_rv += 1;
        let mut stored = lease.clone();
        stored.metadata.namespace = Some(ns.to_string());
        stored.metadata.resource_version = Some(st.next_rv.to_string());
        st.leases.insert(key, stored.clone());
        Ok(stored)
    }

    async fn replace_lease(
        &self,
        ns: &str,
        name: &str,
        lease: &Lease,
    ) -> Result<Lease, LeaseError> {
        let mut st = self.state.lock().unwrap();
        let key = (ns.to_string(), name.to_string());
        let Some(existing) = st.leases.get(&key) else {
            return Err(LeaseError::NotFound(format!("lease '{name}' not found")));
        };
        if lease.metadata.resource_version != existing.metadata.resource_version {
            return Err(LeaseError::Conflict(format!(
                "resourceVersion mismatch for lease '{name}': got {:?}, current {:?}",
                lease.metadata.resource_version, existing.metadata.resource_version
            )));
        }
        st.next_rv += 1;
        let mut stored = lease.clone();
        stored.metadata.name = Some(name.to_string());
        stored.metadata.namespace = Some(ns.to_string());
        stored.metadata.resource_version = Some(st.next_rv.to_string());
        st.leases.insert(key, stored.clone());
        Ok(stored)
    }
}

#[test]
fn operator_run_args_parse_watch_namespace_and_leader_election() {
    // 1. Defaults with empty env -> random UUID holder_id, default lease namespace, 0.0.0.0:8081.
    let empty_env: BTreeMap<&str, String> = BTreeMap::new();
    let RunParseOutcome::Run(defaults) =
        parse_run_args_with_lookup(&[], |k| empty_env.get(k).cloned()).expect("default args")
    else {
        panic!("expected Run");
    };
    assert_eq!(defaults.watch_namespace, None);
    assert_eq!(
        defaults.metrics_bind,
        DEFAULT_METRICS_BIND.parse::<SocketAddr>().unwrap()
    );
    assert!(!defaults.leader_election);
    assert_eq!(defaults.lease_name, DEFAULT_LEASE_NAME);
    assert_eq!(defaults.lease_namespace, DEFAULT_LEASE_NAMESPACE);
    assert!(!defaults.holder_id.is_empty());
    assert_eq!(
        defaults.default_backup_tools_image,
        DEFAULT_BACKUP_TOOLS_IMAGE
    );

    // 2. Environment fallbacks (including POD_NAMESPACE and POD_NAME).
    let env_map = BTreeMap::from([
        ("AGISTACK_OPERATOR_WATCH_NAMESPACE", s("prod-ns")),
        ("AGISTACK_OPERATOR_METRICS_BIND", s("127.0.0.1:9081")),
        ("AGISTACK_OPERATOR_LEADER_ELECTION", s("true")),
        ("POD_NAMESPACE", s("operator-system")),
        ("POD_NAME", s("agistack-operator-0")),
        (
            "AGISTACK_OPERATOR_BACKUP_TOOLS_IMAGE",
            s("registry.example.com/agistack-backup:v1.2.3"),
        ),
    ]);
    let RunParseOutcome::Run(from_env) =
        parse_run_args_with_lookup(&[], |k| env_map.get(k).cloned()).expect("env fallback args")
    else {
        panic!("expected Run");
    };
    assert_eq!(from_env.watch_namespace.as_deref(), Some("prod-ns"));
    assert_eq!(
        from_env.metrics_bind,
        "127.0.0.1:9081".parse::<SocketAddr>().unwrap()
    );
    assert!(from_env.leader_election);
    assert_eq!(from_env.lease_name, DEFAULT_LEASE_NAME);
    assert_eq!(from_env.lease_namespace, "operator-system");
    assert_eq!(from_env.holder_id, "agistack-operator-0");
    assert_eq!(
        from_env.default_backup_tools_image,
        "registry.example.com/agistack-backup:v1.2.3"
    );

    // 3. Explicit CLI flags override env fallbacks (both space-separated and `=` syntax).
    let cli_args = vec![
        s("--watch-namespace"),
        s("staging-ns"),
        s("--metrics-bind=127.0.0.1:8181"),
        s("--leader-election=false"),
        s("--lease-name"),
        s("custom-lease"),
        s("--lease-namespace=custom-ns"),
        s("--holder-id=pod-custom-7"),
        s("--default-backup-tools-image"),
        s("ghcr.io/example/backup:2.0.0"),
    ];
    let RunParseOutcome::Run(from_cli) =
        parse_run_args_with_lookup(&cli_args, |k| env_map.get(k).cloned())
            .expect("cli override args")
    else {
        panic!("expected Run");
    };
    assert_eq!(from_cli.watch_namespace.as_deref(), Some("staging-ns"));
    assert_eq!(
        from_cli.metrics_bind,
        "127.0.0.1:8181".parse::<SocketAddr>().unwrap()
    );
    assert!(!from_cli.leader_election);
    assert_eq!(from_cli.lease_name, "custom-lease");
    assert_eq!(from_cli.lease_namespace, "custom-ns");
    assert_eq!(from_cli.holder_id, "pod-custom-7");
    assert_eq!(
        from_cli.default_backup_tools_image,
        "ghcr.io/example/backup:2.0.0"
    );

    // 4. Bare `--leader-election` enables leader election; empty env watch namespace => None.
    let blank_watch_env = BTreeMap::from([("AGISTACK_OPERATOR_WATCH_NAMESPACE", s("   "))]);
    let RunParseOutcome::Run(bare_flag) =
        parse_run_args_with_lookup(&[s("--leader-election")], |k| {
            blank_watch_env.get(k).cloned()
        })
        .expect("bare --leader-election")
    else {
        panic!("expected Run");
    };
    assert!(bare_flag.leader_election);
    assert_eq!(bare_flag.watch_namespace, None);

    // 5. `--help` returns Help; invalid flags and addresses fail fast.
    assert_eq!(
        parse_run_args_with_lookup(&[s("--help")], |_| None).expect("help"),
        RunParseOutcome::Help
    );
    assert!(
        parse_run_args_with_lookup(&[s("--metrics-bind"), s("not-an-addr")], |_| None).is_err()
    );
    assert!(parse_run_args_with_lookup(&[s("--unknown-flag")], |_| None).is_err());
    assert!(parse_run_args_with_lookup(&[s("--watch-namespace"), s("")], |_| None).is_err());
    let bad_bool = BTreeMap::from([("AGISTACK_OPERATOR_LEADER_ELECTION", s("maybe"))]);
    assert!(parse_run_args_with_lookup(&[], |k| bad_bool.get(k).cloned()).is_err());
}

#[tokio::test]
async fn lease_election_creates_and_acquires_initial_lease() {
    let port = Arc::new(FakeLeasePort::new());
    let elector = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a"),
    );

    let outcome = elector
        .try_acquire_or_renew(t0())
        .await
        .expect("initial lease acquisition");
    assert_eq!(outcome, LeaseOutcome::Acquired { transitions: 0 });

    let stored = port
        .stored("op-ns", "agistack-operator-leader")
        .expect("lease persisted");
    let spec = stored.spec.expect("lease spec");
    assert_eq!(spec.holder_identity.as_deref(), Some("pod-a"));
    assert_eq!(spec.lease_duration_seconds, Some(15));
    assert_eq!(spec.lease_transitions, Some(0));
    assert!(spec.acquire_time.is_some());
    assert!(spec.renew_time.is_some());
}

#[tokio::test]
async fn lease_election_refuses_to_steal_live_lease_held_by_other() {
    let port = Arc::new(FakeLeasePort::new());
    let pod_a = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a"),
    );
    let pod_b = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-b"),
    );

    assert_eq!(
        pod_a.try_acquire_or_renew(t0()).await.unwrap(),
        LeaseOutcome::Acquired { transitions: 0 }
    );

    // 10s < 15s lease duration => pod-b MUST refuse to steal pod-a's live lease.
    let now = t0() + ChronoDuration::seconds(10);
    let outcome = pod_b.try_acquire_or_renew(now).await.unwrap();
    assert_eq!(
        outcome,
        LeaseOutcome::HeldByOther {
            holder_id: "pod-a".to_string(),
            expires_at: t0() + ChronoDuration::seconds(15),
        }
    );

    let stored = port
        .stored("op-ns", "agistack-operator-leader")
        .expect("lease intact");
    assert_eq!(
        stored
            .spec
            .as_ref()
            .and_then(|s| s.holder_identity.as_deref()),
        Some("pod-a")
    );
    assert_eq!(
        stored.spec.as_ref().and_then(|s| s.lease_transitions),
        Some(0)
    );
}

#[tokio::test]
async fn lease_election_takes_over_expired_lease() {
    let port = Arc::new(FakeLeasePort::new());
    let pod_a = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a"),
    );
    let pod_b = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-b"),
    );

    pod_a.try_acquire_or_renew(t0()).await.unwrap();

    // 16s >= 15s lease duration => pod-b takes over the expired lease and increments transitions.
    let takeover_at = t0() + ChronoDuration::seconds(16);
    let outcome = pod_b.try_acquire_or_renew(takeover_at).await.unwrap();
    assert_eq!(outcome, LeaseOutcome::Acquired { transitions: 1 });

    let stored = port
        .stored("op-ns", "agistack-operator-leader")
        .expect("lease updated");
    let spec = stored.spec.expect("lease spec");
    assert_eq!(spec.holder_identity.as_deref(), Some("pod-b"));
    assert_eq!(spec.lease_transitions, Some(1));
    assert_eq!(
        spec.acquire_time.as_ref().map(|t| t.0.as_second()),
        Some(takeover_at.timestamp())
    );
    assert_eq!(
        spec.renew_time.as_ref().map(|t| t.0.as_second()),
        Some(takeover_at.timestamp())
    );
}

#[tokio::test]
async fn lease_election_renews_existing_lease_preserving_acquire_time() {
    let port = Arc::new(FakeLeasePort::new());
    let pod_a = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a"),
    );

    pod_a.try_acquire_or_renew(t0()).await.unwrap();
    let renew_at = t0() + ChronoDuration::seconds(5);
    let outcome = pod_a.try_acquire_or_renew(renew_at).await.unwrap();
    assert_eq!(outcome, LeaseOutcome::Renewed { transitions: 0 });

    let stored = port
        .stored("op-ns", "agistack-operator-leader")
        .expect("lease renewed");
    let spec = stored.spec.expect("lease spec");
    assert_eq!(spec.holder_identity.as_deref(), Some("pod-a"));
    assert_eq!(spec.lease_transitions, Some(0));
    assert_eq!(
        spec.acquire_time.as_ref().map(|t| t.0.as_second()),
        Some(t0().timestamp())
    );
    assert_eq!(
        spec.renew_time.as_ref().map(|t| t.0.as_second()),
        Some(renew_at.timestamp())
    );
}

#[tokio::test]
async fn lease_election_releases_gracefully_and_refuses_unowned_release() {
    let port = Arc::new(FakeLeasePort::new());
    let pod_a = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a"),
    );
    let pod_b = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-b"),
    );

    pod_a.try_acquire_or_renew(t0()).await.unwrap();

    // Non-holder MUST NOT release pod-a's lease.
    let b_release = pod_b
        .release(t0() + ChronoDuration::seconds(2))
        .await
        .unwrap();
    assert!(!b_release);
    assert_eq!(
        port.stored("op-ns", "agistack-operator-leader")
            .unwrap()
            .spec
            .unwrap()
            .holder_identity
            .as_deref(),
        Some("pod-a")
    );

    // Holder pod-a releases gracefully -> holder_identity cleared, pod-b takes over immediately.
    let release_at = t0() + ChronoDuration::seconds(3);
    let a_release = pod_a.release(release_at).await.unwrap();
    assert!(a_release);
    assert_eq!(
        port.stored("op-ns", "agistack-operator-leader")
            .unwrap()
            .spec
            .unwrap()
            .holder_identity,
        None
    );

    let takeover = pod_b.try_acquire_or_renew(release_at).await.unwrap();
    assert_eq!(takeover, LeaseOutcome::Acquired { transitions: 1 });
}

#[tokio::test]
async fn lease_renewal_loop_cancels_controllers_and_clears_leader_on_lease_loss() {
    let port = Arc::new(FakeLeasePort::new());
    let mut cfg_a = LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a");
    cfg_a.lease_duration = Duration::from_secs(15);
    cfg_a.renew_deadline = Duration::from_millis(200);
    cfg_a.retry_period = Duration::from_millis(25);
    let pod_a = LeaseElector::new(Arc::clone(&port), cfg_a);

    let now = Utc::now();
    assert_eq!(
        pod_a.try_acquire_or_renew(now).await.unwrap(),
        LeaseOutcome::Acquired { transitions: 0 }
    );

    // Simulate another pod taking ownership of the Lease externally.
    let mut stolen = port
        .stored("op-ns", "agistack-operator-leader")
        .expect("lease exists");
    let spec = stolen.spec.as_mut().expect("lease spec");
    spec.holder_identity = Some("pod-b".to_string());
    spec.lease_transitions = Some(1);
    port.replace_lease("op-ns", "agistack-operator-leader", &stolen)
        .await
        .expect("simulate external lease steal");

    let metrics = Arc::new(OperatorMetrics::new());
    metrics.set_leader(true);
    let shutdown = CancellationToken::new();
    let controller_cancel = CancellationToken::new();

    let acquired_at = tokio::time::Instant::now();
    let exit = tokio::time::timeout(
        Duration::from_secs(2),
        pod_a.run_renew_loop(
            acquired_at,
            Arc::clone(&metrics),
            shutdown,
            controller_cancel.clone(),
        ),
    )
    .await
    .expect("renew loop must exit promptly on lease loss");

    assert_eq!(exit, LeaderLoopExit::LostLeadership);
    assert!(controller_cancel.is_cancelled());
    assert!(!metrics.is_leader());
    assert!(!metrics.is_leader_ready());
    assert!(!metrics.is_ready());
}

#[test]
fn decision_and_error_policy_map_requeue_durations() {
    assert_eq!(
        decision_to_action(ReconcileDecision::AwaitChange),
        Action::await_change()
    );
    assert_eq!(
        decision_to_action(ReconcileDecision::RequeueAfter(Duration::from_secs(12))),
        Action::requeue(Duration::from_secs(12))
    );
    assert_eq!(
        error_requeue_action(&ControllerError::Conflict("rv".into())),
        Action::requeue(Duration::from_secs(2))
    );
    assert_eq!(
        error_requeue_action(&ControllerError::Validation("bad".into())),
        Action::requeue(Duration::from_secs(60))
    );
    assert_eq!(
        error_requeue_action(&ControllerError::Api("timeout".into())),
        Action::requeue(Duration::from_secs(15))
    );
    assert_eq!(
        error_requeue_action(&ControllerError::S3Cleanup("s3".into())),
        Action::requeue(Duration::from_secs(15))
    );
}

/// Fake LeasePort that fails every call with a transient API error to test renew_deadline expiry.
struct AlwaysFailingLeasePort;

#[async_trait]
impl LeasePort for AlwaysFailingLeasePort {
    async fn get_lease(&self, _ns: &str, _name: &str) -> Result<Option<Lease>, LeaseError> {
        Err(LeaseError::Api("apiserver unreachable".into()))
    }

    async fn create_lease(&self, _ns: &str, _lease: &Lease) -> Result<Lease, LeaseError> {
        Err(LeaseError::Api("apiserver unreachable".into()))
    }

    async fn replace_lease(
        &self,
        _ns: &str,
        _name: &str,
        _lease: &Lease,
    ) -> Result<Lease, LeaseError> {
        Err(LeaseError::Api("apiserver unreachable".into()))
    }
}

#[tokio::test]
async fn lease_election_wait_aborts_cleanly_on_shutdown_while_standby() {
    let port = Arc::new(FakeLeasePort::new());
    let pod_a = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a"),
    );
    let mut cfg_b = LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-b");
    cfg_b.retry_period = Duration::from_millis(20);
    let pod_b = LeaseElector::new(Arc::clone(&port), cfg_b);

    pod_a.try_acquire_or_renew(Utc::now()).await.unwrap();

    let shutdown = CancellationToken::new();
    let cancel_trigger = shutdown.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel_trigger.cancel();
    });

    let acquired =
        tokio::time::timeout(Duration::from_secs(2), pod_b.wait_until_acquired(&shutdown))
            .await
            .expect("standby wait exits promptly on shutdown");
    assert!(acquired.is_none());
    assert_eq!(
        port.stored("op-ns", "agistack-operator-leader")
            .unwrap()
            .spec
            .unwrap()
            .holder_identity
            .as_deref(),
        Some("pod-a")
    );
}

#[tokio::test]
async fn lease_renewal_loop_relinquishes_leadership_after_renew_deadline_errors() {
    let mut cfg = LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a");
    cfg.lease_duration = Duration::from_secs(15);
    cfg.renew_deadline = Duration::from_millis(80);
    cfg.retry_period = Duration::from_millis(20);
    let elector = LeaseElector::new(Arc::new(AlwaysFailingLeasePort), cfg);

    let metrics = Arc::new(OperatorMetrics::new());
    metrics.set_leader(true);
    let shutdown = CancellationToken::new();
    let controller_cancel = CancellationToken::new();

    let exit = tokio::time::timeout(
        Duration::from_secs(2),
        elector.run_renew_loop(
            tokio::time::Instant::now(),
            Arc::clone(&metrics),
            shutdown,
            controller_cancel.clone(),
        ),
    )
    .await
    .expect("renew loop must exit after renew_deadline expires");

    assert_eq!(exit, LeaderLoopExit::LostLeadership);
    assert!(controller_cancel.is_cancelled());
    assert!(!metrics.is_leader());
    assert!(!metrics.is_leader_ready());
    assert!(!metrics.is_ready());
}

#[tokio::test]
async fn lease_port_cas_conflict_prevents_stale_overwrite() {
    let port = Arc::new(FakeLeasePort::new());
    let pod_a = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a"),
    );
    pod_a.try_acquire_or_renew(t0()).await.unwrap();

    let stale = port.stored("op-ns", "agistack-operator-leader").unwrap();
    // Renew once so resourceVersion advances.
    pod_a
        .try_acquire_or_renew(t0() + ChronoDuration::seconds(5))
        .await
        .unwrap();

    // Replacing with stale resourceVersion MUST fail with Conflict.
    let err = port
        .replace_lease("op-ns", "agistack-operator-leader", &stale)
        .await
        .expect_err("stale resourceVersion must fail CAS");
    assert!(matches!(err, LeaseError::Conflict(_)));
}

#[tokio::test]
async fn controller_entry_wrappers_update_reconcile_and_error_metrics() {
    use crate::controllers::fake_k8s::FakeK8sApiPort;
    use crate::controllers::ControllerConfig;
    use crate::crd::{AgiStackBackup, AgiStackCluster, AgiStackRestore};
    use crate::metrics::ControllerKind;
    use serde_json::json;

    let fake = Arc::new(FakeK8sApiPort::new());
    let metrics = Arc::new(OperatorMetrics::new());
    let ctx = Arc::new(super::ReconcileContext {
        api: fake.clone(),
        config: ControllerConfig::default(),
        metrics: Arc::clone(&metrics),
    });

    // Cluster reconcile succeeds on valid minimal cluster -> reconciles=1, errors=0.
    let cluster: AgiStackCluster = serde_json::from_value(json!({
        "apiVersion": "agistack.io/v1alpha1",
        "kind": "AgiStackCluster",
        "metadata": { "name": "demo", "namespace": "default", "uid": "uid-cluster", "generation": 1 },
        "spec": {
            "image": { "repository": "ghcr.io/s1366560/agistack", "tag": "v0.2.0" },
            "auth": {
                "secretKeyRef": { "name": "auth-sec", "key": "SECRET_KEY" },
                "vaultMasterKeyRef": { "name": "vault-sec", "key": "MASTER_KEY" }
            },
            "storage": {
                "postgres": { "urlSecretRef": { "name": "pg-sec", "key": "DATABASE_URL" } },
                "s3": {
                    "bucket": "agistack-data",
                    "credentialsSecretRef": { "name": "s3-sec" }
                }
            }
        }
    }))
    .expect("cluster fixture");
    let stored_cluster = fake.put_cluster(cluster);
    let _ = super::reconcile_cluster_entry(Arc::new(stored_cluster), Arc::clone(&ctx))
        .await
        .expect("cluster reconcile succeeds");
    assert_eq!(metrics.reconciles(ControllerKind::Cluster), 1);
    assert_eq!(metrics.errors(ControllerKind::Cluster), 0);

    // Backup reconcile returns error when CR is missing from fake store on finalizer/status patch
    // -> reconciles=1, errors=1.
    let missing_backup: AgiStackBackup = serde_json::from_value(json!({
        "apiVersion": "agistack.io/v1alpha1",
        "kind": "AgiStackBackup",
        "metadata": { "name": "missing-bk", "namespace": "default", "uid": "uid-bk", "generation": 1 },
        "spec": { "clusterRef": "nonexistent" }
    }))
    .expect("backup fixture");
    let bk_res = super::reconcile_backup_entry(Arc::new(missing_backup), Arc::clone(&ctx)).await;
    assert!(bk_res.is_err());
    assert_eq!(metrics.reconciles(ControllerKind::Backup), 1);
    assert_eq!(metrics.errors(ControllerKind::Backup), 1);

    // Restore reconcile on missing CR fails status update -> reconciles=1, errors=1.
    let missing_restore: AgiStackRestore = serde_json::from_value(json!({
        "apiVersion": "agistack.io/v1alpha1",
        "kind": "AgiStackRestore",
        "metadata": { "name": "missing-rs", "namespace": "default", "uid": "uid-rs", "generation": 1 },
        "spec": { "clusterRef": "nonexistent", "backupRef": "b1" }
    }))
    .expect("restore fixture");
    let rs_res = super::reconcile_restore_entry(Arc::new(missing_restore), Arc::clone(&ctx)).await;
    assert!(rs_res.is_err());
    assert_eq!(metrics.reconciles(ControllerKind::Restore), 1);
    assert_eq!(metrics.errors(ControllerKind::Restore), 1);
}

#[test]
fn owned_watcher_config_filters_by_managed_by_label() {
    let cfg = super::owned_watcher_config();
    assert_eq!(
        cfg.label_selector.as_deref(),
        Some("app.kubernetes.io/managed-by=agistack-operator")
    );
}
