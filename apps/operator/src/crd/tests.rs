//! Unit tests for `agistack.io/v1alpha1` CRDs, schema rendering, cron parsing, and validation.

use chrono::{Datelike, TimeZone, Utc, Weekday};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use serde::Deserialize;
use serde_json::json;

use super::*;

fn minimal_cluster_spec_json() -> serde_json::Value {
    json!({
        "image": {
            "repository": "ghcr.io/s1366560/agistack-host",
            "tag": "v0.2.0"
        },
        "auth": {
            "secretKeyRef": { "name": "agistack-auth", "key": "secretKey" },
            "vaultMasterKeyRef": { "name": "agistack-auth", "key": "vaultMasterKey" }
        },
        "storage": {
            "postgres": {
                "urlSecretRef": { "name": "agistack-pg", "key": "databaseUrl" }
            },
            "s3": {
                "bucket": "agistack-artifacts",
                "keyPrefix": "prod-data",
                "credentialsSecretRef": { "name": "agistack-s3" }
            }
        }
    })
}

fn sample_backup_destination(bucket: &str, prefix: Option<&str>) -> S3BackupDestination {
    S3BackupDestination {
        bucket: bucket.into(),
        endpoint: None,
        region: Some("us-east-1".into()),
        prefix: prefix.map(str::to_string),
        force_path_style: false,
        ensure_bucket: false,
        credentials_secret_ref: S3CredentialsSecretRef {
            name: "agistack-backup-s3".into(),
            access_key_id_key: "accessKeyId".into(),
            secret_access_key_key: "secretAccessKey".into(),
            session_token_key: None,
        },
    }
}

fn contains_forbidden_openapi_keys(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            if map.contains_key("$ref")
                || map.contains_key("$defs")
                || map.contains_key("definitions")
            {
                return true;
            }
            map.values().any(contains_forbidden_openapi_keys)
        }
        serde_json::Value::Array(items) => items.iter().any(contains_forbidden_openapi_keys),
        _ => false,
    }
}

#[test]
fn render_crds_yaml_emits_three_valid_v1alpha1_crds_with_status_subresource() {
    let yaml = render_crds_yaml().expect("render_crds_yaml should succeed");
    let docs: Vec<CustomResourceDefinition> = serde_yaml::Deserializer::from_str(&yaml)
        .map(|doc| CustomResourceDefinition::deserialize(doc).expect("valid CRD YAML document"))
        .collect();

    assert_eq!(docs.len(), 3, "expected exactly 3 CRD documents");

    let names: Vec<String> = docs
        .iter()
        .map(|crd| crd.metadata.name.clone().expect("CRD metadata.name"))
        .collect();
    assert_eq!(
        names,
        vec![
            "agistackclusters.agistack.io",
            "agistackbackups.agistack.io",
            "agistackrestores.agistack.io",
        ]
    );

    let expected_shortnames = ["agic", "agib", "agir"];
    for (crd, shortname) in docs.iter().zip(expected_shortnames) {
        assert_eq!(crd.spec.group, "agistack.io");
        assert_eq!(crd.spec.scope, "Namespaced");
        let shorts = crd.spec.names.short_names.as_deref().unwrap_or_default();
        assert!(
            shorts.contains(&shortname.to_string()),
            "CRD {:?} missing shortName {shortname}: {shorts:?}",
            crd.metadata.name
        );
        assert_eq!(crd.spec.versions.len(), 1);
        let version = &crd.spec.versions[0];
        assert_eq!(version.name, "v1alpha1");
        assert!(version.served);
        assert!(version.storage);
        let subresources = version
            .subresources
            .as_ref()
            .expect("CRD version must declare subresources");
        assert!(
            subresources.status.is_some(),
            "CRD {:?} must enable status subresource",
            crd.metadata.name
        );
        assert!(
            !version
                .additional_printer_columns
                .as_deref()
                .unwrap_or_default()
                .is_empty(),
            "CRD {:?} must declare printer columns",
            crd.metadata.name
        );
        let schema = version
            .schema
            .as_ref()
            .and_then(|s| s.open_api_v3_schema.as_ref())
            .expect("CRD must include openAPIV3Schema");
        let schema_json = serde_json::to_value(schema).expect("serialize schema");
        assert!(
            !contains_forbidden_openapi_keys(&schema_json),
            "CRD {:?} openAPIV3Schema must not contain $ref/$defs/definitions",
            crd.metadata.name
        );
    }

    let files = render_crd_files().expect("render_crd_files should succeed");
    let keys: Vec<&'static str> = files.keys().copied().collect();
    assert_eq!(
        keys,
        vec![
            "agistackbackups.yaml",
            "agistackclusters.yaml",
            "agistackrestores.yaml",
        ]
    );
    for (file, body) in &files {
        assert!(
            body.ends_with('\n'),
            "{file} must end with trailing newline"
        );
    }
    assert_eq!(
        files,
        render_crd_files().expect("second render must succeed"),
        "CRD YAML generation must be byte-for-byte deterministic"
    );
    assert_eq!(
        yaml,
        render_crds_yaml().expect("second multi-doc render must succeed"),
        "multi-doc CRD stream must be byte-for-byte deterministic"
    );
}

