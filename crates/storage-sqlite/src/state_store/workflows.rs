use super::*;

mod owner;

fn read_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredWorkflowRunRow> {
    Ok(StoredWorkflowRunRow {
        run_id: r.get(0)?,
        workflow_id: r.get(1)?,
        session_id: r.get(2)?,
        status: r.get(3)?,
        steps_json: r.get(4)?,
        created_at_ms: r.get(5)?,
    })
}

fn storage(e: rusqlite::Error) -> CoreError {
    CoreError::Storage(format!("workflow checkpoint: {e}"))
}

fn same_steps(actual: &str, expected: &str) -> bool {
    // Legacy writers may use different whitespace or object field order.
    let parse = serde_json::from_str::<serde_json::Value>;
    actual == expected || matches!((parse(actual), parse(expected)), (Ok(a), Ok(b)) if a == b)
}

// Recovering a running claim may reseal its status, never change an approval,
// the operation binding, or any completed step.
fn same_interrupted_steps(expected: &str, next: &str) -> bool {
    let parse = |raw: &str| {
        let mut value = serde_json::from_str::<serde_json::Value>(raw).ok()?;
        if let Some(checkpoint) = value.get_mut("checkpoint")?.as_object_mut() {
            checkpoint.remove("progress_digest");
        }
        Some(value)
    };
    same_steps(expected, next)
        || matches!((parse(expected), parse(next)), (Some(a), Some(b)) if a == b)
}

impl SqliteStateStore {
    pub fn insert_workflow_run(&self, row: &StoredWorkflowRunRow) -> CoreResult<()> {
        self.db.write_sync(|conn| {
            conn.execute(
                "INSERT INTO workflow_runs
                 (run_id, workflow_id, session_id, status, steps_json, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    row.run_id,
                    row.workflow_id,
                    row.session_id,
                    row.status,
                    row.steps_json,
                    row.created_at_ms,
                ],
            )
            .map_err(|e| CoreError::Storage(format!("insert workflow run: {e}")))?;
            Ok(())
        })
    }

