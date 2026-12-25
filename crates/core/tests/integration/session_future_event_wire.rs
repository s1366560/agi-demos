use agistack_core::agent::session::{
    SessionEventEnvelope, SessionEventPayload, SessionLog, SurfaceOp,
};
use serde_json::{json, Value};

const GOLDEN: &str = include_str!("../fixtures/session-future-event-v1.json");

#[test]
fn future_event_round_trips_without_entering_the_model_or_transcript() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let events: Vec<SessionEventEnvelope> =
        serde_json::from_value(golden["events"].clone()).unwrap();
    let SessionEventPayload::FutureWire(unknown) = &events[1].payload else {
        panic!("future wire must be opaque, not legacy Unknown");
    };
    assert_eq!(unknown.wire(), &golden["events"][1]["payload"]);
    assert_eq!(serde_json::to_value(&events).unwrap(), golden["events"]);
    let replay = SessionLog::from_events("fixture", events.clone(), 0).unwrap();
    assert_eq!(
        json!(replay.surface().nodes()),
        golden["expected_positions"]
    );
    assert_eq!(
        json!(replay
            .transcript_events()
            .iter()
            .map(|e| e.seq)
            .collect::<Vec<_>>()),
        golden["expected_positions"]
    );

    let mut invalid = events[1].clone();
    invalid.ignorable = false;
    assert!(serde_json::to_value(&invalid).is_err());
    invalid.ignorable = true;
    invalid.surface_op = Some(SurfaceOp::Append);
    assert!(serde_json::to_value(&invalid).is_err());
    invalid.surface_op = None;
    invalid.source_event_seqs = vec![1];
    assert!(serde_json::to_value(&invalid).is_err());
}

#[test]
fn required_or_malformed_events_are_not_downgraded() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    for invalid in golden["invalid_replacements"].as_array().unwrap() {
        assert!(
            serde_json::from_value::<SessionEventEnvelope>(invalid["replacement"].clone()).is_err(),
            "{}",
            invalid["name"]
        );
    }
}

#[test]
fn explicit_legacy_unknown_keeps_its_wire_discriminator() {
    let value = json!({
        "seq":0, "timestamp_ms":1, "ignorable":true, "generation_digest":"",
        "payload":{"type":"unknown", "data":{"event_type":"legacy_extension", "raw":[1,2,3]}},
    });
    let event: SessionEventEnvelope = serde_json::from_value(value.clone()).unwrap();
    assert!(matches!(event.payload, SessionEventPayload::Unknown { .. }));
    assert_eq!(serde_json::to_value(event).unwrap(), value);
}

#[test]
fn plugin_custom_must_be_ignorable_and_off_surface() {
    let mut raw = serde_json::json!({"seq":0,"timestamp_ms":1,"payload":{"type":"plugin_custom","data":{"plugin_id":"probe","event_type":"counter","payload":1}}});
    assert!(serde_json::from_value::<agistack_core::SessionEventEnvelope>(raw.clone()).is_err());
    raw["ignorable"] = true.into();
    let event: agistack_core::SessionEventEnvelope = serde_json::from_value(raw.clone()).unwrap();
    assert!(matches!(
        event.payload,
        SessionEventPayload::PluginCustom { .. }
    ));
    assert_eq!(
        serde_json::to_value(event).unwrap()["payload"],
        raw["payload"]
    );
}
