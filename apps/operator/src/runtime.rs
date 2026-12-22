//! Operator runtime: CLI/env config, Lease leader election, `:8081` health/metrics server,
//! and `kube::runtime::Controller` loops for `AgiStackCluster`, `AgiStackBackup`, and
//! `AgiStackRestore`.

pub mod leader;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_leader_timing;

use std::fmt::Debug;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use futures::StreamExt;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Service;
use k8s_openapi::api::networking::v1::{Ingress, NetworkPolicy};
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use kube::core::NamespaceResourceScope;
use kube::runtime::controller::{
    Action, Config as KubeControllerConfig, Controller, Error as KubeControllerError,
};
use kube::runtime::reflector::ObjectRef;
use kube::runtime::watcher;
use kube::{Api, Client, Resource};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::controllers::{
    reconcile_backup, reconcile_cluster, reconcile_restore, ControllerConfig, ControllerError,
    K8sApiPort, KubeApiPort, ReconcileDecision, DEFAULT_BACKUP_TOOLS_IMAGE,
};
use crate::crd::{AgiStackBackup, AgiStackCluster, AgiStackRestore};
use crate::metrics::{build_operator_http_router, ControllerKind, OperatorMetrics};

pub use leader::{
    KubeLeasePort, LeaderLoopExit, LeaseConfig, LeaseElector, LeaseError, LeaseOutcome, LeasePort,
    DEFAULT_LEASE_DURATION, DEFAULT_RENEW_DEADLINE, DEFAULT_RETRY_PERIOD,
};

pub const DEFAULT_METRICS_BIND: &str = "0.0.0.0:8081";
pub const DEFAULT_LEASE_NAME: &str = "agistack-operator-leader";
pub const DEFAULT_LEASE_NAMESPACE: &str = "default";

const CONTROLLER_DEBOUNCE: Duration = Duration::from_millis(250);
const CONTROLLER_CONCURRENCY: u16 = 4;
const LEASE_RELEASE_TIMEOUT: Duration = Duration::from_secs(5);

/// Parsed runtime configuration for `agistack-operator run`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperatorRunConfig {
    pub watch_namespace: Option<String>,
    pub metrics_bind: SocketAddr,
    pub leader_election: bool,
    pub lease_name: String,
    pub lease_namespace: String,
    pub holder_id: String,
    pub default_backup_tools_image: String,
}

/// Result of parsing `agistack-operator run` arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunParseOutcome {
    Run(OperatorRunConfig),
    Help,
}

fn non_empty_env<F>(lookup: &F, key: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    lookup(key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_bool_str(raw: &str, source: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(format!(
            "invalid boolean value '{other}' for {source} (expected true/false or 1/0)"
        )),
    }
}

fn take_non_empty_flag_value(
    args: &[String],
    idx: &mut usize,
    flag: &str,
) -> Result<String, String> {
    *idx += 1;
    let raw = args
        .get(*idx)
        .ok_or_else(|| format!("missing value for {flag}"))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{flag} value must be non-empty"));
    }
    Ok(trimmed.to_string())
}

fn require_non_empty_inline(raw: &str, flag: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{flag} value must be non-empty"));
    }
    Ok(trimmed.to_string())
}

