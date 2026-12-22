//! Unit tests for Deployment resource builder and shared test fixtures.

use k8s_openapi::api::core::v1::{Container, EnvVar, SecurityContext};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use serde_json::json;

use super::*;
use crate::crd::{
    AgiStackCluster, AgiStackClusterSpec, AgiStackClusterStatus, BootstrapAdminSpec,
    CubeSandboxSpec, DinDSpec, LlmSpec, Neo4jStorageSpec, S3BackupDestination,
    S3CredentialsSecretRef, SandboxMode, SecretKeyRef,
};

pub(super) fn base_cluster() -> AgiStackCluster {
    let spec: AgiStackClusterSpec = serde_json::from_value(json!({
        "image": {
            "repository": "ghcr.io/s1366560/agistack-host",
            "tag": "v0.3.0",
            "pullPolicy": "IfNotPresent",
            "pullSecrets": ["ghcr-creds"]
        },
        "replicas": 3,
        "auth": {
            "secretKeyRef": { "name": "agistack-auth", "key": "secretKey" },
            "vaultMasterKeyRef": { "name": "agistack-auth", "key": "vaultMasterKey" },
            "corsOrigins": ["https://app.example.com", "https://admin.example.com"]
        },
        "storage": {
            "postgres": {
                "urlSecretRef": { "name": "agistack-pg", "key": "databaseUrl" },
                "projectId": "prod-main",
                "maxConnections": 32,
                "leasePoolConnections": 6,
                "statementTimeoutMs": 15000
            },
            "s3": {
                "bucket": "agistack-artifacts",
                "endpoint": "https://s3.internal:9000",
                "region": "us-east-1",
                "keyPrefix": "prod-data",
                "forcePathStyle": true,
                "ensureBucket": true,
                "credentialsSecretRef": {
                    "name": "agistack-s3",
                    "accessKeyIdKey": "accessKeyId",
                    "secretAccessKeyKey": "secretAccessKey",
                    "sessionTokenKey": "sessionToken"
                }
            }
        }
    }))
    .expect("valid base cluster spec");

    AgiStackCluster {
        metadata: ObjectMeta {
            name: Some("prod-agi".into()),
            namespace: Some("agistack-prod".into()),
            uid: Some("cluster-uid-123".into()),
            ..Default::default()
        },
        spec,
        status: Some(AgiStackClusterStatus {
            current_image: Some("ghcr.io/s1366560/agistack-host:v0.2.9".into()),
            ..Default::default()
        }),
    }
}

pub(super) fn sample_backup_dest() -> S3BackupDestination {
    S3BackupDestination {
        bucket: "agistack-backups".into(),
        endpoint: Some("https://backup-s3.internal:9000".into()),
        region: Some("us-west-2".into()),
        prefix: Some("nightly".into()),
        force_path_style: true,
        ensure_bucket: false,
        credentials_secret_ref: S3CredentialsSecretRef {
            name: "agistack-backup-s3".into(),
            access_key_id_key: "bkAccessKey".into(),
            secret_access_key_key: "bkSecretKey".into(),
            session_token_key: Some("bkSessionToken".into()),
        },
    }
}

pub(super) fn find_env<'a>(container: &'a Container, name: &str) -> Option<&'a EnvVar> {
    container
        .env
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|e| e.name == name)
}

pub(super) fn assert_env_value(container: &Container, name: &str, expected: &str) {
    let var = find_env(container, name)
        .unwrap_or_else(|| panic!("expected env var {name} on container {}", container.name));
    assert_eq!(var.value.as_deref(), Some(expected), "env var {name}");
    assert!(var.value_from.is_none(), "env var {name} must be plain");
}

