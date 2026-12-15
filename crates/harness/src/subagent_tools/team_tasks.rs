//! Keep the CAS board in the session. Bind its command provider anew at each step.
use std::collections::BTreeMap;
use std::sync::Arc;

use super::CoordinationTools;
use agistack_agent_runtime_contracts::{tool_invoke_topic, AGENT_RUNTIME_PLUGIN_ID};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_runtime::{event_bus::BoundRequest, HostEventBus, PrincipalContext};
use agistack_subagent_team_contracts::TEAM_TASK_TOOLS;
use serde_json::{json, Value};

#[derive(Clone)]
pub(super) enum TeamTasks {
    Offline,
    Mounted(BTreeMap<&'static str, BoundRequest>),
}

impl CoordinationTools {
    pub(crate) fn for_step(
        self: &Arc<Self>,
        bus: Option<&HostEventBus>,
        principal: &PrincipalContext,
    ) -> Arc<dyn ToolHost> {
        let Some(bus) = bus else { return self.clone() };
        let handlers = TEAM_TASK_TOOLS
            .into_iter()
            .filter_map(|tool| {
                Some((
                    tool,
                    bus.bind_exact_request(&tool_invoke_topic(tool), principal)?,
                ))
            })
            .collect();
        Arc::new(Self {
            team_tasks: TeamTasks::Mounted(handlers),
            ..self.as_ref().clone()
        })
    }
}

impl TeamTasks {
    pub(super) fn available(&self, tool: &str) -> bool {
        match self {
            Self::Offline => TEAM_TASK_TOOLS.contains(&tool),
            Self::Mounted(handlers) => handlers.get(tool).is_some_and(BoundRequest::is_current),
        }
    }

    pub(super) async fn validate(&self, sid: &str, tool: &str, input: &str) -> CoreResult<()> {
        let Self::Mounted(handlers) = self else {
            return Ok(());
        };
        let unavailable =
            || CoreError::Tool(format!("team task provider unavailable for '{tool}'"));
        let handler = handlers.get(tool).ok_or_else(unavailable)?;
        let arguments: Value = serde_json::from_str(input)
            .map_err(|e| CoreError::Tool(format!("invalid {tool} args: {e}")))?;
        let result = handler
            .request(
                AGENT_RUNTIME_PLUGIN_ID,
                json!({"session_id":sid,"tool":tool,"arguments":arguments}),
            )
            .await
            .map_err(|e| CoreError::Tool(e.to_string()))?;
        if result["validated"] != true {
            return Err(unavailable());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
