//! Unit tests for Service, Ingress, NetworkPolicy, ServiceMonitor, HPA, PDB, and Job builders.

use std::collections::BTreeMap;

use k8s_openapi::api::networking::v1::{
    IPBlock, IngressTLS, NetworkPolicyEgressRule, NetworkPolicyPeer, NetworkPolicyPort,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;

use super::tests::{
    assert_env_secret_ref, assert_env_value, assert_hardened_security_context, base_cluster,
    sample_backup_dest,
};
use super::*;
use crate::crd::{
    AgiStackBackup, AgiStackBackupSpec, AgiStackRestore, AgiStackRestoreSpec, IngressSpec,
    NetworkPolicyEgressMode, PdbSpec,
};

#[test]
fn ingress_routes_only_http_port_8000_and_never_metrics_9090() {
    let mut cluster = base_cluster();
    assert!(build_ingress(&cluster).is_none());

    cluster.spec.ingress = Some(IngressSpec {
        enabled: false,
        class_name: Some("nginx".into()),
        hosts: vec!["agi.example.com".into()],
        tls: Vec::new(),
        annotations: BTreeMap::new(),
    });
    assert!(build_ingress(&cluster).is_none());

    let mut user_ann = BTreeMap::new();
    user_ann.insert(
        "cert-manager.io/cluster-issuer".into(),
        "letsencrypt".into(),
    );
    user_ann.insert(
        "nginx.ingress.kubernetes.io/proxy-read-timeout".into(),
        "7200".into(),
    );
    cluster.spec.ingress = Some(IngressSpec {
        enabled: true,
        class_name: Some("nginx".into()),
        hosts: vec!["agi.example.com".into(), "api.example.com".into()],
        tls: vec![IngressTLS {
            hosts: Some(vec!["agi.example.com".into()]),
            secret_name: Some("agi-tls".into()),
        }],
        annotations: user_ann,
    });

    let ing = build_ingress(&cluster).expect("enabled Ingress");
    let ing_json = serde_json::to_value(&ing).expect("serialize Ingress");
    assert_eq!(ing_json["apiVersion"], "networking.k8s.io/v1");
    assert_eq!(ing_json["kind"], "Ingress");
    assert!(ing_json.get("status").is_none());

    let ann = ing.metadata.annotations.as_ref().expect("annotations");
    assert_eq!(
        ann.get("nginx.ingress.kubernetes.io/proxy-read-timeout")
            .map(String::as_str),
        Some("7200")
    );
    assert_eq!(
        ann.get("nginx.ingress.kubernetes.io/proxy-send-timeout")
            .map(String::as_str),
        Some("3600")
    );
    assert_eq!(
        ann.get("nginx.ingress.kubernetes.io/proxy-buffering")
            .map(String::as_str),
        Some("off")
    );
    assert_eq!(
        ann.get("cert-manager.io/cluster-issuer")
            .map(String::as_str),
        Some("letsencrypt")
    );

    let spec = ing.spec.as_ref().expect("IngressSpec");
    assert_eq!(spec.ingress_class_name.as_deref(), Some("nginx"));
    let rules = spec.rules.as_deref().expect("Ingress rules");
    assert_eq!(rules.len(), 2);
    for rule in rules {
        let paths = &rule.http.as_ref().expect("http rule").paths;
        assert_eq!(paths.len(), 1);
        let backend_svc = paths[0].backend.service.as_ref().expect("service backend");
        assert_eq!(backend_svc.name, "prod-agi");
        let port = backend_svc.port.as_ref().expect("backend port");
        assert_eq!(port.number, Some(8000));
        assert_ne!(port.number, Some(9090));
    }

    let serialized = serde_json::to_string(&ing).expect("serialize Ingress");
    assert!(!serialized.contains("9090"), "must never expose 9090");
    assert!(
        !serialized.contains("\"metrics\""),
        "must never expose metrics"
    );

    // Non-nginx class preserves user annotations without injecting nginx-specific defaults.
    cluster.spec.ingress = Some(IngressSpec {
        enabled: true,
        class_name: Some("alb".into()),
        hosts: vec!["agi.example.com".into()],
        tls: Vec::new(),
        annotations: BTreeMap::from([(
            "alb.ingress.kubernetes.io/scheme".into(),
            "internet-facing".into(),
        )]),
    });
    let alb = build_ingress(&cluster).expect("ALB Ingress");
    let alb_ann = alb.metadata.annotations.as_ref().expect("ALB annotations");
    assert_eq!(
        alb_ann
            .get("alb.ingress.kubernetes.io/scheme")
            .map(String::as_str),
        Some("internet-facing")
    );
    assert!(!alb_ann.contains_key("nginx.ingress.kubernetes.io/proxy-buffering"));
}

#[test]
fn network_policy_blocks_imds_in_restricted_public_https_and_denies_all_in_strict_mode() {
    let mut cluster = base_cluster();
    assert!(build_network_policy(&cluster).is_none());

    let pg_egress = NetworkPolicyEgressRule {
        ports: Some(vec![NetworkPolicyPort {
            port: Some(IntOrString::Int(5432)),
            protocol: Some("TCP".into()),
            end_port: None,
        }]),
        to: Some(vec![NetworkPolicyPeer {
            ip_block: Some(IPBlock {
                cidr: "10.20.0.0/16".into(),
                except: None,
            }),
            namespace_selector: None,
            pod_selector: None,
        }]),
    };

    cluster.spec.network_policy.enabled = true;
    cluster.spec.network_policy.egress_mode = NetworkPolicyEgressMode::RestrictedPublicHttps;
    cluster.spec.network_policy.extra_egress_rules = vec![pg_egress.clone()];
    cluster.spec.network_policy.ingress_namespace_selector = Some(LabelSelector {
        match_labels: Some(BTreeMap::from([(
            "kubernetes.io/metadata.name".into(),
            "ingress-nginx".into(),
        )])),
        ..Default::default()
    });
    cluster.spec.network_policy.ingress_pod_selector = Some(LabelSelector {
        match_labels: Some(BTreeMap::from([(
            "app.kubernetes.io/name".into(),
            "ingress-nginx".into(),
        )])),
        ..Default::default()
    });
    cluster.spec.network_policy.monitoring_namespace_selector = Some(LabelSelector {
        match_labels: Some(BTreeMap::from([(
            "kubernetes.io/metadata.name".into(),
            "monitoring".into(),
        )])),
        ..Default::default()
    });

    let restricted = build_network_policy(&cluster).expect("RestrictedPublicHttps policy");
    let r_spec = restricted.spec.as_ref().expect("NetworkPolicySpec");
    let r_ingress = r_spec.ingress.as_deref().expect("ingress rules");
    assert_eq!(
        r_ingress.len(),
        2,
        "expected HTTP 8000 + metrics 9090 rules"
    );
    let http_peer = &r_ingress[0].from.as_deref().unwrap()[0];
    assert!(http_peer.namespace_selector.is_some());
    assert!(http_peer.pod_selector.is_some());
    assert_eq!(
        r_ingress[1].ports.as_deref().unwrap()[0].port,
        Some(IntOrString::Int(9090))
    );

    let r_egress = r_spec.egress.as_deref().expect("egress rules");
    assert!(r_egress.iter().any(|rule| {
        let ports = rule.ports.as_deref().unwrap_or_default();
        ports
            .iter()
            .any(|p| p.port == Some(IntOrString::Int(53)) && p.protocol.as_deref() == Some("UDP"))
            && ports.iter().any(|p| {
                p.port == Some(IntOrString::Int(53)) && p.protocol.as_deref() == Some("TCP")
            })
    }));

    let https_rule = r_egress
        .iter()
        .find(|rule| {
            rule.ports
                .as_deref()
                .unwrap_or_default()
                .iter()
                .any(|p| p.port == Some(IntOrString::Int(443)))
        })
        .expect("public HTTPS 443 egress rule");
    let ip_block = https_rule
        .to
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find_map(|peer| peer.ip_block.as_ref())
        .expect("HTTPS ipBlock");
    assert_eq!(ip_block.cidr, "0.0.0.0/0");
    let except = ip_block.except.as_deref().unwrap_or_default();
    for blocked in [
        "169.254.169.254/32",
        "169.254.0.0/16",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
    ] {
        assert!(
            except.iter().any(|c| c == blocked),
            "RestrictedPublicHttps must exclude {blocked}, got {except:?}"
        );
    }
    assert!(r_egress.contains(&pg_egress));

    // DenyAllExceptExtra mode: ONLY DNS 53 + extraEgressRules, zero 443/public rules,
    // and no metrics ingress rule when monitoring selector and ServiceMonitor are both unset.
    cluster.spec.network_policy.egress_mode = NetworkPolicyEgressMode::DenyAllExceptExtra;
    cluster.spec.network_policy.monitoring_namespace_selector = None;
    cluster.spec.monitoring.service_monitor.enabled = false;
    let strict = build_network_policy(&cluster).expect("DenyAllExceptExtra policy");
    let s_spec = strict.spec.as_ref().unwrap();
    assert_eq!(
        s_spec.ingress.as_deref().unwrap().len(),
        1,
        "metrics port stays closed when monitoring selector and ServiceMonitor are disabled"
    );
    let s_egress = s_spec.egress.as_deref().unwrap();
    assert_eq!(s_egress.len(), 2, "strict mode emits only DNS 53 + extra");
    assert!(!s_egress.iter().any(|rule| {
        rule.ports
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|p| p.port == Some(IntOrString::Int(443)))
    }));
    assert!(s_egress.contains(&pg_egress));
}

