//! `AgiStackCluster` (`agistack.io/v1alpha1`) custom resource definition and core spec types.

use agistack_storage_s3::{validate_bucket_name, validate_endpoint_url, validate_key_prefix};
use agistack_vault_auth::TenantRole;
use k8s_openapi::api::core::v1::{EnvVar, ResourceRequirements};
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use super::cluster_ops::*;
use super::{S3CredentialsSecretRef, SecretKeyRef};

fn default_replicas() -> i32 {
    2
}

fn default_dind_image() -> String {
    "docker:27-dind".to_string()
}

/// Desired state for a multi-replica AGI Stack Cloud deployment on Kubernetes.
#[derive(CustomResource, Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[kube(
    group = "agistack.io",
    version = "v1alpha1",
    kind = "AgiStackCluster",
    plural = "agistackclusters",
    singular = "agistackcluster",
    namespaced,
    shortname = "agic",
    status = "AgiStackClusterStatus",
    doc = "Declarative multi-replica AGI Stack Cloud cluster managed by agistack-operator.",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Ready","type":"integer","jsonPath":".status.readyReplicas"}"#,
    printcolumn = r#"{"name":"Desired","type":"integer","jsonPath":".status.desiredReplicas"}"#,
    printcolumn = r#"{"name":"Image","type":"string","jsonPath":".status.currentImage"}"#,
    printcolumn = r#"{"name":"Upgrade","type":"string","jsonPath":".status.upgradePhase"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct AgiStackClusterSpec {
    /// Container image specification for `agistack-host` pods and migration jobs.
    pub image: ImageSpec,
    /// Desired replica count (default `2`; omitted from Deployment SSA patch when HPA is active and not quiesced).
    #[serde(default = "default_replicas")]
    pub replicas: i32,
    /// Authentication, shared encrypted vault, bootstrap admin, and CORS settings.
    pub auth: AuthSpec,
    /// External PostgreSQL, S3-compatible object storage, and optional Neo4j bindings.
    pub storage: StorageSpec,
    /// Optional LLM provider secret envFrom and extra environment variables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm: Option<LlmSpec>,
    /// Plugin distribution and bootstrap controls.
    #[serde(default)]
    pub plugins: PluginsSpec,
    /// Cloud sandbox execution configuration (defaults to external CubeSandbox).
    #[serde(default)]
    pub sandbox: SandboxSpec,
    /// HorizontalPodAutoscaler settings (enabled by default for multi-replica HA).
    #[serde(default)]
    pub autoscaling: AutoscalingSpec,
    /// Controlled rollout, migration job, and pre-upgrade backup policy.
    #[serde(default)]
    pub upgrade: UpgradeSpec,
    /// Optional backup destination, cron schedule, and retention policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<ClusterBackupSpec>,
    /// Maintenance pause and explicit post-failure resume token controls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<MaintenanceSpec>,
    /// Optional Kubernetes Ingress routing exclusively to HTTP port `8000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress: Option<IngressSpec>,
    /// Optional PodDisruptionBudget overrides (defaults to enabled when effective replicas >= 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdb: Option<PdbSpec>,
    /// NetworkPolicy settings (disabled by default; defaults to `RestrictedPublicHttps` blocking IMDS).
    #[serde(default)]
    pub network_policy: NetworkPolicySpec,
    /// Isolated internal Prometheus metrics port and optional ServiceMonitor settings.
    #[serde(default)]
    pub monitoring: MonitoringSpec,
    /// Pod scheduling, resource requests/limits, annotations, and graceful drain timing overrides.
    #[serde(default)]
    pub pod: PodSpecOverrides,
}

impl AgiStackClusterSpec {
    /// Validate all structural, arithmetic, cron, and safety invariants on the cluster spec.
    pub fn validate(&self) -> Result<(), String> {
        self.image.validate()?;
        if self.replicas < 0 {
            return Err("spec.replicas must be >= 0".into());
        }
        self.auth.validate()?;
        self.storage.validate()?;
        if let Some(ref llm) = self.llm {
            llm.validate()?;
        }
        self.plugins.validate()?;
        self.sandbox.validate()?;
        self.autoscaling.validate()?;
        self.upgrade.validate(self.backup.is_some())?;
        if let Some(ref backup) = self.backup {
            backup.validate()?;
        }
        if let Some(ref ingress) = self.ingress {
            ingress.validate()?;
        }
        if let Some(ref pdb) = self.pdb {
            pdb.validate()?;
        }
        self.monitoring.validate()?;
        self.pod.validate()?;
        Ok(())
    }
}

/// Container image reference and pull policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageSpec {
    pub repository: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pull_secrets: Vec<String>,
}

