use std::num::NonZeroU64;

use agistack_core::agent::inbox::{AgentInbox, InboxDisposition, InboxLane, InboxScope};

fn scope(tenant: &str, project: &str, account: &str, session: &str, run: &str) -> InboxScope {
    InboxScope::from_authorized_run(tenant, project, account, session, run).unwrap()
}

fn epoch(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

fn inbox() -> AgentInbox {
    AgentInbox::new_for_authorized_run(scope("t", "p", "a", "s", "r"))
}

#[test]
fn fifo_per_lane_is_exactly_deduplicated_for_the_lifetime_of_a_run() {
    let mut inbox = inbox();
    let first = inbox.enqueue("f", InboxLane::FollowUp, "later").unwrap();
    let steering = inbox.enqueue("s", InboxLane::Steer, "now").unwrap();
    let injection = inbox.enqueue("i", InboxLane::Inject, "record").unwrap();
    let next = inbox.enqueue("next", InboxLane::Steer, "now").unwrap();
    assert_eq!(
        [
            first.sequence(),
            steering.sequence(),
            injection.sequence(),
            next.sequence()
        ],
        [1, 2, 3, 4]
    );
    assert_eq!(
        inbox.enqueue("s", InboxLane::Steer, "now").unwrap(),
        steering
    );
    assert!(inbox.enqueue("s", InboxLane::FollowUp, "now").is_err());
    assert!(inbox.enqueue("s", InboxLane::Steer, "changed").is_err());
    assert!(inbox.claim_next(InboxLane::Steer, epoch(1)).is_err());
    inbox.activate_epoch(epoch(1)).unwrap();
    let claim = inbox
        .claim_next(InboxLane::Steer, epoch(1))
        .unwrap()
        .unwrap();
    assert_eq!(claim.input(), &steering);
    assert_eq!(
        inbox
            .claim_next(InboxLane::Steer, epoch(1))
            .unwrap()
            .unwrap(),
        claim
    );
    let other_lane = inbox
        .claim_next(InboxLane::FollowUp, epoch(1))
        .unwrap()
        .unwrap();
    assert_eq!(other_lane.input(), &first);
    inbox.settle(&claim, InboxDisposition::Applied).unwrap();
    inbox.settle(&claim, InboxDisposition::Applied).unwrap();
    assert!(inbox.settle(&claim, InboxDisposition::Rejected).is_err());
    assert_eq!(
        inbox.enqueue("s", InboxLane::Steer, "now").unwrap(),
        steering
    );
    assert_eq!(
        inbox
            .claim_next(InboxLane::Steer, epoch(1))
            .unwrap()
            .unwrap()
            .input(),
        &next
    );
    assert_eq!(
        inbox
            .claim_next(InboxLane::Inject, epoch(1))
            .unwrap()
            .unwrap()
            .input(),
        &injection
    );
}

#[test]
fn replacement_epoch_recovers_only_unfinished_work_and_fences_previous_owner() {
    let mut inbox = inbox();
    inbox.activate_epoch(epoch(6)).unwrap();
    inbox
        .enqueue("committed", InboxLane::Steer, "saved")
        .unwrap();
    let committed = inbox
        .claim_next(InboxLane::Steer, epoch(6))
        .unwrap()
        .unwrap();
    inbox.settle(&committed, InboxDisposition::Applied).unwrap();
    inbox
        .enqueue("pending", InboxLane::Steer, "in progress")
        .unwrap();
    let old = inbox
        .claim_next(InboxLane::Steer, epoch(6))
        .unwrap()
        .unwrap();
    inbox.activate_epoch(epoch(7)).unwrap();
    assert!(inbox.activate_epoch(epoch(6)).is_err());
    assert!(inbox.claim_next(InboxLane::Steer, epoch(6)).is_err());
    assert!(inbox.settle(&old, InboxDisposition::Applied).is_err());
    let new = inbox
        .claim_next(InboxLane::Steer, epoch(7))
        .unwrap()
        .unwrap();
    assert_eq!(new.epoch(), epoch(7));
    assert_eq!(new.input(), old.input());
    assert!(inbox.settle(&old, InboxDisposition::Rejected).is_err());
    inbox.settle(&new, InboxDisposition::Applied).unwrap();
    assert!(inbox
        .claim_next(InboxLane::Steer, epoch(7))
        .unwrap()
        .is_none());
}

#[test]
fn exact_scope_is_part_of_every_claim() {
    let mut original = inbox();
    original.activate_epoch(epoch(1)).unwrap();
    original
        .enqueue("same", InboxLane::Steer, "same input")
        .unwrap();
    let claim = original
        .claim_next(InboxLane::Steer, epoch(1))
        .unwrap()
        .unwrap();
    for other_scope in [
        scope("other", "p", "a", "s", "r"),
        scope("t", "other", "a", "s", "r"),
        scope("t", "p", "other", "s", "r"),
        scope("t", "p", "a", "other", "r"),
        scope("t", "p", "a", "s", "other"),
    ] {
        let mut other = AgentInbox::new_for_authorized_run(other_scope);
        other.activate_epoch(epoch(1)).unwrap();
        other
            .enqueue("same", InboxLane::Steer, "same input")
            .unwrap();
        let own = other
            .claim_next(InboxLane::Steer, epoch(1))
            .unwrap()
            .unwrap();
        assert!(other.settle(&claim, InboxDisposition::Applied).is_err());
        assert_eq!(
            other
                .claim_next(InboxLane::Steer, epoch(1))
                .unwrap()
                .unwrap(),
            own
        );
    }
}

#[test]
fn limits_do_not_evict_settled_idempotency_records() {
    let mut inbox = inbox();
    assert!(inbox.enqueue("\n", InboxLane::Steer, "body").is_err());
    assert!(inbox.enqueue("empty", InboxLane::Steer, "  ").is_err());
    assert!(inbox
        .enqueue("large", InboxLane::Steer, &"\u{1F9EA}".repeat(4_097))
        .is_err());
    inbox.activate_epoch(epoch(1)).unwrap();
    for index in 0..256 {
        let id = format!("input-{index}");
        inbox.enqueue(&id, InboxLane::Steer, "valid").unwrap();
        let claim = inbox
            .claim_next(InboxLane::Steer, epoch(1))
            .unwrap()
            .unwrap();
        inbox.settle(&claim, InboxDisposition::Rejected).unwrap();
    }
    assert!(inbox.enqueue("new", InboxLane::Steer, "valid").is_err());
    assert_eq!(
        inbox
            .enqueue("input-0", InboxLane::Steer, "valid")
            .unwrap()
            .sequence(),
        1
    );
    assert!(inbox
        .claim_next(InboxLane::Steer, epoch(1))
        .unwrap()
        .is_none());
}

#[test]
fn persisted_snapshot_roundtrips_and_rejects_corrupted_authority() {
    let scope = scope("t", "p", "a", "s", "r");
    let mut original = AgentInbox::new_for_authorized_run(scope.clone());
    original.activate_epoch(epoch(1)).unwrap();
    original
        .enqueue("first", InboxLane::Steer, "keep\0\u{1F9EA}")
        .unwrap();
    original
        .enqueue("second", InboxLane::Steer, "wait")
        .unwrap();
    let first = original
        .claim_next(InboxLane::Steer, epoch(1))
        .unwrap()
        .unwrap();
    let snapshot = original.into_storage_snapshot().unwrap();
    let mut restored =
        AgentInbox::restore_for_authorized_run(scope.clone(), snapshot.clone()).unwrap();
    assert_eq!(
        restored
            .claim_next(InboxLane::Steer, epoch(1))
            .unwrap()
            .unwrap(),
        first
    );
    restored.settle(&first, InboxDisposition::Applied).unwrap();
    assert_eq!(
        restored.disposition("first"),
        Some(InboxDisposition::Applied)
    );

    for (path, replacement) in [
        ("/version", serde_json::json!(2)),
        ("/scope/2", serde_json::json!("wrong")),
        ("/active_epoch", serde_json::json!(null)),
        ("/entries/0/input/sequence", serde_json::json!(9)),
        ("/entries/1/input/request_id", serde_json::json!("first")),
        ("/entries/1/claimed_epoch", serde_json::json!(1)),
        ("/entries/1/disposition", serde_json::json!("applied")),
    ] {
        let mut corrupted = snapshot.clone();
        *corrupted.pointer_mut(path).unwrap() = replacement;
        assert!(
            AgentInbox::restore_for_authorized_run(scope.clone(), corrupted).is_err(),
            "{path}"
        );
    }
}
