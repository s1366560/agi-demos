//! Recorded model inputs and persisted prefix checks for snapshot 24.
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, DerivedRole, SessionEventPayload, SessionLog,
};

pub(super) fn system_prefix(session: &SessionLog) -> Vec<ContentBlock> {
    session
        .events()
        .iter()
        .find_map(|event| match &event.payload {
            SessionEventPayload::SystemMessage { content, .. } => Some(content.clone()),
            _ => None,
        })
        .expect("a system message is persisted")
}

pub(super) fn assert_scoped_rules(
    calls: &[Vec<DerivedModelMessage>],
    persisted: Vec<ContentBlock>,
    session: &SessionLog,
) {
    assert_eq!(calls.len(), 2);
    let sys_turn1 = match calls[0][0].content.first() {
        Some(ContentBlock::Text { text }) => text.clone(),
        other => panic!("expected system text on turn 1, got {other:?}"),
    };
    let sys_turn2 = match calls[1][0].content.first() {
        Some(ContentBlock::Text { text }) => text.clone(),
        other => panic!("expected system text on turn 2, got {other:?}"),
    };
    assert_eq!(
        sys_turn1, sys_turn2,
        "seq 0 system prompt must remain KV-cache stable"
    );
    assert!(!sys_turn1.contains("# Workspace Project Rules"));
    assert_eq!(persisted, system_prefix(session));
    assert!(persisted.iter().all(|block| !matches!(
        block, ContentBlock::Text { text } if text.contains("# Workspace Project Rules")
    )));

    // The model receives current rules as a separate, transient system block.
    // A reload between turns must retire prior rules without moving the anchor.
    for (turn, current, retired) in [
        (0, "Zero emojis.", "Run unit tests."),
        (1, "Run unit tests.", "Zero emojis."),
    ] {
        let first = &calls[turn][0];
        assert_eq!(first.role, DerivedRole::System);
        let rules = first
            .content
            .iter()
            .skip(1)
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rules.contains("# Workspace Project Rules"));
        assert!(rules.contains("## AGENTS.md"));
        assert!(rules.contains("Run clippy with -D warnings."));
        assert!(rules.contains(current));
        assert!(!rules.contains(retired));
    }
}
