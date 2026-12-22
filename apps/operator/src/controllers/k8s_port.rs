//! Thin async Kubernetes API port (`K8sApiPort`) and production `KubeApiPort` using Server-Side Apply.

use std::sync::Arc;

use async_trait::async_trait;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{ObjectReference, Pod, Service};
use k8s_openapi::api::networking::v1::{Ingress, NetworkPolicy};
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use kube::api::{
    Api, DeleteParams, DynamicObject, GroupVersionKind, ListParams, Patch, PatchParams, PostParams,
};
use kube::discovery::ApiResource;
use kube::runtime::events::{Event as KubeEvent, EventType as KubeEventType, Recorder, Reporter};
use kube::{Client, ResourceExt};
use serde_json::json;

use crate::builders::FIELD_MANAGER;
use crate::crd::{
    AgiStackBackup, AgiStackBackupStatus, AgiStackCluster, AgiStackClusterStatus, AgiStackRestore,
    AgiStackRestoreStatus, S3BackupDestination,
};

pub use super::remote_cleaner::{RemoteBackupCleaner, S3RemoteBackupCleaner};
use super::{truncate_utf8_bytes, ControllerError};

const MAX_EVENT_NOTE_BYTES: usize = 1000;
const MAX_EVENT_TOKEN_BYTES: usize = 128;

/// Event severity emitted via Kubernetes `events.k8s.io/v1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum K8sEventType {
    Normal,
    Warning,
}

/// Structured Kubernetes Event payload (must never contain secrets).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct K8sEventSpec {
    pub event_type: K8sEventType,
    pub reason: String,
    pub action: String,
    pub message: String,
}

impl K8sEventSpec {
    pub fn normal(
        reason: impl Into<String>,
        action: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            event_type: K8sEventType::Normal,
            reason: reason.into(),
            action: action.into(),
            message: message.into(),
        }
    }

    pub fn warning(
        reason: impl Into<String>,
        action: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            event_type: K8sEventType::Warning,
            reason: reason.into(),
            action: action.into(),
            message: message.into(),
        }
    }
}