#[test]
fn jobs_inject_secrets_strictly_via_env_never_argv() {
    let cluster = base_cluster();
    let dest = sample_backup_dest();

    let backup = AgiStackBackup {
        metadata: ObjectMeta {
            name: Some("prod-agi-20261222".into()),
            namespace: Some("agistack-prod".into()),
            uid: Some("backup-uid-456".into()),
            ..Default::default()
        },
        spec: AgiStackBackupSpec {
            cluster_ref: "prod-agi".into(),
            destination: Some(dest.clone()),
            tools_image: None,
            include_s3_artifacts: true,
            delete_remote_on_delete: false,
            active_deadline_seconds: 1800,
        },
        status: None,
    };

    let restore = AgiStackRestore {
        metadata: ObjectMeta {
            name: Some("prod-agi-restore-1".into()),
            namespace: Some("agistack-prod".into()),
            uid: Some("restore-uid-789".into()),
            ..Default::default()
        },
        spec: AgiStackRestoreSpec {
            cluster_ref: "prod-agi".into(),
            backup_ref: Some("prod-agi-20261222".into()),
            external_source: None,
            restore_s3_artifacts: true,
            purge_s3_prefix_before_restore: false,
            ignore_vault_key_mismatch: true,
            suspend_cluster_during_restore: true,
            run_post_restore_migration: true,
            tools_image: None,
            active_deadline_seconds: 2400,
        },
        status: None,
    };

    // 1. Migration Job.
    let mig = build_migration_job(
        &cluster,
        "ghcr.io/s1366560/agistack-host:v0.4.0",
        "prod-agi-migrate-v040",
    );
    let mig_spec = mig.spec.as_ref().expect("migration JobSpec");
    assert_eq!(mig_spec.backoff_limit, Some(2));
    assert_eq!(mig_spec.active_deadline_seconds, Some(600));
    assert_ne!(
        mig_spec
            .template
            .metadata
            .as_ref()
            .and_then(|m| m.labels.as_ref())
            .and_then(|l| l.get("app.kubernetes.io/component"))
            .map(String::as_str),
        Some(COMPONENT_HOST),
        "Job pods must never match the host Service selector"
    );
    let mig_pod = mig_spec.template.spec.as_ref().expect("migration PodSpec");
    let mig_c = &mig_pod.containers[0];
    assert_eq!(mig_c.command, None);
    assert_eq!(mig_c.args.as_deref(), Some(&["migrate".to_string()][..]));
    assert_hardened_security_context(
        mig_c
            .security_context
            .as_ref()
            .expect("mig securityContext"),
        "migrate container",
    );
    assert_env_secret_ref(mig_c, ENV_DATABASE_URL, "agistack-pg", "databaseUrl");
    assert!(mig_pod
        .volumes
        .as_deref()
        .unwrap_or_default()
        .iter()
        .any(|v| v.name == "tmp" && v.empty_dir.is_some()));

    // 2. Backup Job.
    let bk = build_backup_job(
        &cluster,
        &backup,
        &dest,
        "ghcr.io/s1366560/agistack-backup:v0.3.0",
        "prod-agi-backup-job",
    );
    let bk_spec = bk.spec.as_ref().expect("backup JobSpec");
    assert_eq!(bk_spec.backoff_limit, Some(0));
    assert_eq!(bk_spec.active_deadline_seconds, Some(1800));
    assert_eq!(
        bk.metadata
            .owner_references
            .as_ref()
            .and_then(|o| o.first())
            .map(|o| (o.kind.as_str(), o.uid.as_str(), o.controller)),
        Some(("AgiStackBackup", "backup-uid-456", Some(true)))
    );
    let bk_pod = bk_spec.template.spec.as_ref().expect("backup PodSpec");
    let bk_c = &bk_pod.containers[0];
    assert_eq!(bk_c.command, None);
    assert_eq!(bk_c.args.as_deref(), Some(&["backup-exec".to_string()][..]));
    assert_hardened_security_context(
        bk_c.security_context
            .as_ref()
            .expect("backup securityContext"),
        "backup container",
    );
    assert_env_secret_ref(bk_c, ENV_DATABASE_URL, "agistack-pg", "databaseUrl");
    assert_env_secret_ref(
        bk_c,
        ENV_VAULT_MASTER_KEY,
        "agistack-auth",
        "vaultMasterKey",
    );
    assert_env_secret_ref(bk_c, ENV_SOURCE_S3_ACCESS_KEY, "agistack-s3", "accessKeyId");
    assert_env_secret_ref(
        bk_c,
        ENV_SOURCE_S3_SECRET_KEY,
        "agistack-s3",
        "secretAccessKey",
    );
    assert_env_secret_ref(
        bk_c,
        ENV_SOURCE_S3_SESSION_TOKEN,
        "agistack-s3",
        "sessionToken",
    );
    assert_env_secret_ref(
        bk_c,
        ENV_BACKUP_S3_ACCESS_KEY,
        "agistack-backup-s3",
        "bkAccessKey",
    );
    assert_env_secret_ref(
        bk_c,
        ENV_BACKUP_S3_SECRET_KEY,
        "agistack-backup-s3",
        "bkSecretKey",
    );
    assert_env_secret_ref(
        bk_c,
        ENV_BACKUP_S3_SESSION_TOKEN,
        "agistack-backup-s3",
        "bkSessionToken",
    );
    assert_env_value(bk_c, ENV_BACKUP_ID, "prod-agi-20261222");
    assert_env_value(bk_c, ENV_CLUSTER_NAME, "prod-agi");
    assert_env_value(bk_c, ENV_CLUSTER_NAMESPACE, "agistack-prod");
    assert_env_value(
        bk_c,
        ENV_CLUSTER_IMAGE,
        "ghcr.io/s1366560/agistack-host:v0.2.9",
    );
    assert_env_value(bk_c, ENV_BACKUP_INCLUDE_S3, "1");
    assert_env_value(bk_c, ENV_BACKUP_S3_BUCKET, "agistack-backups");
    assert_env_value(bk_c, ENV_BACKUP_S3_PREFIX, "nightly");
    assert_env_value(bk_c, ENV_SCRATCH_DIR, "/tmp");
    assert_env_value(bk_c, ENV_TERMINATION_LOG_PATH, "/dev/termination-log");

    // 3. Validate-only & Full Restore Jobs.
    let val_job = build_restore_job(
        &cluster,
        &restore,
        &dest,
        "nightly/prod-agi-20261222/manifest.json",
        "ghcr.io/s1366560/agistack-backup:v0.3.0",
        true,
        "prod-agi-validate-1",
    );
    let val_c = &val_job
        .spec
        .as_ref()
        .unwrap()
        .template
        .spec
        .as_ref()
        .unwrap()
        .containers[0];
    assert_eq!(val_c.command, None);
    assert_eq!(
        val_c.args.as_deref(),
        Some(&["restore-exec".to_string(), "--validate-only".to_string()][..])
    );
    assert_env_value(val_c, ENV_RESTORE_VALIDATE_ONLY, "1");
    assert_env_value(
        val_c,
        ENV_RESTORE_MANIFEST_KEY,
        "nightly/prod-agi-20261222/manifest.json",
    );
    assert_env_value(val_c, ENV_RESTORE_S3_ARTIFACTS, "1");
    assert_env_value(val_c, ENV_RESTORE_PURGE_S3_PREFIX, "0");
    assert_env_value(val_c, ENV_RESTORE_IGNORE_VAULT_KEY_MISMATCH, "1");
    assert_env_secret_ref(val_c, ENV_DATABASE_URL, "agistack-pg", "databaseUrl");
    assert_env_secret_ref(
        val_c,
        ENV_VAULT_MASTER_KEY,
        "agistack-auth",
        "vaultMasterKey",
    );

    let res_job = build_restore_job(
        &cluster,
        &restore,
        &dest,
        "nightly/prod-agi-20261222/manifest.json",
        "ghcr.io/s1366560/agistack-backup:v0.3.0",
        false,
        "prod-agi-restore-job-1",
    );
    let res_spec = res_job.spec.as_ref().expect("restore JobSpec");
    assert_eq!(res_spec.backoff_limit, Some(0));
    assert_eq!(res_spec.active_deadline_seconds, Some(2400));
    assert_eq!(
        res_job
            .metadata
            .owner_references
            .as_ref()
            .and_then(|o| o.first())
            .map(|o| (o.kind.as_str(), o.uid.as_str(), o.controller)),
        Some(("AgiStackRestore", "restore-uid-789", Some(true)))
    );
    let res_c = &res_spec.template.spec.as_ref().unwrap().containers[0];
    assert_eq!(res_c.command, None);
    assert_eq!(
        res_c.args.as_deref(),
        Some(&["restore-exec".to_string()][..])
    );
    assert_env_value(res_c, ENV_RESTORE_VALIDATE_ONLY, "0");
    assert_hardened_security_context(
        res_c
            .security_context
            .as_ref()
            .expect("restore securityContext"),
        "restore container",
    );
}