/// Parse `agistack-operator run` CLI arguments with environment variable fallbacks.
pub fn parse_run_args_with_lookup<F>(args: &[String], lookup: F) -> Result<RunParseOutcome, String>
where
    F: Fn(&str) -> Option<String>,
{
    let mut watch_namespace = non_empty_env(&lookup, "AGISTACK_OPERATOR_WATCH_NAMESPACE");
    let mut metrics_bind_raw = non_empty_env(&lookup, "AGISTACK_OPERATOR_METRICS_BIND")
        .unwrap_or_else(|| DEFAULT_METRICS_BIND.to_string());
    let mut leader_election = match non_empty_env(&lookup, "AGISTACK_OPERATOR_LEADER_ELECTION") {
        Some(raw) => parse_bool_str(&raw, "AGISTACK_OPERATOR_LEADER_ELECTION")?,
        None => false,
    };
    let mut lease_name = non_empty_env(&lookup, "AGISTACK_OPERATOR_LEASE_NAME")
        .unwrap_or_else(|| DEFAULT_LEASE_NAME.to_string());
    let mut lease_namespace = non_empty_env(&lookup, "AGISTACK_OPERATOR_LEASE_NAMESPACE")
        .or_else(|| non_empty_env(&lookup, "POD_NAMESPACE"))
        .unwrap_or_else(|| DEFAULT_LEASE_NAMESPACE.to_string());
    let mut holder_id = non_empty_env(&lookup, "AGISTACK_OPERATOR_HOLDER_ID")
        .or_else(|| non_empty_env(&lookup, "POD_NAME"))
        .unwrap_or_else(|| format!("agistack-operator-{}", uuid::Uuid::new_v4()));
    let mut default_backup_tools_image =
        non_empty_env(&lookup, "AGISTACK_OPERATOR_BACKUP_TOOLS_IMAGE")
            .unwrap_or_else(|| DEFAULT_BACKUP_TOOLS_IMAGE.to_string());

    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if matches!(arg, "-h" | "--help") {
            return Ok(RunParseOutcome::Help);
        } else if arg == "--watch-namespace" {
            watch_namespace = Some(take_non_empty_flag_value(
                args,
                &mut idx,
                "--watch-namespace",
            )?);
        } else if let Some(val) = arg.strip_prefix("--watch-namespace=") {
            watch_namespace = Some(require_non_empty_inline(val, "--watch-namespace")?);
        } else if arg == "--metrics-bind" {
            metrics_bind_raw = take_non_empty_flag_value(args, &mut idx, "--metrics-bind")?;
        } else if let Some(val) = arg.strip_prefix("--metrics-bind=") {
            metrics_bind_raw = require_non_empty_inline(val, "--metrics-bind")?;
        } else if arg == "--leader-election" {
            leader_election = true;
        } else if let Some(val) = arg.strip_prefix("--leader-election=") {
            leader_election = parse_bool_str(val, "--leader-election")?;
        } else if arg == "--lease-name" {
            lease_name = take_non_empty_flag_value(args, &mut idx, "--lease-name")?;
        } else if let Some(val) = arg.strip_prefix("--lease-name=") {
            lease_name = require_non_empty_inline(val, "--lease-name")?;
        } else if arg == "--lease-namespace" {
            lease_namespace = take_non_empty_flag_value(args, &mut idx, "--lease-namespace")?;
        } else if let Some(val) = arg.strip_prefix("--lease-namespace=") {
            lease_namespace = require_non_empty_inline(val, "--lease-namespace")?;
        } else if arg == "--holder-id" {
            holder_id = take_non_empty_flag_value(args, &mut idx, "--holder-id")?;
        } else if let Some(val) = arg.strip_prefix("--holder-id=") {
            holder_id = require_non_empty_inline(val, "--holder-id")?;
        } else if arg == "--default-backup-tools-image" {
            default_backup_tools_image =
                take_non_empty_flag_value(args, &mut idx, "--default-backup-tools-image")?;
        } else if let Some(val) = arg.strip_prefix("--default-backup-tools-image=") {
            default_backup_tools_image =
                require_non_empty_inline(val, "--default-backup-tools-image")?;
        } else {
            return Err(format!("unknown flag '{arg}' for `run` subcommand"));
        }
        idx += 1;
    }

    let metrics_bind: SocketAddr = metrics_bind_raw
        .parse()
        .map_err(|err| format!("invalid --metrics-bind address '{metrics_bind_raw}': {err}"))?;

    Ok(RunParseOutcome::Run(OperatorRunConfig {
        watch_namespace,
        metrics_bind,
        leader_election,
        lease_name,
        lease_namespace,
        holder_id,
        default_backup_tools_image,
    }))
}

struct ReconcileContext {
    api: Arc<dyn K8sApiPort>,
    config: ControllerConfig,
    metrics: Arc<OperatorMetrics>,
}

pub(crate) fn decision_to_action(decision: ReconcileDecision) -> Action {
    match decision {
        ReconcileDecision::RequeueAfter(duration) => Action::requeue(duration),
        ReconcileDecision::AwaitChange => Action::await_change(),
    }
}

pub(crate) fn error_requeue_action(err: &ControllerError) -> Action {
    match err {
        ControllerError::Conflict(_) => Action::requeue(Duration::from_secs(2)),
        ControllerError::Validation(_) => Action::requeue(Duration::from_secs(60)),
        ControllerError::Api(_) | ControllerError::S3Cleanup(_) => {
            Action::requeue(Duration::from_secs(15))
        }
    }
}

