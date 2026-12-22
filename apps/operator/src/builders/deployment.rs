//! Pure Deployment builder for `AgiStackCluster`.

use std::collections::BTreeSet;

use k8s_openapi::api::apps::v1::{
    Deployment, DeploymentSpec, DeploymentStrategy, RollingUpdateDeployment,
};
use k8s_openapi::api::core::v1::{
    Container, ContainerPort, EmptyDirVolumeSource, EnvFromSource, EnvVar, ExecAction,
    HTTPGetAction, Lifecycle, LifecycleHandler, PersistentVolumeClaimVolumeSource,
    PodSecurityContext, PodSpec, PodTemplateSpec, Probe, SecretEnvSource, SecurityContext, Volume,
    VolumeMount,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::ResourceExt;

use crate::crd::{AgiStackCluster, SandboxMode};

use super::{
    cluster_resource_name, common_labels, controller_owner_refs, env_field_ref, env_plain,
    env_secret, hardened_container_security_context, hardened_pod_security_context,
    image_pull_secrets, push_source_s3_env, selector_labels, trimmed_opt, COMPONENT_HOST,
    DATA_DIR_PATH, HTTP_PORT, HTTP_PORT_NAME, METRICS_PORT_NAME, NON_ROOT_UID,
    SEED_PLUGINS_DIR_PATH, WEB_DIST_PATH, WORKSPACE_DIR_PATH,
};

const VOLUME_DATA: &str = "data";
const VOLUME_WORKSPACE: &str = "workspace";
const VOLUME_SEED_PLUGINS: &str = "seed-plugins";
const VOLUME_DIND_STORAGE: &str = "dind-storage";
const HOST_CONTAINER_NAME: &str = "agistack-host";
const SEED_INIT_CONTAINER_NAME: &str = "seed-plugins";
const DIND_CONTAINER_NAME: &str = "dind";

/// Runtime overrides supplied by the cluster/restore controllers when rendering a `Deployment`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeploymentBuildOpts {
    /// Explicit container image override (e.g. hold current image during pre-rollout phases).
    pub image_override: Option<String>,
    /// When `true`, forces `spec.replicas = Some(0)` even if HPA is enabled (safe quiesced restore).
    pub quiesced: bool,
    /// When `true`, sets `AGISTACK_SKIP_AUTO_MIGRATE=1` because migrations ran in a dedicated Job.
    pub skip_auto_migrate: bool,
}

