use super::*;
use tokio::sync::Notify;

#[tokio::test]
async fn serialized_fifo_queue_prevents_duplicates_and_tracks_progress() {
    let q = PluginTaskQueue::new();
    let t1 = q
        .enqueue(
            PluginTaskKind::Install,
            "plug-a",
            "plug-a",
            |ctx| async move {
                ctx.report(40, "verifying", Some("checked manifest".into()));
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                ctx.report(85, "mounting", Some("hot-mounted".into()));
                Ok(TaskCompletion {
                    needs_restart: false,
                    needs_reload: true,
                    summary_line: Some("completed".into()),
                })
            },
        )
        .unwrap();

    // Duplicate active target is rejected while t1 is running/pending.
    assert!(q
        .enqueue(PluginTaskKind::Update, "plug-a", "plug-a", |_| async {
            Ok(TaskCompletion::default())
        })
        .is_err());

    let settled = q.wait_for(&t1.id, 2_000).await.unwrap();
    assert_eq!(settled.status, PluginTaskStatus::Done);
    assert_eq!(settled.progress, 100);
    assert!(!settled.needs_restart);
    assert!(settled.needs_reload);
    assert!(settled.lines.iter().any(|l| l.contains("hot-mounted")));
}

#[tokio::test]
async fn more_than_100_queued_tasks_all_complete_without_deadlock_and_history_is_capped() {
    let q = PluginTaskQueue::new();
    let started = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let order = Arc::new(Mutex::new(Vec::<usize>::new()));

    let started_clone = Arc::clone(&started);
    let gate_clone = Arc::clone(&gate);
    let order_clone = Arc::clone(&order);
    let first = q
        .enqueue(
            PluginTaskKind::Install,
            "plug-0",
            "plug-0",
            move |_| async move {
                started_clone.notify_one();
                gate_clone.notified().await;
                order_clone.lock().unwrap().push(0);
                Ok(TaskCompletion::default())
            },
        )
        .unwrap();
    started.notified().await;

    let mut ids = vec![first.id.clone()];
    for i in 1..=120usize {
        let order_i = Arc::clone(&order);
        let snap = q
            .enqueue(
                PluginTaskKind::Install,
                format!("plug-{i}"),
                format!("plug-{i}"),
                move |_| async move {
                    order_i.lock().unwrap().push(i);
                    Ok(TaskCompletion::default())
                },
            )
            .unwrap();
        ids.push(snap.id);
    }

    // All 121 active tasks are retained without truncation.
    assert_eq!(q.list().len(), 121);
    assert!(q.get(&ids[0]).is_some());
    assert!(q.get(&ids[120]).is_some());

    gate.notify_one();

    let last = q.wait_for(&ids[120], 5_000).await.unwrap();
    assert_eq!(last.status, PluginTaskStatus::Done);

    let recorded = order.lock().unwrap().clone();
    assert_eq!(recorded, (0..=120).collect::<Vec<_>>());
    assert_eq!(q.list().len(), MAX_TASK_HISTORY);
    assert!(
        q.list().iter().all(|t| t.status == PluginTaskStatus::Done),
        "no active task should remain after draining"
    );
}

#[tokio::test]
async fn worker_panic_marks_task_failed_and_respawns_for_remaining_jobs() {
    let q = PluginTaskQueue::new();
    let gate = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());

    let gate_c = Arc::clone(&gate);
    let started_c = Arc::clone(&started);
    let t1 = q
        .enqueue(
            PluginTaskKind::Install,
            "plug-panic",
            "spec",
            move |_| async move {
                started_c.notify_one();
                gate_c.notified().await;
                panic!("simulated plugin task panic");
            },
        )
        .unwrap();
    started.notified().await;

    let t2 = q
        .enqueue(PluginTaskKind::Install, "plug-after", "spec", |_| async {
            Ok(TaskCompletion::default())
        })
        .unwrap();

    gate.notify_one();

    let s1 = q.wait_for(&t1.id, 3_000).await.unwrap();
    assert_eq!(s1.status, PluginTaskStatus::Failed);
    assert!(s1.error.as_deref().is_some_and(|e| e.contains("panicked")));

    let s2 = q.wait_for(&t2.id, 3_000).await.unwrap();
    assert_eq!(s2.status, PluginTaskStatus::Done);

    // Enqueueing the panicked plugin again must NOT be blocked by a phantom active task.
    let t3 = q
        .enqueue(PluginTaskKind::Update, "plug-panic", "spec", |_| async {
            Ok(TaskCompletion::default())
        })
        .unwrap();
    let s3 = q.wait_for(&t3.id, 3_000).await.unwrap();
    assert_eq!(s3.status, PluginTaskStatus::Done);
}

