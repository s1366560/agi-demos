use agistack_core::agent::session::{
    ContentBlock, SessionEventEnvelope, SessionEventPayload, SessionLog, SurfaceOp,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Row {
    event_id: String,
    event_time_us: u64,
    event_counter: u64,
    rust_seq: u64,
    rust_payload: SessionEventPayload,
    surface_op: SurfaceOp,
}

#[derive(Deserialize)]
struct Fixture {
    events: Vec<Row>,
    checkpoint_event_id: String,
    expected_checkpoint: Vec<String>,
    expected_active: Vec<String>,
    expected_transcript: Vec<String>,
}

#[test]
fn same_timestamp_replace_replays_full_prefix_and_preserves_transcript() {
    let mut fixture: Fixture = serde_json::from_str(include_str!(
        "../../../docs/contracts/session-replace-replay-v1.json"
    ))
    .unwrap();
    fixture
        .events
        .sort_by_key(|row| (row.event_time_us, row.event_counter));
    let ids: Vec<_> = fixture
        .events
        .iter()
        .map(|row| row.event_id.clone())
        .collect();
    let checkpoint = ids
        .iter()
        .position(|id| id == &fixture.checkpoint_event_id)
        .unwrap();
    let events: Vec<_> = fixture
        .events
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            assert_eq!(row.rust_seq, i as u64);
            SessionEventEnvelope {
                seq: row.rust_seq,
                timestamp_ms: row.event_time_us / 1000,
                ignorable: false,
                surface_op: Some(row.surface_op),
                source_event_seqs: vec![],
                generation_digest: "fixture-generation".into(),
                payload: row.rust_payload,
            }
        })
        .collect();
    let map_ids = |seqs: Vec<u64>| {
        seqs.into_iter()
            .map(|seq| ids[seq as usize].clone())
            .collect::<Vec<_>>()
    };
    let mut prefix = SessionLog::from_events("fixture", events[..=checkpoint].to_vec(), 0).unwrap();
    assert_eq!(
        map_ids(prefix.surface().nodes().to_vec()),
        fixture.expected_checkpoint
    );
    let prior = prefix.derive_messages();
    assert_eq!(
        prior[1].tool_calls[0].call_id.as_str(),
        prior[2].call_id.as_deref().unwrap()
    );
    assert!(SessionLog::from_events("fixture", events[checkpoint + 1..].to_vec(), 0).is_err());

    let mut bad = events.clone();
    let op = bad[3].surface_op.as_mut().unwrap();
    if let SurfaceOp::Replace { shadowed_seqs, .. } = op {
        shadowed_seqs.reverse();
    } else {
        panic!("fixture needs replacement");
    }
    assert!(SessionLog::from_events("fixture", bad, 0).is_err());

    let mut replay = SessionLog::from_events("fixture", events, 0).unwrap();
    assert_eq!(
        map_ids(replay.surface().nodes().to_vec()),
        fixture.expected_active
    );
    assert_eq!(
        map_ids(
            replay
                .transcript_events()
                .iter()
                .map(|event| event.seq)
                .collect()
        ),
        fixture.expected_transcript
    );
    assert_eq!(
        replay.derive_messages()[1].content,
        [ContentBlock::Text {
            text: "Colors listed: blue and green.".into()
        }]
    );
}
