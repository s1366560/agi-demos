use super::*;

fn append_text(log: &mut SessionLog, id: &str, text: String) {
    log.append(
        SessionEventPayload::UserMessage {
            message_id: id.into(),
            source: MessageSource::User,
            content: vec![ContentBlock::Text { text }],
        },
        10,
        Some(SurfaceOp::Append),
        vec![],
        "branch-fixture",
        false,
    )
    .unwrap();
}

#[test]
fn descendants_share_payload_addresses_without_seeing_uninherited_suffix() {
    let mut parent = SessionLog::new("parent");
    append_text(&mut parent, "first", "large payload".repeat(65_536));
    append_text(&mut parent, "not-inherited", "private parent suffix".into());
    let original_address = parent.event(0).unwrap() as *const SessionEventEnvelope;
    let mut child = parent.fork("child", Some(0), 11).unwrap();
    assert_eq!(child.inherited_event_count(), 1);
    assert!(std::ptr::eq(child.event(0).unwrap(), original_address));
    assert!(std::ptr::eq(
        child.event(0).unwrap(),
        parent.event(0).unwrap()
    ));
    assert!(matches!(
        child.event(1).unwrap().payload,
        SessionEventPayload::SessionEndSeed { inherited: true }
    ));
    assert_eq!(child.surface().nodes(), [0]);

    append_text(&mut parent, "parent-tail", "parent only".into());
    append_text(&mut child, "child-tail", "child only".into());
    let mut grandchild = child.fork("grandchild", None, 12).unwrap();
    assert_eq!(grandchild.inherited_event_count(), 3);
    for seq in 0..3 {
        assert!(std::ptr::eq(
            child.event(seq).unwrap(),
            grandchild.event(seq).unwrap()
        ));
    }
    assert_ne!(parent.event(2), child.event(2));
    assert_eq!(grandchild.derive_messages(), child.derive_messages());
    assert_ne!(grandchild.derive_messages(), parent.derive_messages());

    // Export remains a contiguous sequence with the original event format.
    // A later append invalidates the compatibility view but not shared events.
    let prefix = grandchild.events().to_vec();
    let encoded = serde_json::to_string(&prefix).unwrap();
    let mut restored = SessionLog::from_events(
        "grandchild",
        serde_json::from_str(&encoded).unwrap(),
        grandchild.inherited_event_count(),
    )
    .unwrap();
    assert_eq!(restored.derive_messages(), grandchild.derive_messages());
    assert_eq!(restored.transcript_events(), grandchild.transcript_events());
    append_text(&mut grandchild, "grandchild-tail", "grandchild only".into());
    assert_eq!(&grandchild.events()[..prefix.len()], &prefix);
    assert_eq!(grandchild.events().len(), prefix.len() + 1);
    assert!(std::ptr::eq(grandchild.event(0).unwrap(), original_address));
    assert!(child.event(3).is_none());
}

#[test]
fn fork_replays_only_the_selected_surface_before_a_parent_replace() {
    let mut parent = SessionLog::new("parent");
    append_text(&mut parent, "first", "original".into());
    parent
        .append(
            SessionEventPayload::UserMessage {
                message_id: "summary".into(),
                source: MessageSource::CompactionCheckpoint {
                    compaction_id: "c".into(),
                },
                content: vec![ContentBlock::Text {
                    text: "summary".into(),
                }],
            },
            12,
            Some(SurfaceOp::Replace {
                start_seq: 0,
                end_seq: 0,
                shadowed_seqs: vec![0],
            }),
            vec![0],
            "branch-fixture",
            false,
        )
        .unwrap();

    let mut early = parent.fork("early", Some(0), 13).unwrap();
    let mut latest = parent.fork("latest", None, 14).unwrap();
    assert_eq!(early.surface().nodes(), [0]);
    assert_eq!(latest.surface().nodes(), [1]);
    assert_ne!(early.derive_messages(), latest.derive_messages());
    assert_eq!(parent.derive_messages(), latest.derive_messages());
    assert_eq!(parent.transcript_events(), early.transcript_events());
}
