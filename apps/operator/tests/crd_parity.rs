//! Byte-for-byte CRD YAML parity and example manifest validation tests.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use agistack_operator::crd::{
    render_crd_files, AgiStackBackup, AgiStackCluster, AgiStackRestore, API_GROUP, API_VERSION,
    BACKUP_CRD_FILE, CLUSTER_CRD_FILE, RESTORE_CRD_FILE,
};
use agistack_vault_auth::SecretCipher;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::{CustomResourceExt, ResourceExt};
use serde::Deserialize;
use serde_json::Value as JsonValue;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repository root")
}

fn parse_yaml_documents(path: &Path) -> Vec<serde_yaml::Value> {
    let raw = fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("failed to read '{}': {err}", path.display()));
    let mut docs = Vec::new();
    for (idx, doc) in serde_yaml::Deserializer::from_str(&raw).enumerate() {
        let value = serde_yaml::Value::deserialize(doc).unwrap_or_else(|err| {
            panic!(
                "invalid YAML in '{}' document #{}: {err}",
                path.display(),
                idx + 1
            )
        });
        if !value.is_null() {
            docs.push(value);
        }
    }
    docs
}

fn crd_openapi_schema_json<T: CustomResourceExt>() -> JsonValue {
    let crd = T::crd();
    let version = crd
        .spec
        .versions
        .first()
        .expect("CRD must define at least one version");
    let schema = version
        .schema
        .as_ref()
        .and_then(|s| s.open_api_v3_schema.as_ref())
        .expect("CRD version must include openAPIV3Schema");
    serde_json::to_value(schema).expect("serialize openAPIV3Schema to JSON")
}

fn check_unknown_fields(
    schema: &JsonValue,
    instance: &JsonValue,
    path: &str,
    errors: &mut Vec<String>,
) {
    let Some(schema_obj) = schema.as_object() else {
        return;
    };
    if schema_obj
        .get("x-kubernetes-preserve-unknown-fields")
        .and_then(JsonValue::as_bool)
        == Some(true)
    {
        return;
    }

    match instance {
        JsonValue::Object(map) => {
            let props = schema_obj.get("properties").and_then(JsonValue::as_object);
            let additional = schema_obj.get("additionalProperties");
            for (key, child_val) in map {
                let child_path = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                if let Some(prop_schema) = props.and_then(|p| p.get(key)) {
                    check_unknown_fields(prop_schema, child_val, &child_path, errors);
                } else if let Some(add_schema) = additional {
                    if add_schema.as_bool() == Some(false) {
                        errors.push(format!("unknown field '{child_path}'"));
                    } else if add_schema.is_object() {
                        check_unknown_fields(add_schema, child_val, &child_path, errors);
                    }
                } else if props.is_some() {
                    errors.push(format!("unknown field '{child_path}' (not in CRD schema)"));
                }
            }
        }
        JsonValue::Array(items) => {
            if let Some(item_schema) = schema_obj.get("items") {
                for (idx, item) in items.iter().enumerate() {
                    check_unknown_fields(item_schema, item, &format!("{path}[{idx}]"), errors);
                }
            }
        }
        _ => {}
    }
}

fn assert_matches_crd_schema<T: CustomResourceExt>(yaml_doc: &serde_yaml::Value, source: &str) {
    let schema = crd_openapi_schema_json::<T>();
    let instance = serde_json::to_value(yaml_doc)
        .unwrap_or_else(|err| panic!("failed to convert {source} YAML to JSON: {err}"));
    let obj = instance
        .as_object()
        .unwrap_or_else(|| panic!("{source} root must be a YAML mapping"));
    let mut errors = Vec::new();
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "apiVersion" | "kind" | "metadata" | "spec" | "status"
        ) {
            errors.push(format!("unknown top-level key '{key}'"));
        }
    }
    let root_props = schema
        .get("properties")
        .and_then(JsonValue::as_object)
        .expect("CRD openAPIV3Schema must define properties");
    if let (Some(spec_schema), Some(spec_val)) = (root_props.get("spec"), obj.get("spec")) {
        check_unknown_fields(spec_schema, spec_val, "spec", &mut errors);
    } else {
        errors.push("missing required top-level 'spec'".to_string());
    }
    if let (Some(status_schema), Some(status_val)) = (root_props.get("status"), obj.get("status")) {
        check_unknown_fields(status_schema, status_val, "status", &mut errors);
    }
    assert!(
        errors.is_empty(),
        "schema field validation failed for {source}:\n  - {}",
        errors.join("\n  - ")
    );
}

