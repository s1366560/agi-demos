//! Deterministic in-memory `FakeK8sApiPort` for reconciler state-machine unit tests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use k8s_openapi::api::apps::v1::{Deployment, DeploymentCondition, DeploymentStatus};
use k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler;
use k8s_openapi::api::batch::v1::{Job, JobCondition, JobStatus};
use k8s_openapi::api::core::v1::{ObjectReference, Service};
use k8s_openapi::api::networking::v1::{Ingress, NetworkPolicy};
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::ResourceExt;

use crate::crd::{
    AgiStackBackup, AgiStackBackupStatus, AgiStackCluster, AgiStackClusterStatus, AgiStackRestore,
    AgiStackRestoreStatus, S3BackupDestination,
};

use super::k8s_port::{K8sApiPort, K8sEventSpec};
use super::remote_cleaner::validate_remote_cleanup_prefix;
use super::ControllerError;

type Key = (String, String);

#[derive(Clone, Debug, PartialEq)]
pub struct RecordedEvent {
    pub regarding: ObjectReference,
    pub event: K8sEventSpec,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedRemoteCleanup {
    pub namespace: String,
    pub destination: S3BackupDestination,
    pub prefix: String,
}

#[derive(Default)]
struct FakeState {
    next_rv: u64,
    clusters: BTreeMap<Key, AgiStackCluster>,
    backups: BTreeMap<Key, AgiStackBackup>,
    restores: BTreeMap<Key, AgiStackRestore>,
    deployments: BTreeMap<Key, Deployment>,
    deployment_operator_owns_replicas: BTreeMap<Key, bool>,
    applied_deployments: Vec<Deployment>,
    services: BTreeMap<Key, Service>,
    ingresses: BTreeMap<Key, Ingress>,
    hpas: BTreeMap<Key, HorizontalPodAutoscaler>,
    pdbs: BTreeMap<Key, PodDisruptionBudget>,
    network_policies: BTreeMap<Key, NetworkPolicy>,
    service_monitors: BTreeMap<Key, serde_json::Value>,
    jobs: BTreeMap<Key, Job>,
    job_termination_messages: BTreeMap<Key, String>,
    events: Vec<RecordedEvent>,
    remote_cleanups: Vec<RecordedRemoteCleanup>,
    remote_cleanup_error: Option<String>,
    remote_cleanup_deleted_count: u64,
}

impl FakeState {
    fn bump_rv(&mut self) -> String {
        self.next_rv += 1;
        self.next_rv.to_string()
    }
}

fn key(ns: &str, name: &str) -> Key {
    (ns.to_string(), name.to_string())
}

fn utc_to_k8s_time(dt: DateTime<Utc>) -> Time {
    let ts = k8s_openapi::jiff::Timestamp::from_second(dt.timestamp())
        .unwrap_or(k8s_openapi::jiff::Timestamp::UNIX_EPOCH);
    Time(ts)
}

/// Deterministic in-memory [`K8sApiPort`] implementation for state-machine testing.
#[derive(Clone, Default)]
pub struct FakeK8sApiPort {
    state: Arc<Mutex<FakeState>>,
}

impl FakeK8sApiPort {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeState {
                remote_cleanup_deleted_count: 3,
                ..Default::default()
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().expect("lock fake k8s")
    }

    pub fn put_cluster(&self, mut cluster: AgiStackCluster) -> AgiStackCluster {
        let mut st = self.lock();
        let ns = cluster.namespace().unwrap_or_else(|| "default".to_string());
        let name = cluster.name_any();
        cluster.metadata.namespace = Some(ns.clone());
        cluster.metadata.resource_version = Some(st.bump_rv());
        cluster
            .metadata
            .uid
            .get_or_insert_with(|| format!("uid-cluster-{name}"));
        cluster.metadata.generation.get_or_insert(1);
        st.clusters.insert((ns, name), cluster.clone());
        cluster
    }

