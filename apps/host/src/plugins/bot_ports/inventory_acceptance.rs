//! Opt-in local test. Source text stays in the scoped tool response and is
//! never written to the log. No model, shell, networking or Agent required.
use super::*;

#[tokio::test]
async fn source_inventory_is_scoped_bound_and_contains_only_metadata() {
    let (kernel, host) = fixture().await;
    let owner = PrincipalContext::local_desktop();
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().canonicalize().unwrap();
    std::fs::write(folder.join("main.rs"), "not model input").unwrap();
    let plugin = WorkspaceToolsPlugin::from_config(
        std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
        folder,
        "local".into(),
        SandboxMode::ReadOnly,
        false,
        30000,
        "missing".into(),
    );
    kernel
        .mount_plugin(Arc::new(plugin), None, None)
        .await
        .unwrap();
    assert!(source_inventory(&host, &owner, "..").await.is_err());
    let data = source_inventory(&host, &owner, ".").await.unwrap();
    assert_eq!(data["paths"], json!(["main.rs"]));
    assert_eq!(data["sizes"], json!([15]));
    assert!(data.get("root").is_none());
    assert!(!data.to_string().contains("not model input"));
    let tools = catalog(&host, &owner).await.unwrap();
    for name in ["list", "read"] {
        let entry = tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap();
        assert_eq!(entry["binding"], data[format!("{name}_binding")]);
    }
    kernel.dispose().await;
}

#[tokio::test]
#[ignore = "requires AGISTACK_REVIEW_TEST_ROOT pointing to an authorized, stable checkout"]
async fn inventory_read_all_sources() {
    let folder = std::path::PathBuf::from(std::env::var_os("AGISTACK_REVIEW_TEST_ROOT").unwrap());
    assert!(folder.is_absolute());
    let (kernel, host) = fixture().await;
    let owner = PrincipalContext::local_desktop();
    let plugin = WorkspaceToolsPlugin::from_config(
        std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
        folder.canonicalize().unwrap(),
        "local".into(),
        SandboxMode::ReadOnly,
        false,
        30000,
        "unused".into(),
    );
    kernel
        .mount_plugin(Arc::new(plugin), None, None)
        .await
        .unwrap();
    let inventory = source_inventory(&host, &owner, ".").await.unwrap();
    let paths = inventory["paths"].as_array().unwrap();
    let sizes = inventory["sizes"].as_array().unwrap();
    assert!(!paths.is_empty() && paths.len() == sizes.len());
    let mut lines = 0u64;
    let mut pages = 0;
    for (index, path) in paths.iter().enumerate() {
        let mut seen = 0u64;
        let mut previous = None;
        loop {
            let call = uuid::Uuid::new_v4().to_string();
            let req = json!({"tool":"read","workspace":".","allow_network":false,
                "task_id":"inventory-read-only","call_id":call,"binding":inventory["read_binding"],
                "arguments":{"path":path,"offset_line":seen+1,"limit_lines":2000}});
            let result = execute(&host, &owner, req)
                .await
                .unwrap_or_else(|_| panic!("read failed at file {index}"));
            let proof = &result["read_receipt"];
            assert!(
                result["denied"] == false && proof["failed"] == false,
                "denied file {index}"
            );
            assert!(
                proof["path"] == *path
                    && proof["call_id"] == call
                    && proof["offset_line"] == seen + 1
            );
            let output: Value = serde_json::from_str(result["output"].as_str().unwrap()).unwrap();
            let version = proof["version"].as_str().unwrap();
            assert!(
                !version.is_empty()
                    && output["fs_version"] == version
                    && result["observation"]["version"] == version
            );
            let total = output["total_lines"].as_u64().unwrap();
            let identity = (version.to_owned(), total);
            assert!(
                previous.as_ref().is_none_or(|v| v == &identity),
                "version drift at file {index}"
            );
            previous = Some(identity);
            let delivered = proof["delivered_lines"].as_u64().unwrap();
            let returned = proof["returned_lines"].as_u64().unwrap();
            assert!(delivered <= returned && seen + returned <= total);
            assert!(
                delivered > 0 || total == 0,
                "truncated file {index} at {seen}"
            );
            let text = output["content"].as_str().unwrap();
            let mut received = 0;
            for row in text.lines() {
                assert!(row.starts_with(&format!("{}: ", seen + received + 1)));
                received += 1;
            }
            assert_eq!(received, delivered);
            seen += received;
            pages += 1;
            if seen == total {
                lines += seen;
                break;
            }
        }
    }
    let after = source_inventory(&host, &owner, ".").await.unwrap();
    assert!(inventory == after, "Workspace changed during the read");
    let bytes: u64 = sizes.iter().map(|n| n.as_u64().unwrap()).sum();
    println!(
        "files={} bytes={bytes} pages={pages} lines={lines} fingerprint={}",
        paths.len(),
        inventory["fingerprint"]
    );
    kernel.dispose().await;
}
