use super::*;

#[test]
fn delayed_approval_and_closed_waiter_never_grant_permission() {
    let ledger = ApprovalLedger::new();
    let current = PendingApproval {
        session_id: "s".into(),
        call_id: "id".into(),
        tool_name: "write".into(),
        kind: "tool_approval".into(),
        reason: String::new(),
        raw_arguments: "{}".into(),
        options: vec![],
        created_at_ms: 91,
    };
    ledger.record_pending(current);
    let rx = ledger.register_waiter("s", "id", "t", "write");
    assert!(!ledger
        .resolve_waiter_at(
            "s",
            Some("t"),
            "id",
            ApprovalDecision::ApproveSession,
            Some(90)
        )
        .unwrap());
    assert!(ledger.has_waiter("s", "id"));
    assert!(!ledger.is_granted_and_consume("s", "write", &json!({})));
    drop(rx);
    assert!(!ledger
        .resolve_waiter_at(
            "s",
            Some("t"),
            "id",
            ApprovalDecision::ApproveSession,
            Some(91)
        )
        .unwrap());
    assert!(!ledger.is_granted_and_consume("s", "write", &json!({})));
}

#[test]
fn prune_expired_pending_removes_old_parked_approvals_only() {
    let ledger = ApprovalLedger::new();
    ledger.record_pending(PendingApproval {
        session_id: "s".into(),
        call_id: "old-parked".into(),
        tool_name: "bash".into(),
        kind: "tool_approval".into(),
        reason: String::new(),
        raw_arguments: "{}".into(),
        options: vec![],
        created_at_ms: 1_000,
    });
    ledger.record_pending(PendingApproval {
        session_id: "s".into(),
        call_id: "live-waiter".into(),
        tool_name: "bash".into(),
        kind: "tool_approval".into(),
        reason: String::new(),
        raw_arguments: "{}".into(),
        options: vec![],
        created_at_ms: 1_000,
    });
    let _rx = ledger.register_waiter("s", "live-waiter", "t", "bash");
    assert_eq!(ledger.prune_expired_pending(100_000, 60_000), 1);
    assert!(!ledger.has_pending("s", "old-parked"));
    assert!(ledger.has_pending("s", "live-waiter"));
}