#[test]
fn cluster_spec_defaults_are_secure_and_multi_replica() {
    let spec: AgiStackClusterSpec = serde_json::from_value(minimal_cluster_spec_json())
        .expect("minimal cluster spec should deserialize");

    assert_eq!(spec.replicas, 2);
    assert_eq!(spec.sandbox.mode, SandboxMode::CubeSandbox);
    assert!(spec.autoscaling.enabled);
    assert_eq!(spec.autoscaling.min_replicas, 2);
    assert_eq!(spec.autoscaling.max_replicas, 10);
    assert_eq!(spec.autoscaling.target_cpu_utilization_percentage, Some(70));
    assert_eq!(
        spec.autoscaling.target_memory_utilization_percentage,
        Some(80)
    );
    assert_eq!(spec.autoscaling.scale_down_stabilization_seconds, 300);
    assert!(!spec.network_policy.enabled);
    assert_eq!(
        spec.network_policy.egress_mode,
        NetworkPolicyEgressMode::RestrictedPublicHttps
    );
    assert!(!spec.upgrade.backup_before_upgrade);
    assert!(spec.upgrade.run_migration_job);
    assert_eq!(spec.upgrade.progress_deadline_seconds, 600);
    assert_eq!(spec.upgrade.migration_backoff_limit, 2);
    assert!(!spec.upgrade.auto_rollback_on_rollout_failure);
    assert!(!spec.plugins.skip_default_plugins);
    assert!(!spec.plugins.disable_external_plugins);
    assert_eq!(spec.monitoring.metrics_port, 9090);
    assert_eq!(spec.pod.termination_grace_period_seconds, 45);
    assert_eq!(spec.pod.pre_drain_seconds, 5);
    assert_eq!(
        spec.storage.s3.credentials_secret_ref.access_key_id_key,
        "accessKeyId"
    );
    assert_eq!(
        spec.storage.s3.credentials_secret_ref.secret_access_key_key,
        "secretAccessKey"
    );

    assert!(
        spec.validate().is_ok(),
        "minimal valid cluster spec should pass validation: {:?}",
        spec.validate()
    );
}

