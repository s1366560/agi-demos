//! Portable reducer used by the team guest and by offline/legacy sessions.
//! The caller supplies a snapshot and opaque ID. No event is committed here.
use super::{TEAM_TASK_CREATE_TOOL, TEAM_TASK_LIST_TOOL, TEAM_TASK_UPDATE_TOOL};
use agistack_core::agent::{
    session::{TeamTaskSnapshot, TeamTaskStatus},
    team_task_board::TeamTaskBoard,
};
use serde_json::{json, Value};

pub fn propose(tool: &str, request: &Value) -> Result<Value, &'static str> {
    let args = &request["arguments"];
    let fields = args.as_object().ok_or("missing arguments")?;
    let field = |name: &str| args[name].as_str().ok_or("missing task field");
    let strings = |name: &str| {
        serde_json::from_value::<Vec<String>>(args[name].clone()).map_err(|_| "invalid task list")
    };
    let mutation = match tool {
        TEAM_TASK_CREATE_TOOL => TeamTaskSnapshot {
            id: request["assigned_id"]
                .as_str()
                .ok_or("missing task identity")?
                .into(),
            revision: 1,
            subject: field("subject")?.into(),
            description: args["description"].as_str().unwrap_or_default().into(),
            status: TeamTaskStatus::Pending,
            owner_id: None,
            owner_name: None,
            blocked_by: if fields.contains_key("blocked_by") {
                strings("blocked_by")?
            } else {
                vec![]
            },
            write_scopes: if fields.contains_key("write_scopes") {
                strings("write_scopes")?
            } else {
                vec![]
            },
        },
        TEAM_TASK_UPDATE_TOOL => {
            let mut next: TeamTaskSnapshot = serde_json::from_value(request["current"].clone())
                .map_err(|_| "unknown team task")?;
            if field("id")? != next.id || args["expected_revision"].as_u64() != Some(next.revision)
            {
                return Err("stale expected revision");
            }
            next.revision = next.revision.checked_add(1).ok_or("revision overflow")?;
            next.status = serde_json::from_value(args["status"].clone())
                .map_err(|_| "invalid task status")?;
            if fields.contains_key("owner_id") {
                next.owner_id = Some(field("owner_id")?.into());
            }
            if fields.contains_key("owner_name") {
                next.owner_name = Some(field("owner_name")?.into());
            }
            if fields.contains_key("description") {
                next.description = field("description")?.into();
            }
            if fields.contains_key("blocked_by") {
                next.blocked_by = strings("blocked_by")?;
            }
            if fields.contains_key("write_scopes") {
                next.write_scopes = strings("write_scopes")?;
            }
            next
        }
        TEAM_TASK_LIST_TOOL => {
            let board: TeamTaskBoard = serde_json::from_value(request["board"].clone())
                .map_err(|_| "invalid task board")?;
            let tasks = board
                .visible()
                .map(|task| {
                    let mut row = json!(task);
                    row["ready"] = json!(board.is_ready(&task.id));
                    row["owner_id"] = json!(task.owner_id);
                    row["owner_name"] = json!(task.owner_name);
                    row
                })
                .collect::<Vec<_>>();
            return Ok(
                json!({"validated":true,"view":{"tasks":tasks,"write_scope_warnings":board.write_scope_warnings()}}),
            );
        }
        _ => return Err("unknown team task"),
    };
    Ok(json!({"validated":true,"mutation":mutation}))
}