    pub fn load_workflow_runs(&self, limit: usize) -> CoreResult<Vec<StoredWorkflowRunRow>> {
        self.db.read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT run_id, workflow_id, session_id, status, steps_json, created_at_ms
                     FROM workflow_runs
                     ORDER BY created_at_ms DESC
                     LIMIT ?1",
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![limit.clamp(1, 200) as i64], read_row)
                .map_err(|e| CoreError::Storage(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(rows)
        })
    }

    /// Visit the current checkpoint of every run in one session, independently
    /// of the display limit. Release the connection before calling the visitor,
    /// which may need to look up the definition or other persisted state.
    pub fn visit_session_workflow_runs(
        &self,
        session_id: &str,
        visit: &mut dyn FnMut(StoredWorkflowRunRow) -> CoreResult<()>,
    ) -> CoreResult<()> {
        const PAGE: usize = 32;
        let mut through = i64::MAX;
        loop {
            let batch = self.db.read_sync(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT run_id, workflow_id, session_id, status, steps_json, created_at_ms, rowid
                         FROM workflow_runs WHERE session_id = ?1 AND rowid <= ?2
                         ORDER BY rowid DESC LIMIT ?3",
                    )
                    .map_err(storage)?;
                let rows = stmt
                    .query_map(params![session_id, through, PAGE], |r| {
                        Ok((r.get::<_, i64>(6)?, read_row(r)?))
                    })
                    .map_err(storage)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(storage)
            })?;
            let next = batch.last().and_then(|(id, _)| id.checked_sub(1));
            let done = batch.len() < PAGE;
            for (_, run) in batch {
                visit(run)?;
            }
            match next {
                Some(id) if !done => through = id,
                _ => return Ok(()),
            }
        }
    }

    pub fn load_workflow_run(
        &self,
        run_id: &str,
        approval_call_id: Option<&str>,
    ) -> CoreResult<Option<StoredWorkflowRunRow>> {
        self.db.read_sync(|conn| {
            match approval_call_id {
                None => conn.query_row(
                    "SELECT run_id, workflow_id, session_id, status, steps_json, created_at_ms
                     FROM workflow_runs WHERE run_id = ?1",
                    [run_id],
                    read_row,
                ),
                Some(call) => conn.query_row(
                    "SELECT r.run_id, r.workflow_id, r.session_id, d.status, d.steps_json, r.created_at_ms
                     FROM workflow_decision_receipts d JOIN workflow_runs r USING (run_id)
                     WHERE d.run_id = ?1 AND d.approval_call_id = ?2",
                    [run_id,call],
                    read_row,
                ),
            }
            .optional()
            .map_err(storage)
        })
    }

    /// Retention is independent of paginated UI history. Legacy checkpoints
    /// use an array and have no associated packaged policy.
    pub fn workflow_policy_in_use(&self, artifact: &str) -> CoreResult<bool> {
        self.db.read_sync(|conn| {
            conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM workflow_runs
                 WHERE status IN ('running','awaiting_approval','resumable')
                   AND json_extract(steps_json, '$.checkpoint.artifact') = ?1)",
                [artifact],
                |row| row.get(0),
            )
            .map_err(storage)
        })
    }

    pub fn advance_workflow_run(
        &self,
        expected: &StoredWorkflowRunRow,
        next: &StoredWorkflowRunRow,
    ) -> CoreResult<bool> {
        self.workflow_transition(expected, next, None)
    }

    /// Claim a pending decision before running side effects, or finish a claim.
    /// The full steps payload distinguishes successive gates in the same state.
    pub fn compare_and_set_workflow_run(
        &self,
        expected: &StoredWorkflowRunRow,
        next: &StoredWorkflowRunRow,
        approval_call_id: &str,
    ) -> CoreResult<bool> {
        self.workflow_transition(expected, next, Some(approval_call_id))
    }

    fn workflow_transition(
        &self,
        expected: &StoredWorkflowRunRow,
        next: &StoredWorkflowRunRow,
        approval_call_id: Option<&str>,
    ) -> CoreResult<bool> {
        if expected.run_id != next.run_id
            || expected.workflow_id != next.workflow_id
            || expected.session_id != next.session_id
            || approval_call_id.is_some_and(|call| call.trim().is_empty())
            || !match (approval_call_id, expected.status.as_str()) {
                (_, "running") | (Some(_), "awaiting_approval") => true,
                (None, "awaiting_approval") => next.status == "cancelled",
                (None, "resumable") => next.status == "running" || next.status == "cancelled",
                _ => false,
            }
        {
            return Ok(false);
        }
        self.db.write_sync(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            let stored: Option<String> = tx
                .query_row(
                    "SELECT steps_json FROM workflow_runs WHERE run_id = ?1",
                    [&expected.run_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(storage)?;
            let Some(raw) = stored.filter(|s| same_steps(s, &expected.steps_json)) else {
                return Ok(false);
            };
            let changed = tx
                .execute(
                    "UPDATE workflow_runs SET status = ?1, steps_json = ?2
                 WHERE run_id = ?3 AND workflow_id = ?4 AND session_id = ?5
                   AND status = ?6 AND steps_json = ?7",
                    params![
                        next.status,
                        next.steps_json,
                        expected.run_id,
                        expected.workflow_id,
                        expected.session_id,
                        expected.status,
                        raw
                    ],
                )
                .map_err(storage)?;
            if changed != 1 {
                return Ok(false);
            }
            let Some(approval_call_id) = approval_call_id else {
                let claimed: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM workflow_decision_receipts WHERE run_id=?1 AND status='running')",
                    [&expected.run_id], |row| row.get(0),
                ).map_err(storage)?;
                if claimed {
                    if !matches!(
                        next.status.as_str(),
                        "interrupted" | "resumable" | "cancelled"
                    ) || !same_interrupted_steps(&expected.steps_json, &next.steps_json)
                    {
                        return Ok(false);
                    }
                    let count = tx
                        .execute(
                            "UPDATE workflow_decision_receipts SET status=?1, steps_json=?2
                             WHERE run_id=?3 AND status='running'",
                            params![next.status, next.steps_json, next.run_id],
                        )
                        .map_err(storage)?;
                    if count != 1 {
                        return Ok(false);
                    }
                }
                tx.commit().map_err(storage)?;
                return Ok(true);
            };
            let sql = if expected.status == "running" {
                "UPDATE workflow_decision_receipts SET status = ?3, steps_json = ?4
                 WHERE run_id = ?1 AND approval_call_id = ?2 AND status = 'running'"
            } else {
                "INSERT INTO workflow_decision_receipts
                    (run_id, approval_call_id, status, steps_json) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(run_id, approval_call_id) DO NOTHING"
            };
            let recorded = tx
                .execute(
                    sql,
                    params![next.run_id, approval_call_id, next.status, next.steps_json],
                )
                .map_err(storage)?;
            if recorded != 1 {
                return Ok(false);
            }
            tx.commit().map_err(storage)?;
            Ok(true)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteStore;

    fn row(status: &str, steps: &str) -> StoredWorkflowRunRow {
        StoredWorkflowRunRow {
            run_id: "run".into(),
            workflow_id: "workflow".into(),
            session_id: "session".into(),
            status: status.into(),
            steps_json: steps.into(),
            created_at_ms: 1,
        }
    }

    #[test]
    fn session_workflow_visit_reaches_old_checkpoints_without_loading_other_sessions_or_receipts() {
        let store = SqliteStore::open_in_memory().unwrap().state();
        let waiting = row("awaiting_approval", "[]");
        let running = row("running", "[1]");
        let failed = row("failed", "[2]");
        store.insert_workflow_run(&waiting).unwrap();
        assert!(store
            .compare_and_set_workflow_run(&waiting, &running, "gate")
            .unwrap());
        assert!(store
            .compare_and_set_workflow_run(&running, &failed, "gate")
            .unwrap());
        for n in 0..402 {
            let mut newer = row("completed", "[]");
            newer.run_id = format!("new-{n}");
            if n % 2 == 0 {
                newer.session_id = "other".into();
            }
            newer.created_at_ms = 2;
            store.insert_workflow_run(&newer).unwrap();
        }
        let history = store.load_workflow_runs(1_000).unwrap();
        assert_eq!(history.len(), 200);
        assert!(history.iter().all(|run| run.run_id != failed.run_id));
        let mut seen = std::collections::HashSet::new();
        store
            .visit_session_workflow_runs("session", &mut |run| {
                assert_eq!(run.session_id, "session");
                assert!(seen.insert(run.run_id.clone()));
                if run.run_id == failed.run_id {
                    assert_eq!(run, failed);
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(seen.len(), 202);
        assert!(seen.contains(&failed.run_id));
    }

    #[test]
    fn session_workflow_visit_propagates_failure_and_stops_immediately() {
        let store = SqliteStore::open_in_memory().unwrap().state();
        for id in ["one", "two"] {
            let mut entry = row("failed", "[]");
            entry.run_id = id.into();
            store.insert_workflow_run(&entry).unwrap();
        }
        let mut calls = 0;
        let error = store
            .visit_session_workflow_runs("session", &mut |_| {
                calls += 1;
                Err(CoreError::Storage("stop".into()))
            })
            .unwrap_err();
        assert!(matches!(error, CoreError::Storage(msg) if msg == "stop"));
        assert_eq!(calls, 1);
    }

    #[test]
    fn only_one_resume_can_claim_a_recoverable_workflow() {
        let store = SqliteStore::open_in_memory().unwrap().state();
        let paused = row("resumable", r#"{"checkpoint":{"artifact":"a"},"steps":[]}"#);
        let run = row("running", &paused.steps_json);
        store.insert_workflow_run(&paused).unwrap();
        assert!(store.workflow_policy_in_use("a").unwrap());
        assert!(!store
            .compare_and_set_workflow_run(&paused, &run, "approval")
            .unwrap());
        assert!(store.advance_workflow_run(&paused, &run).unwrap());
        assert!(!store.advance_workflow_run(&paused, &run).unwrap());
    }

    #[test]
    fn interrupted_agent_resume_keeps_the_approved_prefix_and_receipt() {
        let store = SqliteStore::open_in_memory().unwrap().state();
        let waiting = row("awaiting_approval", "[]");
        let steps = r#"[{"kind":"approval_gate","status":"completed"},{"kind":"agent_prompt","status":"resumable","output":"{\"operation_id\":\"wfstep-test\"}"}]"#;
        let running = row("running", steps);
        let paused = row("resumable", steps);
        store.insert_workflow_run(&waiting).unwrap();
        assert!(store
            .compare_and_set_workflow_run(&waiting, &running, "approved")
            .unwrap());
        assert_eq!(store.running_workflow_ids().unwrap(), ["run"]);
        assert!(!store
            .advance_workflow_run(&running, &row("resumable", "[]"))
            .unwrap());
        assert!(store.advance_workflow_run(&running, &paused).unwrap());
        assert_eq!(
            store.load_workflow_run("run", Some("approved")).unwrap(),
            Some(paused.clone())
        );
        assert!(store.advance_workflow_run(&paused, &running).unwrap());
        assert!(!store.advance_workflow_run(&paused, &running).unwrap());
        assert!(store
            .advance_workflow_run(&running, &row("completed", "[]"))
            .unwrap());
        assert_eq!(
            store.load_workflow_run("run", Some("approved")).unwrap(),
            Some(paused)
        );
    }

    #[test]
    fn workflow_owner_excludes_live_runners_and_interrupts_both_claim_and_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.sqlite");
        let a = SqliteStore::open(&path).unwrap().state();
        let b = SqliteStore::open(&path).unwrap().state();
        let wait = row("awaiting_approval", "[]");
        let run = row("running", r#"{"checkpoint":{"artifact":"a"},"steps":[1]}"#);
        let stopped = row(
            "interrupted",
            r#"{"checkpoint":{"artifact":"a"},"steps":[1]}"#,
        );
        let active = a.claim_workflow_run("run").unwrap().unwrap();
        a.insert_workflow_run(&wait).unwrap();
        assert!(a.compare_and_set_workflow_run(&wait, &run, "gate").unwrap());
        assert!(b.claim_workflow_run("run").unwrap().is_none());
        assert_eq!(b.running_workflow_ids().unwrap(), ["run"]);
        drop(active);
        let _recovery = b.claim_workflow_run("run").unwrap().unwrap();
        assert!(b.advance_workflow_run(&run, &stopped).unwrap());
        assert_eq!(
            a.load_workflow_run("run", None).unwrap(),
            Some(stopped.clone())
        );
        assert_eq!(
            a.load_workflow_run("run", Some("gate")).unwrap(),
            Some(stopped)
        );
        assert!(a.running_workflow_ids().unwrap().is_empty());
        assert!(!a.workflow_policy_in_use("a").unwrap());
    }

    #[test]
    fn workflow_policy_retained_beyond_display_history_until_terminal_commit() {
        let store = SqliteStore::open_in_memory().unwrap().state();
        let first = row("running", r#"{"checkpoint":{"artifact":"one"},"steps":[]}"#);
        store.insert_workflow_run(&first).unwrap();
        for i in 0..201 {
            let mut noise = row("awaiting_approval", "[]");
            noise.run_id = format!("noise{i}");
            noise.created_at_ms = i + 2;
            store.insert_workflow_run(&noise).unwrap();
        }
        assert!(store.workflow_policy_in_use("one").unwrap());
        assert!(!store.workflow_policy_in_use("two").unwrap());
        let waiting = row(
            "awaiting_approval",
            r#"{"checkpoint":{"artifact":"one"},"steps":[1]}"#,
        );
        assert!(store.advance_workflow_run(&first, &waiting).unwrap());
        assert!(!store.advance_workflow_run(&first, &waiting).unwrap());
        assert!(store.workflow_policy_in_use("one").unwrap());
        let end = row("rejected", &waiting.steps_json);
        assert!(!store.advance_workflow_run(&waiting, &end).unwrap());
        assert!(store
            .compare_and_set_workflow_run(&waiting, &end, "approve")
            .unwrap());
        assert!(!store.workflow_policy_in_use("one").unwrap());
    }

    #[test]
    fn workflow_v10_migration_keeps_approvals_and_adds_receipts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v10.db");
        let waiting = row("awaiting_approval", "[1]");
        SqliteStore::open(&path)
            .unwrap()
            .state()
            .insert_workflow_run(&waiting)
            .unwrap();
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "DROP TABLE IF EXISTS workflow_decision_receipts; PRAGMA user_version=10;",
            )
            .unwrap();
        let _ = SqliteStore::open(&path).unwrap();
        let conn = Connection::open(&path).unwrap();
        let steps: String = conn
            .query_row(
                "SELECT steps_json FROM workflow_runs WHERE run_id='run'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(steps, waiting.steps_json);
        let receipts: i64 = conn
            .query_row("SELECT count(*) FROM workflow_decision_receipts", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(receipts, 0);
    }

    #[test]
    fn workflow_legacy_json_formatting_preserves_checkpoint_identity() {
        let store = SqliteStore::open_in_memory().unwrap().state();
        let old = row(
            "awaiting_approval",
            r#"[{ "kind": "approval_gate", "step_id": "one" }]"#,
        );
        let expected = row(
            "awaiting_approval",
            r#"[{"step_id":"one","kind":"approval_gate"}]"#,
        );
        let changed = row(
            "awaiting_approval",
            r#"[{"step_id":"two","kind":"approval_gate"}]"#,
        );
        let next = row("rejected", "[]");
        store.insert_workflow_run(&old).unwrap();
        assert!(!store
            .compare_and_set_workflow_run(&changed, &next, "call")
            .unwrap());
        assert!(store
            .compare_and_set_workflow_run(&expected, &next, "call")
            .unwrap());
        assert_eq!(
            store.load_workflow_run("run", Some("call")).unwrap(),
            Some(next)
        );
    }

    #[test]
    fn workflow_decisions_claim_once_across_connections_and_keep_earlier_receipts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("race.db");
        let store = SqliteStore::open(&path).unwrap().state();
        let other = SqliteStore::open(&path).unwrap().state();
        let waiting = row("awaiting_approval", "[1]");
        let sibling = row("awaiting_approval", "[2]");
        let running = row("running", "[3]");
        let done = row("completed", "[4]");
        store.insert_workflow_run(&waiting).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let attempt = |st: &SqliteStateStore| {
            barrier.wait();
            st.compare_and_set_workflow_run(&waiting, &sibling, "first")
                .unwrap()
        };
        std::thread::scope(|scope| {
            let competitor = scope.spawn(|| attempt(&other));
            assert_ne!(attempt(&store), competitor.join().unwrap());
        });
        assert!(!store
            .compare_and_set_workflow_run(&waiting, &running, "second")
            .unwrap());
        assert!(!store
            .compare_and_set_workflow_run(&sibling, &running, "first")
            .unwrap());
        assert_eq!(
            store.load_workflow_run("run", None).unwrap(),
            Some(sibling.clone())
        );
        assert!(other
            .compare_and_set_workflow_run(&sibling, &running, "second")
            .unwrap());
        assert!(!store.advance_workflow_run(&running, &done).unwrap());
        assert!(!store
            .compare_and_set_workflow_run(&running, &done, "first")
            .unwrap());
        assert!(store
            .compare_and_set_workflow_run(&running, &done, "second")
            .unwrap());
        assert!(store.insert_workflow_run(&waiting).is_err());
        drop((store, other));
        let st = SqliteStore::open(&path).unwrap().state();
        assert_eq!(
            st.load_workflow_run("run", Some("first")).unwrap(),
            Some(sibling)
        );
        assert_eq!(
            st.load_workflow_run("run", Some("second")).unwrap(),
            Some(done)
        );
        st.db
            .write_sync(|conn| {
                conn.execute("DELETE FROM workflow_runs WHERE session_id='session'", [])
                    .unwrap();
                let count: i64 = conn
                    .query_row("SELECT count(*) FROM workflow_decision_receipts", [], |r| {
                        r.get(0)
                    })
                    .unwrap();
                assert_eq!(count, 0);
                Ok(())
            })
            .unwrap();
        assert!(!st
            .compare_and_set_workflow_run(&waiting, &running, "first")
            .unwrap());
        assert_eq!(st.load_workflow_run("run", None).unwrap(), None);
    }
}
