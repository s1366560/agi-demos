use std::{path::Path, process::Command};

use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, SessionEventEnvelope, SessionLog,
};
use serde_json::{json, Value};

fn legacy_shape(message: DerivedModelMessage) -> Value {
    let content: String = message
        .content
        .into_iter()
        .map(|block| match block {
            ContentBlock::Text { text } => text,
            _ => panic!("legacy archive only supports text"),
        })
        .collect();
    let mut output = json!({ "role": message.role, "content": content });
    if let Some(call_id) = message.call_id {
        output["tool_call_id"] = json!(call_id);
    }
    if !message.tool_calls.is_empty() {
        output["tool_calls"] = json!(message
            .tool_calls
            .iter()
            .map(|call| {
                json!({
                    "id": call.call_id,
                    "type": "function",
                    "function": { "name": call.name, "arguments": call.raw_arguments }
                })
            })
            .collect::<Vec<_>>());
    }
    output
}

#[test]
#[ignore = "requires a disposable legacy PostgreSQL database and prepared Python environment"]
fn archived_legacy_postgres_messages_replay_in_native_session_order() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let interpreter = std::env::var_os("AGISTACK_CROSS_REPLAY_PYTHON").expect("Python path");
    let dsn = std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("disposable test DSN");
    let url = dsn
        .strip_prefix("postgresql://")
        .expect("only the explicit PostgreSQL fixture URL");
    let result = Command::new(interpreter)
        .current_dir(root)
        .env("PYTHONPATH", ".:sdk/memstack-plugin-sdk/src")
        .env("DATABASE_URL", format!("postgresql+asyncpg://{url}"))
        .arg("agi-stack/crates/adapters-postgres/tests/python_legacy_postgres_replay.py")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "legacy fixture Python failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let output: Value = serde_json::from_slice(&result.stdout).unwrap();
    let archive = &output["archive"];
    assert_eq!(archive["format"], "legacy-session-append-v1");
    assert_eq!(archive["conversation_id"], "fixture");
    let data = archive["records"].as_array().unwrap();
    assert_eq!(data.len(), 5);
    for (row, (id, time, counter)) in data.iter().zip([
        ("11000000-0000-4000-8000-000000000001", 1000, 2),
        ("11000000-0000-4000-8000-000000000050", 1000, 5),
        ("audit-only", 1000, 6),
        ("11000000-0000-4000-8000-000000000003", 1000, 9),
        ("11000000-0000-4000-8000-000000000004", 2000, 0),
    ]) {
        assert_eq!(row["event_id"], id);
        assert_eq!(
            row["cursor"],
            json!({"event_time_us": time, "event_counter": counter})
        );
    }
    assert_eq!(data[2]["legacy_data"], json!({"status": "running"}));
    assert!(data[2]["rust_envelope"].is_null());

    let events: Vec<SessionEventEnvelope> = data
        .iter()
        .filter_map(|row| {
            let envelope = &row["rust_envelope"];
            (!envelope.is_null()).then(|| serde_json::from_value(envelope.clone()).unwrap())
        })
        .collect();
    let mut replay = SessionLog::from_events("fixture", events, 0).unwrap();
    let actual: Vec<_> = replay
        .derive_messages()
        .into_iter()
        .map(legacy_shape)
        .collect();
    assert_eq!(json!(actual), output["expected"]);
    assert_eq!(replay.surface().nodes(), [0, 1, 2, 3]);
    assert_eq!(replay.transcript_events().len(), 4);
}
