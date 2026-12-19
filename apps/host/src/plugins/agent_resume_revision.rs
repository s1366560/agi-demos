//! Interleave a confirmed session failure, parent receipt settlement and
//! a competing child reservation in both durable commit orders.
use super::*;
use agistack_core::{CompactStreamFrame, LoopCancellation, ModelStepRequest};

#[derive(Default)]
struct InterruptOnce(AtomicUsize);

#[async_trait::async_trait]
impl SurfaceModelPort for InterruptOnce {
    async fn generate_step(
        &self,
        h: &EpochHeader,
        m: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        LocalEchoModel.generate_step(h, m).await
    }

    async fn stream_step(
        &self,
        req: &ModelStepRequest<'_>,
        emit: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        _: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            emit(CompactStreamFrame::TextDelta {
                text: "partial".into(),
            });
            return Err(CoreError::Llm("STREAM_INTERRUPTED: injected".into()));
        }
        self.generate_step(req.header, req.messages).await
    }
}

#[derive(Default)]
struct Gate {
    parent_ready: Notify,
    settle_parent: Notify,
    settled: Notify,
    child_first: bool,
}

struct Race<T>(T, Arc<Gate>);
#[async_trait::async_trait]
impl<T: ScopedJournalPort> ScopedJournalPort for Race<T> {
    async fn load(&self, scope: JournalScope) -> RuntimeResult<Option<(i64, String)>> {
        self.0.load(scope).await
    }
    async fn page(
        &self,
        scope: JournalScope,
        query: JournalQuery,
    ) -> RuntimeResult<Vec<JournalEntry>> {
        self.0.page(scope, query).await
    }
    async fn due(
        &self,
        plugin: &str,
        now: i64,
        after: Option<DueKey>,
    ) -> RuntimeResult<Vec<DueKey>> {
        self.0.due(plugin, now, after).await
    }
    async fn compare_and_append(
        &self,
        scope: JournalScope,
        batch: JournalBatch,
    ) -> RuntimeResult<bool> {
        let first = batch.expected_revision == 1;
        let terminal = batch
            .append
            .iter()
            .any(|r| r.category == "operation.v1" && r.channel.ends_with(":op123"));
        if first && terminal {
            self.1.parent_ready.notify_one();
            self.1.settle_parent.notified().await;
        } else if first && !self.1.child_first {
            self.1.settle_parent.notify_one();
            self.1.settled.notified().await;
        }
        let result = self.0.compare_and_append(scope, batch).await?;
        if first && terminal {
            self.1.settled.notify_one();
        }
        Ok(result)
    }
}

#[tokio::test]
async fn terminal_commit_and_early_resume_cannot_fork_a_successor() {
    for child_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let model = Arc::new(InterruptOnce::default());
        let (kernel, _pm, _rt, db) =
            boot_agent_with_model(dir.path(), &dir.path().join("agent.db"), model.clone()).await;
        let gate = Arc::new(Gate {
            child_first,
            ..Default::default()
        });
        kernel.attach_journal_port(Arc::new(Race(db.journal(), gate.clone())));
        kernel.attach_identity_port(Arc::new(Members));
        let p = make_principal("tenant-a", "member");
        let resume = |rev: &Value| {
            call_route(
                &kernel,
                AGENT_RUNTIME_PLUGIN_ID,
                "POST",
                "/operations/op123/review",
                BTreeMap::from([("action".into(), "resume".into())]),
                p.clone(),
                Some(json!({"session_id":"demo","request_id":"early","expected_revision":rev})),
            )
        };
        let early = async {
            gate.parent_ready.notified().await;
            let (_, parent) = lookup(&kernel, &p).await;
            assert_eq!(parent["failure"]["code"], "PARTIAL_RESPONSE", "{parent}");
            let result = resume(&parent["revision"]).await;
            if child_first {
                gate.settle_parent.notify_one();
            }
            (parent, result)
        };
        let (_, (before, (code, early))) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(submit(&kernel, &p, "first"), early)
        })
        .await
        .expect("journal race stalled");
        let (_, after) = lookup(&kernel, &p).await;
        assert_ne!(before["revision"], after["revision"]);
        if child_first {
            assert_eq!(code, 200, "{early}");
            assert_eq!(after["successor_id"], early["operation_id"]);
            assert_eq!(
                resume(&before["revision"]).await.1["operation_id"],
                early["operation_id"]
            );
        } else {
            assert_eq!(code, 409, "{early}");
            assert!(after.get("successor_id").is_none());
        }
        let (status, child) = resume(&after["revision"]).await;
        assert_eq!(status, 200, "{child}");
        assert_eq!(child["status"], "completed");
        assert_eq!(
            lookup(&kernel, &p).await.1["successor_id"],
            child["operation_id"]
        );
        assert_eq!(model.0.load(Ordering::SeqCst), 2);
        kernel.dispose().await;
    }
}