/// Build the deterministic `apps/v1 Deployment` for `cluster`.
///
/// Omits `spec.replicas` (`None`) when `autoscaling.enabled && !opts.quiesced` so Server-Side
/// Apply never fights `HorizontalPodAutoscaler`, and forces `Some(0)` whenever `opts.quiesced`
/// is true.
pub fn build_deployment(cluster: &AgiStackCluster, opts: DeploymentBuildOpts) -> Deployment {
    let replicas = if opts.quiesced {
        Some(0)
    } else if cluster.spec.autoscaling.enabled {
        None
    } else {
        Some(cluster.spec.replicas)
    };

    let seed_image = trimmed_opt(cluster.spec.plugins.seed_image.as_deref());
    let seed_pvc = trimmed_opt(cluster.spec.plugins.seed_volume_claim_name.as_deref());
    let has_seed_plugins = seed_image.is_some() || seed_pvc.is_some();
    let is_dind = cluster.spec.sandbox.mode == SandboxMode::DinD;

    let containers = vec![build_host_container(cluster, &opts, has_seed_plugins)];

    let mut init_list = Vec::new();
    if let Some(img) = seed_image.as_deref() {
        init_list.push(build_seed_init_container(cluster, img));
    }
    if is_dind {
        init_list.push(build_dind_sidecar(cluster));
    }
    let init_containers = if init_list.is_empty() {
        None
    } else {
        Some(init_list)
    };

    let volumes = build_pod_volumes(seed_image.is_some(), seed_pvc.as_deref(), is_dind);

    let pod_security_context = if is_dind {
        // Keep shared fsGroup for non-root host volumes; per-container securityContexts enforce
        // strict non-root hardening on agistack-host/initContainers while allowing DinD root.
        PodSecurityContext {
            fs_group: Some(NON_ROOT_UID),
            ..Default::default()
        }
    } else {
        hardened_pod_security_context()
    };

    let pod_annotations = if cluster.spec.pod.pod_annotations.is_empty() {
        None
    } else {
        Some(cluster.spec.pod.pod_annotations.clone())
    };
    let node_selector = if cluster.spec.pod.node_selector.is_empty() {
        None
    } else {
        Some(cluster.spec.pod.node_selector.clone())
    };
    let tolerations = if cluster.spec.pod.tolerations.is_empty() {
        None
    } else {
        Some(cluster.spec.pod.tolerations.clone())
    };
    let topology_spread_constraints = if cluster.spec.pod.topology_spread_constraints.is_empty() {
        None
    } else {
        Some(cluster.spec.pod.topology_spread_constraints.clone())
    };

    Deployment {
        metadata: ObjectMeta {
            name: Some(cluster_resource_name(cluster)),
            namespace: cluster.namespace(),
            labels: Some(common_labels(cluster, COMPONENT_HOST)),
            owner_references: controller_owner_refs(cluster),
            ..Default::default()
        },
        spec: Some(DeploymentSpec {
            replicas,
            progress_deadline_seconds: Some(cluster.spec.upgrade.progress_deadline_seconds),
            selector: LabelSelector {
                match_labels: Some(selector_labels(cluster)),
                ..Default::default()
            },
            strategy: Some(DeploymentStrategy {
                type_: Some("RollingUpdate".to_string()),
                rolling_update: Some(RollingUpdateDeployment {
                    max_unavailable: Some(IntOrString::Int(0)),
                    max_surge: Some(IntOrString::Int(1)),
                }),
            }),
            template: PodTemplateSpec {
                metadata: Some(ObjectMeta {
                    labels: Some(common_labels(cluster, COMPONENT_HOST)),
                    annotations: pod_annotations,
                    ..Default::default()
                }),
                spec: Some(PodSpec {
                    service_account_name: trimmed_opt(
                        cluster.spec.pod.service_account_name.as_deref(),
                    ),
                    image_pull_secrets: image_pull_secrets(cluster),
                    termination_grace_period_seconds: Some(
                        cluster.spec.pod.termination_grace_period_seconds,
                    ),
                    security_context: Some(pod_security_context),
                    node_selector,
                    tolerations,
                    affinity: cluster.spec.pod.affinity.clone(),
                    topology_spread_constraints,
                    init_containers,
                    containers,
                    volumes: Some(volumes),
                    ..Default::default()
                }),
            },
            ..Default::default()
        }),
        status: None,
    }
}

