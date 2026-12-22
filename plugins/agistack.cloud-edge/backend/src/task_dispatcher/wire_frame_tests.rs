use super::*;

#[test]
fn canonical_projection_and_session_event_trigger_waiting_approval() {
    let proj = json!({
        "wire": "projection",
        "session_id": "remote-s1",
        "snapshot": {
            "pending_hitl_calls": ["call_edge_1"],
            "last_turn_end_reason": "awaiting_human"
        }
    });
    assert!(is_waiting_approval_wire_frame("wire.projection", &proj));
    assert!(!is_resumed_running_wire_frame("wire.projection", &proj));

    let ev = json!({
        "wire": "session_event",
        "session_id": "remote-s1",
        "event": {
            "event_type": "turn_end",
            "payload": {
                "type": "turn_end",
                "data": { "turn": 1, "reason": "awaiting_human" }
            }
        }
    });
    assert!(is_waiting_approval_wire_frame("wire.session_event", &ev));
}

#[test]
fn cleared_projection_and_stream_frame_resume_running() {
    let cleared = json!({
        "wire": "projection",
        "session_id": "remote-s1",
        "snapshot": {
            "pending_hitl_calls": [],
            "last_turn_end_reason": "completed"
        }
    });
    assert!(!is_waiting_approval_wire_frame("wire.projection", &cleared));
    assert!(is_resumed_running_wire_frame("wire.projection", &cleared));
    assert!(is_resumed_running_wire_frame(
        "wire.stream_frame",
        &json!({"wire": "stream_frame"})
    ));
}