pub(super) fn assert_env_secret_ref(
    container: &Container,
    name: &str,
    secret_name: &str,
    key: &str,
) {
    let var = find_env(container, name).unwrap_or_else(|| {
        panic!(
            "expected secret env var {name} on container {}",
            container.name
        )
    });
    assert!(
        var.value.is_none(),
        "secret {name} must not use plain value"
    );
    let secret_ref = var
        .value_from
        .as_ref()
        .and_then(|vf| vf.secret_key_ref.as_ref())
        .unwrap_or_else(|| panic!("env var {name} must use secretKeyRef"));
    assert_eq!(secret_ref.name, secret_name, "env var {name} secret name");
    assert_eq!(secret_ref.key, key, "env var {name} secret key");
}

pub(super) fn assert_hardened_security_context(sc: &SecurityContext, ctx_label: &str) {
    assert_eq!(sc.run_as_non_root, Some(true), "{ctx_label}: runAsNonRoot");
    assert_eq!(sc.run_as_user, Some(10001), "{ctx_label}: runAsUser");
    assert_eq!(sc.run_as_group, Some(10001), "{ctx_label}: runAsGroup");
    assert_eq!(
        sc.allow_privilege_escalation,
        Some(false),
        "{ctx_label}: allowPrivilegeEscalation"
    );
    let dropped = sc
        .capabilities
        .as_ref()
        .and_then(|c| c.drop.as_deref())
        .unwrap_or_default();
    assert!(
        dropped.iter().any(|cap| cap == "ALL"),
        "{ctx_label}: drop ALL"
    );
    let seccomp = sc
        .seccomp_profile
        .as_ref()
        .map(|s| s.type_.as_str())
        .unwrap_or_default();
    assert_eq!(seccomp, "RuntimeDefault", "{ctx_label}: seccompProfile");
    assert_ne!(sc.privileged, Some(true), "{ctx_label}: non-privileged");
}