#[test]
fn committed_crds_match_render_crd_files_byte_for_byte() {
    let root = repo_root();
    let crd_dir = root.join("charts/agistack-operator/crds");
    assert!(
        crd_dir.is_dir(),
        "CRD directory '{}' does not exist (run 'make generate-crds')",
        crd_dir.display()
    );

    let expected = render_crd_files().expect("render_crd_files should succeed");
    let expected_names: BTreeSet<String> = expected.keys().map(|k| (*k).to_string()).collect();

    let actual_names: BTreeSet<String> = fs::read_dir(&crd_dir)
        .expect("read charts/agistack-operator/crds")
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".yaml") || name.ends_with(".yml") {
                Some(name)
            } else {
                None
            }
        })
        .collect();

    assert_eq!(
        actual_names, expected_names,
        "charts/agistack-operator/crds/ must contain exactly {expected_names:?}"
    );

    for filename in [CLUSTER_CRD_FILE, BACKUP_CRD_FILE, RESTORE_CRD_FILE] {
        let path = crd_dir.join(filename);
        let actual = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("missing CRD '{}': {err}", path.display()));
        assert_eq!(
            actual,
            expected[filename],
            "committed CRD '{}' drifted from Rust CRD schema; run 'make generate-crds'",
            path.display()
        );
        let parsed: CustomResourceDefinition = serde_yaml::from_str(&actual)
            .unwrap_or_else(|err| panic!("failed to parse '{}': {err}", path.display()));
        assert_eq!(parsed.spec.group, API_GROUP);
    }
}