    pub fn update_cluster_spec<F>(&self, ns: &str, name: &str, mutate: F) -> AgiStackCluster
    where
        F: FnOnce(&mut AgiStackCluster),
    {
        let mut st = self.lock();
        let rv = st.bump_rv();
        let cluster = st.clusters.get_mut(&key(ns, name)).expect("cluster exists");
        mutate(cluster);
        cluster.metadata.generation = Some(cluster.metadata.generation.unwrap_or(1) + 1);
        cluster.metadata.resource_version = Some(rv);
        cluster.clone()
    }

    pub fn cluster(&self, ns: &str, name: &str) -> AgiStackCluster {
        self.lock()
            .clusters
            .get(&key(ns, name))
            .cloned()
            .expect("cluster exists")
    }

    pub fn put_backup(&self, mut backup: AgiStackBackup) -> AgiStackBackup {
        let mut st = self.lock();
        let ns = backup.namespace().unwrap_or_else(|| "default".to_string());
        let name = backup.name_any();
        backup.metadata.namespace = Some(ns.clone());
        backup.metadata.resource_version = Some(st.bump_rv());
        backup
            .metadata
            .uid
            .get_or_insert_with(|| format!("uid-backup-{name}"));
        backup.metadata.generation.get_or_insert(1);
        st.backups.insert((ns, name), backup.clone());
        backup
    }

    pub fn backup(&self, ns: &str, name: &str) -> Option<AgiStackBackup> {
        self.lock().backups.get(&key(ns, name)).cloned()
    }

    pub fn remove_backup_immediately(&self, ns: &str, name: &str) {
        self.lock().backups.remove(&key(ns, name));
    }

    pub fn all_backups(&self, ns: &str) -> Vec<AgiStackBackup> {
        self.lock()
            .backups
            .iter()
            .filter(|((k_ns, _), _)| k_ns == ns)
            .map(|(_, b)| b.clone())
            .collect()
    }

    pub fn put_restore(&self, mut restore: AgiStackRestore) -> AgiStackRestore {
        let mut st = self.lock();
        let ns = restore.namespace().unwrap_or_else(|| "default".to_string());
        let name = restore.name_any();
        restore.metadata.namespace = Some(ns.clone());
        restore.metadata.resource_version = Some(st.bump_rv());
        restore
            .metadata
            .uid
            .get_or_insert_with(|| format!("uid-restore-{name}"));
        restore.metadata.generation.get_or_insert(1);
        st.restores.insert((ns, name), restore.clone());
        restore
    }

    pub fn restore(&self, ns: &str, name: &str) -> Option<AgiStackRestore> {
        self.lock().restores.get(&key(ns, name)).cloned()
    }

    pub fn delete_restore(&self, ns: &str, name: &str) {
        self.lock().restores.remove(&key(ns, name));
    }

    pub fn deployment(&self, ns: &str, name: &str) -> Option<Deployment> {
        self.lock().deployments.get(&key(ns, name)).cloned()
    }

    pub fn applied_deployments(&self) -> Vec<Deployment> {
        self.lock().applied_deployments.clone()
    }

    pub fn set_deployment_status(
        &self,
        ns: &str,
        name: &str,
        replicas: i32,
        updated_replicas: i32,
        ready_replicas: i32,
    ) {
        let mut st = self.lock();
        let dep = st.deployments.get_mut(&key(ns, name)).expect("dep exists");
        let gen = dep.metadata.generation;
        let unavailable = (replicas - ready_replicas).max(0);
        dep.status = Some(DeploymentStatus {
            observed_generation: gen,
            replicas: Some(replicas),
            updated_replicas: Some(updated_replicas),
            ready_replicas: Some(ready_replicas),
            available_replicas: Some(ready_replicas),
            unavailable_replicas: Some(unavailable),
            ..Default::default()
        });
    }

    pub fn set_deployment_raw_status(&self, ns: &str, name: &str, status: DeploymentStatus) {
        let mut st = self.lock();
        let dep = st.deployments.get_mut(&key(ns, name)).expect("dep exists");
        dep.status = Some(status);
    }