/// Thin async abstraction over Kubernetes API and remote backup cleanup operations.
#[async_trait]
pub trait K8sApiPort: Send + Sync {
    async fn get_cluster(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<AgiStackCluster>, ControllerError>;
    async fn update_cluster_status(
        &self,
        cluster: &AgiStackCluster,
        status: AgiStackClusterStatus,
    ) -> Result<AgiStackCluster, ControllerError>;

    async fn get_backup(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<AgiStackBackup>, ControllerError>;
    async fn list_backups(&self, ns: &str) -> Result<Vec<AgiStackBackup>, ControllerError>;
    async fn create_backup(
        &self,
        ns: &str,
        backup: &AgiStackBackup,
    ) -> Result<AgiStackBackup, ControllerError>;
    async fn update_backup_status(
        &self,
        backup: &AgiStackBackup,
        status: AgiStackBackupStatus,
    ) -> Result<AgiStackBackup, ControllerError>;
    async fn patch_backup_finalizers(
        &self,
        ns: &str,
        name: &str,
        finalizers: Vec<String>,
    ) -> Result<AgiStackBackup, ControllerError>;
    async fn delete_backup(&self, ns: &str, name: &str) -> Result<(), ControllerError>;

    async fn get_restore(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<AgiStackRestore>, ControllerError>;
    async fn update_restore_status(
        &self,
        restore: &AgiStackRestore,
        status: AgiStackRestoreStatus,
    ) -> Result<AgiStackRestore, ControllerError>;

    async fn get_deployment(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<Deployment>, ControllerError>;
    async fn apply_deployment(
        &self,
        ns: &str,
        deployment: &Deployment,
    ) -> Result<Deployment, ControllerError>;

    async fn apply_service(&self, ns: &str, service: &Service) -> Result<Service, ControllerError>;

    async fn apply_ingress(&self, ns: &str, ingress: &Ingress) -> Result<Ingress, ControllerError>;
    async fn delete_ingress(&self, ns: &str, name: &str) -> Result<(), ControllerError>;

    async fn get_hpa(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<HorizontalPodAutoscaler>, ControllerError>;
    async fn apply_hpa(
        &self,
        ns: &str,
        hpa: &HorizontalPodAutoscaler,
    ) -> Result<HorizontalPodAutoscaler, ControllerError>;
    async fn delete_hpa(&self, ns: &str, name: &str) -> Result<(), ControllerError>;

    async fn apply_pdb(
        &self,
        ns: &str,
        pdb: &PodDisruptionBudget,
    ) -> Result<PodDisruptionBudget, ControllerError>;
    async fn delete_pdb(&self, ns: &str, name: &str) -> Result<(), ControllerError>;

    async fn apply_network_policy(
        &self,
        ns: &str,
        np: &NetworkPolicy,
    ) -> Result<NetworkPolicy, ControllerError>;
    async fn delete_network_policy(&self, ns: &str, name: &str) -> Result<(), ControllerError>;

    async fn apply_service_monitor(
        &self,
        ns: &str,
        name: &str,
        service_monitor: &serde_json::Value,
    ) -> Result<(), ControllerError>;
    async fn delete_service_monitor(&self, ns: &str, name: &str) -> Result<(), ControllerError>;

    async fn get_job(&self, ns: &str, name: &str) -> Result<Option<Job>, ControllerError>;
    async fn create_job(&self, ns: &str, job: &Job) -> Result<Job, ControllerError>;
    async fn get_job_termination_message(
        &self,
        ns: &str,
        job_name: &str,
    ) -> Result<Option<String>, ControllerError>;

    async fn emit_event(
        &self,
        regarding: &ObjectReference,
        event: K8sEventSpec,
    ) -> Result<(), ControllerError>;

    async fn delete_remote_backup_prefix(
        &self,
        ns: &str,
        dest: &S3BackupDestination,
        backup_prefix: &str,
    ) -> Result<u64, ControllerError>;
}

/// Production [`K8sApiPort`] backed by `kube::Client` using Server-Side Apply (`agistack-operator`).
#[derive(Clone)]
pub struct KubeApiPort {
    client: Client,
    recorder: Recorder,
    remote_cleaner: Arc<dyn RemoteBackupCleaner>,
}

impl KubeApiPort {
    pub fn new(client: Client) -> Self {
        let cleaner = Arc::new(S3RemoteBackupCleaner::new(client.clone()));
        Self::with_remote_cleaner(client, cleaner)
    }

    pub fn with_remote_cleaner(
        client: Client,
        remote_cleaner: Arc<dyn RemoteBackupCleaner>,
    ) -> Self {
        let reporter = Reporter {
            controller: FIELD_MANAGER.to_string(),
            instance: std::env::var("POD_NAME")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        };
        let recorder = Recorder::new(client.clone(), reporter);
        Self {
            client,
            recorder,
            remote_cleaner,
        }
    }

    fn ssa_params() -> PatchParams {
        PatchParams::apply(FIELD_MANAGER).force()
    }

    fn service_monitor_api(&self, ns: &str) -> Api<DynamicObject> {
        let gvk = GroupVersionKind::gvk("monitoring.coreos.com", "v1", "ServiceMonitor");
        let ar = ApiResource::from_gvk(&gvk);
        Api::namespaced_with(self.client.clone(), ns, &ar)
    }
}

pub(crate) fn map_kube_err(err: kube::Error) -> ControllerError {
    match err {
        kube::Error::Api(ref status) if status.is_conflict() => {
            ControllerError::Conflict(status.message.clone())
        }
        other => ControllerError::Api(other.to_string()),
    }
}

fn ignore_not_found<T>(res: Result<T, kube::Error>) -> Result<(), ControllerError> {
    match res {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(ref status)) if status.is_not_found() => Ok(()),
        Err(err) => Err(map_kube_err(err)),
    }
}

fn is_kube_already_exists(err: &kube::Error) -> bool {
    matches!(err, kube::Error::Api(status) if status.is_already_exists())
}

#[async_trait]
impl K8sApiPort for KubeApiPort {
    async fn get_cluster(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<AgiStackCluster>, ControllerError> {
        let api: Api<AgiStackCluster> = Api::namespaced(self.client.clone(), ns);
        api.get_opt(name).await.map_err(map_kube_err)
    }

    async fn update_cluster_status(
        &self,
        cluster: &AgiStackCluster,
        status: AgiStackClusterStatus,
    ) -> Result<AgiStackCluster, ControllerError> {
        let ns = cluster.namespace().unwrap_or_else(|| "default".to_string());
        let name = cluster.name_any();
        let api: Api<AgiStackCluster> = Api::namespaced(self.client.clone(), &ns);
        let mut updated = cluster.clone();
        updated.status = Some(status);
        api.replace_status(&name, &PostParams::default(), &updated)
            .await
            .map_err(map_kube_err)
    }

    async fn get_backup(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<AgiStackBackup>, ControllerError> {
        let api: Api<AgiStackBackup> = Api::namespaced(self.client.clone(), ns);
        api.get_opt(name).await.map_err(map_kube_err)
    }

    async fn list_backups(&self, ns: &str) -> Result<Vec<AgiStackBackup>, ControllerError> {
        let api: Api<AgiStackBackup> = Api::namespaced(self.client.clone(), ns);
        api.list(&ListParams::default())
            .await
            .map(|list| list.items)
            .map_err(map_kube_err)
    }

    async fn create_backup(
        &self,
        ns: &str,
        backup: &AgiStackBackup,
    ) -> Result<AgiStackBackup, ControllerError> {
        let api: Api<AgiStackBackup> = Api::namespaced(self.client.clone(), ns);
        match api.create(&PostParams::default(), backup).await {
            Ok(created) => Ok(created),
            Err(err) if is_kube_already_exists(&err) => {
                api.get(&backup.name_any()).await.map_err(map_kube_err)
            }
            Err(err) => Err(map_kube_err(err)),
        }
    }

    async fn update_backup_status(
        &self,
        backup: &AgiStackBackup,
        status: AgiStackBackupStatus,
    ) -> Result<AgiStackBackup, ControllerError> {
        let ns = backup.namespace().unwrap_or_else(|| "default".to_string());
        let name = backup.name_any();
        let api: Api<AgiStackBackup> = Api::namespaced(self.client.clone(), &ns);
        let mut updated = backup.clone();
        updated.status = Some(status);
        api.replace_status(&name, &PostParams::default(), &updated)
            .await
            .map_err(map_kube_err)
    }

    async fn patch_backup_finalizers(
        &self,
        ns: &str,
        name: &str,
        finalizers: Vec<String>,
    ) -> Result<AgiStackBackup, ControllerError> {
        let api: Api<AgiStackBackup> = Api::namespaced(self.client.clone(), ns);
        let patch = json!({ "metadata": { "finalizers": finalizers } });
        api.patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await
            .map_err(map_kube_err)
    }

    async fn delete_backup(&self, ns: &str, name: &str) -> Result<(), ControllerError> {
        let api: Api<AgiStackBackup> = Api::namespaced(self.client.clone(), ns);
        ignore_not_found(api.delete(name, &DeleteParams::background()).await)
    }

    async fn get_restore(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<AgiStackRestore>, ControllerError> {
        let api: Api<AgiStackRestore> = Api::namespaced(self.client.clone(), ns);
        api.get_opt(name).await.map_err(map_kube_err)
    }

    async fn update_restore_status(
        &self,
        restore: &AgiStackRestore,
        status: AgiStackRestoreStatus,
    ) -> Result<AgiStackRestore, ControllerError> {
        let ns = restore.namespace().unwrap_or_else(|| "default".to_string());
        let name = restore.name_any();
        let api: Api<AgiStackRestore> = Api::namespaced(self.client.clone(), &ns);
        let mut updated = restore.clone();
        updated.status = Some(status);
        api.replace_status(&name, &PostParams::default(), &updated)
            .await
            .map_err(map_kube_err)
    }

    async fn get_deployment(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<Deployment>, ControllerError> {
        let api: Api<Deployment> = Api::namespaced(self.client.clone(), ns);
        api.get_opt(name).await.map_err(map_kube_err)
    }

    async fn apply_deployment(
        &self,
        ns: &str,
        deployment: &Deployment,
    ) -> Result<Deployment, ControllerError> {
        let api: Api<Deployment> = Api::namespaced(self.client.clone(), ns);
        api.patch(
            &deployment.name_any(),
            &Self::ssa_params(),
            &Patch::Apply(deployment),
        )
        .await
        .map_err(map_kube_err)
    }

    async fn apply_service(&self, ns: &str, service: &Service) -> Result<Service, ControllerError> {
        let api: Api<Service> = Api::namespaced(self.client.clone(), ns);
        api.patch(
            &service.name_any(),
            &Self::ssa_params(),
            &Patch::Apply(service),
        )
        .await
        .map_err(map_kube_err)
    }

    async fn apply_ingress(&self, ns: &str, ingress: &Ingress) -> Result<Ingress, ControllerError> {
        let api: Api<Ingress> = Api::namespaced(self.client.clone(), ns);
        api.patch(
            &ingress.name_any(),
            &Self::ssa_params(),
            &Patch::Apply(ingress),
        )
        .await
        .map_err(map_kube_err)
    }

    async fn delete_ingress(&self, ns: &str, name: &str) -> Result<(), ControllerError> {
        let api: Api<Ingress> = Api::namespaced(self.client.clone(), ns);
        ignore_not_found(api.delete(name, &DeleteParams::background()).await)
    }

    async fn get_hpa(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<HorizontalPodAutoscaler>, ControllerError> {
        let api: Api<HorizontalPodAutoscaler> = Api::namespaced(self.client.clone(), ns);
        api.get_opt(name).await.map_err(map_kube_err)
    }

    async fn apply_hpa(
        &self,
        ns: &str,
        hpa: &HorizontalPodAutoscaler,
    ) -> Result<HorizontalPodAutoscaler, ControllerError> {
        let api: Api<HorizontalPodAutoscaler> = Api::namespaced(self.client.clone(), ns);
        api.patch(&hpa.name_any(), &Self::ssa_params(), &Patch::Apply(hpa))
            .await
            .map_err(map_kube_err)
    }

    async fn delete_hpa(&self, ns: &str, name: &str) -> Result<(), ControllerError> {
        let api: Api<HorizontalPodAutoscaler> = Api::namespaced(self.client.clone(), ns);
        ignore_not_found(api.delete(name, &DeleteParams::background()).await)
    }

    async fn apply_pdb(
        &self,
        ns: &str,
        pdb: &PodDisruptionBudget,
    ) -> Result<PodDisruptionBudget, ControllerError> {
        let api: Api<PodDisruptionBudget> = Api::namespaced(self.client.clone(), ns);
        api.patch(&pdb.name_any(), &Self::ssa_params(), &Patch::Apply(pdb))
            .await
            .map_err(map_kube_err)
    }

    async fn delete_pdb(&self, ns: &str, name: &str) -> Result<(), ControllerError> {
        let api: Api<PodDisruptionBudget> = Api::namespaced(self.client.clone(), ns);
        ignore_not_found(api.delete(name, &DeleteParams::background()).await)
    }

    async fn apply_network_policy(
        &self,
        ns: &str,
        np: &NetworkPolicy,
    ) -> Result<NetworkPolicy, ControllerError> {
        let api: Api<NetworkPolicy> = Api::namespaced(self.client.clone(), ns);
        api.patch(&np.name_any(), &Self::ssa_params(), &Patch::Apply(np))
            .await
            .map_err(map_kube_err)
    }

    async fn delete_network_policy(&self, ns: &str, name: &str) -> Result<(), ControllerError> {
        let api: Api<NetworkPolicy> = Api::namespaced(self.client.clone(), ns);
        ignore_not_found(api.delete(name, &DeleteParams::background()).await)
    }

    async fn apply_service_monitor(
        &self,
        ns: &str,
        name: &str,
        service_monitor: &serde_json::Value,
    ) -> Result<(), ControllerError> {
        let api = self.service_monitor_api(ns);
        api.patch(name, &Self::ssa_params(), &Patch::Apply(service_monitor))
            .await
            .map(|_| ())
            .map_err(map_kube_err)
    }

    async fn delete_service_monitor(&self, ns: &str, name: &str) -> Result<(), ControllerError> {
        let api = self.service_monitor_api(ns);
        ignore_not_found(api.delete(name, &DeleteParams::background()).await)
    }

    async fn get_job(&self, ns: &str, name: &str) -> Result<Option<Job>, ControllerError> {
        let api: Api<Job> = Api::namespaced(self.client.clone(), ns);
        api.get_opt(name).await.map_err(map_kube_err)
    }

    async fn create_job(&self, ns: &str, job: &Job) -> Result<Job, ControllerError> {
        let api: Api<Job> = Api::namespaced(self.client.clone(), ns);
        match api.create(&PostParams::default(), job).await {
            Ok(created) => Ok(created),
            Err(err) if is_kube_already_exists(&err) => {
                api.get(&job.name_any()).await.map_err(map_kube_err)
            }
            Err(err) => Err(map_kube_err(err)),
        }
    }

    async fn get_job_termination_message(
        &self,
        ns: &str,
        job_name: &str,
    ) -> Result<Option<String>, ControllerError> {
        let pods_api: Api<Pod> = Api::namespaced(self.client.clone(), ns);
        let lp = ListParams::default().labels(&format!("job-name={job_name}"));
        let pods = pods_api.list(&lp).await.map_err(map_kube_err)?;

        let mut best: Option<(i64, String)> = None;
        for pod in pods.items {
            let pod_ts = pod
                .metadata
                .creation_timestamp
                .as_ref()
                .map(|t| t.0.as_second())
                .unwrap_or(0);
            let Some(statuses) = pod.status.and_then(|s| s.container_statuses) else {
                continue;
            };
            for cs in statuses {
                let Some(terminated) = cs.state.and_then(|st| st.terminated) else {
                    continue;
                };
                let Some(msg) = terminated
                    .message
                    .map(|m| m.trim().to_string())
                    .filter(|m| !m.is_empty())
                else {
                    continue;
                };
                let fin_ts = terminated
                    .finished_at
                    .as_ref()
                    .map(|t| t.0.as_second())
                    .unwrap_or(pod_ts);
                if best.as_ref().is_none_or(|(prev, _)| fin_ts >= *prev) {
                    best = Some((fin_ts, msg));
                }
            }
        }
        Ok(best.map(|(_, msg)| msg))
    }

    async fn emit_event(
        &self,
        regarding: &ObjectReference,
        event: K8sEventSpec,
    ) -> Result<(), ControllerError> {
        let kube_ev = KubeEvent {
            type_: match event.event_type {
                K8sEventType::Normal => KubeEventType::Normal,
                K8sEventType::Warning => KubeEventType::Warning,
            },
            reason: truncate_utf8_bytes(&event.reason, MAX_EVENT_TOKEN_BYTES),
            note: Some(truncate_utf8_bytes(&event.message, MAX_EVENT_NOTE_BYTES)),
            action: truncate_utf8_bytes(&event.action, MAX_EVENT_TOKEN_BYTES),
            secondary: None,
        };
        if let Err(err) = self.recorder.publish(&kube_ev, regarding).await {
            tracing::warn!(error = %err, reason = %event.reason, "failed to publish Kubernetes Event");
        }
        Ok(())
    }

    async fn delete_remote_backup_prefix(
        &self,
        ns: &str,
        dest: &S3BackupDestination,
        backup_prefix: &str,
    ) -> Result<u64, ControllerError> {
        self.remote_cleaner
            .delete_prefix(ns, dest, backup_prefix)
            .await
    }
}
