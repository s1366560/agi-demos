use agistack_core::agent::{
    session::{SessionEventPayload, SessionLog, TeamTaskSnapshot, TeamTaskStatus::*},
    team_task_board::TeamTaskBoard,
};

fn task(id: &str, dependencies: &[&str]) -> TeamTaskSnapshot {
    TeamTaskSnapshot {
        id: id.into(),
        revision: 1,
        subject: format!("Task {id}"),
        description: String::new(),
        status: Pending,
        owner_id: None,
        owner_name: None,
        blocked_by: dependencies.iter().map(|id| (*id).into()).collect(),
        write_scopes: vec![],
    }
}

fn append(log: &mut SessionLog, snapshot: TeamTaskSnapshot) {
    log.append(
        SessionEventPayload::TeamTaskUpdated { snapshot },
        1,
        None,
        vec![],
        "fixture",
        false,
    )
    .unwrap();
}

#[test]
fn revision_and_dependencies_control_readiness_without_mutating_stale_updates() {
    let mut board = TeamTaskBoard::default();
    board.compare_and_set(None, task("spec", &[])).unwrap();
    board
        .compare_and_set(None, task("implementation", &["spec"]))
        .unwrap();
    assert!(board.is_ready("spec"));
    assert!(!board.is_ready("implementation"));
    let mut implementation = board.task("implementation").unwrap().clone();
    implementation.revision = 2;
    implementation.status = InProgress;
    assert!(board
        .compare_and_set(Some(1), implementation.clone())
        .is_err());
    assert_eq!(board.task("implementation").unwrap().revision, 1);

    let mut spec = board.task("spec").unwrap().clone();
    spec.revision = 2;
    spec.status = InProgress;
    board.compare_and_set(Some(1), spec.clone()).unwrap();
    assert!(board.compare_and_set(Some(1), spec.clone()).is_err());
    spec.status = Completed;
    spec.revision = 3;
    board.compare_and_set(Some(2), spec.clone()).unwrap();
    assert!(board.is_ready("implementation"));
    board.compare_and_set(Some(1), implementation).unwrap();
    assert!(!board.is_ready("implementation"));

    spec.revision = 4;
    spec.status = Deleted;
    assert!(board.compare_and_set(Some(3), spec).is_err());
    assert_eq!(board.task("spec").unwrap().status, Completed);
}

#[test]
fn rejects_cycles_dangling_edges_duplicates_and_reuse_of_tombstones() {
    let mut board = TeamTaskBoard::default();
    assert!(board
        .compare_and_set(None, task("unknown", &["missing"]))
        .is_err());
    board.compare_and_set(None, task("a", &[])).unwrap();
    assert!(board
        .compare_and_set(None, task("duplicate", &["a", "a"]))
        .is_err());
    assert!(board
        .compare_and_set(None, task("self", &["self"]))
        .is_err());
    board.compare_and_set(None, task("b", &["a"])).unwrap();
    board.compare_and_set(None, task("c", &["b"])).unwrap();
    let mut cycle = task("a", &["c"]);
    cycle.revision = 2;
    assert!(board.compare_and_set(Some(1), cycle).is_err());
    assert!(board.task("a").unwrap().blocked_by.is_empty());
    let mut deleted = task("c", &["b"]);
    deleted.revision = 2;
    deleted.status = Deleted;
    board.compare_and_set(Some(1), deleted).unwrap();
    assert_eq!(
        board.visible().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert!(board.compare_and_set(None, task("c", &[])).is_err());
    let mut resurrection = task("c", &[]);
    resurrection.revision = 3;
    assert!(board.compare_and_set(Some(2), resurrection).is_err());
    assert!(board.compare_and_set(None, task("d", &["c"])).is_err());
}

#[test]
fn projection_never_inherits_parent_tasks_and_requires_valid_fork_metadata() {
    let mut parent = SessionLog::new("parent");
    let mut private = task("parent-only", &[]);
    private.write_scopes.push("host-described-scope".into());
    append(&mut parent, private);
    let mut child = parent.fork("child", None, 2).unwrap();
    let child_only = task("child-only", &[]);
    append(&mut child, child_only.clone());
    assert!(child.derive_messages().is_empty());
    let projection = TeamTaskBoard::from_authorized_session(&child).unwrap();
    assert!(projection.task("parent-only").is_none());
    assert_eq!(projection.task("child-only"), Some(&child_only));
    let restored = SessionLog::from_events(
        "child",
        child.events().to_vec(),
        child.inherited_event_count(),
    )
    .unwrap();
    assert_eq!(
        TeamTaskBoard::from_authorized_session(&restored).unwrap(),
        projection
    );
    let missing = SessionLog::from_events("child", child.events().to_vec(), 0).unwrap();
    assert!(TeamTaskBoard::from_authorized_session(&missing).is_err());
    let grandchild = child.fork("grandchild", None, 3).unwrap();
    assert_eq!(
        TeamTaskBoard::from_authorized_session(&grandchild)
            .unwrap()
            .visible()
            .count(),
        0
    );
    assert!(TeamTaskBoard::from_authorized_session(&parent)
        .unwrap()
        .task("parent-only")
        .is_some());
}

#[test]
fn invalid_task_event_does_not_change_archive_or_model_surface() {
    let mut log = SessionLog::new("parent");
    append(&mut log, task("a", &[]));
    let mut malformed = task("a", &[]);
    malformed.revision = 7;
    append(&mut log, malformed);
    let recorded = log.events().to_vec();
    assert!(TeamTaskBoard::from_authorized_session(&log).is_err());
    assert_eq!(log.events(), recorded);
    assert!(log.derive_messages().is_empty());
}