#[test]
fn deployment_builder_omits_replicas_when_hpa_active_and_forces_zero_when_quiesced() {
    let mut cluster = base_cluster();
    cluster.spec.auth.bootstrap_admin = Some(BootstrapAdminSpec {
        email: "admin@example.com".into(),
        password_secret_ref: SecretKeyRef {
            name: "agistack-admin".into(),
            key: "password".into(),
        },
        tenant_id: Some("acme".into()),
        role: Some("owner".into()),
    });
    cluster.spec.storage.neo4j = Some(Neo4jStorageSpec {
        uri: "bolt://neo4j.internal:7687".into(),
        user: Some("neo4j".into()),
        password_secret_ref: SecretKeyRef {
            name: "agistack-neo4j".into(),
            key: "password".into(),
        },
    });
    cluster.spec.sandbox.cube_sandbox = Some(CubeSandboxSpec {
        api_url: "https://sandbox.example.com".into(),
        domain: Some("sandbox.example.com".into()),
        template_id: Some("tmpl-base".into()),
        proxy_node_ip: Some("203.0.113.10".into()),
        proxy_port: Some(8443),
        api_key_secret_ref: Some(SecretKeyRef {
            name: "cubesandbox-secret".into(),
            key: "apiKey".into(),
        }),
        sync_secrets_on_boot: true,
    });
    cluster.spec.llm = Some(LlmSpec {
        env_from_secret_refs: vec!["llm-provider-keys".into()],
        extra_env: vec![
            EnvVar {
                name: " AGISTACK_MAX_TURN_TOKENS ".into(),
                value: Some("64000".into()),
                ..Default::default()
            },
            // Operator-managed security env vars must not be duplicated or overridden by extraEnv.
            EnvVar {
                name: "AGISTACK_REQUIRE_SHARED_VAULT".into(),
                value: Some("0".into()),
                ..Default::default()
            },
        ],
    });
    cluster.spec.plugins.skip_default_plugins = true;
    cluster.spec.plugins.disable_external_plugins = true;
    cluster.spec.pod.service_account_name = Some("agistack-sa".into());
    cluster
        .spec
        .pod
        .pod_annotations
        .insert("example.com/trace".into(), "enabled".into());

    // 1. HPA enabled && !quiesced => replicas MUST be None (omitted for SSA).
    let dep = build_deployment(
        &cluster,
        DeploymentBuildOpts {
            image_override: Some("ghcr.io/s1366560/agistack-host:v0.3.1".into()),
            quiesced: false,
            skip_auto_migrate: true,
        },
    );
    let spec = dep.spec.as_ref().expect("DeploymentSpec");
    assert_eq!(spec.replicas, None, "HPA active must omit spec.replicas");
    let dep_json = serde_json::to_value(&dep).expect("serialize Deployment");
    assert_eq!(dep_json["apiVersion"], "apps/v1");
    assert_eq!(dep_json["kind"], "Deployment");
    assert!(dep_json.get("status").is_none(), "SSA payload omits status");
    assert!(
        dep_json["spec"].get("replicas").is_none(),
        "serialized Deployment JSON must omit spec.replicas when HPA is active"
    );

    // OwnerReference + deterministic labels.
    assert_eq!(dep.metadata.name.as_deref(), Some("prod-agi"));
    assert_eq!(dep.metadata.namespace.as_deref(), Some("agistack-prod"));
    let labels = dep.metadata.labels.as_ref().expect("labels");
    assert_eq!(
        labels
            .get("app.kubernetes.io/managed-by")
            .map(String::as_str),
        Some("agistack-operator")
    );
    assert_eq!(
        labels.get("app.kubernetes.io/instance").map(String::as_str),
        Some("prod-agi")
    );
    assert_eq!(
        labels.get("app.kubernetes.io/name").map(String::as_str),
        Some("agistack")
    );
    let owner_refs = dep
        .metadata
        .owner_references
        .as_ref()
        .expect("ownerReferences");
    assert_eq!(owner_refs.len(), 1);
    assert_eq!(owner_refs[0].controller, Some(true));
    assert_eq!(owner_refs[0].uid, "cluster-uid-123");
    assert_eq!(owner_refs[0].kind, "AgiStackCluster");

    // RollingUpdate strategy: maxUnavailable 0, maxSurge 1.
    let ru = spec
        .strategy
        .as_ref()
        .and_then(|s| s.rolling_update.as_ref())
        .expect("RollingUpdateDeployment");
    assert_eq!(ru.max_unavailable, Some(IntOrString::Int(0)));
    assert_eq!(ru.max_surge, Some(IntOrString::Int(1)));

    let pod_spec = spec.template.spec.as_ref().expect("PodSpec");
    assert_eq!(pod_spec.termination_grace_period_seconds, Some(45));
    assert_eq!(
        pod_spec.service_account_name.as_deref(),
        Some("agistack-sa")
    );
    assert_eq!(pod_spec.containers.len(), 1, "CubeSandbox adds no sidecars");
    let host = &pod_spec.containers[0];
    assert_eq!(
        host.image.as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v0.3.1")
    );
    assert_hardened_security_context(
        host.security_context
            .as_ref()
            .expect("host securityContext"),
        "agistack-host",
    );

    // Exact host args including plugin flags.
    assert_eq!(
        host.args.as_deref(),
        Some(
            &[
                "--profile".to_string(),
                "cloud".to_string(),
                "--bind".to_string(),
                "0.0.0.0:8000".to_string(),
                "--web-dist".to_string(),
                "/srv/agistack/web-dist".to_string(),
                "--data-dir".to_string(),
                "/var/lib/agistack/data".to_string(),
                "--workspace".to_string(),
                "/var/lib/agistack/workspace".to_string(),
                "--skip-default-plugins".to_string(),
                "--disable-external-plugins".to_string(),
            ][..]
        )
    );

    // emptyDir mounts for --data-dir and --workspace.
    let mounts = host.volume_mounts.as_deref().unwrap_or_default();
    assert!(mounts
        .iter()
        .any(|m| m.mount_path == "/var/lib/agistack/data"));
    assert!(mounts
        .iter()
        .any(|m| m.mount_path == "/var/lib/agistack/workspace"));
    let volumes = pod_spec.volumes.as_deref().unwrap_or_default();
    assert!(volumes
        .iter()
        .any(|v| v.name == "data" && v.empty_dir.is_some()));
    assert!(volumes
        .iter()
        .any(|v| v.name == "workspace" && v.empty_dir.is_some()));

    // Probes and preStop sleep.
    let liveness = host.liveness_probe.as_ref().expect("livenessProbe");
    assert_eq!(
        liveness.http_get.as_ref().and_then(|h| h.path.as_deref()),
        Some("/health")
    );
    assert_eq!(
        liveness.http_get.as_ref().map(|h| &h.port),
        Some(&IntOrString::Int(8000))
    );
    let readiness = host.readiness_probe.as_ref().expect("readinessProbe");
    assert_eq!(
        readiness.http_get.as_ref().and_then(|h| h.path.as_deref()),
        Some("/ready")
    );
    assert_eq!(
        readiness.http_get.as_ref().map(|h| &h.port),
        Some(&IntOrString::Int(8000))
    );
    let startup = host.startup_probe.as_ref().expect("startupProbe");
    assert_eq!(
        startup.http_get.as_ref().and_then(|h| h.path.as_deref()),
        Some("/ready")
    );
    assert_eq!(startup.period_seconds, Some(5));
    assert_eq!(startup.failure_threshold, Some(36));

    let pre_stop_cmd = host
        .lifecycle
        .as_ref()
        .and_then(|l| l.pre_stop.as_ref())
        .and_then(|h| h.exec.as_ref())
        .and_then(|e| e.command.as_deref());
    assert_eq!(
        pre_stop_cmd,
        Some(&["sh".to_string(), "-c".to_string(), "sleep 5".to_string()][..])
    );

    // Core, auth, storage, CubeSandbox, and LLM env vars.
    let pod_name_ref = find_env(host, "POD_NAME")
        .and_then(|e| e.value_from.as_ref())
        .and_then(|vf| vf.field_ref.as_ref())
        .expect("POD_NAME fieldRef");
    assert_eq!(pod_name_ref.field_path, "metadata.name");
    assert_env_secret_ref(host, "SECRET_KEY", "agistack-auth", "secretKey");
    assert_env_secret_ref(
        host,
        "AGISTACK_VAULT_MASTER_KEY",
        "agistack-auth",
        "vaultMasterKey",
    );
    assert_env_value(host, "AGISTACK_REQUIRE_SHARED_VAULT", "1");
    assert_eq!(
        host.env
            .as_deref()
            .unwrap()
            .iter()
            .filter(|e| e.name == "AGISTACK_REQUIRE_SHARED_VAULT")
            .count(),
        1,
        "operator-managed env var must not be duplicated by extraEnv"
    );
    assert_env_value(host, "AGISTACK_METRICS_BIND", "0.0.0.0:9090");
    assert_env_value(host, "AGISTACK_SHUTDOWN_PRE_DRAIN_SECS", "5");
    assert_env_value(
        host,
        "AGISTACK_CORS_ORIGINS",
        "https://app.example.com,https://admin.example.com",
    );
    assert_env_value(host, "AGISTACK_SKIP_AUTO_MIGRATE", "1");
    assert_env_value(host, "AGISTACK_BOOTSTRAP_ADMIN_EMAIL", "admin@example.com");
    assert_env_secret_ref(
        host,
        "AGISTACK_BOOTSTRAP_ADMIN_PASSWORD",
        "agistack-admin",
        "password",
    );
    assert_env_value(host, "AGISTACK_BOOTSTRAP_ADMIN_ROLE", "owner");
    assert_env_value(host, "AGISTACK_BOOTSTRAP_ADMIN_TENANT", "acme");
    assert_env_secret_ref(host, "DATABASE_URL", "agistack-pg", "databaseUrl");
    assert_env_value(host, "AGISTACK_PG_PROJECT_ID", "prod-main");
    assert_env_value(host, "AGISTACK_PG_MAX_CONNECTIONS", "32");
    assert_env_value(host, "AGISTACK_PG_LEASE_POOL_CONNECTIONS", "6");
    assert_env_value(host, "AGISTACK_PG_STATEMENT_TIMEOUT_MS", "15000");
    assert_env_value(host, "AGISTACK_S3_BUCKET", "agistack-artifacts");
    assert_env_value(host, "AGISTACK_S3_ENDPOINT", "https://s3.internal:9000");
    assert_env_value(host, "AGISTACK_S3_REGION", "us-east-1");
    assert_env_value(host, "AGISTACK_S3_KEY_PREFIX", "prod-data");
    assert_env_value(host, "AGISTACK_S3_FORCE_PATH_STYLE", "true");
    assert_env_value(host, "AGISTACK_S3_ENSURE_BUCKET", "true");
    assert_env_secret_ref(host, "AGISTACK_S3_ACCESS_KEY", "agistack-s3", "accessKeyId");
    assert_env_secret_ref(
        host,
        "AGISTACK_S3_SECRET_KEY",
        "agistack-s3",
        "secretAccessKey",
    );
    assert_env_secret_ref(
        host,
        "AGISTACK_S3_SESSION_TOKEN",
        "agistack-s3",
        "sessionToken",
    );
    assert_env_value(host, "NEO4J_URI", "bolt://neo4j.internal:7687");
    assert_env_value(host, "NEO4J_USER", "neo4j");
    assert_env_secret_ref(host, "NEO4J_PASSWORD", "agistack-neo4j", "password");
    assert_env_value(host, "AGISTACK_SANDBOX_ACTIVE_PROVIDER", "cubesandbox");
    assert_env_value(host, "AGISTACK_SANDBOX_FALLBACK_ENABLED", "false");
    assert_env_value(
        host,
        "AGISTACK_CUBESANDBOX_API_URL",
        "https://sandbox.example.com",
    );
    assert_env_value(host, "AGISTACK_CUBESANDBOX_DOMAIN", "sandbox.example.com");
    assert_env_value(host, "AGISTACK_CUBESANDBOX_TEMPLATE_ID", "tmpl-base");
    assert_env_value(host, "AGISTACK_CUBESANDBOX_PROXY_NODE_IP", "203.0.113.10");
    assert_env_value(host, "AGISTACK_CUBESANDBOX_PROXY_PORT", "8443");
    assert_env_secret_ref(
        host,
        "AGISTACK_CUBESANDBOX_API_KEY",
        "cubesandbox-secret",
        "apiKey",
    );
    assert_env_value(host, "AGISTACK_SANDBOX_SYNC_SECRETS", "1");
    assert_env_value(host, "AGISTACK_MAX_TURN_TOKENS", "64000");

    let env_from = host.env_from.as_deref().unwrap_or_default();
    assert_eq!(env_from.len(), 1);
    assert_eq!(
        env_from[0].secret_ref.as_ref().map(|s| s.name.as_str()),
        Some("llm-provider-keys")
    );

    // 2. Quiesced == true forces replicas = Some(0) even when HPA is enabled, and falls back to resolved_image.
    let quiesced_dep = build_deployment(
        &cluster,
        DeploymentBuildOpts {
            image_override: None,
            quiesced: true,
            skip_auto_migrate: false,
        },
    );
    assert_eq!(quiesced_dep.spec.as_ref().and_then(|s| s.replicas), Some(0));
    let q_host = &quiesced_dep
        .spec
        .as_ref()
        .unwrap()
        .template
        .spec
        .as_ref()
        .unwrap()
        .containers[0];
    assert_eq!(
        q_host.image.as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v0.3.0")
    );
    assert!(find_env(q_host, "AGISTACK_SKIP_AUTO_MIGRATE").is_none());

    // 3. HPA disabled && !quiesced => replicas == Some(spec.replicas).
    cluster.spec.autoscaling.enabled = false;
    let static_dep = build_deployment(&cluster, DeploymentBuildOpts::default());
    assert_eq!(static_dep.spec.as_ref().and_then(|s| s.replicas), Some(3));
}

