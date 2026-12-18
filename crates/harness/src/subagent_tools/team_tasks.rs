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

    async fn propose(&self, tool: &str, request: &Value) -> CoreResult<Value> {
        if let Self::Mounted(handlers) = self {
            let handler = handlers.get(tool).ok_or_else(|| {
                CoreError::Tool(format!("team task provider unavailable for '{tool}'"))
            })?;
            let reply = handler
                .request(AGENT_RUNTIME_PLUGIN_ID, request.clone())
                .await
                .map_err(|e| CoreError::Tool(e.to_string()))?;
            if reply["validated"] != true {
                return Err(CoreError::Tool("task validation rejected".into()));
            }
            // Only the exact historical acknowledgement may use the old protocol.
            if reply != json!({"validated":true}) {
                return Ok(reply);
            }
        }
        agistack_subagent_team_contracts::task_command::propose(tool, request)
            .map_err(|e| CoreError::Tool(e.into()))
    }
}

use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::session::TeamTaskSnapshot;
use agistack_core::ports::ToolResult;
use agistack_subagent_team_contracts::{
    TEAM_TASK_CREATE_TOOL, TEAM_TASK_LIST_TOOL, TEAM_TASK_UPDATE_TOOL,
};
use uuid::Uuid;

fn lock_err<T>(_: T) -> CoreError {
    CoreError::Tool("team task board lock poisoned".into())
}
fn invalid() -> CoreError {
    CoreError::Tool("task reply does not match authorized operation".into())
}

impl CoordinationTools {
    pub(super) async fn execute_board(
        &self,
        tool: &str,
        input: &str,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ToolResult> {
        let args: Value = serde_json::from_str(input)
            .map_err(|e| CoreError::Tool(format!("invalid {tool} args: {e}")))?;
        let schema = agistack_subagent_team_contracts::task_definition(tool)
            .and_then(|d| d.input_schema)
            .ok_or_else(invalid)?;
        agistack_runtime::validate_json_schema(&schema, &args, "$").map_err(CoreError::Tool)?;
        let mut request =
            json!({"command_version":1,"session_id":self.session_id,"tool":tool,"arguments":args});
        let id = args["id"].as_str().filter(|s| !s.trim().is_empty());
        match tool {
            TEAM_TASK_CREATE_TOOL => {
                request["assigned_id"] = json!(id
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("task-{}", &Uuid::new_v4().to_string()[..8])))
            }
            TEAM_TASK_UPDATE_TOOL => {
                let id = id.ok_or_else(invalid)?;
                let board = self.board.lock().map_err(lock_err)?;
                let current = board
                    .task(id)
                    .ok_or_else(|| CoreError::Tool(format!("unknown team task '{id}'")))?;
                if Some(current.revision) != args["expected_revision"].as_u64() {
                    return Err(CoreError::Tool("stale expected revision".into()));
                }
                request["current"] = json!(current);
            }
            TEAM_TASK_LIST_TOOL => {
                request["board"] = json!(&*self.board.lock().map_err(lock_err)?)
            }
            _ => return Err(invalid()),
        }
        let reply = self.team_tasks.propose(tool, &request).await?;
        if cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Err(CoreError::Cancelled(format!(
                "TOOL_CANCELLED: '{tool}' cancelled before board commit"
            )));
        }
        if tool == TEAM_TASK_LIST_TOOL {
            let view = &reply["view"];
            if !view["tasks"].is_array()
                || !view["write_scope_warnings"].is_array()
                || reply.get("mutation").is_some()
            {
                return Err(invalid());
            }
            return Ok(ToolResult::text(view.to_string()));
        }
        let next: TeamTaskSnapshot =
            serde_json::from_value(reply["mutation"].clone()).map_err(|_| invalid())?;
        let prior = args["expected_revision"].as_u64();
        let row = json!(next);
        let current = &request["current"];
        let target = id.unwrap_or_else(|| request["assigned_id"].as_str().unwrap_or_default());
        if next.id != target
            || next.revision != prior.unwrap_or(0).checked_add(1).ok_or_else(invalid)?
        {
            return Err(invalid());
        }
        // Check both explicit arguments and fields the caller did not grant
        // permission to change, without trusting the guest's validation bit.
        for key in [
            "subject",
            "description",
            "owner_id",
            "owner_name",
            "write_scopes",
            "blocked_by",
            "status",
        ] {
            let expected = args
                .get(key)
                .or_else(|| current.get(key))
                .cloned()
                .unwrap_or_else(|| match key {
                    "status" => json!("pending"),
                    "description" => json!(""),
                    "write_scopes" | "blocked_by" => json!([]),
                    _ => Value::Null,
                });
            if row[key] != expected {
                return Err(invalid());
            }
        }
        // Commit the CAS and queue its event in one critical section. A
        // concurrent update cannot publish the next revision ahead of this one.
        let mut board = self.board.lock().map_err(lock_err)?;
        let mut pending = self.pending_task_updates.lock().map_err(lock_err)?;
        board.compare_and_set(prior, next.clone())?;
        pending.push(next);
        Ok(ToolResult::text(row.to_string()))
    }
}

#[cfg(test)]
mod tests;