#[test]
fn service_hpa_pdb_and_service_monitor_builders_follow_cluster_spec() {
    let mut cluster = base_cluster();
    cluster.spec.monitoring.metrics_port = 9191;
    cluster.spec.monitoring.service_monitor.enabled = true;
    cluster.spec.monitoring.service_monitor.interval = Some("15s".into());
    cluster
        .spec
        .monitoring
        .service_monitor
        .additional_labels
        .insert("release".into(), "kube-prometheus".into());
    cluster
        .spec
        .monitoring
        .service_monitor
        .additional_labels
        .insert(
            "app.kubernetes.io/managed-by".into(),
            "override-attempt".into(),
        );
    cluster.spec.autoscaling.target_active_ws_per_pod = Some(250);

    let svc = build_service(&cluster);
    let svc_json = serde_json::to_value(&svc).expect("serialize Service");
    assert_eq!(svc_json["apiVersion"], "v1");
    assert_eq!(svc_json["kind"], "Service");
    let svc_ports = svc.spec.as_ref().unwrap().ports.as_deref().unwrap();
    assert_eq!(svc_ports.len(), 2);
    assert_eq!(svc_ports[0].name.as_deref(), Some("http"));
    assert_eq!(svc_ports[0].port, 8000);
    assert_eq!(svc_ports[1].name.as_deref(), Some("metrics"));
    assert_eq!(svc_ports[1].port, 9191);

    let sm = build_service_monitor(&cluster).expect("ServiceMonitor");
    assert_eq!(sm["apiVersion"], "monitoring.coreos.com/v1");
    assert_eq!(sm["kind"], "ServiceMonitor");
    assert_eq!(sm["metadata"]["labels"]["release"], "kube-prometheus");
    assert_eq!(
        sm["metadata"]["labels"]["app.kubernetes.io/managed-by"], "agistack-operator",
        "additionalLabels must not clobber operator ownership labels"
    );
    assert_eq!(sm["spec"]["endpoints"][0]["port"], "metrics");
    assert_eq!(sm["spec"]["endpoints"][0]["path"], "/metrics");
    assert_eq!(sm["spec"]["endpoints"][0]["interval"], "15s");

    let hpa = build_hpa(&cluster).expect("HPA");
    let hpa_json = serde_json::to_value(&hpa).expect("serialize HPA");
    assert_eq!(hpa_json["apiVersion"], "autoscaling/v2");
    assert_eq!(hpa_json["kind"], "HorizontalPodAutoscaler");
    let hpa_spec = hpa.spec.as_ref().unwrap();
    assert_eq!(hpa_spec.scale_target_ref.kind, "Deployment");
    assert_eq!(hpa_spec.scale_target_ref.name, "prod-agi");
    assert_eq!(hpa_spec.min_replicas, Some(2));
    assert_eq!(hpa_spec.max_replicas, 10);
    assert_eq!(hpa_spec.metrics.as_deref().unwrap().len(), 3);
    assert_eq!(
        hpa_spec
            .behavior
            .as_ref()
            .and_then(|b| b.scale_down.as_ref())
            .and_then(|sd| sd.stabilization_window_seconds),
        Some(300)
    );

    let pdb = build_pdb(&cluster).expect("default PDB for minReplicas=2");
    let pdb_json = serde_json::to_value(&pdb).expect("serialize PDB");
    assert_eq!(pdb_json["apiVersion"], "policy/v1");
    assert_eq!(pdb_json["kind"], "PodDisruptionBudget");
    assert_eq!(
        pdb.spec.as_ref().unwrap().max_unavailable,
        Some(IntOrString::Int(1))
    );
    assert_eq!(pdb.spec.as_ref().unwrap().min_available, None);

    cluster.spec.pdb = Some(PdbSpec {
        enabled: None,
        min_available: Some(IntOrString::String("50%".into())),
        max_unavailable: None,
    });
    let pdb_min = build_pdb(&cluster).expect("minAvailable PDB");
    assert_eq!(
        pdb_min.spec.as_ref().unwrap().min_available,
        Some(IntOrString::String("50%".into()))
    );
    assert_eq!(pdb_min.spec.as_ref().unwrap().max_unavailable, None);

    cluster.spec.pdb = None;
    cluster.spec.autoscaling.enabled = false;
    cluster.spec.replicas = 1;
    assert!(build_hpa(&cluster).is_none());
    assert!(build_pdb(&cluster).is_none());
}