#[test]
fn deployment_builder_mounts_seed_plugins_and_opt_in_dind_sidecar() {
    // Case A: seedImage + DinD sidecar.
    let mut cluster = base_cluster();
    cluster.spec.plugins.seed_image = Some("ghcr.io/s1366560/agistack-seed-plugins:v0.3.0".into());
    cluster.spec.sandbox.mode = SandboxMode::DinD;
    cluster.spec.sandbox.dind = Some(DinDSpec {
        image: "docker:27.4-dind".into(),
        resources: None,
    });

    let dep = build_deployment(&cluster, DeploymentBuildOpts::default());
    let pod_spec = dep.spec.unwrap().template.spec.unwrap();

    let init = pod_spec
        .init_containers
        .as_deref()
        .expect("seed-plugins + dind native sidecar in initContainers");
    assert_eq!(
        init.len(),
        2,
        "expected seed-plugins initContainer followed by dind native sidecar"
    );
    assert_eq!(init[0].name, "seed-plugins");
    assert_eq!(
        init[0].image.as_deref(),
        Some("ghcr.io/s1366560/agistack-seed-plugins:v0.3.0")
    );
    assert_eq!(init[0].restart_policy, None);
    assert_hardened_security_context(
        init[0]
            .security_context
            .as_ref()
            .expect("init securityContext"),
        "seed-plugins initContainer",
    );
    let init_cmd = init[0].command.as_deref().unwrap_or_default().join(" ");
    assert!(init_cmd.contains("/seed-plugins/."));

    assert_eq!(
        pod_spec.containers.len(),
        1,
        "regular containers must hold only agistack-host when dind runs as native sidecar"
    );
    let host = &pod_spec.containers[0];
    assert_eq!(host.name, "agistack-host");
    assert_hardened_security_context(
        host.security_context
            .as_ref()
            .expect("host securityContext"),
        "agistack-host in DinD pod",
    );
    assert_env_value(
        host,
        "AGISTACK_SEED_PLUGINS_DIR",
        "/var/lib/agistack/seed-plugins",
    );
    assert_env_value(host, "AGISTACK_SANDBOX_ACTIVE_PROVIDER", "docker");
    assert_env_value(host, "AGISTACK_SANDBOX_FALLBACK_ENABLED", "false");
    assert_env_value(host, "DOCKER_HOST", "tcp://127.0.0.1:2375");
    assert_env_value(host, "AGISTACK_REQUIRE_DOCKER_ON_BOOT", "1");
    let seed_mount = host
        .volume_mounts
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|m| m.mount_path == "/var/lib/agistack/seed-plugins")
        .expect("host seed-plugins mount");
    assert_eq!(seed_mount.read_only, Some(true));

    // Native Kubernetes sidecar container in initContainers with loopback-only bind & TCP startupProbe.
    let dind = &init[1];
    assert_eq!(dind.name, "dind");
    assert_eq!(dind.image.as_deref(), Some("docker:27.4-dind"));
    assert_eq!(
        dind.restart_policy.as_deref(),
        Some("Always"),
        "dind must run as a Kubernetes native sidecar (restartPolicy: Always)"
    );
    assert_eq!(
        dind.args.as_deref(),
        Some(
            &[
                "dockerd".to_string(),
                "--host=tcp://127.0.0.1:2375".to_string(),
                "--host=unix:///var/run/docker.sock".to_string(),
            ][..]
        ),
        "DinD args must start with `dockerd` and bind strictly to loopback 127.0.0.1:2375"
    );
    let dind_sc = dind
        .security_context
        .as_ref()
        .expect("dind securityContext");
    assert_eq!(dind_sc.privileged, Some(true));
    assert_eq!(dind_sc.run_as_non_root, Some(false));
    assert_eq!(dind_sc.run_as_user, Some(0));
    assert_eq!(dind_sc.run_as_group, Some(0));
    assert_env_value(dind, "DOCKER_TLS_CERTDIR", "");
    let dind_probe = dind
        .startup_probe
        .as_ref()
        .expect("dind exec startupProbe to gate agistack-host boot");
    assert!(
        dind_probe.tcp_socket.is_none(),
        "dind startupProbe must use in-container exec rather than kubelet tcpSocket to 127.0.0.1"
    );
    let dind_exec_cmd = dind_probe.exec.as_ref().and_then(|e| e.command.as_deref());
    assert_eq!(
        dind_exec_cmd,
        Some(
            &[
                "docker".to_string(),
                "-H".to_string(),
                "tcp://127.0.0.1:2375".to_string(),
                "info".to_string(),
            ][..]
        )
    );
    assert_eq!(dind_probe.period_seconds, Some(2));
    assert_eq!(dind_probe.timeout_seconds, Some(3));
    assert_eq!(dind_probe.failure_threshold, Some(30));

    // Case B: seedVolumeClaimName + CubeSandbox (read-only PVC, no initContainers).
    let mut pvc_cluster = base_cluster();
    pvc_cluster.spec.plugins.seed_volume_claim_name = Some("shared-plugins-pvc".into());
    let pvc_dep = build_deployment(&pvc_cluster, DeploymentBuildOpts::default());
    let pvc_pod = pvc_dep.spec.unwrap().template.spec.unwrap();
    assert!(pvc_pod.init_containers.is_none());
    let pvc_host = &pvc_pod.containers[0];
    assert_env_value(
        pvc_host,
        "AGISTACK_SEED_PLUGINS_DIR",
        "/var/lib/agistack/seed-plugins",
    );
    let pvc_vol = pvc_pod
        .volumes
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|v| v.name == "seed-plugins")
        .expect("seed-plugins PVC volume");
    let pvc_src = pvc_vol
        .persistent_volume_claim
        .as_ref()
        .expect("persistentVolumeClaim source");
    assert_eq!(pvc_src.claim_name, "shared-plugins-pvc");
    assert_eq!(pvc_src.read_only, Some(true));

    // Case C: DinD without seedImage emits solely the native dind sidecar in initContainers.
    let mut dind_only_cluster = base_cluster();
    dind_only_cluster.spec.sandbox.mode = SandboxMode::DinD;
    let dind_only_pod = build_deployment(&dind_only_cluster, DeploymentBuildOpts::default())
        .spec
        .unwrap()
        .template
        .spec
        .unwrap();
    let dind_only_init = dind_only_pod
        .init_containers
        .as_deref()
        .expect("dind-only initContainers");
    assert_eq!(dind_only_init.len(), 1);
    assert_eq!(dind_only_init[0].name, "dind");
    assert_eq!(dind_only_init[0].restart_policy.as_deref(), Some("Always"));
    assert_eq!(dind_only_pod.containers.len(), 1);
}