fn controller_error_policy<K>(
    _obj: Arc<K>,
    err: &ControllerError,
    _ctx: Arc<ReconcileContext>,
) -> Action {
    error_requeue_action(err)
}

async fn reconcile_cluster_entry(
    obj: Arc<AgiStackCluster>,
    ctx: Arc<ReconcileContext>,
) -> Result<Action, ControllerError> {
    ctx.metrics.record_reconcile(ControllerKind::Cluster);
    match reconcile_cluster(obj.as_ref(), ctx.api.as_ref(), &ctx.config, &Utc::now).await {
        Ok(decision) => Ok(decision_to_action(decision)),
        Err(err) => {
            ctx.metrics.record_error(ControllerKind::Cluster);
            Err(err)
        }
    }
}

async fn reconcile_backup_entry(
    obj: Arc<AgiStackBackup>,
    ctx: Arc<ReconcileContext>,
) -> Result<Action, ControllerError> {
    ctx.metrics.record_reconcile(ControllerKind::Backup);
    match reconcile_backup(obj.as_ref(), ctx.api.as_ref(), &ctx.config, &Utc::now).await {
        Ok(decision) => Ok(decision_to_action(decision)),
        Err(err) => {
            ctx.metrics.record_error(ControllerKind::Backup);
            Err(err)
        }
    }
}

async fn reconcile_restore_entry(
    obj: Arc<AgiStackRestore>,
    ctx: Arc<ReconcileContext>,
) -> Result<Action, ControllerError> {
    ctx.metrics.record_reconcile(ControllerKind::Restore);
    match reconcile_restore(obj.as_ref(), ctx.api.as_ref(), &ctx.config, &Utc::now).await {
        Ok(decision) => Ok(decision_to_action(decision)),
        Err(err) => {
            ctx.metrics.record_error(ControllerKind::Restore);
            Err(err)
        }
    }
}

fn log_controller_result<K>(
    controller: &'static str,
    result: Result<(ObjectRef<K>, Action), KubeControllerError<ControllerError, watcher::Error>>,
) where
    K: Resource,
    K::DynamicType: Debug,
{
    match result {
        Ok((obj_ref, action)) => {
            tracing::debug!(
                controller,
                object = %obj_ref,
                ?action,
                "reconciled object"
            );
        }
        Err(err) => {
            tracing::warn!(
                controller,
                error = %err,
                "controller reconcile error"
            );
        }
    }
}

fn scoped_api<K>(client: Client, watch_namespace: Option<&str>) -> Api<K>
where
    K: Resource<Scope = NamespaceResourceScope>,
    <K as Resource>::DynamicType: Default,
{
    match watch_namespace {
        Some(ns) => Api::namespaced(client, ns),
        None => Api::all(client),
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {
                        tracing::info!("received SIGINT; initiating operator shutdown");
                    }
                    _ = sigterm.recv() => {
                        tracing::info!("received SIGTERM; initiating operator shutdown");
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to install SIGTERM handler; falling back to SIGINT"
                );
                let _ = tokio::signal::ctrl_c().await;
                tracing::info!("received SIGINT; initiating operator shutdown");
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("received Ctrl-C; initiating operator shutdown");
    }
}

pub(crate) fn owned_watcher_config() -> watcher::Config {
    watcher::Config::default().labels(&format!(
        "app.kubernetes.io/managed-by={}",
        crate::builders::MANAGED_BY_VALUE
    ))
}