    pub fn set_deployment_observed_generation(&self, ns: &str, name: &str, observed_gen: i64) {
        let mut st = self.lock();
        let dep = st.deployments.get_mut(&key(ns, name)).expect("dep exists");
        dep.status
            .get_or_insert_with(Default::default)
            .observed_generation = Some(observed_gen);
    }

    pub fn set_deployment_progress_deadline_exceeded(&self, ns: &str, name: &str) {
        let mut st = self.lock();
        let dep = st.deployments.get_mut(&key(ns, name)).expect("dep exists");
        dep.status.get_or_insert_with(Default::default).conditions =
            Some(vec![DeploymentCondition {
                type_: "Progressing".to_string(),
                status: "False".to_string(),
                reason: Some("ProgressDeadlineExceeded".to_string()),
                message: Some("ReplicaSet has timed out progressing.".to_string()),
                ..Default::default()
            }]);
    }

    pub fn set_deployment_hpa_replicas(&self, ns: &str, name: &str, replicas: i32) {
        let mut st = self.lock();
        let k = key(ns, name);
        if let Some(dep) = st.deployments.get_mut(&k) {
            if let Some(spec) = dep.spec.as_mut() {
                spec.replicas = Some(replicas);
            }
        }
        st.deployment_operator_owns_replicas.insert(k, false);
    }

    pub fn service(&self, ns: &str, name: &str) -> Option<Service> {
        self.lock().services.get(&key(ns, name)).cloned()
    }

    pub fn ingress(&self, ns: &str, name: &str) -> Option<Ingress> {
        self.lock().ingresses.get(&key(ns, name)).cloned()
    }

    pub fn hpa(&self, ns: &str, name: &str) -> Option<HorizontalPodAutoscaler> {
        self.lock().hpas.get(&key(ns, name)).cloned()
    }

    pub fn pdb(&self, ns: &str, name: &str) -> Option<PodDisruptionBudget> {
        self.lock().pdbs.get(&key(ns, name)).cloned()
    }

    pub fn job(&self, ns: &str, name: &str) -> Option<Job> {
        self.lock().jobs.get(&key(ns, name)).cloned()
    }

    pub fn all_jobs(&self, ns: &str) -> Vec<Job> {
        self.lock()
            .jobs
            .iter()
            .filter(|((k_ns, _), _)| k_ns == ns)
            .map(|(_, j)| j.clone())
            .collect()
    }

    pub fn mark_job_succeeded(&self, ns: &str, name: &str, termination_message: Option<String>) {
        let mut st = self.lock();
        let k = key(ns, name);
        let job = st.jobs.get_mut(&k).expect("job exists");
        job.status = Some(JobStatus {
            succeeded: Some(1),
            conditions: Some(vec![JobCondition {
                type_: "Complete".to_string(),
                status: "True".to_string(),
                ..Default::default()
            }]),
            ..Default::default()
        });
        if let Some(msg) = termination_message {
            st.job_termination_messages.insert(k, msg);
        }
    }

