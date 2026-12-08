//! Model-only adapter for a direct, workspace-scoped HTTP V2 turn.
use std::sync::{Arc, Mutex};

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, TokenUsage,
};
use agistack_core::agent::types::{AgentAction, Role, TranscriptEntry};
use agistack_core::ports::{CoreError, CoreResult, LlmPort};
use async_trait::async_trait;

use super::content_blocks_to_string;

/// Bridges Sidecar's `Arc<dyn LlmPort>` into `AgentLoopDriver`'s `SurfaceModelPort`.
pub(super) struct LlmPortSurfaceAdapter<'a> {
    llm: Arc<dyn LlmPort>,
    current: &'a (dyn Fn() -> bool + Send + Sync),
}

impl<'a> LlmPortSurfaceAdapter<'a> {
    pub(super) fn new(
        llm: Arc<dyn LlmPort>,
        current: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> Self {
        Self { llm, current }
    }
}

#[async_trait]
impl SurfaceModelPort for LlmPortSurfaceAdapter<'_> {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        if !(self.current)() {
            return Err(CoreError::Llm("scoped turn authority expired".into()));
        }
        let goal = messages
            .iter()
            .rev()
            .find(|m| m.role == DerivedRole::User)
            .map(|m| content_blocks_to_string(&m.content))
            .unwrap_or_default();

        let mut transcript = Vec::with_capacity(messages.len());
        let mut msg_round: u64 = 1;
        for msg in messages {
            let role = match msg.role {
                DerivedRole::System => Role::Thought,
                DerivedRole::User => Role::Human,
                DerivedRole::Assistant => {
                    msg_round += 1;
                    Role::Answer
                }
                DerivedRole::Tool => Role::Observation,
            };
            transcript.push(TranscriptEntry::new(
                msg_round,
                role,
                content_blocks_to_string(&msg.content),
            ));
        }
        let round = messages
            .iter()
            .filter(|m| m.role == DerivedRole::Assistant)
            .count() as u64;

        let streamed = Arc::new(Mutex::new(Vec::<CompactStreamFrame>::new()));
        let streamed_cb = Arc::clone(&streamed);
        let action = self
            .llm
            .decide_with_tools_stream(&goal, round, &transcript, &[], &move |delta| {
                if !delta.is_empty() {
                    if let Ok(mut frames) = streamed_cb.lock() {
                        frames.push(CompactStreamFrame::TextDelta {
                            text: delta.to_string(),
                        });
                    }
                }
            })
            .await?;

        if !(self.current)() {
            return Err(CoreError::Llm("scoped turn authority expired".into()));
        }
        let frames = streamed.lock().map(|g| g.clone()).unwrap_or_default();
        match action {
            AgentAction::CallTool { .. } => {
                Err(CoreError::Tool("approved workspace run required".into()))
            }
            AgentAction::Finish { answer } => {
                let stream = if frames.is_empty() && !answer.is_empty() {
                    vec![CompactStreamFrame::TextDelta {
                        text: answer.clone(),
                    }]
                } else {
                    frames
                };
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text { text: answer }],
                    tool_calls: vec![],
                    stream,
                    usage: Some(TokenUsage::default()),
                })
            }
            AgentAction::RequestHuman { request } => Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: request.prompt,
                }],
                tool_calls: vec![],
                stream: frames,
                usage: Some(TokenUsage::default()),
            }),
        }
    }
}