async fn run_controllers(
    client: Client,
    watch_namespace: Option<&str>,
    ctx: Arc<ReconcileContext>,
    controller_cancel: CancellationToken,
) {
    let ctrl_cfg = KubeControllerConfig::default()
        .debounce(CONTROLLER_DEBOUNCE)
        .concurrency(CONTROLLER_CONCURRENCY);
    let owned_cfg = owned_watcher_config();

    let cluster_cancel = controller_cancel.clone();
    let cluster_loop = Controller::new(
        scoped_api::<AgiStackCluster>(client.clone(), watch_namespace),
        watcher::Config::default(),
    )
    .with_config(ctrl_cfg.clone())
    .owns(
        scoped_api::<Deployment>(client.clone(), watch_namespace),
        owned_cfg.clone(),
    )
    .owns(
        scoped_api::<Service>(client.clone(), watch_namespace),
        owned_cfg.clone(),
    )
    .owns(
        scoped_api::<Ingress>(client.clone(), watch_namespace),
        owned_cfg.clone(),
    )
    .owns(
        scoped_api::<HorizontalPodAutoscaler>(client.clone(), watch_namespace),
        owned_cfg.clone(),
    )
    .owns(
        scoped_api::<PodDisruptionBudget>(client.clone(), watch_namespace),
        owned_cfg.clone(),
    )
    .owns(
        scoped_api::<NetworkPolicy>(client.clone(), watch_namespace),
        owned_cfg.clone(),
    )
    .owns(
        scoped_api::<Job>(client.clone(), watch_namespace),
        owned_cfg.clone(),
    )
    .owns(
        scoped_api::<AgiStackBackup>(client.clone(), watch_namespace),
        owned_cfg.clone(),
    )
    .graceful_shutdown_on(async move {
        cluster_cancel.cancelled().await;
    })
    .run(
        reconcile_cluster_entry,
        controller_error_policy,
        Arc::clone(&ctx),
    )
    .for_each(|res| async move {
        log_controller_result("cluster", res);
    });

    let backup_cancel = controller_cancel.clone();
    let backup_loop = Controller::new(
        scoped_api::<AgiStackBackup>(client.clone(), watch_namespace),
        watcher::Config::default(),
    )
    .with_config(ctrl_cfg.clone())
    .owns(
        scoped_api::<Job>(client.clone(), watch_namespace),
        owned_cfg.clone(),
    )
    .graceful_shutdown_on(async move {
        backup_cancel.cancelled().await;
    })
    .run(
        reconcile_backup_entry,
        controller_error_policy,
        Arc::clone(&ctx),
    )
    .for_each(|res| async move {
        log_controller_result("backup", res);
    });

    let restore_cancel = controller_cancel;
    let restore_loop = Controller::new(
        scoped_api::<AgiStackRestore>(client.clone(), watch_namespace),
        watcher::Config::default(),
    )
    .with_config(ctrl_cfg)
    .owns(scoped_api::<Job>(client, watch_namespace), owned_cfg)
    .graceful_shutdown_on(async move {
        restore_cancel.cancelled().await;
    })
    .run(reconcile_restore_entry, controller_error_policy, ctx)
    .for_each(|res| async move {
        log_controller_result("restore", res);
    });

    tokio::join!(cluster_loop, backup_loop, restore_loop);
}

/// Execute the Kubernetes operator runtime until `SIGTERM`/`SIGINT` or leader lease loss.
pub async fn run_operator(config: OperatorRunConfig) -> Result<(), String> {
    let metrics = Arc::new(OperatorMetrics::new());
    let shutdown = CancellationToken::new();
    let http_shutdown = CancellationToken::new();

    let listener = TcpListener::bind(config.metrics_bind)
        .await
        .map_err(|err| {
            format!(
                "failed to bind operator HTTP listener on {}: {err}",
                config.metrics_bind
            )
        })?;
    let bound_addr = listener
        .local_addr()
        .map_err(|err| format!("failed to read bound HTTP address: {err}"))?;
    tracing::info!(
        addr = %bound_addr,
        watch_namespace = config.watch_namespace.as_deref().unwrap_or("<all>"),
        leader_election = config.leader_election,
        lease_name = %config.lease_name,
        lease_namespace = %config.lease_namespace,
        holder_id = %config.holder_id,
        "starting agistack-operator runtime"
    );

    let signal_task = tokio::spawn({
        let metrics = Arc::clone(&metrics);
        let shutdown = shutdown.clone();
        async move {
            wait_for_shutdown_signal().await;
            metrics.mark_shutting_down();
            metrics.set_leader(false);
            shutdown.cancel();
        }
    });

    let http_task = tokio::spawn({
        let router = build_operator_http_router(Arc::clone(&metrics));
        let http_shutdown = http_shutdown.clone();
        async move {
            if let Err(err) = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    http_shutdown.cancelled().await;
                })
                .await
            {
                tracing::error!(error = %err, "operator HTTP health/metrics server exited with error");
            }
        }
    });

    let run_result = run_operator_inner(&config, Arc::clone(&metrics), shutdown.clone()).await;

    metrics.mark_shutting_down();
    metrics.set_leader(false);
    http_shutdown.cancel();
    signal_task.abort();
    let _ = http_task.await;

    run_result
}

