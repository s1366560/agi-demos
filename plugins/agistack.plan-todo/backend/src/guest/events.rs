use super::*;
use crate::{catalog, TodoStatus, SUBMIT_PLAN_TOOL, TODO_READ_TOOL, TODO_WRITE_TOOL};
use agistack_agent_runtime_contracts::{
    TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG, TOPIC_TOOLS_INVOKE_PREFIX, TOPIC_TOOLS_PIPELINE,
};
use agistack_plan_todo_contracts::{TOPIC_PLAN_GET, TOPIC_PLAN_MODE_GET, TOPIC_PLAN_MODE_SET};

fn append(payload: &mut Value, key: &str, item: Value) -> Outcome<()> {
    let array = payload
        .as_object_mut()
        .ok_or(INVALID)?
        .entry(key)
        .or_insert_with(|| json!([]));
    array.as_array_mut().ok_or(INVALID)?.push(item);
    Ok(())
}

fn tools(mut payload: Value) -> Outcome<Value> {
    for name in [SUBMIT_PLAN_TOOL, TODO_WRITE_TOOL, TODO_READ_TOOL] {
        let (description, schema) = catalog::definition(name).ok_or(INVALID)?;
        append(
            &mut payload,
            "tools",
            json!({
                "plugin_id":"agistack.plan-todo","name":name,"description":description,
                "input_schema":schema,"read_only":name==TODO_READ_TOOL,
                "mutating":false,"elevated":false,
            }),
        )?;
    }
    // Preserve user data inside the SDK envelope. A payload key named
    // short_circuit must never be interpreted as an interceptor decision.
    Ok(json!({"payload":payload}))
}

fn pipeline(mode: ExecutionMode, mut payload: Value) -> Outcome<Value> {
    let name = payload["tool"].as_str().ok_or(INVALID)?;
    if !catalog::blocks_tool(
        mode,
        name,
        payload["mutating"].as_bool().unwrap_or(true),
        payload["elevated"].as_bool().unwrap_or(true),
    ) {
        return Ok(Value::Null);
    }
    let reason = format!(
        "PLAN_MODE_ACTIVE: tool '{name}' is blocked in Plan Mode. Call `submit_plan` for approval first."
    );
    let code = "PLAN_MODE_ACTIVE";
    payload["decision"] = json!({"kind":"deny","code":code,"reason":reason});
    payload["denied_code"] = json!(code);
    payload["denied_reason"] = json!(reason);
    Ok(json!({"short_circuit":true,"result":payload}))
}

pub(super) async fn dispatch(
    host: &impl Port,
    topic: &str,
    mut payload: Value,
    principal: CallContext,
) -> Outcome<Value> {
    if topic == TOPIC_TOOLS_CATALOG {
        return tools(payload);
    }
    if topic == TOPIC_PROMPT_ASSEMBLE && payload["phase"] != "runtime_reminder" {
        return Ok(Value::Null);
    }
    let sid = payload["session_id"].as_str().ok_or(INVALID)?;
    let session = Session::new(host, sid, principal)?;
    match topic {
        TOPIC_PLAN_MODE_GET => {
            Ok(json!({"session_id":sid,"mode":session.plan().await?.1.data.mode}))
        }
        TOPIC_PLAN_MODE_SET => {
            session
                .set_mode(
                    payload["mode"]
                        .as_str()
                        .and_then(ExecutionMode::parse)
                        .ok_or(INVALID)?,
                )
                .await
        }
        TOPIC_PLAN_GET => {
            let (doc, state) = session.plan().await?;
            Ok(json!({"session_id":sid,"plan":session.view(&doc,&state)}))
        }
        TOPIC_TOOLS_PIPELINE => pipeline(session.plan().await?.1.data.mode, payload),
        TOPIC_PROMPT_ASSEMBLE => {
            if session.plan().await?.1.data.mode != ExecutionMode::Plan {
                return Ok(Value::Null);
            }
            let reminder = "Execution Mode: PLAN MODE (read-only). Analyze the codebase and call `submit_plan` when ready for user approval.";
            append(&mut payload, "sections", json!(reminder))?;
            Ok(json!({"payload":payload}))
        }
        _ => {
            let args = &payload["arguments"];
            let output = match topic.strip_prefix(TOPIC_TOOLS_INVOKE_PREFIX) {
                Some(SUBMIT_PLAN_TOOL) => session.submit(args).await?,
                Some(TODO_READ_TOOL) => json!({"items":session.read("todos").await?.todos()?}),
                Some(TODO_WRITE_TOOL) => session.write_todos(args).await?,
                _ => return Err(INVALID),
            };
            Ok(json!({"output":output.to_string()}))
        }
    }
}

impl<P: Port> Session<'_, P> {
    async fn submit(&self, args: &Value) -> Outcome<Value> {
        let field = |key: &str| {
            args[key]
                .as_str()
                .filter(|x| !x.trim().is_empty())
                .map(str::to_owned)
                .ok_or(INVALID)
        };
        let title = field("title")?;
        // Keep the heading on one line in the review card and the resume
        // message. Preserve intentional spacing within each line and the body.
        let title = title
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let content_markdown = field("content_markdown")?;
        let (doc, mut state) = self.plan().await?;
        state.archive_decision(&doc)?;
        let version = state
            .data
            .plan
            .as_ref()
            .map_or(0, |p| p.version)
            .checked_add(1)
            .ok_or(CONFLICT)?;
        state.data.mode = ExecutionMode::Plan;
        state.data.plan = Some(PlanDocument {
            session_id: self.sid.into(),
            version,
            title,
            content_markdown,
            status: PlanStatus::PendingApproval,
            updated_at_ms: doc.now_ms,
        });
        self.save_plan(&doc, &mut state, Some(true)).await?;
        self.notify(
            &doc.owner,
            TOPIC_PLAN_UPDATED,
            json!({"session_id":self.sid,"plan":state.data.plan}),
        )
        .await;
        Ok(json!(state.data.plan))
    }

    async fn write_todos(&self, args: &Value) -> Outcome<Value> {
        let items: Vec<TodoItem> =
            serde_json::from_value(args["items"].clone()).map_err(|_| INVALID)?;
        if items
            .iter()
            .any(|i| i.id.trim().is_empty() || i.content.trim().is_empty())
        {
            return Err(INVALID);
        }
        let doc = self.read("todos").await?;
        doc.todos()?;
        self.cas(&doc, "todos", json!(items), None).await?;
        let completed = items
            .iter()
            .filter(|i| i.status == TodoStatus::Completed)
            .count();
        Ok(json!({"items":items,"total":items.len(),"completed":completed}))
    }
}