#[test]
fn restore_spec_rejects_ambiguous_source_and_unsafe_s3_purge() {
    let ext = ExternalBackupSource {
        destination: sample_backup_destination("agistack-artifacts", Some("backups")),
        manifest_key: "backups/b1/manifest.json".into(),
    };

    let neither: AgiStackRestoreSpec = serde_json::from_value(json!({
        "clusterRef": "prod"
    }))
    .expect("deserialize neither");
    assert!(neither.restore_s3_artifacts);
    assert!(!neither.purge_s3_prefix_before_restore);
    assert!(!neither.ignore_vault_key_mismatch);
    assert!(neither.suspend_cluster_during_restore);
    assert!(neither.run_post_restore_migration);
    assert_eq!(neither.active_deadline_seconds, 3600);
    assert!(
        neither.validate().is_err(),
        "restore with neither backupRef nor externalSource must fail"
    );

    let both = AgiStackRestoreSpec {
        backup_ref: Some("daily-001".into()),
        external_source: Some(ext.clone()),
        ..neither.clone()
    };
    assert!(
        both.validate().is_err(),
        "restore with both backupRef and externalSource must fail"
    );

    let by_ref = AgiStackRestoreSpec {
        backup_ref: Some("daily-001".into()),
        ..neither.clone()
    };
    assert!(by_ref.validate().is_ok());

    let by_ext = AgiStackRestoreSpec {
        external_source: Some(ext),
        ..neither.clone()
    };
    assert!(by_ext.validate().is_ok());

    let purge_without_restore = AgiStackRestoreSpec {
        backup_ref: Some("daily-001".into()),
        restore_s3_artifacts: false,
        purge_s3_prefix_before_restore: true,
        ..neither.clone()
    };
    assert!(
        purge_without_restore.validate().is_err(),
        "purgeS3PrefixBeforeRestore without restoreS3Artifacts must fail"
    );

    // S3 disjoint prefix checks:
    assert!(validate_disjoint_s3_prefixes("b", None, "b", Some("backups"), true).is_err());
    assert!(validate_disjoint_s3_prefixes("b", Some(""), "b", Some("backups"), true).is_err());
    assert!(validate_disjoint_s3_prefixes("b", Some("///"), "b", Some("backups"), true).is_err());
    assert!(validate_disjoint_s3_prefixes("b", Some("data"), "b", Some("data"), true).is_err());
    assert!(
        validate_disjoint_s3_prefixes("b", Some("data"), "b", Some("data/backups"), true).is_err()
    );
    assert!(validate_disjoint_s3_prefixes("b", Some("data/app"), "b", Some("data"), true).is_err());
    assert!(validate_disjoint_s3_prefixes("b", Some("data"), "b", None, true).is_err());
    assert!(validate_disjoint_s3_prefixes("b", None, "other", Some("backups"), true).is_err());

    // Safe purge cases:
    assert!(validate_disjoint_s3_prefixes("b", Some("data"), "b", Some("backups"), true).is_ok());
    assert!(
        validate_disjoint_s3_prefixes("b", Some("app"), "b", Some("app-backups"), true).is_ok()
    );
    assert!(validate_disjoint_s3_prefixes(
        "source-b",
        Some("data"),
        "backup-b",
        Some("data"),
        true
    )
    .is_ok());
    assert!(
        validate_disjoint_s3_prefixes("source-b", Some("data"), "backup-b", None, true).is_ok()
    );

    // Upsert/merge mode (purge = false) always allowed:
    assert!(validate_disjoint_s3_prefixes("b", None, "b", None, false).is_ok());
    assert!(validate_disjoint_s3_prefixes("b", Some("data"), "b", Some("data"), false).is_ok());

    // externalSource.manifestKey must reside under destination.prefix when destination.prefix is set:
    let manifest_outside_dest_prefix = AgiStackRestoreSpec {
        external_source: Some(ExternalBackupSource {
            destination: sample_backup_destination("agistack-artifacts", Some("backups")),
            manifest_key: "other/b1/manifest.json".into(),
        }),
        ..neither.clone()
    };
    assert!(
        manifest_outside_dest_prefix.validate().is_err(),
        "manifestKey outside configured destination.prefix must fail validation"
    );

    let manifest_prefix_boundary_bypass = AgiStackRestoreSpec {
        external_source: Some(ExternalBackupSource {
            destination: sample_backup_destination("agistack-artifacts", Some("backups")),
            manifest_key: "backups-extra/b1/manifest.json".into(),
        }),
        ..neither.clone()
    };
    assert!(
        manifest_prefix_boundary_bypass.validate().is_err(),
        "manifestKey must match destination.prefix at a '/' segment boundary"
    );

    let trailing_slash_manifest = AgiStackRestoreSpec {
        external_source: Some(ExternalBackupSource {
            destination: sample_backup_destination("agistack-artifacts", Some("backups")),
            manifest_key: "backups/b1/".into(),
        }),
        ..neither.clone()
    };
    assert!(
        trailing_slash_manifest.validate().is_err(),
        "manifestKey ending with '/' must fail validation"
    );

    assert_eq!(
        ExternalBackupSource {
            destination: sample_backup_destination("agistack-artifacts", None),
            manifest_key: "manifest.json".into(),
        }
        .manifest_parent_prefix(),
        None
    );
    assert_eq!(
        ExternalBackupSource {
            destination: sample_backup_destination("agistack-artifacts", None),
            manifest_key: "shared/b1/manifest.json".into(),
        }
        .manifest_parent_prefix(),
        Some("shared/b1")
    );

    // Cross-CRD validate_with_cluster:
    let mut cluster: AgiStackClusterSpec =
        serde_json::from_value(minimal_cluster_spec_json()).expect("cluster spec");
    cluster.storage.s3.key_prefix = Some("shared".into());
    let unsafe_purge = AgiStackRestoreSpec {
        external_source: Some(ExternalBackupSource {
            destination: sample_backup_destination("agistack-artifacts", Some("shared/bak")),
            manifest_key: "shared/bak/b1/manifest.json".into(),
        }),
        purge_s3_prefix_before_restore: true,
        ..neither.clone()
    };
    assert!(unsafe_purge.validate_with_cluster(&cluster, None).is_err());

    // Shared-bucket externalSource with disjoint destination.prefix but manifestKey inside cluster keyPrefix:
    let manifest_inside_cluster_prefix = AgiStackRestoreSpec {
        external_source: Some(ExternalBackupSource {
            destination: sample_backup_destination("agistack-artifacts", Some("backups")),
            manifest_key: "shared/b1/manifest.json".into(),
        }),
        purge_s3_prefix_before_restore: true,
        ..neither.clone()
    };
    assert!(
        manifest_inside_cluster_prefix
            .validate_with_cluster(&cluster, None)
            .is_err(),
        "manifestKey inside cluster storage.s3.keyPrefix must fail purge validation"
    );

    // Shared-bucket externalSource with no destination.prefix and manifestKey inside cluster keyPrefix:
    let manifest_inside_cluster_no_dest_prefix = AgiStackRestoreSpec {
        external_source: Some(ExternalBackupSource {
            destination: sample_backup_destination("agistack-artifacts", None),
            manifest_key: "shared/b1/manifest.json".into(),
        }),
        purge_s3_prefix_before_restore: true,
        ..neither.clone()
    };
    assert!(
        manifest_inside_cluster_no_dest_prefix
            .validate_with_cluster(&cluster, None)
            .is_err(),
        "shared-bucket manifestKey inside cluster keyPrefix without destination.prefix must fail"
    );

    // Shared-bucket externalSource with root-level manifestKey (no '/'):
    let root_level_manifest = AgiStackRestoreSpec {
        external_source: Some(ExternalBackupSource {
            destination: sample_backup_destination("agistack-artifacts", None),
            manifest_key: "manifest.json".into(),
        }),
        purge_s3_prefix_before_restore: true,
        ..neither.clone()
    };
    assert!(
        root_level_manifest
            .validate_with_cluster(&cluster, None)
            .is_err(),
        "root-level manifestKey on shared bucket must fail purge validation"
    );

    let safe_purge = AgiStackRestoreSpec {
        external_source: Some(ExternalBackupSource {
            destination: sample_backup_destination("agistack-artifacts", Some("backups")),
            manifest_key: "backups/b1/manifest.json".into(),
        }),
        purge_s3_prefix_before_restore: true,
        ..neither.clone()
    };
    assert!(safe_purge.validate_with_cluster(&cluster, None).is_ok());

    // Different bucket with root-level manifestKey and non-empty cluster keyPrefix is safe:
    let cross_bucket_root_manifest = AgiStackRestoreSpec {
        external_source: Some(ExternalBackupSource {
            destination: sample_backup_destination("agistack-dr-backups", None),
            manifest_key: "manifest.json".into(),
        }),
        purge_s3_prefix_before_restore: true,
        ..neither
    };
    assert!(cross_bucket_root_manifest
        .validate_with_cluster(&cluster, None)
        .is_ok());
}