#[test]
fn deployment_builder_emits_shutdown_drain_cap_leaving_headroom_for_both_pre_drain_sleeps() {
    for (grace, pre_drain, expected_cap) in
        [(45, 5, "30"), (30, 2, "21"), (15, 5, "4"), (11, 5, "1")]
    {
        let mut cluster = base_cluster();
        cluster.spec.pod.termination_grace_period_seconds = grace;
        cluster.spec.pod.pre_drain_seconds = pre_drain;
        let dep = build_deployment(&cluster, DeploymentBuildOpts::default());
        let host = &dep.spec.unwrap().template.spec.unwrap().containers[0];
        assert_env_value(
            host,
            "AGISTACK_SHUTDOWN_PRE_DRAIN_SECS",
            &pre_drain.to_string(),
        );
        assert_env_value(host, "AGISTACK_SHUTDOWN_DRAIN_CAP_SECS", expected_cap);
    }
}

#[test]
fn job_builders_sanitize_overlong_cr_names_into_valid_k8s_labels_and_preserve_annotations() {
    use crate::crd::{AgiStackBackup, AgiStackRestore};

    let assert_valid = |label: &str, ctx: &str| {
        let b = label.as_bytes();
        assert!(!b.is_empty() && b.len() <= 63, "{ctx}: len {}", b.len());
        assert!(
            b[0].is_ascii_alphanumeric() && b[b.len() - 1].is_ascii_alphanumeric(),
            "{ctx}: {label}"
        );
        assert!(
            b.iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')),
            "{ctx}: {label}"
        );
    };
    assert_eq!(sanitize_k8s_label_value("short-ok.1_a"), "short-ok.1_a");
    assert_valid(&sanitize_k8s_label_value("---"), "all-punct");

    let long_cluster = format!("{}-cluster-{}", "a".repeat(52), "c".repeat(60));
    let long_bk = format!("{}---{}", "b".repeat(52), "x".repeat(65));
    let long_bk_alt = format!("{}---{}", "b".repeat(52), "y".repeat(65));
    let long_rs = format!("{}...{}", "r".repeat(52), "z".repeat(65));
    assert_eq!((long_bk.len(), long_rs.len()), (120, 120));

    let mut cluster = base_cluster();
    cluster.metadata.name = Some(long_cluster.clone());
    let dest = sample_backup_dest();

    let mk_bk = |name: &str| -> AgiStackBackup {
        serde_json::from_value(json!({
            "apiVersion": "agistack.io/v1alpha1", "kind": "AgiStackBackup",
            "metadata": { "name": name, "namespace": "agistack-prod", "uid": "bk-uid-long" },
            "spec": { "clusterRef": long_cluster }
        }))
        .unwrap()
    };
    let bk1 = build_backup_job(&cluster, &mk_bk(&long_bk), &dest, "img:v1", "bk-1");
    let bk1_dup = build_backup_job(&cluster, &mk_bk(&long_bk), &dest, "img:v1", "bk-1");
    let bk2 = build_backup_job(&cluster, &mk_bk(&long_bk_alt), &dest, "img:v1", "bk-2");
    let bk_labels = bk1.metadata.labels.as_ref().unwrap();
    let bk_val = &bk_labels["agistack.io/backup"];
    assert_valid(bk_val, "agistack.io/backup");
    assert_valid(&bk_labels["app.kubernetes.io/instance"], "instance");
    assert_eq!(
        bk_val,
        &bk1_dup.metadata.labels.as_ref().unwrap()["agistack.io/backup"]
    );
    assert_ne!(
        bk_val,
        &bk2.metadata.labels.as_ref().unwrap()["agistack.io/backup"]
    );
    assert_eq!(
        bk1.metadata.annotations.as_ref().unwrap()["agistack.io/backup-name"],
        long_bk
    );

    let restore: AgiStackRestore = serde_json::from_value(json!({
        "apiVersion": "agistack.io/v1alpha1", "kind": "AgiStackRestore",
        "metadata": { "name": long_rs, "namespace": "agistack-prod", "uid": "rs-uid-long" },
        "spec": { "clusterRef": long_cluster, "backupRef": long_bk }
    }))
    .unwrap();
    let rs1 = build_restore_job(
        &cluster,
        &restore,
        &dest,
        "nightly/bk/manifest.json",
        "img:v1",
        false,
        "rs-1",
    );
    let rs1_dup = build_restore_job(
        &cluster,
        &restore,
        &dest,
        "nightly/bk/manifest.json",
        "img:v1",
        false,
        "rs-1",
    );
    let rs_val = &rs1.metadata.labels.as_ref().unwrap()["agistack.io/restore"];
    assert_valid(rs_val, "agistack.io/restore");
    assert_eq!(
        rs_val,
        &rs1_dup.metadata.labels.as_ref().unwrap()["agistack.io/restore"]
    );
    assert_eq!(
        rs1.metadata.annotations.as_ref().unwrap()["agistack.io/restore-name"],
        long_rs
    );
}
