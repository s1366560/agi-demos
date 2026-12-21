use super::*;
use crate::runtime::{HarnessConfig, InputFence, ResumeCheckpoint};
use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::{
    agent::{
        projections::{enqueue_session_input, fold_session_inbox},
        session::{InboxTarget, QueuedInput, SessionPersistencePort, StopReason},
    },
    ports::CoreError,
    DerivedModelMessage, EpochHeader, ModelStepOutput, SurfaceModelPort, ToolCallSpec,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering::SeqCst},
    Arc,
};

#[derive(Default)]
struct Model(AtomicUsize);

#[async_trait::async_trait]
impl SurfaceModelPort for Model {
    fn supervision_binding(&self) -> Option<String> {
        Some("test-only".into())
    }

    async fn generate_step(
        &self,
        header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        if header.tool_names == ["submit_supervisor_verdict"] {
            return Err(CoreError::Llm("RATE_LIMITED: retry_after_ms=130000".into()));
        }
        if self.0.fetch_add(1, SeqCst) == 0 {
            return Ok(ModelStepOutput {
                tool_calls: (0..3)
                    .map(|n| ToolCallSpec {
                        call_id: format!("pending-{n}"),
                        name: "read".into(),
                        raw_arguments: "{}".into(),
                    })
                    .collect(),
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            });
        }
        let texts: Vec<&str> = messages
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|b| {
                if let ContentBlock::Text { text } = b {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect();
        let guidance = texts.iter().filter(|t| t.contains("late guidance")).count();
        if texts.contains(&"fresh independent task") {
            assert_eq!(
                guidance, 0,
                "a new prompt cannot inherit a paused task's queued instructions"
            );
            assert!(texts.contains(&"child update"));
        } else {
            assert_eq!(guidance, 1);
        }
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "done".into(),
            }],
            stop_reason: Some(StopReason::EndTurn),
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn queued_steer_and_child_notice_cannot_wake_or_orphan_a_supervisor_pause() {
    let db = Arc::new(InMemorySessionPersistence::new());
    let model = Arc::new(Model::default());
    let rt = HarnessRuntime::new(HarnessConfig::default(), db.clone(), model.clone()).into_arc();
    rt.rebind_model("test", "test", model.clone(), true);
    let sid = "late-steer";
    rt.create_session_header_if_absent_for_tenant(sid, "a", None, None, None)
        .await
        .unwrap();
    let created = rt
        .verify_session_tenant(sid, "a")
        .await
        .unwrap()
        .created_at_ms;
    let fence = |message_id| InputFence {
        operation_attempt: None,
        admission: None,
        sender: None,
        message_id,
        session_created_at_ms: created,
        authorized: &|| true,
    };
    let turn = rt
        .send_operation_for_tenant(sid, "a", "original", None, &[], Some(fence("op-parent")))
        .await
        .unwrap();
    assert_eq!(turn.reason, TurnEndReason::AwaitingHuman);
    let mut log = rt.load_session(sid).await.unwrap();
    let pause = SupervisionPause::read(&log, "op-parent").unwrap();
    assert!(pause.permits(SupervisionAction::SkipOnce));
    let saved_tail = log.next_seq();
    // Reserve before the post-turn flush races the next lease.
    let cp = ResumeCheckpoint {
        parent_message: "op-parent",
        tail: saved_tail,
        turn: pause.turn,
        step: pause.step,
        revision: 1,
        upgrade: None,
        intervention: Some(SupervisionIntervention {
            binding: pause.binding.clone().unwrap(),
            pause,
            action: SupervisionAction::SkipOnce,
            guidance: None,
            confirmed_target: None,
        }),
    };
    for (target, source, text) in [
        (InboxTarget::NextStep, MessageSource::User, "late guidance"),
        (
            InboxTarget::NextTurn,
            MessageSource::SubagentSettled {
                sender_session_id: "owned-child".into(),
                summary: "summary".into(),
                stop_reason: "completed".into(),
            },
            "child result",
        ),
    ] {
        enqueue_session_input(
            &mut log,
            target,
            QueuedInput {
                message_id: text.into(),
                source,
                content: vec![ContentBlock::Text { text: text.into() }],
            },
            1,
        )
        .unwrap();
    }
    db.append_events_for_tenant(sid, "a", &log.events()[saved_tail as usize..])
        .await
        .unwrap();
    rt.run_idle_wakeup_turn(sid, Some("a"), rt.slot_for(sid).await)
        .await;
    assert_eq!(model.0.load(SeqCst), 1);
    assert!(SupervisionPause::read(&log, "op-parent").is_some());
    let mut unsafe_log = log;
    unsafe_log
        .append(Event::TurnStart { turn: 2 }, 1, None, vec![], "test", false)
        .unwrap();
    assert!(SupervisionPause::read(&unsafe_log, "op-parent").is_none());
    let result = rt
        .resume_operation_for_tenant(sid, "a", None, fence("op-successor"), cp)
        .await
        .unwrap();
    assert_eq!(result.reason, TurnEndReason::Completed);
    assert_eq!(model.0.load(SeqCst), 2);
    let log = rt.load_session(sid).await.unwrap();
    let inbox = fold_session_inbox(&log).unwrap();
    assert!(inbox.next_step.is_empty());
    assert_eq!(inbox.next_turn.len(), 1);
    assert_eq!(inbox.next_turn[0].message_id, "child result");
    assert!(SupervisionPause::read(&log, "op-parent").is_none());
}

#[tokio::test]
async fn paused_task_steering_does_not_follow_an_independent_prompt_after_restart() {
    let db = Arc::new(InMemorySessionPersistence::new());
    let model = Arc::new(Model::default());
    let boot = || {
        let rt =
            HarnessRuntime::new(HarnessConfig::default(), db.clone(), model.clone()).into_arc();
        rt.rebind_model("test", "test", model.clone(), true);
        rt
    };
    let rt = boot();
    let sid = "new-task";
    rt.create_session_header_if_absent_for_tenant(sid, "a", None, None, None)
        .await
        .unwrap();
    let created = rt
        .verify_session_tenant(sid, "a")
        .await
        .unwrap()
        .created_at_ms;
    let fence = |message_id| InputFence {
        operation_attempt: None,
        admission: None,
        sender: None,
        message_id,
        session_created_at_ms: created,
        authorized: &|| true,
    };
    let turn = rt
        .send_operation_for_tenant(sid, "a", "first task", None, &[], Some(fence("op-parent")))
        .await
        .unwrap();
    assert_eq!(turn.reason, TurnEndReason::AwaitingHuman);
    let mut log = rt.load_session(sid).await.unwrap();
    let tail = log.next_seq();
    for (id, text, source) in [
        ("op-steer-1", "late guidance", MessageSource::User),
        (
            "child",
            "child update",
            MessageSource::SubagentSettled {
                sender_session_id: "child".into(),
                summary: "child update".into(),
                stop_reason: "completed".into(),
            },
        ),
        ("op-steer-2", "late guidance 2", MessageSource::User),
    ] {
        enqueue_session_input(
            &mut log,
            InboxTarget::NextStep,
            QueuedInput {
                message_id: id.into(),
                source,
                content: vec![ContentBlock::Text { text: text.into() }],
            },
            1,
        )
        .unwrap();
    }
    db.append_events_for_tenant(sid, "a", &log.events()[tail as usize..])
        .await
        .unwrap();
    assert!(SupervisionPause::read(&log, "op-parent").is_some());
    drop(rt);
    let rt = boot();
    let result = rt
        .send_operation_for_tenant(
            sid,
            "a",
            "fresh independent task",
            None,
            &[],
            Some(fence("op-new")),
        )
        .await
        .unwrap();
    assert_eq!(result.reason, TurnEndReason::Completed);
    let log = rt.load_session(sid).await.unwrap();
    assert!(fold_session_inbox(&log).unwrap().next_step.is_empty());
    let messages = log
        .iter_events()
        .filter_map(|e| match &e.payload {
            Event::UserMessage { message_id, .. } => Some(message_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(messages, ["op-parent", "op-new", "child"]);
}

fn aborted_review() -> SessionLog {
    let mut log = SessionLog::new("aborted");
    for event in [
        Event::TurnStart { turn: 1 },
        Event::PluginCustom {
            plugin_id: RUNTIME.into(),
            event_type: "supervisor.review.v1".into(),
            payload: json!({"turn":1,"decision":"cancelled"}),
        },
        Event::TurnEnd {
            turn: 1,
            reason: TurnEndReason::Aborted,
        },
    ] {
        log.append(event, 1, None, vec![], "test", false).unwrap();
    }
    log
}

#[tokio::test]
async fn steering_that_finishes_admission_after_cancel_cannot_wake_the_ended_turn() {
    let db = Arc::new(InMemorySessionPersistence::new());
    let rt = HarnessRuntime::new(
        HarnessConfig::default(),
        db.clone(),
        Arc::new(Model::default()),
    )
    .into_arc();
    let sid = "aborted";
    rt.create_session_header_if_absent_for_tenant(sid, "a", None, None, None)
        .await
        .unwrap();
    db.append_events_for_tenant(sid, "a", aborted_review().events())
        .await
        .unwrap();
    let slot = rt.slot_for(sid).await;
    let _guard = crate::runtime::actor_registry::SessionSlot::try_lock_slot(&slot).unwrap();
    // This simulates the caller passing its active turn check just before
    // cancellation, then completing the durable enqueue after the last drain.
    slot.inbox.push_with_durable_key(
        InboxTarget::NextStep,
        QueuedInput {
            message_id: "op-delayed".into(),
            content: vec![],
            source: MessageSource::User,
        },
        Some("a".into()),
        None,
    );
    rt.flush_inbox_while_locked(&slot, sid, Some("a"), "a", None)
        .await
        .unwrap();
    let log = rt.load_session(sid).await.unwrap();
    assert!(fold_session_inbox(&log).unwrap().next_step.is_empty());
    assert!(log.iter_events().any(|e| matches!(&e.payload,
        Event::PluginCustom {event_type, payload, ..}
            if event_type == "supervisor.steering_discarded.v1" && payload["message"] == "op-delayed")));
}

#[test]
fn cancelled_supervisor_discards_only_unapplied_user_guidance() {
    let mut log = aborted_review();
    enqueue_session_input(
        &mut log,
        InboxTarget::NextStep,
        QueuedInput {
            message_id: "op-live".into(),
            content: vec![],
            source: MessageSource::User,
        },
        1,
    )
    .unwrap();
    SupervisionPause::discard_paused_steering(&mut log, 2).unwrap();
    assert!(fold_session_inbox(&log).unwrap().next_step.is_empty());
}
