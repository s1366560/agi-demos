//! Exercise the complete stdio exchange, including server restart behavior.
#![cfg(unix)]

use agistack_lsp::{LspError, LspHost, LspOperation, LspServerConfig};
use serde_json::{json, Value};
use std::fs;
use tempfile::TempDir;

struct Probe {
    root: TempDir,
    host: LspHost,
}

impl Probe {
    fn new(scenario: &str, request_timeout_ms: u64) -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("example.rs"), "fn example() {}").unwrap();
        let host = LspHost::new(LspServerConfig {
            language_id: "rust".into(),
            command: "python3".into(),
            args: vec![
                "-I".into(),
                "-c".into(),
                include_str!("server.py").into(),
                scenario.into(),
            ],
            workspace_root: root.path().to_owned(),
            request_timeout_ms,
        })
        .unwrap();
        Self { root, host }
    }

    async fn query(&self) -> Result<Value, LspError> {
        self.host
            .query(LspOperation::Hover, "example.rs", 1, 4)
            .await
    }

    fn events(&self) -> Vec<String> {
        fs::read_to_string(self.root.path().join("events"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

#[tokio::test]
async fn retries_content_modified_with_a_new_id_on_the_same_server() {
    let p = Probe::new("transient", 2_000);
    assert_eq!(p.query().await.unwrap(), json!({"contents":"ok"}));
    assert_eq!(p.events(), ["start", "open", "query", "query"]);
}

#[tokio::test]
async fn repeated_content_modified_is_bounded_and_does_not_kill_the_connection() {
    let p = Probe::new("persistent", 2_000);
    assert!(matches!(p.query().await, Err(LspError::ContentModified)));
    assert_eq!(p.events(), ["start", "open", "query", "query", "query"]);
    assert_eq!(p.query().await.unwrap(), json!({"contents":"ok"}));
    assert_eq!(p.events().iter().filter(|e| *e == "start").count(), 1);
}

#[tokio::test]
async fn never_replays_a_request_for_changed_document_contents() {
    let p = Probe::new("edited", 2_000);
    assert!(matches!(p.query().await, Err(LspError::ContentModified)));
    assert_eq!(p.events(), ["start", "open", "query"]);
    assert_eq!(p.query().await.unwrap(), json!({"contents":"ok"}));
    assert_eq!(
        p.events(),
        ["start", "open", "query", "close", "open", "query"]
    );
}

#[tokio::test]
async fn a_message_without_the_protocol_code_cannot_trigger_a_retry() {
    let p = Probe::new("other-error", 2_000);
    assert!(p.query().await.is_err());
    assert_eq!(p.events(), ["start", "open", "query"]);
}

#[tokio::test]
async fn ordinary_empty_results_are_final() {
    let p = Probe::new("empty", 2_000);
    assert_eq!(p.query().await.unwrap(), Value::Null);
    assert_eq!(p.query().await.unwrap(), json!([]));
    assert_eq!(p.events(), ["start", "open", "query", "query"]);
}

#[tokio::test]
async fn only_an_explicit_busy_status_defers_an_empty_result() {
    let p = Probe::new("indexing", 2_000);
    assert_eq!(p.query().await.unwrap(), json!({"contents":"ok"}));
    assert_eq!(p.events(), ["start", "open", "query", "ready", "query"]);
}

#[tokio::test]
async fn an_indexing_wait_expires_without_losing_a_partial_notification() {
    let p = Probe::new("slow-index", 800);
    assert!(matches!(p.query().await, Err(LspError::Indexing)));
    assert_eq!(p.events(), ["start", "open", "query"]);
    assert_eq!(p.query().await.unwrap(), json!({"contents":"ok"}));
    assert_eq!(p.events(), ["start", "open", "query", "ready", "query"]);
}

#[tokio::test]
async fn content_modified_retries_share_the_request_deadline() {
    let p = Probe::new("slow-retry", 1_000);
    assert!(matches!(p.query().await, Err(LspError::TimedOut(1_000))));
    assert_eq!(p.events(), ["start", "open", "query", "query"]);
}

#[tokio::test]
async fn changed_file_is_reopened_on_an_ordinary_query() {
    let p = Probe::new("simple", 2_000);
    p.query().await.unwrap();
    fs::write(p.root.path().join("example.rs"), "fn changed() {}").unwrap();
    p.query().await.unwrap();
    assert_eq!(
        p.events(),
        ["start", "open", "query", "close", "open", "query"]
    );
}

#[tokio::test]
async fn a_missing_file_does_not_discard_the_server() {
    let p = Probe::new("simple", 2_000);
    p.query().await.unwrap();
    let result = p.host.query(LspOperation::Hover, "missing.rs", 1, 4).await;
    assert!(matches!(result, Err(LspError::Io(_))));
    p.query().await.unwrap();
    assert_eq!(p.events(), ["start", "open", "query", "query"]);
}

#[tokio::test]
async fn a_broken_stream_resets_even_a_live_process() {
    let p = Probe::new("broken", 2_000);
    assert!(matches!(p.query().await, Err(LspError::Framing(_))));
    p.query().await.unwrap();
    assert_eq!(
        p.events(),
        ["start", "open", "query", "start", "open", "query"]
    );
}

#[tokio::test]
async fn useful_results_are_returned_even_when_indexing() {
    let p = Probe::new("useful", 1_000);
    assert_eq!(p.query().await.unwrap(), json!({"contents":"ok"}));
    assert_eq!(p.query().await.unwrap(), json!({"contents":"ok"}));
    assert_eq!(p.events(), ["start", "open", "query", "query"]);
}

#[tokio::test]
async fn an_overdue_reply_from_a_busy_server_does_not_match_the_next_call() {
    let p = Probe::new("busy-slow", 800);
    assert!(matches!(p.query().await, Err(LspError::Indexing)));
    assert_eq!(p.query().await.unwrap(), json!({"contents":"ok"}));
    assert_eq!(p.events(), ["start", "open", "query", "query"]);
}

#[tokio::test]
async fn tool_reports_indexing_as_a_pending_state_and_can_be_polled_again() {
    use agistack_core::ports::ToolHost;
    let p = Probe::new("slow-index", 800);
    let args = r#"{"operation":"hover","file_path":"example.rs","line":1,"character":4}"#;
    let first: Value = serde_json::from_str(&p.host.call("lsp", args).await.unwrap()).unwrap();
    assert_eq!(first["status"], "indexing");
    assert_eq!(first["completed"], false);
    assert!(first.get("contents").is_none());
    let next: Value = serde_json::from_str(&p.host.call("lsp", args).await.unwrap()).unwrap();
    assert_eq!(next, json!({"contents":"ok"}));
    assert_eq!(p.events(), ["start", "open", "query", "ready", "query"]);
}

#[tokio::test]
async fn changed_content_is_a_status_but_broken_transport_is_an_error() {
    use agistack_core::ports::ToolHost;
    let args = r#"{"operation":"hover","file_path":"example.rs","line":1,"character":4}"#;
    let p = Probe::new("edited", 2_000);
    let result: Value = serde_json::from_str(&p.host.call("lsp", args).await.unwrap()).unwrap();
    assert_eq!(result["status"], "content_modified");
    assert_eq!(result["completed"], false);
    assert_eq!(p.events(), ["start", "open", "query"]);
    let p = Probe::new("broken", 2_000);
    assert!(p.host.call("lsp", args).await.is_err());
}
