//! Stateless standalone plugin. The guest decides transitions and delivery,
//! while the host authenticates the caller and fences each document write.
use agistack_agent_runtime_contracts::{validate_session_id, TOPIC_AGENT_CMD_SEND};
use agistack_plan_todo_contracts::{
    ApprovePlanRequest, ExecutionMode, ExecutionModeDto, PersistedPlanState, PlanDocument,
    PlanDocumentDto, PlanStatus, TodoItem, TOPIC_PLAN_APPROVED, TOPIC_PLAN_UPDATED,
};
use agistack_plugin_sdk::{CallContext, PluginError, PluginHttpRequest, PluginHttpResponse};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))]
mod adapter;
mod approval;
mod documents;
mod events;
use approval::Outbox;
use documents::{Document, PlanState};
#[cfg(test)]
mod tests;

trait Port {
    async fn request(
        &self,
        target: &str,
        topic: &str,
        payload: Value,
    ) -> Result<Value, PluginError>;
    async fn publish(&self, topic: &str, payload: Value);
    async fn legacy(&self, key: &str) -> Result<Option<Value>, PluginError>;
}

#[derive(Debug)]
struct Failure(u16, &'static str);
type Outcome<T> = Result<T, Failure>;
const INVALID: Failure = Failure(400, "invalid plan request");
const FORBIDDEN: Failure = Failure(403, "operation is not authorized");
const CONFLICT: Failure = Failure(409, "plan or session changed");
const UNAVAILABLE: Failure = Failure(503, "session document unavailable");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Actor {
    tenant_id: String,
    user_id: String,
}

struct Session<'a, P> {
    host: &'a P,
    sid: &'a str,
    actor: Actor,
}

impl<'a, P: Port> Session<'a, P> {
    fn new(host: &'a P, sid: &'a str, caller: CallContext) -> Outcome<Self> {
        let sid = validate_session_id(sid).map_err(|_| INVALID)?;
        if caller.tenant_id.trim().is_empty() || caller.user_id.trim().is_empty() {
            return Err(FORBIDDEN);
        }
        Ok(Self {
            host,
            sid,
            actor: Actor {
                tenant_id: caller.tenant_id,
                user_id: caller.user_id,
            },
        })
    }

    async fn notify(&self, owner: &str, topic: &str, data: Value) {
        if self.actor.tenant_id == owner {
            self.host.publish(topic, data).await;
        }
    }

    async fn legacy(&self, doc: &Document, todos: bool) -> Outcome<Value> {
        if !doc.can_export_legacy || self.actor.tenant_id != doc.owner {
            return Err(FORBIDDEN);
        }
        let key = format!("{}:{}", if todos { "todos" } else { "plan" }, self.sid);
        let raw = self
            .host
            .legacy(&key)
            .await
            .map_err(|_| UNAVAILABLE)?
            .ok_or(Failure(404, "legacy record not found"))?;
        if todos {
            Ok(json!(
                serde_json::from_value::<Vec<TodoItem>>(raw).map_err(|_| UNAVAILABLE)?
            ))
        } else {
            let row: PersistedPlanState = serde_json::from_value(raw).map_err(|_| UNAVAILABLE)?;
            documents::validate_plan(&row, self.sid)?;
            Ok(json!(row))
        }
    }
}

async fn handle(host: &impl Port, req: PluginHttpRequest) -> Outcome<Value> {
    let sid = req.path_params.get("id").ok_or(INVALID)?;
    let session = Session::new(host, sid, req.principal)?;
    let path = req.relative_path.trim_end_matches('/');
    let legacy = req.query.get("legacy").is_some_and(|s| s == "1");
    match req.method.as_str() {
        "GET" if path.ends_with("/todos") => {
            let doc = session.read("todos").await?;
            if legacy {
                return session.legacy(&doc, true).await;
            }
            Ok(json!(doc.todos()?))
        }
        "GET" if path.ends_with("/plan") => {
            let doc = session.read("plans").await?;
            if legacy {
                return session.legacy(&doc, false).await;
            }
            Ok(json!(session.view(&doc, &doc.plans(sid)?)))
        }
        "GET" if path.ends_with("/mode") => {
            let (_, state) = session.plan().await?;
            Ok(json!({"mode":state.data.mode}))
        }
        "PUT" if path.ends_with("/mode") => {
            let body: ExecutionModeDto = serde_json::from_slice(&req.body).map_err(|_| INVALID)?;
            let mode = ExecutionMode::parse(&body.mode).ok_or(INVALID)?;
            session.set_mode(mode).await?;
            Ok(json!({"mode":mode}))
        }
        "POST" if path.ends_with("/plan/approve") => {
            let body: ApprovePlanRequest =
                serde_json::from_slice(&req.body).map_err(|_| INVALID)?;
            Ok(json!(session.approve(body).await?))
        }
        _ => Err(Failure(404, "unknown plan route")),
    }
}

async fn route(host: &impl Port, req: PluginHttpRequest) -> PluginHttpResponse {
    let (status, body) = match handle(host, req).await {
        Ok(value) => (200, value),
        Err(Failure(status, detail)) => (status, json!({"error":detail})),
    };
    PluginHttpResponse {
        status,
        headers: [
            ("content-type".into(), "application/json".into()),
            ("cache-control".into(), "no-store".into()),
        ]
        .into(),
        body: body.to_string().into_bytes(),
    }
}

async fn event(
    host: &impl Port,
    topic: &str,
    payload: Value,
    principal: CallContext,
) -> Outcome<Value> {
    events::dispatch(host, topic, payload, principal).await
}
