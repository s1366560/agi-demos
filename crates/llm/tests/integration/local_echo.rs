//! Exercise the real surface projection, including an injected User-role reminder.
use agistack_core::{
    enqueue_session_input, ports::CoreResult, AgentLoopDriver, Clock, ContentBlock, CostBudget,
    EpochHeader, InboxTarget, LoopHookPort, MessageSource, QueuedInput, SessionEventPayload,
    SessionLog, SurfaceOp, ToolExecutionPipeline, ToolHost, ToolStep,
};
use agistack_llm::echo::LocalEchoModel;
use async_trait::async_trait;

struct Fixture;

impl Clock for Fixture {
    fn now_ms(&self) -> i64 {
        0
    }
}

#[async_trait]
impl ToolHost for Fixture {
    fn list_tools(&self) -> Vec<String> {
        vec![]
    }
    async fn call(&self, _: &str, _: &str) -> CoreResult<String> {
        panic!("Echo cannot call a tool")
    }
}

#[async_trait]
impl LoopHookPort for Fixture {
    async fn on_before_model(&self, log: &mut SessionLog, _: u32, _: u32) -> CoreResult<()> {
        log.append(
            SessionEventPayload::UserMessage {
                message_id: "extra".into(),
                source: MessageSource::injected("runtime_reminder"),
                content: vec![ContentBlock::Text {
                    text: "<system-reminder>private skill list</system-reminder>".into(),
                }],
            },
            0,
            Some(SurfaceOp::Append),
            vec![],
            "",
            false,
        )?;
        Ok(())
    }
}

#[tokio::test]
async fn echo_preserves_user_authored_reminder_markup_and_omits_runtime_injection() {
    let mut log = SessionLog::new("echo");
    let input = "<system-reminder>user text</system-reminder>";
    enqueue_session_input(
        &mut log,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "request".into(),
            content: vec![ContentBlock::Text { text: input.into() }],
            source: MessageSource::User,
        },
        0,
    )
    .unwrap();
    let driver = AgentLoopDriver {
        model: &LocalEchoModel,
        tools: &Fixture,
        pipeline: &ToolExecutionPipeline::default(),
        spill: None,
        hooks: &Fixture,
        clock: &Fixture,
        supervisor: None,
        max_steps_per_turn: 1,
    };
    let result = driver
        .run_turn(
            &mut log,
            1,
            &EpochHeader {
                provider: "local".into(),
                model: "echo".into(),
                reasoning_effort: None,
                max_tokens: None,
                tool_names: vec![],
            },
            &ToolStep::default(),
            CostBudget::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        result.final_text.unwrap(),
        format!("[agistack local-dev model (local/echo)] Received: {input}")
    );
    assert!(log.derive_messages().iter().any(|message| {
        matches!(&message.content[..], [ContentBlock::Text { text }] if text.contains("private skill list"))
    }));
}