#[test]
fn cluster_spec_validates_cron_schedule_and_invariants() {
    let mut spec: AgiStackClusterSpec =
        serde_json::from_value(minimal_cluster_spec_json()).expect("cluster spec");
    spec.backup = Some(ClusterBackupSpec {
        destination: sample_backup_destination("agistack-backups", Some("daily")),
        tools_image: None,
        schedule: Some("0 2 * * *".into()),
        include_s3_artifacts: true,
        retention: BackupRetentionSpec {
            max_backups: 7,
            max_age_days: Some(30),
        },
    });
    assert!(spec.validate().is_ok());

    let sunday = parse_k8s_cron("0 3 * * 0").expect("Sunday cron");
    let after = Utc.with_ymd_and_hms(2026, 12, 21, 0, 0, 0).unwrap();
    let next_sunday = sunday.after(&after).next().expect("next Sunday");
    assert_eq!(next_sunday.weekday(), Weekday::Sun);

    let weekdays = parse_k8s_cron("0 3 * * 1-5").expect("Mon-Fri cron");
    let first_five: Vec<Weekday> = weekdays
        .after(&after)
        .take(5)
        .map(|dt| dt.weekday())
        .collect();
    assert_eq!(
        first_five,
        vec![
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
        ]
    );

    for invalid in [
        "",
        "bad",
        "0 2 * *",
        "0 0 2 * * *",
        "60 2 * * *",
        "0 3 * * 8",
    ] {
        spec.backup.as_mut().unwrap().schedule = Some(invalid.into());
        assert!(
            spec.validate().is_err(),
            "expected invalid cron '{invalid}' to fail validation"
        );
    }
    spec.backup.as_mut().unwrap().schedule = Some("0 2 * * *".into());

    // backupBeforeUpgrade requires backup section:
    let mut no_backup = spec.clone();
    no_backup.backup = None;
    no_backup.upgrade.backup_before_upgrade = true;
    assert!(no_backup.validate().is_err());

    // autoscaling bounds:
    let mut bad_hpa = spec.clone();
    bad_hpa.autoscaling.min_replicas = 5;
    bad_hpa.autoscaling.max_replicas = 3;
    assert!(bad_hpa.validate().is_err());

    // metrics port cannot collide with HTTP 8000:
    let mut bad_metrics = spec.clone();
    bad_metrics.monitoring.metrics_port = 8000;
    assert!(bad_metrics.validate().is_err());

    // PDB cannot set both minAvailable and maxUnavailable:
    let mut bad_pdb = spec.clone();
    bad_pdb.pdb = Some(PdbSpec {
        enabled: Some(true),
        min_available: Some(IntOrString::Int(1)),
        max_unavailable: Some(IntOrString::Int(1)),
    });
    assert!(bad_pdb.validate().is_err());

    // preDrainSeconds * 2 must be strictly less than terminationGracePeriodSeconds
    // (accounting for both preStop sleep and host pre-drain sleep phases):
    for (grace, pre_drain) in [(45, 45), (30, 15), (30, 20)] {
        let mut bad_drain = spec.clone();
        bad_drain.pod.termination_grace_period_seconds = grace;
        bad_drain.pod.pre_drain_seconds = pre_drain;
        let err = bad_drain.validate().expect_err(&format!(
            "grace={grace}, preDrain={pre_drain} must be rejected"
        ));
        assert!(
            err.contains("preStop") || err.contains("pre-drain"),
            "error should explain preStop/pre-drain phases, got: {err}"
        );
    }
    for (grace, pre_drain) in [(45, 5), (30, 2), (30, 14), (1, 0)] {
        let mut ok_drain = spec.clone();
        ok_drain.pod.termination_grace_period_seconds = grace;
        ok_drain.pod.pre_drain_seconds = pre_drain;
        assert!(
            ok_drain.validate().is_ok(),
            "grace={grace}, preDrain={pre_drain} should pass validation: {:?}",
            ok_drain.validate()
        );
    }

    // plugins seedImage and seedVolumeClaimName are mutually exclusive:
    let mut bad_seed = spec;
    bad_seed.plugins.seed_image = Some("ghcr.io/example/seeds:v1".into());
    bad_seed.plugins.seed_volume_claim_name = Some("seed-pvc".into());
    assert!(bad_seed.validate().is_err());
}