    pub fn mark_job_failed(
        &self,
        ns: &str,
        name: &str,
        reason: &str,
        termination_message: Option<String>,
    ) {
        let mut st = self.lock();
        let k = key(ns, name);
        let job = st.jobs.get_mut(&k).expect("job exists");
        job.status = Some(JobStatus {
            failed: Some(3),
            conditions: Some(vec![JobCondition {
                type_: "Failed".to_string(),
                status: "True".to_string(),
                reason: Some("BackoffLimitExceeded".to_string()),
                message: Some(reason.to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        });
        if let Some(msg) = termination_message {
            st.job_termination_messages.insert(k, msg);
        }
    }

    pub fn set_remote_cleanup_error(&self, err: Option<String>) {
        self.lock().remote_cleanup_error = err;
    }

    pub fn remote_cleanups(&self) -> Vec<RecordedRemoteCleanup> {
        self.lock().remote_cleanups.clone()
    }

    pub fn events(&self) -> Vec<RecordedEvent> {
        self.lock().events.clone()
    }

    pub fn mark_backup_deleting(&self, ns: &str, name: &str, now: DateTime<Utc>) {
        if let Some(backup) = self.lock().backups.get_mut(&key(ns, name)) {
            backup.metadata.deletion_timestamp = Some(utc_to_k8s_time(now));
        }
    }
}

#[async_trait]
impl K8sApiPort for FakeK8sApiPort {
    async fn get_cluster(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<AgiStackCluster>, ControllerError> {
        Ok(self.lock().clusters.get(&key(ns, name)).cloned())
    }

    async fn update_cluster_status(
        &self,
        cluster: &AgiStackCluster,
        status: AgiStackClusterStatus,
    ) -> Result<AgiStackCluster, ControllerError> {
        let mut st = self.lock();
        let ns = cluster.namespace().unwrap_or_else(|| "default".to_string());
        let name = cluster.name_any();
        let k = (ns, name.clone());
        let current = st
            .clusters
            .get(&k)
            .ok_or_else(|| ControllerError::Api(format!("cluster '{name}' not found")))?;
        if let (Some(expected_rv), Some(actual_rv)) = (
            cluster.metadata.resource_version.as_deref(),
            current.metadata.resource_version.as_deref(),
        ) {
            if expected_rv != actual_rv {
                return Err(ControllerError::Conflict(format!(
                    "cluster '{name}' resourceVersion mismatch: expected {expected_rv}, actual {actual_rv}"
                )));
            }
        }
        let mut updated = current.clone();
        updated.status = Some(status);
        updated.metadata.resource_version = Some(st.bump_rv());
        st.clusters.insert(k, updated.clone());
        Ok(updated)
    }

    async fn get_backup(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<AgiStackBackup>, ControllerError> {
        Ok(self.lock().backups.get(&key(ns, name)).cloned())
    }

    async fn list_backups(&self, ns: &str) -> Result<Vec<AgiStackBackup>, ControllerError> {
        Ok(self.all_backups(ns))
    }

    async fn create_backup(
        &self,
        ns: &str,
        backup: &AgiStackBackup,
    ) -> Result<AgiStackBackup, ControllerError> {
        let mut st = self.lock();
        let name = backup.name_any();
        let k = key(ns, &name);
        if let Some(existing) = st.backups.get(&k) {
            return Ok(existing.clone());
        }
        let mut created = backup.clone();
        created.metadata.namespace = Some(ns.to_string());
        created.metadata.resource_version = Some(st.bump_rv());
        created
            .metadata
            .uid
            .get_or_insert_with(|| format!("uid-backup-{name}"));
        created.metadata.generation.get_or_insert(1);
        st.backups.insert(k, created.clone());
        Ok(created)
    }

    async fn update_backup_status(
        &self,
        backup: &AgiStackBackup,
        status: AgiStackBackupStatus,
    ) -> Result<AgiStackBackup, ControllerError> {
        let mut st = self.lock();
        let ns = backup.namespace().unwrap_or_else(|| "default".to_string());
        let name = backup.name_any();
        let k = (ns, name.clone());
        let current = st
            .backups
            .get(&k)
            .ok_or_else(|| ControllerError::Api(format!("backup '{name}' not found")))?;
        let mut updated = current.clone();
        updated.status = Some(status);
        updated.metadata.resource_version = Some(st.bump_rv());
        st.backups.insert(k, updated.clone());
        Ok(updated)
    }

    async fn patch_backup_finalizers(
        &self,
        ns: &str,
        name: &str,
        finalizers: Vec<String>,
    ) -> Result<AgiStackBackup, ControllerError> {
        let mut st = self.lock();
        let k = key(ns, name);
        let current = st
            .backups
            .get(&k)
            .ok_or_else(|| ControllerError::Api(format!("backup '{name}' not found")))?;
        let mut updated = current.clone();
        updated.metadata.finalizers = (!finalizers.is_empty()).then_some(finalizers);
        updated.metadata.resource_version = Some(st.bump_rv());
        if updated.metadata.deletion_timestamp.is_some()
            && updated
                .metadata
                .finalizers
                .as_deref()
                .unwrap_or_default()
                .is_empty()
        {
            st.backups.remove(&k);
        } else {
            st.backups.insert(k, updated.clone());
        }
        Ok(updated)
    }

    async fn delete_backup(&self, ns: &str, name: &str) -> Result<(), ControllerError> {
        let mut st = self.lock();
        let k = key(ns, name);
        if let Some(existing) = st.backups.get_mut(&k) {
            let has_fin = !existing
                .metadata
                .finalizers
                .as_deref()
                .unwrap_or_default()
                .is_empty();
            if has_fin {
                existing
                    .metadata
                    .deletion_timestamp
                    .get_or_insert_with(|| utc_to_k8s_time(Utc::now()));
            } else {
                st.backups.remove(&k);
            }
        }
        Ok(())
    }

    async fn get_restore(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<AgiStackRestore>, ControllerError> {
        Ok(self.lock().restores.get(&key(ns, name)).cloned())
    }

    async fn update_restore_status(
        &self,
        restore: &AgiStackRestore,
        status: AgiStackRestoreStatus,
    ) -> Result<AgiStackRestore, ControllerError> {
        let mut st = self.lock();
        let ns = restore.namespace().unwrap_or_else(|| "default".to_string());
        let name = restore.name_any();
        let k = (ns, name.clone());
        let current = st
            .restores
            .get(&k)
            .ok_or_else(|| ControllerError::Api(format!("restore '{name}' not found")))?;
        let mut updated = current.clone();
        updated.status = Some(status);
        updated.metadata.resource_version = Some(st.bump_rv());
        st.restores.insert(k, updated.clone());
        Ok(updated)
    }

    async fn get_deployment(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<Deployment>, ControllerError> {
        Ok(self.lock().deployments.get(&key(ns, name)).cloned())
    }

    async fn apply_deployment(
        &self,
        ns: &str,
        deployment: &Deployment,
    ) -> Result<Deployment, ControllerError> {
        let mut st = self.lock();
        let k = key(ns, &deployment.name_any());
        st.applied_deployments.push(deployment.clone());

        let existing = st.deployments.get(&k).cloned();
        let prev_op_owned = st
            .deployment_operator_owns_replicas
            .get(&k)
            .copied()
            .unwrap_or(false);
        let mut merged = deployment.clone();
        merged.metadata.namespace = Some(ns.to_string());

        match merged.spec.as_ref().and_then(|s| s.replicas) {
            Some(_) => {
                st.deployment_operator_owns_replicas.insert(k.clone(), true);
            }
            None => {
                let existing_replicas = existing
                    .as_ref()
                    .and_then(|d| d.spec.as_ref())
                    .and_then(|s| s.replicas);
                let resolved = if !prev_op_owned {
                    existing_replicas.or(Some(1))
                } else {
                    Some(1)
                };
                if let Some(spec) = merged.spec.as_mut() {
                    spec.replicas = resolved;
                }
                st.deployment_operator_owns_replicas
                    .insert(k.clone(), false);
            }
        }

        let spec_changed = existing
            .as_ref()
            .map(|e| e.spec != merged.spec)
            .unwrap_or(true);
        let prev_gen = existing
            .as_ref()
            .and_then(|e| e.metadata.generation)
            .unwrap_or(0);
        merged.metadata.generation = Some(if spec_changed {
            prev_gen + 1
        } else {
            prev_gen.max(1)
        });
        merged.status = existing.and_then(|e| e.status);
        st.deployments.insert(k, merged.clone());
        Ok(merged)
    }

    async fn apply_service(&self, ns: &str, service: &Service) -> Result<Service, ControllerError> {
        self.lock()
            .services
            .insert(key(ns, &service.name_any()), service.clone());
        Ok(service.clone())
    }

    async fn apply_ingress(&self, ns: &str, ingress: &Ingress) -> Result<Ingress, ControllerError> {
        self.lock()
            .ingresses
            .insert(key(ns, &ingress.name_any()), ingress.clone());
        Ok(ingress.clone())
    }

    async fn delete_ingress(&self, ns: &str, name: &str) -> Result<(), ControllerError> {
        self.lock().ingresses.remove(&key(ns, name));
        Ok(())
    }

    async fn get_hpa(
        &self,
        ns: &str,
        name: &str,
    ) -> Result<Option<HorizontalPodAutoscaler>, ControllerError> {
        Ok(self.lock().hpas.get(&key(ns, name)).cloned())
    }

    async fn apply_hpa(
        &self,
        ns: &str,
        hpa: &HorizontalPodAutoscaler,
    ) -> Result<HorizontalPodAutoscaler, ControllerError> {
        self.lock()
            .hpas
            .insert(key(ns, &hpa.name_any()), hpa.clone());
        Ok(hpa.clone())
    }

    async fn delete_hpa(&self, ns: &str, name: &str) -> Result<(), ControllerError> {
        self.lock().hpas.remove(&key(ns, name));
        Ok(())
    }

    async fn apply_pdb(
        &self,
        ns: &str,
        pdb: &PodDisruptionBudget,
    ) -> Result<PodDisruptionBudget, ControllerError> {
        self.lock()
            .pdbs
            .insert(key(ns, &pdb.name_any()), pdb.clone());
        Ok(pdb.clone())
    }

    async fn delete_pdb(&self, ns: &str, name: &str) -> Result<(), ControllerError> {
        self.lock().pdbs.remove(&key(ns, name));
        Ok(())
    }

    async fn apply_network_policy(
        &self,
        ns: &str,
        np: &NetworkPolicy,
    ) -> Result<NetworkPolicy, ControllerError> {
        self.lock()
            .network_policies
            .insert(key(ns, &np.name_any()), np.clone());
        Ok(np.clone())
    }

    async fn delete_network_policy(&self, ns: &str, name: &str) -> Result<(), ControllerError> {
        self.lock().network_policies.remove(&key(ns, name));
        Ok(())
    }

    async fn apply_service_monitor(
        &self,
        ns: &str,
        name: &str,
        service_monitor: &serde_json::Value,
    ) -> Result<(), ControllerError> {
        self.lock()
            .service_monitors
            .insert(key(ns, name), service_monitor.clone());
        Ok(())
    }

    async fn delete_service_monitor(&self, ns: &str, name: &str) -> Result<(), ControllerError> {
        self.lock().service_monitors.remove(&key(ns, name));
        Ok(())
    }

    async fn get_job(&self, ns: &str, name: &str) -> Result<Option<Job>, ControllerError> {
        Ok(self.lock().jobs.get(&key(ns, name)).cloned())
    }

    async fn create_job(&self, ns: &str, job: &Job) -> Result<Job, ControllerError> {
        let mut st = self.lock();
        let k = key(ns, &job.name_any());
        if let Some(existing) = st.jobs.get(&k) {
            return Ok(existing.clone());
        }
        let mut created = job.clone();
        created.metadata.namespace = Some(ns.to_string());
        st.jobs.insert(k, created.clone());
        Ok(created)
    }

    async fn get_job_termination_message(
        &self,
        ns: &str,
        job_name: &str,
    ) -> Result<Option<String>, ControllerError> {
        Ok(self
            .lock()
            .job_termination_messages
            .get(&key(ns, job_name))
            .cloned())
    }

    async fn emit_event(
        &self,
        regarding: &ObjectReference,
        event: K8sEventSpec,
    ) -> Result<(), ControllerError> {
        self.lock().events.push(RecordedEvent {
            regarding: regarding.clone(),
            event,
        });
        Ok(())
    }

    async fn delete_remote_backup_prefix(
        &self,
        ns: &str,
        dest: &S3BackupDestination,
        backup_prefix: &str,
    ) -> Result<u64, ControllerError> {
        let norm = validate_remote_cleanup_prefix(dest, backup_prefix)?;
        let mut st = self.lock();
        if let Some(ref err) = st.remote_cleanup_error {
            return Err(ControllerError::S3Cleanup(err.clone()));
        }
        st.remote_cleanups.push(RecordedRemoteCleanup {
            namespace: ns.to_string(),
            destination: dest.clone(),
            prefix: norm,
        });
        Ok(st.remote_cleanup_deleted_count)
    }
}