impl ImageSpec {
    /// Resolve the canonical OCI image string (`repo:tag`, `repo@digest`, or `repo:tag@digest`).
    pub fn resolved_image(&self) -> String {
        let repo = self.repository.trim();
        let tag = self.tag.trim();
        match self
            .digest
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(digest) if !tag.is_empty() => format!("{repo}:{tag}@{digest}"),
            Some(digest) => format!("{repo}@{digest}"),
            None => format!("{repo}:{tag}"),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.repository.trim().is_empty() {
            return Err("spec.image.repository must be non-empty".into());
        }
        let has_tag = !self.tag.trim().is_empty();
        let has_digest = self.digest.as_deref().is_some_and(|d| !d.trim().is_empty());
        if !has_tag && !has_digest {
            return Err("spec.image must specify at least one of tag or digest".into());
        }
        if let Some(ref policy) = self.pull_policy {
            if !matches!(policy.as_str(), "Always" | "IfNotPresent" | "Never") {
                return Err(format!(
                    "spec.image.pullPolicy '{policy}' must be one of Always, IfNotPresent, or Never"
                ));
            }
        }
        if self.pull_secrets.iter().any(|s| s.trim().is_empty()) {
            return Err("spec.image.pullSecrets entries must be non-empty".into());
        }
        Ok(())
    }
}

/// Authentication, shared encrypted vault master key, bootstrap admin, and CORS settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuthSpec {
    pub secret_key_ref: SecretKeyRef,
    pub vault_master_key_ref: SecretKeyRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bootstrap_admin: Option<BootstrapAdminSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cors_origins: Vec<String>,
}

impl AuthSpec {
    pub fn validate(&self) -> Result<(), String> {
        self.secret_key_ref.validate("spec.auth.secretKeyRef")?;
        self.vault_master_key_ref
            .validate("spec.auth.vaultMasterKeyRef")?;
        if let Some(ref admin) = self.bootstrap_admin {
            admin.validate()?;
        }
        if self.cors_origins.iter().any(|o| o.trim().is_empty()) {
            return Err("spec.auth.corsOrigins entries must be non-empty".into());
        }
        Ok(())
    }
}

/// Optional initial administrator seeded once on an empty identity database.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapAdminSpec {
    pub email: String,
    pub password_secret_ref: SecretKeyRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

impl BootstrapAdminSpec {
    pub fn validate(&self) -> Result<(), String> {
        let email = self.email.trim();
        if email.is_empty() || !email.contains('@') {
            return Err("spec.auth.bootstrapAdmin.email must be a valid email address".into());
        }
        self.password_secret_ref
            .validate("spec.auth.bootstrapAdmin.passwordSecretRef")?;
        if let Some(ref tenant) = self.tenant_id {
            if tenant.trim().is_empty() {
                return Err("spec.auth.bootstrapAdmin.tenantId must be non-empty when set".into());
            }
        }
        if let Some(ref role) = self.role {
            if TenantRole::parse(role.trim()).is_none() {
                return Err(format!(
                    "spec.auth.bootstrapAdmin.role '{role}' is not a valid TenantRole"
                ));
            }
        }
        Ok(())
    }
}

/// External PostgreSQL, S3, and optional Neo4j storage configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StorageSpec {
    pub postgres: PostgresStorageSpec,
    pub s3: S3StorageSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neo4j: Option<Neo4jStorageSpec>,
}

impl StorageSpec {
    pub fn validate(&self) -> Result<(), String> {
        self.postgres.validate()?;
        self.s3.validate()?;
        if let Some(ref neo4j) = self.neo4j {
            neo4j.validate()?;
        }
        Ok(())
    }
}

/// PostgreSQL connection secret and pool settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PostgresStorageSpec {
    pub url_secret_ref: SecretKeyRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_connections: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_pool_connections: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement_timeout_ms: Option<u64>,
}

impl PostgresStorageSpec {
    pub fn validate(&self) -> Result<(), String> {
        self.url_secret_ref
            .validate("spec.storage.postgres.urlSecretRef")?;
        if let Some(ref project_id) = self.project_id {
            if project_id.trim().is_empty() {
                return Err("spec.storage.postgres.projectId must be non-empty when set".into());
            }
        }
        if matches!(self.max_connections, Some(0)) {
            return Err("spec.storage.postgres.maxConnections must be >= 1".into());
        }
        if matches!(self.lease_pool_connections, Some(0)) {
            return Err("spec.storage.postgres.leasePoolConnections must be >= 1".into());
        }
        if let Some(timeout) = self.statement_timeout_ms {
            if timeout < 100 {
                return Err("spec.storage.postgres.statementTimeoutMs must be >= 100".into());
            }
        }
        Ok(())
    }
}

/// S3-compatible object storage settings for artifacts and spill data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct S3StorageSpec {
    pub bucket: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_prefix: Option<String>,
    #[serde(default)]
    pub force_path_style: bool,
    #[serde(default)]
    pub ensure_bucket: bool,
    pub credentials_secret_ref: S3CredentialsSecretRef,
}