#[test]
fn backup_spec_defaults_and_validation() {
    let spec: AgiStackBackupSpec = serde_json::from_value(json!({
        "clusterRef": "prod"
    }))
    .expect("minimal backup spec");
    assert!(spec.include_s3_artifacts);
    assert!(!spec.delete_remote_on_delete);
    assert_eq!(spec.active_deadline_seconds, 3600);
    assert!(spec.validate().is_ok());

    let empty_ref = AgiStackBackupSpec {
        cluster_ref: "  ".into(),
        ..spec.clone()
    };
    assert!(empty_ref.validate().is_err());

    let zero_deadline = AgiStackBackupSpec {
        active_deadline_seconds: 0,
        ..spec
    };
    assert!(zero_deadline.validate().is_err());
}

#[test]
fn helpers_image_pdb_condition_and_cron_edge_cases() {
    let tag_only = ImageSpec {
        repository: "ghcr.io/s1366560/agistack-host".into(),
        tag: "v0.2.0".into(),
        digest: None,
        pull_policy: Some("IfNotPresent".into()),
        pull_secrets: vec![],
    };
    assert_eq!(
        tag_only.resolved_image(),
        "ghcr.io/s1366560/agistack-host:v0.2.0"
    );
    assert!(tag_only.validate().is_ok());

    let with_digest = ImageSpec {
        digest: Some("sha256:abcdef".into()),
        ..tag_only.clone()
    };
    assert_eq!(
        with_digest.resolved_image(),
        "ghcr.io/s1366560/agistack-host:v0.2.0@sha256:abcdef"
    );

    let digest_only = ImageSpec {
        tag: "".into(),
        digest: Some("sha256:abcdef".into()),
        ..tag_only
    };
    assert_eq!(
        digest_only.resolved_image(),
        "ghcr.io/s1366560/agistack-host@sha256:abcdef"
    );
    assert!(digest_only.validate().is_ok());

    let pdb = PdbSpec::default();
    assert!(!pdb.is_enabled_for_replicas(1));
    assert!(pdb.is_enabled_for_replicas(2));
    assert_eq!(pdb.effective_max_unavailable(), Some(IntOrString::Int(1)));

    let mut conditions = Vec::new();
    let initial = Condition {
        type_: "Ready".into(),
        status: "False".into(),
        reason: "Provisioning".into(),
        message: "starting".into(),
        observed_generation: Some(1),
        last_transition_time: "2026-01-01T00:00:00Z".into(),
    };
    upsert_condition(&mut conditions, initial);
    upsert_condition(
        &mut conditions,
        Condition::now("Ready", "False", "Migrating", "migrating", Some(1)),
    );
    assert_eq!(conditions.len(), 1);
    assert_eq!(conditions[0].last_transition_time, "2026-01-01T00:00:00Z");
    assert_eq!(conditions[0].reason, "Migrating");

    upsert_condition(
        &mut conditions,
        Condition::now("Ready", "True", "ClusterReady", "ready", Some(1)),
    );
    assert_ne!(conditions[0].last_transition_time, "2026-01-01T00:00:00Z");
    assert_eq!(conditions[0].status, "True");

    let mut cluster: AgiStackClusterSpec =
        serde_json::from_value(minimal_cluster_spec_json()).expect("cluster spec");
    cluster.auth.bootstrap_admin = Some(BootstrapAdminSpec {
        email: "admin@example.com".into(),
        password_secret_ref: SecretKeyRef {
            name: "admin-secret".into(),
            key: "password".into(),
        },
        tenant_id: Some("default".into()),
        role: Some("superadmin".into()),
    });
    assert!(cluster.validate().is_ok());

    cluster.auth.bootstrap_admin.as_mut().unwrap().role = Some("not-a-role".into());
    assert!(cluster.validate().is_err());

    // Extended K8s 5-field cron day-of-week coverage:
    let sun7 = parse_k8s_cron("0 3 * * 7").expect("7=Sunday");
    let after = Utc.with_ymd_and_hms(2026, 12, 21, 0, 0, 0).unwrap();
    assert_eq!(sun7.after(&after).next().unwrap().weekday(), Weekday::Sun);

    let fri_sun = parse_k8s_cron("0 3 * * 5-7").expect("5-7=Fri..Sun");
    let days: Vec<Weekday> = fri_sun.after(&after).take(3).map(|d| d.weekday()).collect();
    assert_eq!(days, vec![Weekday::Fri, Weekday::Sat, Weekday::Sun]);

    assert!(parse_k8s_cron("0 3 * * MON-FRI").is_ok());
    assert!(parse_k8s_cron("*/15 * * * *").is_ok());
    assert!(parse_k8s_cron("0 3 * * 5-2").is_err());
}
