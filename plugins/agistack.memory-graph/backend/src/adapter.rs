//! Native storage and permission checks for the package's portable decisions.
use agistack_core::{
    model::Memory,
    ports::{EmbeddingPort, MemoryRepository, VectorIndexPort},
};
use agistack_memory_graph_contracts::{CreateMemoryRequest, DistillPlan};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use agistack_tools_builtin::memory_tools;
use serde_json::{json, Value};
use std::sync::Arc;

fn invalid() -> RuntimeError {
    RuntimeError::Other("invalid memory policy result".into())
}

async fn ask(
    api: &ScopedHostApi,
    caller: &PrincipalContext,
    op: &str,
    input: Value,
) -> RuntimeResult<Value> {
    if api.has_stream_policy() {
        api.stream_policy(caller, op, input).await
    } else {
        crate::policy::dispatch(op, input).ok_or_else(invalid)
    }
}

pub(crate) async fn distill(
    api: &ScopedHostApi,
    caller: &PrincipalContext,
) -> RuntimeResult<DistillPlan> {
    let value = ask(api, caller, "memory.distill", json!({})).await?;
    let plan: DistillPlan = serde_json::from_value(value).map_err(|_| invalid())?;
    if !plan.valid() {
        return Err(invalid());
    }
    Ok(plan)
}

pub(crate) async fn limit(
    api: &ScopedHostApi,
    caller: &PrincipalContext,
    limit: Option<usize>,
) -> RuntimeResult<usize> {
    let value = ask(api, caller, "memory.list", json!({"limit":limit})).await?;
    value["limit"]
        .as_u64()
        .filter(|n| (1..=500).contains(n))
        .map(|n| n as usize)
        .ok_or_else(invalid)
}

pub(crate) struct Writer {
    pub project: String,
    pub repo: Arc<dyn MemoryRepository>,
    pub vectors: Option<Arc<dyn VectorIndexPort>>,
    pub embedder: Option<Arc<dyn EmbeddingPort>>,
}

impl Writer {
    pub async fn save(
        &self,
        api: &ScopedHostApi,
        caller: &PrincipalContext,
        input: Value,
        tool: bool,
    ) -> RuntimeResult<Value> {
        let value = ask(api, caller, "memory.prepare", input).await?;
        let body: CreateMemoryRequest =
            serde_json::from_value(value.clone()).map_err(|_| invalid())?;
        if body.title.trim().is_empty()
            || body.content.trim().is_empty()
            || !body.project_id.is_empty()
        {
            return Err(invalid());
        }
        let fields = value["index_fields"]
            .as_array()
            .filter(|v| v.len() <= 2)
            .ok_or_else(invalid)?;
        let pieces = fields
            .iter()
            .map(|field| match field.as_str() {
                Some("title") => Ok(body.title.as_str()),
                Some("content") => Ok(body.content.as_str()),
                _ => Err(invalid()),
            })
            .collect::<RuntimeResult<Vec<_>>>()?;
        let text = (!pieces.is_empty()).then(|| pieces.join("\n"));
        let memory = Memory {
            id: format!("mem-{}", uuid::Uuid::new_v4()),
            project_id: self.project.clone(),
            title: body.title,
            content: body.content,
            author_id: if tool {
                "agent".into()
            } else {
                caller.user_id.clone()
            },
            content_type: "text".into(),
            tags: body.tags,
            entities: Vec::new(),
            version: 1,
            status: "active".into(),
            created_at_ms: chrono::Utc::now().timestamp_millis(),
            embedding: None,
        };
        let tenant = &caller.tenant_id;
        let capability = if tool {
            "event:handle:tools.invoke.memory_save"
        } else {
            "route:register:/memories"
        };
        let authorized = || {
            api.require_capability(tenant, capability).is_ok()
                && (!api.has_stream_policy()
                    || api
                        .require_capability(tenant, "event:request:host.service.memory-graph")
                        .is_ok())
                && (tool
                    || api
                        .check_principal_permission(caller, "agistack.memory-graph:write")
                        .is_ok())
        };
        let (saved, status) = memory_tools::save_prepared(
            memory,
            &self.repo,
            self.vectors.as_ref(),
            self.embedder.as_ref(),
            text.as_deref(),
            authorized,
        )
        .await
        .map_err(|_| RuntimeError::Other("memory write failed".into()))?;
        let mut result = if tool {
            json!({"id":saved.id,"project_id":saved.project_id,"title":saved.title})
        } else {
            json!(saved)
        };
        result["index_status"] = json!(status);
        result["indexed_vector"] = json!(status == "indexed");
        Ok(result)
    }
}
