use super::*;
use serde_json::json;
use std::fs;

// Recreate the previous publisher format. Today's packer deliberately rejects this route.
fn legacy_release(key: &Path, label: &str) -> Files {
    let mut manifest = PluginManifestV2::new(
        "acme.terminal",
        label,
        "0.2.0",
        PluginRuntimeKind::WasmModule,
    );
    manifest.schema_version = PLUGIN_SCHEMA_VERSION_V2_1.into();
    manifest.runtime.entry = Some("backend/module.wasm".into());
    let mut files = Files::from([("backend/module.wasm".into(), b"\0asm\x01\0\0\0".to_vec())]);
    let mut doc = json!(manifest);
    doc["routes"] = json!([{"method":"WS","path":"/terminal"}]);
    doc["artifact_hashes"] = payload_hashes(&files);
    doc["sdk_api_version"] = json!("0.2.0");
    files.insert(MANIFEST.into(), canonical(&doc).unwrap());
    files.insert(CHECKSUMS.into(), checksums(&files));
    let signed = [&files[MANIFEST][..], b"\n", &files[CHECKSUMS][..]].concat();
    files.insert(SIGNATURE.into(), sign_detached(&signed, key).unwrap().1);
    files
}

#[tokio::test]
async fn historical_transport_is_indexed_only_after_signature_and_trust_checks() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let key = root.join("publisher.key");
    let signer = keygen(&key).unwrap();
    let trust = root.join("trusted_publishers.json");
    let trusted = json!([fs::read_to_string(key.with_extension("pub")).unwrap()]).to_string();
    fs::write(&trust, &trusted).unwrap();
    let input = root.join("sources.yaml");
    let output = root.join("index.json");
    fs::write(&input, "trusted_keys: trusted_publishers.json\nsources:\n  - kind: directory\n    path: packages\n    base_url: https://example.org/plugins\n").unwrap();
    let packages = root.join("packages");
    fs::create_dir(&packages).unwrap();
    let path = packages.join("legacy.agipkg");
    let files = legacy_release(&key, "Legacy");
    let bytes = codec::encode(&files).unwrap();
    fs::write(&path, &bytes).unwrap();
    let installed = root.join("installed");
    codec::materialize(&files, &installed).unwrap();
    for result in [
        verify(&bytes, Some(&trust)),
        verified_directory(&installed, root),
        verify_index_release(&bytes, None),
    ] {
        assert!(result.err().unwrap().contains("scoped duplex service"));
    }
    assert!(sign(&path, &key).is_err());

    let generate = || crate::generate_market_index(&input, &output, "History");
    assert_eq!(generate().await.unwrap(), 1);
    let published = fs::read(&output).unwrap();
    let index: Value = serde_json::from_slice(&published).unwrap();
    let version = &index["packages"][0]["versions"][0];
    assert_eq!(version["signer_key_id"], signer);
    assert_eq!(version["sha256"], sha256(&bytes));
    assert_eq!(version["version"], "0.2.0");

    fs::write(&trust, "[]").unwrap();
    assert!(generate().await.unwrap_err().contains("untrusted"));
    fs::write(&trust, trusted).unwrap();
    let other = legacy_release(&key, "Changed");
    fs::write(
        packages.join("conflict.agipkg"),
        codec::encode(&other).unwrap(),
    )
    .unwrap();
    assert!(generate()
        .await
        .unwrap_err()
        .contains("conflicting releases"));

    let mut forged = files;
    forged.insert(SIGNATURE.into(), other[SIGNATURE].clone());
    fs::write(&path, codec::encode(&forged).unwrap()).unwrap();
    assert!(generate()
        .await
        .unwrap_err()
        .contains("invalid package signature"));
    assert_eq!(fs::read(output).unwrap(), published);
}