#[test]
fn deploy_examples_deserialize_and_validate_against_crd_structs() {
    let root = repo_root();
    let examples_dir = root.join("deploy/examples");
    assert!(
        examples_dir.is_dir(),
        "examples directory '{}' does not exist",
        examples_dir.display()
    );

    let required_files = [
        "cluster-production.yaml",
        "dev-backing-services.yaml",
        "cluster-dev.yaml",
        "backup-adhoc.yaml",
        "restore.yaml",
    ];
    for file in required_files {
        let path = examples_dir.join(file);
        assert!(
            path.is_file(),
            "required example manifest '{}' is missing",
            path.display()
        );
    }

    let expected_api_version = format!("{API_GROUP}/{API_VERSION}");
    let mut clusters: BTreeMap<String, (String, AgiStackCluster)> = BTreeMap::new();
    let mut backups: BTreeMap<String, (String, AgiStackBackup)> = BTreeMap::new();
    let mut restores: Vec<(String, AgiStackRestore)> = Vec::new();
    let mut dev_secrets: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    let mut yaml_files: Vec<PathBuf> = fs::read_dir(&examples_dir)
        .expect("read deploy/examples")
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| {
            p.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| matches!(ext, "yaml" | "yml"))
        })
        .collect();
    yaml_files.sort();

    for path in yaml_files {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("<unknown>")
            .to_string();
        let docs = parse_yaml_documents(&path);
        assert!(
            !docs.is_empty(),
            "example file '{}' contains no YAML documents",
            path.display()
        );

        for (idx, doc) in docs.iter().enumerate() {
            let source = format!("{file_name}#{}", idx + 1);
            let api_version = doc
                .get("apiVersion")
                .and_then(serde_yaml::Value::as_str)
                .unwrap_or_else(|| panic!("{source} missing string apiVersion"));
            let kind = doc
                .get("kind")
                .and_then(serde_yaml::Value::as_str)
                .unwrap_or_else(|| panic!("{source} missing string kind"));
            let meta_name = doc
                .get("metadata")
                .and_then(|m| m.get("name"))
                .and_then(serde_yaml::Value::as_str)
                .unwrap_or_else(|| panic!("{source} missing metadata.name"));
            assert!(
                !meta_name.trim().is_empty(),
                "{source} metadata.name must be non-empty"
            );

            if file_name == "dev-backing-services.yaml" && kind == "Secret" {
                let mut entries = BTreeMap::new();
                if let Some(map) = doc
                    .get("stringData")
                    .and_then(serde_yaml::Value::as_mapping)
                {
                    for (k, v) in map {
                        if let (Some(ks), Some(vs)) = (k.as_str(), v.as_str()) {
                            entries.insert(ks.to_string(), vs.to_string());
                        }
                    }
                }
                dev_secrets.insert(meta_name.to_string(), entries);
            }

            match classify_agistack_document(api_version, kind) {
                Ok(false) => continue,
                Ok(true) => {}
                Err(msg) => panic!("{source}: {msg}"),
            }

            match kind {
                "AgiStackCluster" => {
                    assert_matches_crd_schema::<AgiStackCluster>(doc, &source);
                    let cluster: AgiStackCluster = serde_yaml::from_value(doc.clone())
                        .unwrap_or_else(|err| {
                            panic!("failed to deserialize {source} as AgiStackCluster: {err}")
                        });
                    cluster.spec.validate().unwrap_or_else(|err| {
                        panic!("{source} failed AgiStackClusterSpec::validate(): {err}")
                    });
                    clusters.insert(cluster.name_any(), (file_name.clone(), cluster));
                }
                "AgiStackBackup" => {
                    assert_matches_crd_schema::<AgiStackBackup>(doc, &source);
                    let backup: AgiStackBackup = serde_yaml::from_value(doc.clone())
                        .unwrap_or_else(|err| {
                            panic!("failed to deserialize {source} as AgiStackBackup: {err}")
                        });
                    backup.spec.validate().unwrap_or_else(|err| {
                        panic!("{source} failed AgiStackBackupSpec::validate(): {err}")
                    });
                    backups.insert(backup.name_any(), (file_name.clone(), backup));
                }
                "AgiStackRestore" => {
                    assert_matches_crd_schema::<AgiStackRestore>(doc, &source);
                    let restore: AgiStackRestore = serde_yaml::from_value(doc.clone())
                        .unwrap_or_else(|err| {
                            panic!("failed to deserialize {source} as AgiStackRestore: {err}")
                        });
                    restore.spec.validate().unwrap_or_else(|err| {
                        panic!("{source} failed AgiStackRestoreSpec::validate(): {err}")
                    });
                    restores.push((file_name.clone(), restore));
                }
                other => {
                    panic!("unexpected kind '{other}' under {expected_api_version} in {source}");
                }
            }
        }
    }

    assert!(
        clusters.len() >= 2,
        "expected at least 2 AgiStackCluster examples (prod + dev), found {}",
        clusters.len()
    );
    assert!(
        !backups.is_empty(),
        "expected at least 1 AgiStackBackup example"
    );
    assert!(
        !restores.is_empty(),
        "expected at least 1 AgiStackRestore example"
    );

    for (name, (file, backup)) in &backups {
        assert!(
            clusters.contains_key(&backup.spec.cluster_ref),
            "backup '{name}' in {file} references unknown example cluster '{}'",
            backup.spec.cluster_ref
        );
    }

    for (file, restore) in &restores {
        let (_, target_cluster) = clusters.get(&restore.spec.cluster_ref).unwrap_or_else(|| {
            panic!(
                "restore '{}' in {file} references unknown example cluster '{}'",
                restore.name_any(),
                restore.spec.cluster_ref
            )
        });
        let backup_dest = restore.spec.backup_ref.as_ref().and_then(|bref| {
            let (_, backup) = backups.get(bref).unwrap_or_else(|| {
                panic!(
                    "restore '{}' in {file} references unknown example backup '{bref}'",
                    restore.name_any()
                )
            });
            backup.spec.destination.as_ref()
        });
        restore
            .spec
            .validate_with_cluster(&target_cluster.spec, backup_dest)
            .unwrap_or_else(|err| {
                panic!(
                    "restore '{}' in {file} failed validate_with_cluster against '{}': {err}",
                    restore.name_any(),
                    target_cluster.name_any()
                )
            });

        // Confirm target cluster uses disjoint S3 storage/backup prefixes if purge is later opted in.
        let mut purge_probe = restore.spec.clone();
        purge_probe.purge_s3_prefix_before_restore = true;
        purge_probe
            .validate_with_cluster(&target_cluster.spec, backup_dest)
            .unwrap_or_else(|err| {
                panic!(
                    "example cluster '{}' + restore '{}' should have disjoint S3 prefixes: {err}",
                    target_cluster.name_any(),
                    restore.name_any()
                )
            });
    }

    // Verify cluster-dev.yaml Secret references match dev-backing-services.yaml exactly.
    let (_, dev_cluster) = clusters
        .values()
        .find(|(file, _)| file == "cluster-dev.yaml")
        .expect("cluster-dev.yaml must define an AgiStackCluster");
    let assert_dev_secret_key = |secret_name: &str, key: &str, field: &str| {
        let keys = dev_secrets.get(secret_name).unwrap_or_else(|| {
            panic!("cluster-dev.yaml {field} references Secret '{secret_name}' not found in dev-backing-services.yaml")
        });
        let value = keys.get(key).unwrap_or_else(|| {
            panic!("dev-backing-services.yaml Secret '{secret_name}' missing key '{key}' required by cluster-dev.yaml {field}")
        });
        assert!(
            !value.trim().is_empty(),
            "dev-backing-services.yaml Secret '{secret_name}' key '{key}' must be non-empty"
        );
        value.as_str()
    };

    assert_dev_secret_key(
        &dev_cluster.spec.auth.secret_key_ref.name,
        &dev_cluster.spec.auth.secret_key_ref.key,
        "auth.secretKeyRef",
    );
    let dev_vault_key = assert_dev_secret_key(
        &dev_cluster.spec.auth.vault_master_key_ref.name,
        &dev_cluster.spec.auth.vault_master_key_ref.key,
        "auth.vaultMasterKeyRef",
    );
    SecretCipher::from_master_key_str(dev_vault_key)
        .expect("dev-backing-services.yaml vaultMasterKey must be valid for SecretCipher");

    if let Some(ref admin) = dev_cluster.spec.auth.bootstrap_admin {
        assert_dev_secret_key(
            &admin.password_secret_ref.name,
            &admin.password_secret_ref.key,
            "auth.bootstrapAdmin.passwordSecretRef",
        );
    }
    assert_dev_secret_key(
        &dev_cluster.spec.storage.postgres.url_secret_ref.name,
        &dev_cluster.spec.storage.postgres.url_secret_ref.key,
        "storage.postgres.urlSecretRef",
    );
    assert_dev_secret_key(
        &dev_cluster.spec.storage.s3.credentials_secret_ref.name,
        &dev_cluster
            .spec
            .storage
            .s3
            .credentials_secret_ref
            .access_key_id_key,
        "storage.s3.credentialsSecretRef.accessKeyIdKey",
    );
    assert_dev_secret_key(
        &dev_cluster.spec.storage.s3.credentials_secret_ref.name,
        &dev_cluster
            .spec
            .storage
            .s3
            .credentials_secret_ref
            .secret_access_key_key,
        "storage.s3.credentialsSecretRef.secretAccessKeyKey",
    );

    let restore_raw = fs::read_to_string(examples_dir.join("restore.yaml"))
        .expect("read deploy/examples/restore.yaml");
    assert!(
        restore_raw.contains("externalSource:"),
        "deploy/examples/restore.yaml should document the externalSource disaster-recovery alternative"
    );
}