impl S3StorageSpec {
    pub fn validate(&self) -> Result<(), String> {
        validate_bucket_name(&self.bucket)
            .map_err(|e| format!("spec.storage.s3.bucket invalid: {e}"))?;
        if let Some(ref ep) = self.endpoint {
            validate_endpoint_url(ep)
                .map_err(|e| format!("spec.storage.s3.endpoint invalid: {e}"))?;
        }
        if let Some(ref region) = self.region {
            if region.trim().is_empty() {
                return Err("spec.storage.s3.region must be non-empty when set".into());
            }
        }
        if let Some(ref prefix) = self.key_prefix {
            validate_key_prefix(prefix)
                .map_err(|e| format!("spec.storage.s3.keyPrefix invalid: {e}"))?;
        }
        self.credentials_secret_ref
            .validate("spec.storage.s3.credentialsSecretRef")?;
        Ok(())
    }
}

/// Optional external Neo4j knowledge graph binding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Neo4jStorageSpec {
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    pub password_secret_ref: SecretKeyRef,
}

impl Neo4jStorageSpec {
    pub fn validate(&self) -> Result<(), String> {
        if self.uri.trim().is_empty() {
            return Err("spec.storage.neo4j.uri must be non-empty".into());
        }
        if let Some(ref user) = self.user {
            if user.trim().is_empty() {
                return Err("spec.storage.neo4j.user must be non-empty when set".into());
            }
        }
        self.password_secret_ref
            .validate("spec.storage.neo4j.passwordSecretRef")?;
        Ok(())
    }
}

/// LLM provider secret references and extra environment variables.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LlmSpec {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_from_secret_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_env: Vec<EnvVar>,
}

impl LlmSpec {
    pub fn validate(&self) -> Result<(), String> {
        if self
            .env_from_secret_refs
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err("spec.llm.envFromSecretRefs entries must be non-empty".into());
        }
        Ok(())
    }
}

/// Plugin seed image, PVC, and bootstrap flags.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PluginsSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_volume_claim_name: Option<String>,
    #[serde(default)]
    pub skip_default_plugins: bool,
    #[serde(default)]
    pub disable_external_plugins: bool,
}

impl PluginsSpec {
    pub fn validate(&self) -> Result<(), String> {
        if self.seed_image.is_some() && self.seed_volume_claim_name.is_some() {
            return Err(
                "spec.plugins.seedImage and spec.plugins.seedVolumeClaimName are mutually exclusive"
                    .into(),
            );
        }
        if let Some(ref img) = self.seed_image {
            if img.trim().is_empty() {
                return Err("spec.plugins.seedImage must be non-empty when set".into());
            }
        }
        if let Some(ref pvc) = self.seed_volume_claim_name {
            if pvc.trim().is_empty() {
                return Err("spec.plugins.seedVolumeClaimName must be non-empty when set".into());
            }
        }
        Ok(())
    }
}

/// Sandbox runtime mode for `agistack-host` pods.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum SandboxMode {
    #[default]
    CubeSandbox,
    DinD,
}

/// Cloud sandbox configuration.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SandboxSpec {
    #[serde(default)]
    pub mode: SandboxMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cube_sandbox: Option<CubeSandboxSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dind: Option<DinDSpec>,
}

impl SandboxSpec {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(ref cube) = self.cube_sandbox {
            cube.validate()?;
        }
        if let Some(ref dind) = self.dind {
            dind.validate()?;
        }
        Ok(())
    }
}

/// Declarative CubeSandbox defaults seeded into `agistack.cloud-sandbox` on pod boot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CubeSandboxSpec {
    pub api_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_node_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_secret_ref: Option<SecretKeyRef>,
    #[serde(default)]
    pub sync_secrets_on_boot: bool,
}

impl CubeSandboxSpec {
    pub fn validate(&self) -> Result<(), String> {
        let url = self.api_url.trim();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(
                "spec.sandbox.cubeSandbox.apiUrl must start with http:// or https://".into(),
            );
        }
        if matches!(self.proxy_port, Some(0)) {
            return Err("spec.sandbox.cubeSandbox.proxyPort must be >= 1".into());
        }
        if let Some(ref key_ref) = self.api_key_secret_ref {
            key_ref.validate("spec.sandbox.cubeSandbox.apiKeySecretRef")?;
        }
        Ok(())
    }
}

/// Opt-in Docker-in-Docker sidecar settings when `sandbox.mode == DinD`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DinDSpec {
    #[serde(default = "default_dind_image")]
    pub image: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<ResourceRequirements>,
}

impl Default for DinDSpec {
    fn default() -> Self {
        Self {
            image: default_dind_image(),
            resources: None,
        }
    }
}

impl DinDSpec {
    pub fn validate(&self) -> Result<(), String> {
        if self.image.trim().is_empty() {
            return Err("spec.sandbox.dind.image must be non-empty".into());
        }
        Ok(())
    }
}