async fn run_operator_inner(
    config: &OperatorRunConfig,
    metrics: Arc<OperatorMetrics>,
    shutdown: CancellationToken,
) -> Result<(), String> {
    let client = Client::try_default()
        .await
        .map_err(|err| format!("failed to initialize Kubernetes client: {err}"))?;

    let elector_lease = if config.leader_election {
        let lease_cfg = LeaseConfig::new(
            &config.lease_name,
            &config.lease_namespace,
            &config.holder_id,
        );
        let elector = Arc::new(LeaseElector::new(
            Arc::new(KubeLeasePort::new(client.clone())),
            lease_cfg,
        ));
        let Some(acquired_at) = elector.wait_until_acquired(&shutdown).await else {
            tracing::info!("shutdown requested before leader lease was acquired");
            return Ok(());
        };
        if acquired_at.elapsed() >= elector.config().renew_deadline {
            tracing::error!(
                lease = %elector.config().lease_name,
                namespace = %elector.config().lease_namespace,
                holder = %elector.config().holder_id,
                "initial leader lease acquisition exceeded renew deadline; refusing to start controllers"
            );
            return Err("lost Kubernetes leader election lease".into());
        }
        Some((elector, acquired_at))
    } else {
        None
    };

    let elector_ref = elector_lease.as_ref().map(|(el, _)| el.as_ref());
    if shutdown.is_cancelled() {
        release_lease_best_effort(elector_ref).await;
        return Ok(());
    }

    metrics.set_leader(true);
    if shutdown.is_cancelled() {
        metrics.set_leader(false);
        release_lease_best_effort(elector_ref).await;
        return Ok(());
    }
    let controller_cancel = shutdown.child_token();
    let renew_stop = shutdown.child_token();

    let renew_task = elector_lease.as_ref().map(|(el, acquired_at)| {
        let el = Arc::clone(el);
        let acquired_at = *acquired_at;
        let metrics = Arc::clone(&metrics);
        let renew_stop = renew_stop.clone();
        let controller_cancel = controller_cancel.clone();
        tokio::spawn(async move {
            el.run_renew_loop(acquired_at, metrics, renew_stop, controller_cancel)
                .await
        })
    });

    let ctx = Arc::new(ReconcileContext {
        api: Arc::new(KubeApiPort::new(client.clone())),
        config: ControllerConfig {
            default_backup_tools_image: config.default_backup_tools_image.clone(),
        },
        metrics: Arc::clone(&metrics),
    });

    run_controllers(
        client,
        config.watch_namespace.as_deref(),
        ctx,
        controller_cancel,
    )
    .await;

    metrics.set_leader(false);
    renew_stop.cancel();

    let lost_leadership = match renew_task {
        Some(handle) => match handle.await {
            Ok(LeaderLoopExit::LostLeadership) => true,
            Ok(LeaderLoopExit::ShutdownRequested) => false,
            Err(err) => {
                tracing::error!(error = %err, "leader lease renew task terminated unexpectedly");
                true
            }
        },
        None => false,
    };

    if !lost_leadership {
        release_lease_best_effort(elector_ref).await;
        Ok(())
    } else {
        Err("lost Kubernetes leader election lease".into())
    }
}

async fn release_lease_best_effort(elector: Option<&LeaseElector<KubeLeasePort>>) {
    let Some(el) = elector else {
        return;
    };
    match tokio::time::timeout(LEASE_RELEASE_TIMEOUT, el.release(Utc::now())).await {
        Ok(Ok(true)) => {
            tracing::info!(
                lease = %el.config().lease_name,
                namespace = %el.config().lease_namespace,
                holder = %el.config().holder_id,
                "released leader election lease cleanly"
            );
        }
        Ok(Ok(false)) => {
            tracing::debug!(
                lease = %el.config().lease_name,
                holder = %el.config().holder_id,
                "leader lease not held by this replica during shutdown release"
            );
        }
        Ok(Err(err)) => {
            tracing::warn!(
                lease = %el.config().lease_name,
                holder = %el.config().holder_id,
                error = %err,
                "failed to release leader lease during shutdown"
            );
        }
        Err(_) => {
            tracing::warn!(
                lease = %el.config().lease_name,
                holder = %el.config().holder_id,
                "timed out releasing leader lease during shutdown"
            );
        }
    }
}
