//! Scripted model and manifest declarations for the plugin integration scenarios.
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, StopReason,
};
use agistack_core::ports::CoreResult;
use agistack_runtime::{PluginRouteSpec, RouteAuthMode};
use async_trait::async_trait;
use std::collections::VecDeque;
use std::sync::Mutex;

pub(super) fn route(
    method: &str,
    path: &str,
    auth: RouteAuthMode,
    permission: Option<String>,
    description: &str,
) -> PluginRouteSpec {
    PluginRouteSpec {
        response_mode: Default::default(),
        method: method.into(),
        path: path.into(),
        auth,
        permission,
        description: description.into(),
        request_schema: None,
        response_schema: None,
    }
}

pub(super) struct ScriptedModel(Mutex<VecDeque<ModelStepOutput>>);

impl ScriptedModel {
    pub(super) fn new(steps: Vec<ModelStepOutput>) -> Self {
        Self(Mutex::new(VecDeque::from(steps)))
    }
}

#[async_trait]
impl SurfaceModelPort for ScriptedModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        if let Some(step) = self.0.lock().unwrap().pop_front() {
            return Ok(step);
        }
        let last_tool = messages
            .iter()
            .rev()
            .find(|m| m.role == DerivedRole::Tool)
            .map(|m| {
                m.content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_else(|| "none".into());
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: format!("tool_result:{last_tool}"),
            }],
            tool_calls: vec![],
            stream: vec![CompactStreamFrame::TextDelta {
                text: format!("tool_result:{last_tool}"),
            }],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}
