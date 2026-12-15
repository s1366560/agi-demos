//! Check that the ACP and startup paths obey real package lifecycle decisions.
use super::{boot_packaged_profile, HostProfile};
use agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID;
use agistack_core::agent::session::{ContentBlock, InboxTarget, MessageSource, QueuedInput};
use agistack_harness::{acp_bus::run_acp_io_via_kernel, DurableInboxEntry, DurableInboxPort};
use agistack_storage_sqlite::SqliteStore;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;

#[tokio::test]
async fn pending_steers_wait_for_the_first_agent_activation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let initial = boot_packaged_profile(HostProfile::Headless, &root).await;
    initial
        .toggle_plugin(AGENT_RUNTIME_PLUGIN_ID, false, true)
        .await
        .unwrap();
    initial.kernel().dispose().await;
    drop(initial);

    let sqlite = SqliteStore::open(&root.join("agistack.db")).unwrap();
    let inbox = crate::wiring::SqliteDurableInboxAdapter(sqlite.state());
    let pending = |id: &str| {
        DurableInboxEntry::new(
            "missing-session",
            "tenant-a",
            true,
            Some(1234),
            InboxTarget::NextStep,
            QueuedInput {
                message_id: id.into(),
                content: vec![ContentBlock::Text {
                    text: "queued".into(),
                }],
                source: MessageSource::User,
            },
            1235,
        )
    };
    inbox.put(&pending("before-boot")).await.unwrap();

    let manager = boot_packaged_profile(HostProfile::Headless, &root).await;
    assert!(!manager
        .kernel()
        .context()
        .plugin_registry()
        .is_active(AGENT_RUNTIME_PLUGIN_ID));
    assert_eq!(inbox.list_all().await.unwrap().len(), 1);
    // Only Agent may reconcile orphaned WAL records from a deleted session.
    manager
        .toggle_plugin(AGENT_RUNTIME_PLUGIN_ID, true, false)
        .await
        .unwrap();
    assert!(inbox.list_all().await.unwrap().is_empty());

    // A later live reload must not consume current-process input as crash recovery.
    inbox.put(&pending("live")).await.unwrap();
    manager
        .toggle_plugin(AGENT_RUNTIME_PLUGIN_ID, false, false)
        .await
        .unwrap();
    manager
        .toggle_plugin(AGENT_RUNTIME_PLUGIN_ID, true, false)
        .await
        .unwrap();
    assert_eq!(inbox.list_all().await.unwrap().len(), 1);
    manager.kernel().dispose().await;
}

#[tokio::test]
async fn acp_cannot_claim_plan_mode_while_its_provider_is_disabled() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let manager = boot_packaged_profile(HostProfile::Acp, &root).await;
    manager
        .toggle_plugin("agistack.plan-todo", false, false)
        .await
        .unwrap();
    let requests = [
        json!({"id":0,"method":"initialize"}),
        json!({"id":1,"method":"session/new","params":{"sessionId":"plain"}}),
        json!({"id":2,"method":"session/set_mode","params":{"sessionId":"plain","mode":"plan"}}),
        json!({"id":3,"method":"session/new","params":{"sessionId":"unavailable","mode":"plan"}}),
    ]
    .map(|request| format!("{request}\n"))
    .concat();
    let (mut receiver, writer) = tokio::io::duplex(16384);
    run_acp_io_via_kernel(manager.kernel(), requests.as_bytes(), writer)
        .await
        .unwrap();
    let mut buffer = String::new();
    receiver.read_to_string(&mut buffer).await.unwrap();
    let rows: Vec<Value> = buffer
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows[0]["result"]["agentCapabilities"]["modes"],
        json!(["execute"])
    );
    let rows = &rows[1..];
    assert_eq!(rows[0]["result"]["availableModes"], json!(["execute"]));
    assert_eq!(rows[0]["result"]["mode"], "execute");
    assert!(rows[1]["error"].is_object());
    assert!(rows[2]["error"].is_object());
    manager.kernel().dispose().await;
}
