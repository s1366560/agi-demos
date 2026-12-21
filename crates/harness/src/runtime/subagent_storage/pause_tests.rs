use super::*;
use crate::runtime::HarnessConfig;
use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::{
    DerivedModelMessage, EpochHeader, ModelStepOutput, SurfaceModelPort, ToolCallSpec,
};

struct Pending;
#[async_trait]
impl SurfaceModelPort for Pending {
    async fn generate_step(
        &self,
        h: &EpochHeader,
        _: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        if h.tool_names == ["submit_supervisor_verdict"] {
            return Err(CoreError::Llm("AUTH_ERROR: private".into()));
        }
        Ok(ModelStepOutput {
            tool_calls: (0..3)
                .map(|n| ToolCallSpec {
                    call_id: format!("call-{n}"),
                    name: "read".into(),
                    raw_arguments: "{}".into(),
                })
                .collect(),
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn supervisor_pause_is_not_a_settlement_and_parent_can_end_it_after_restart() {
    let db = Arc::new(InMemorySessionPersistence::new());
    let boot = || {
        let rt =
            HarnessRuntime::new(HarnessConfig::default(), db.clone(), Arc::new(Pending)).into_arc();
        rt.rebind_model("local", "test", Arc::new(Pending), true);
        rt
    };
    let rt = boot();
    for (parent, tenant) in [("parent", "a"), ("other", "a"), ("foreign", "b")] {
        rt.create_session_header_if_absent_for_tenant(parent, tenant, None, None, None)
            .await
            .unwrap();
    }
    let mut req = SubagentSpawnRequest::simple("parent", "verify", None, 1);
    req.mode = SubagentMode::Spawn;
    let outcome = rt.spawn_subagent_managed(req, Some("a")).await.unwrap();
    assert_eq!(outcome.status, "awaiting_human");
    assert_eq!(outcome.reason, "SUPERVISOR_UNAVAILABLE");
    assert!(outcome.final_text.is_none());
    let sid = &outcome.child_session_id;
    let count = |log: SessionLog| {
        log.iter_events().filter(|e|matches!(&e.payload,SessionEventPayload::InboxSpliced{inserted,..}
        if inserted.iter().any(|i|matches!(&i.source,MessageSource::SubagentSettled{sender_session_id,..} if sender_session_id==sid)))).count()
    };
    assert_eq!(count(rt.load_session("parent").await.unwrap()), 0);
    drop(rt);
    let rt = boot();
    assert!(rt
        .list_subagents_with_pauses("parent", Some("b"))
        .await
        .unwrap()
        .is_empty());
    let owned = rt
        .list_subagents_with_pauses("parent", Some(" a "))
        .await
        .unwrap();
    assert_eq!(owned.len(), 1);
    assert_eq!(&owned[0].child_session_id, sid);
    let waiting = rt
        .wait_subagent_for_tenant("parent", sid, None, Some("a"))
        .await
        .unwrap();
    assert_eq!(waiting.stop_reason, "SUPERVISOR_UNAVAILABLE");
    for (who, tenant) in [("other", "a"), ("foreign", "b"), ("parent", "b")] {
        assert!(rt
            .wait_subagent_for_tenant(who, sid, None, Some(tenant))
            .await
            .is_err());
        assert!(rt
            .cancel_subagent_for_tenant(who, sid, Some(tenant))
            .await
            .is_err());
    }
    let cancelled = rt
        .cancel_subagent_for_tenant("parent", sid, Some("a"))
        .await
        .unwrap();
    assert_eq!(cancelled.as_slice(), std::slice::from_ref(sid));
    drop(rt);
    let rt = boot();
    let result = rt
        .wait_subagent_for_tenant("parent", sid, None, Some("a"))
        .await
        .unwrap();
    assert!(result.failed);
    assert_eq!(result.stop_reason, "aborted");
    assert_eq!(count(rt.load_session("parent").await.unwrap()), 1);
}

#[tokio::test]
async fn restart_between_child_end_and_parent_receipt_reconciles_once() {
    use agistack_core::agent::session::SessionPersistencePort;

    let store = Arc::new(InMemorySessionPersistence::new());
    let boot = |db: Arc<InMemorySessionPersistence>| {
        let rt = HarnessRuntime::new(HarnessConfig::default(), db, Arc::new(Pending)).into_arc();
        rt.rebind_model("local", "test", Arc::new(Pending), true);
        rt
    };
    let rt = boot(store.clone());
    let parent = "supervised-parent";
    rt.create_session_header_if_absent_for_tenant(parent, "a", None, None, None)
        .await
        .unwrap();
    let mut req = SubagentSpawnRequest::simple(parent, "verify", None, 1);
    req.mode = SubagentMode::Spawn;
    let child = rt
        .spawn_subagent_managed(req, Some("a"))
        .await
        .unwrap()
        .child_session_id;
    let before = store.load_events(parent).await.unwrap();
    rt.cancel_subagent_for_tenant(parent, &child, Some("a"))
        .await
        .unwrap();
    let ended = store.load_events(&child).await.unwrap();
    drop(rt);

    // Recreate a crash after the leased child append, before the parent flush.
    let db = Arc::new(InMemorySessionPersistence::new());
    for (sid, events) in [(parent, &before), (child.as_str(), &ended)] {
        let header = store.read_header(sid).await.unwrap().unwrap();
        db.write_header(&header).await.unwrap();
        db.append_events(sid, events).await.unwrap();
    }
    let rt = boot(db.clone());
    assert!(rt
        .wait_subagent_for_tenant(parent, &child, None, Some("b"))
        .await
        .is_err());
    let original = db.read_header(&child).await.unwrap().unwrap();
    let mut replacement = original.clone();
    replacement.created_at_ms += 1;
    db.write_header(&replacement).await.unwrap();
    assert!(rt
        .wait_subagent_for_tenant(parent, &child, None, Some("a"))
        .await
        .is_err());
    db.write_header(&original).await.unwrap();
    assert_eq!(db.load_events(parent).await.unwrap().len(), before.len());
    let (wait, list) = tokio::join!(
        rt.wait_subagent_for_tenant(parent, &child, None, Some("a")),
        rt.list_subagents_with_pauses(parent, Some("a")),
    );
    let result = wait.unwrap();
    assert!(result.failed);
    assert_eq!(result.stop_reason, "aborted");
    assert_eq!(list.unwrap()[0].status, SubagentStatus::Failed);
    drop(rt);
    let rt = boot(db.clone());
    assert_eq!(
        rt.wait_subagent_for_tenant(parent, &child, None, Some("a"))
            .await
            .unwrap(),
        result
    );
    assert_eq!(
        rt.cancel_subagent_for_tenant(parent, &child, Some("a"))
            .await
            .unwrap()
            .as_slice(),
        std::slice::from_ref(&child)
    );
    assert_eq!(db.load_events(&child).await.unwrap(), ended);
    let stored = db.load_events(parent).await.unwrap();
    assert_eq!(stored.len(), before.len() + 1);
    assert!(
        matches!(&stored.last().unwrap().payload, SessionEventPayload::InboxSpliced { inserted, .. }
        if inserted.len() == 1 && matches!(&inserted[0].source, MessageSource::SubagentSettled {
            sender_session_id, stop_reason, ..
        } if sender_session_id == &child && stop_reason == "aborted"))
    );
}
