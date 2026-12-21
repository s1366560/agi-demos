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
        assert_eq!(
            texts.iter().filter(|t| t.contains("late guidance")).count(),
            1
        );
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