#[tokio::test]
async fn worker_panic_with_empty_queue_resets_worker_running_for_future_enqueue() {
    let q = PluginTaskQueue::new();
    let t1 = q
        .enqueue(
            PluginTaskKind::Install,
            "plug-solo-panic",
            "spec",
            |_| async {
                panic!("solo worker panic");
            },
        )
        .unwrap();

    let s1 = q.wait_for(&t1.id, 3_000).await.unwrap();
    assert_eq!(s1.status, PluginTaskStatus::Failed);

    let t2 = q
        .enqueue(PluginTaskKind::Install, "plug-next", "spec", |_| async {
            Ok(TaskCompletion::default())
        })
        .unwrap();
    let s2 = q.wait_for(&t2.id, 3_000).await.unwrap();
    assert_eq!(s2.status, PluginTaskStatus::Done);
}

#[tokio::test]
async fn cancel_pending_task_moves_to_history_and_does_not_stall_subsequent_jobs() {
    let q = PluginTaskQueue::new();
    let started = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());

    let started_c = Arc::clone(&started);
    let gate_c = Arc::clone(&gate);
    let t1 = q
        .enqueue(
            PluginTaskKind::Install,
            "plug-1",
            "spec",
            move |_| async move {
                started_c.notify_one();
                gate_c.notified().await;
                Ok(TaskCompletion::default())
            },
        )
        .unwrap();
    started.notified().await;

    let t2 = q
        .enqueue(PluginTaskKind::Install, "plug-2", "spec", |_| async {
            Ok(TaskCompletion::default())
        })
        .unwrap();
    let t3 = q
        .enqueue(PluginTaskKind::Install, "plug-3", "spec", |_| async {
            Ok(TaskCompletion::default())
        })
        .unwrap();

    let cancelled = q.cancel(&t2.id).unwrap();
    assert_eq!(cancelled.status, PluginTaskStatus::Cancelled);

    gate.notify_one();

    let s1 = q.wait_for(&t1.id, 3_000).await.unwrap();
    let s3 = q.wait_for(&t3.id, 3_000).await.unwrap();
    assert_eq!(s1.status, PluginTaskStatus::Done);
    assert_eq!(s3.status, PluginTaskStatus::Done);
    assert_eq!(q.get(&t2.id).unwrap().status, PluginTaskStatus::Cancelled);
}

#[test]
fn runtime_shutdown_with_in_flight_and_pending_jobs_never_wedges_worker() {
    let q = PluginTaskQueue::new();
    let started = Arc::new(Notify::new());
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    // Runtime 1: start an in-flight job (`drop-1`) and queue a pending job (`drop-2`),
    // then shut down the runtime forcefully while `drop-1` is parked on `.await`.
    let rt1 = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (t1, t2) = rt1.block_on(async {
        let started_c = Arc::clone(&started);
        let t1 = q
            .enqueue(
                PluginTaskKind::Install,
                "drop-1",
                "spec",
                move |_| async move {
                    started_c.notify_one();
                    std::future::pending::<Result<TaskCompletion, String>>().await
                },
            )
            .unwrap();
        started.notified().await;

        let order_2 = Arc::clone(&order);
        let t2 = q
            .enqueue(
                PluginTaskKind::Install,
                "drop-2",
                "spec",
                move |_| async move {
                    order_2.lock().unwrap().push("drop-2");
                    Ok(TaskCompletion::default())
                },
            )
            .unwrap();
        (t1, t2)
    });

    // Shutting down runtime 1 drops the in-flight worker future (and any unpolled respawn)
    // cleanly without panicking, stack-overflowing, or leaving `worker_running` wedged.
    rt1.shutdown_timeout(std::time::Duration::from_millis(200));

    let s1 = q.get(&t1.id).expect("drop-1 must remain in history");
    assert_eq!(s1.status, PluginTaskStatus::Failed);
    assert!(s1.error.as_deref().is_some_and(|e| e.contains("aborted")));
    assert!(
        !q.inner.state.lock().unwrap().worker_running,
        "worker_running must be reset to false after unpolled shutdown drop"
    );

    // Runtime 2: enqueue `drop-3`; a fresh worker must spawn and drain BOTH `drop-2` and `drop-3`.
    let rt2 = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt2.block_on(async {
        let order_3 = Arc::clone(&order);
        let t3 = q
            .enqueue(
                PluginTaskKind::Install,
                "drop-3",
                "spec",
                move |_| async move {
                    order_3.lock().unwrap().push("drop-3");
                    Ok(TaskCompletion::default())
                },
            )
            .unwrap();

        let s2 = q.wait_for(&t2.id, 3_000).await.unwrap();
        let s3 = q.wait_for(&t3.id, 3_000).await.unwrap();
        assert_eq!(s2.status, PluginTaskStatus::Done);
        assert_eq!(s3.status, PluginTaskStatus::Done);
        assert_eq!(*order.lock().unwrap(), vec!["drop-2", "drop-3"]);
    });
}