fn classify_agistack_document(api_version: &str, kind: &str) -> Result<bool, String> {
    let expected = format!("{API_GROUP}/{API_VERSION}");
    let is_agistack_kind = matches!(
        kind,
        "AgiStackCluster" | "AgiStackBackup" | "AgiStackRestore"
    );
    let is_agistack_group = api_version.starts_with(&format!("{API_GROUP}/"));
    if is_agistack_kind || is_agistack_group {
        if api_version != expected {
            return Err(format!(
                "invalid apiVersion '{api_version}' for kind '{kind}' (expected '{expected}')"
            ));
        }
        return Ok(true);
    }
    Ok(false)
}

#[test]
fn classify_agistack_document_rejects_wrong_api_version_for_agistack_manifests() {
    assert_eq!(
        classify_agistack_document("agistack.io/v1alpha1", "AgiStackCluster"),
        Ok(true)
    );
    assert_eq!(classify_agistack_document("v1", "Secret"), Ok(false));
    assert_eq!(
        classify_agistack_document("apps/v1", "Deployment"),
        Ok(false)
    );

    let wrong_version = classify_agistack_document("agistack.io/v1beta1", "AgiStackCluster")
        .expect_err("AgiStackCluster with agistack.io/v1beta1 must fail");
    assert!(wrong_version.contains("agistack.io/v1alpha1"));

    let wrong_group = classify_agistack_document("example.com/v1", "AgiStackBackup")
        .expect_err("AgiStackBackup with non-agistack apiVersion must fail");
    assert!(wrong_group.contains("agistack.io/v1alpha1"));

    let unknown_version_group = classify_agistack_document("agistack.io/v2", "CustomWidget")
        .expect_err("agistack.io/v2 must fail");
    assert!(unknown_version_group.contains("agistack.io/v1alpha1"));
}