fn build_host_container(
    cluster: &AgiStackCluster,
    opts: &DeploymentBuildOpts,
    has_seed_plugins: bool,
) -> Container {
    let image = trimmed_opt(opts.image_override.as_deref())
        .unwrap_or_else(|| cluster.spec.image.resolved_image());

    let mut args = vec![
        "--profile".to_string(),
        "cloud".to_string(),
        "--bind".to_string(),
        format!("0.0.0.0:{HTTP_PORT}"),
        "--web-dist".to_string(),
        WEB_DIST_PATH.to_string(),
        "--data-dir".to_string(),
        DATA_DIR_PATH.to_string(),
        "--workspace".to_string(),
        WORKSPACE_DIR_PATH.to_string(),
    ];
    if cluster.spec.plugins.skip_default_plugins {
        args.push("--skip-default-plugins".to_string());
    }
    if cluster.spec.plugins.disable_external_plugins {
        args.push("--disable-external-plugins".to_string());
    }

    let env = build_host_env(cluster, opts, has_seed_plugins);
    let env_from = build_llm_env_from(cluster);

    let mut volume_mounts = vec![
        VolumeMount {
            name: VOLUME_DATA.to_string(),
            mount_path: DATA_DIR_PATH.to_string(),
            ..Default::default()
        },
        VolumeMount {
            name: VOLUME_WORKSPACE.to_string(),
            mount_path: WORKSPACE_DIR_PATH.to_string(),
            ..Default::default()
        },
    ];
    if has_seed_plugins {
        volume_mounts.push(VolumeMount {
            name: VOLUME_SEED_PLUGINS.to_string(),
            mount_path: SEED_PLUGINS_DIR_PATH.to_string(),
            read_only: Some(true),
            ..Default::default()
        });
    }

    let lifecycle = if cluster.spec.pod.pre_drain_seconds > 0 {
        Some(Lifecycle {
            pre_stop: Some(LifecycleHandler {
                exec: Some(ExecAction {
                    command: Some(vec![
                        "sh".to_string(),
                        "-c".to_string(),
                        format!("sleep {}", cluster.spec.pod.pre_drain_seconds),
                    ]),
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
    } else {
        None
    };

    Container {
        name: HOST_CONTAINER_NAME.to_string(),
        image: Some(image),
        image_pull_policy: cluster.spec.image.pull_policy.clone(),
        args: Some(args),
        ports: Some(vec![
            ContainerPort {
                name: Some(HTTP_PORT_NAME.to_string()),
                container_port: HTTP_PORT,
                protocol: Some("TCP".to_string()),
                ..Default::default()
            },
            ContainerPort {
                name: Some(METRICS_PORT_NAME.to_string()),
                container_port: cluster.spec.monitoring.metrics_port,
                protocol: Some("TCP".to_string()),
                ..Default::default()
            },
        ]),
        env: Some(env),
        env_from,
        resources: cluster.spec.pod.resources.clone(),
        security_context: Some(hardened_container_security_context()),
        liveness_probe: Some(http_probe("/health", HTTP_PORT, 15, 3, 3)),
        readiness_probe: Some(http_probe("/ready", HTTP_PORT, 5, 3, 3)),
        startup_probe: Some(http_probe("/ready", HTTP_PORT, 5, 3, 36)),
        lifecycle,
        volume_mounts: Some(volume_mounts),
        ..Default::default()
    }
}

fn compute_shutdown_drain_cap_secs(
    termination_grace_period_seconds: i64,
    pre_drain_seconds: i64,
) -> i64 {
    let pre_drain_total = pre_drain_seconds.max(0).saturating_mul(2);
    let remaining = termination_grace_period_seconds
        .max(1)
        .saturating_sub(pre_drain_total);
    if remaining > 5 {
        remaining - 5
    } else {
        remaining.saturating_sub(1).max(1)
    }
}

fn build_host_env(
    cluster: &AgiStackCluster,
    opts: &DeploymentBuildOpts,
    has_seed_plugins: bool,
) -> Vec<EnvVar> {
    let drain_cap_secs = compute_shutdown_drain_cap_secs(
        cluster.spec.pod.termination_grace_period_seconds,
        cluster.spec.pod.pre_drain_seconds,
    );
    let mut env = vec![
        env_field_ref("POD_NAME", "metadata.name"),
        env_secret("SECRET_KEY", &cluster.spec.auth.secret_key_ref),
        env_secret(
            "AGISTACK_VAULT_MASTER_KEY",
            &cluster.spec.auth.vault_master_key_ref,
        ),
        env_plain("AGISTACK_REQUIRE_SHARED_VAULT", "1"),
        env_plain(
            "AGISTACK_METRICS_BIND",
            format!("0.0.0.0:{}", cluster.spec.monitoring.metrics_port),
        ),
        env_plain(
            "AGISTACK_SHUTDOWN_PRE_DRAIN_SECS",
            cluster.spec.pod.pre_drain_seconds.to_string(),
        ),
        env_plain(
            "AGISTACK_SHUTDOWN_DRAIN_CAP_SECS",
            drain_cap_secs.to_string(),
        ),
    ];

    let cors: Vec<&str> = cluster
        .spec
        .auth
        .cors_origins
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !cors.is_empty() {
        env.push(env_plain("AGISTACK_CORS_ORIGINS", cors.join(",")));
    }

    if opts.skip_auto_migrate {
        env.push(env_plain("AGISTACK_SKIP_AUTO_MIGRATE", "1"));
    }

    if let Some(ref admin) = cluster.spec.auth.bootstrap_admin {
        env.push(env_plain(
            "AGISTACK_BOOTSTRAP_ADMIN_EMAIL",
            admin.email.trim(),
        ));
        env.push(env_secret(
            "AGISTACK_BOOTSTRAP_ADMIN_PASSWORD",
            &admin.password_secret_ref,
        ));
        if let Some(role) = trimmed_opt(admin.role.as_deref()) {
            env.push(env_plain("AGISTACK_BOOTSTRAP_ADMIN_ROLE", role));
        }
        if let Some(tenant) = trimmed_opt(admin.tenant_id.as_deref()) {
            env.push(env_plain("AGISTACK_BOOTSTRAP_ADMIN_TENANT", tenant));
        }
    }

    push_storage_env(cluster, &mut env);

    if has_seed_plugins {
        env.push(env_plain(
            "AGISTACK_SEED_PLUGINS_DIR",
            SEED_PLUGINS_DIR_PATH,
        ));
    }

    push_sandbox_env(cluster, &mut env);

    if let Some(ref llm) = cluster.spec.llm {
        let seen: BTreeSet<String> = env.iter().map(|e| e.name.clone()).collect();
        let mut extra_seen = BTreeSet::new();
        for extra in &llm.extra_env {
            let name = extra.name.trim();
            if name.is_empty() || seen.contains(name) || !extra_seen.insert(name.to_string()) {
                continue;
            }
            let mut normalized = extra.clone();
            normalized.name = name.to_string();
            env.push(normalized);
        }
    }

    env
}

fn push_storage_env(cluster: &AgiStackCluster, env: &mut Vec<EnvVar>) {
    let pg = &cluster.spec.storage.postgres;
    env.push(env_secret("DATABASE_URL", &pg.url_secret_ref));
    if let Some(project_id) = trimmed_opt(pg.project_id.as_deref()) {
        env.push(env_plain("AGISTACK_PG_PROJECT_ID", project_id));
    }
    if let Some(max_conns) = pg.max_connections {
        env.push(env_plain(
            "AGISTACK_PG_MAX_CONNECTIONS",
            max_conns.to_string(),
        ));
    }
    if let Some(lease_conns) = pg.lease_pool_connections {
        env.push(env_plain(
            "AGISTACK_PG_LEASE_POOL_CONNECTIONS",
            lease_conns.to_string(),
        ));
    }
    if let Some(timeout_ms) = pg.statement_timeout_ms {
        env.push(env_plain(
            "AGISTACK_PG_STATEMENT_TIMEOUT_MS",
            timeout_ms.to_string(),
        ));
    }

    push_source_s3_env(env, &cluster.spec.storage.s3);

    if let Some(ref neo4j) = cluster.spec.storage.neo4j {
        env.push(env_plain("NEO4J_URI", neo4j.uri.trim()));
        if let Some(user) = trimmed_opt(neo4j.user.as_deref()) {
            env.push(env_plain("NEO4J_USER", user));
        }
        env.push(env_secret("NEO4J_PASSWORD", &neo4j.password_secret_ref));
    }
}

fn push_sandbox_env(cluster: &AgiStackCluster, env: &mut Vec<EnvVar>) {
    match cluster.spec.sandbox.mode {
        SandboxMode::CubeSandbox => {
            env.push(env_plain("AGISTACK_SANDBOX_ACTIVE_PROVIDER", "cubesandbox"));
            env.push(env_plain("AGISTACK_SANDBOX_FALLBACK_ENABLED", "false"));
            if let Some(ref cube) = cluster.spec.sandbox.cube_sandbox {
                env.push(env_plain(
                    "AGISTACK_CUBESANDBOX_API_URL",
                    cube.api_url.trim(),
                ));
                if let Some(domain) = trimmed_opt(cube.domain.as_deref()) {
                    env.push(env_plain("AGISTACK_CUBESANDBOX_DOMAIN", domain));
                }
                if let Some(template_id) = trimmed_opt(cube.template_id.as_deref()) {
                    env.push(env_plain("AGISTACK_CUBESANDBOX_TEMPLATE_ID", template_id));
                }
                if let Some(proxy_ip) = trimmed_opt(cube.proxy_node_ip.as_deref()) {
                    env.push(env_plain("AGISTACK_CUBESANDBOX_PROXY_NODE_IP", proxy_ip));
                }
                if let Some(proxy_port) = cube.proxy_port {
                    env.push(env_plain(
                        "AGISTACK_CUBESANDBOX_PROXY_PORT",
                        proxy_port.to_string(),
                    ));
                }
                if let Some(ref key_ref) = cube.api_key_secret_ref {
                    env.push(env_secret("AGISTACK_CUBESANDBOX_API_KEY", key_ref));
                }
                if cube.sync_secrets_on_boot {
                    env.push(env_plain("AGISTACK_SANDBOX_SYNC_SECRETS", "1"));
                }
            }
        }
        SandboxMode::DinD => {
            env.push(env_plain("AGISTACK_SANDBOX_ACTIVE_PROVIDER", "docker"));
            env.push(env_plain("AGISTACK_SANDBOX_FALLBACK_ENABLED", "false"));
            env.push(env_plain("DOCKER_HOST", "tcp://127.0.0.1:2375"));
            env.push(env_plain("AGISTACK_REQUIRE_DOCKER_ON_BOOT", "1"));
        }
    }
}

fn build_llm_env_from(cluster: &AgiStackCluster) -> Option<Vec<EnvFromSource>> {
    let llm = cluster.spec.llm.as_ref()?;
    let refs: Vec<EnvFromSource> = llm
        .env_from_secret_refs
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|name| EnvFromSource {
            secret_ref: Some(SecretEnvSource {
                name: name.to_string(),
                optional: None,
            }),
            ..Default::default()
        })
        .collect();
    if refs.is_empty() {
        None
    } else {
        Some(refs)
    }
}

fn build_seed_init_container(cluster: &AgiStackCluster, seed_image: &str) -> Container {
    Container {
        name: SEED_INIT_CONTAINER_NAME.to_string(),
        image: Some(seed_image.to_string()),
        image_pull_policy: cluster.spec.image.pull_policy.clone(),
        command: Some(vec![
            "sh".to_string(),
            "-c".to_string(),
            format!("cp -R /seed-plugins/. {SEED_PLUGINS_DIR_PATH}/"),
        ]),
        security_context: Some(hardened_container_security_context()),
        volume_mounts: Some(vec![VolumeMount {
            name: VOLUME_SEED_PLUGINS.to_string(),
            mount_path: SEED_PLUGINS_DIR_PATH.to_string(),
            read_only: Some(false),
            ..Default::default()
        }]),
        ..Default::default()
    }
}

fn build_dind_sidecar(cluster: &AgiStackCluster) -> Container {
    let dind = cluster.spec.sandbox.dind.clone().unwrap_or_default();
    Container {
        name: DIND_CONTAINER_NAME.to_string(),
        image: Some(dind.image),
        image_pull_policy: cluster.spec.image.pull_policy.clone(),
        restart_policy: Some("Always".to_string()),
        args: Some(vec![
            "dockerd".to_string(),
            "--host=tcp://127.0.0.1:2375".to_string(),
            "--host=unix:///var/run/docker.sock".to_string(),
        ]),
        env: Some(vec![env_plain("DOCKER_TLS_CERTDIR", "")]),
        resources: dind.resources,
        security_context: Some(SecurityContext {
            privileged: Some(true),
            run_as_non_root: Some(false),
            run_as_user: Some(0),
            run_as_group: Some(0),
            ..Default::default()
        }),
        startup_probe: Some(Probe {
            exec: Some(ExecAction {
                command: Some(vec![
                    "docker".to_string(),
                    "-H".to_string(),
                    "tcp://127.0.0.1:2375".to_string(),
                    "info".to_string(),
                ]),
            }),
            period_seconds: Some(2),
            timeout_seconds: Some(3),
            failure_threshold: Some(30),
            ..Default::default()
        }),
        volume_mounts: Some(vec![VolumeMount {
            name: VOLUME_DIND_STORAGE.to_string(),
            mount_path: "/var/lib/docker".to_string(),
            ..Default::default()
        }]),
        ..Default::default()
    }
}

fn build_pod_volumes(has_seed_image: bool, seed_pvc: Option<&str>, is_dind: bool) -> Vec<Volume> {
    let mut volumes = vec![
        Volume {
            name: VOLUME_DATA.to_string(),
            empty_dir: Some(EmptyDirVolumeSource::default()),
            ..Default::default()
        },
        Volume {
            name: VOLUME_WORKSPACE.to_string(),
            empty_dir: Some(EmptyDirVolumeSource::default()),
            ..Default::default()
        },
    ];
    if has_seed_image {
        volumes.push(Volume {
            name: VOLUME_SEED_PLUGINS.to_string(),
            empty_dir: Some(EmptyDirVolumeSource::default()),
            ..Default::default()
        });
    } else if let Some(claim_name) = seed_pvc {
        volumes.push(Volume {
            name: VOLUME_SEED_PLUGINS.to_string(),
            persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                claim_name: claim_name.to_string(),
                read_only: Some(true),
            }),
            ..Default::default()
        });
    }
    if is_dind {
        volumes.push(Volume {
            name: VOLUME_DIND_STORAGE.to_string(),
            empty_dir: Some(EmptyDirVolumeSource::default()),
            ..Default::default()
        });
    }
    volumes
}

fn http_probe(
    path: &str,
    port: i32,
    period_seconds: i32,
    timeout_seconds: i32,
    failure_threshold: i32,
) -> Probe {
    Probe {
        http_get: Some(HTTPGetAction {
            path: Some(path.to_string()),
            port: IntOrString::Int(port),
            scheme: Some("HTTP".to_string()),
            ..Default::default()
        }),
        period_seconds: Some(period_seconds),
        timeout_seconds: Some(timeout_seconds),
        failure_threshold: Some(failure_threshold),
        ..Default::default()
    }
}
