use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, StopReason, TokenUsage,
    ToolCallSpec,
};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_harness::{AuditEntry, AuditPersistencePort};
use agistack_storage_sqlite::{SqliteStateStore, StoredAuditRow};
use async_trait::async_trait;
use serde_json::{json, Value};

pub struct SqliteAuditBridge(pub SqliteStateStore);

impl AuditPersistencePort for SqliteAuditBridge {
    fn save_audit_entry(&self, entry: &AuditEntry) -> CoreResult<()> {
        self.0.insert_audit_event(&StoredAuditRow {
            id: entry.id.clone(),
            kind: entry.kind.clone(),
            session_id: entry.session_id.clone(),
            agent_id: entry.agent_id.clone(),
            tool_name: entry.tool_name.clone(),
            verdict: entry.verdict.clone(),
            rationale: entry.rationale.clone(),
            latency_ms: entry.latency_ms,
            payload_json: entry.payload.to_string(),
            created_at_ms: entry.created_at_ms,
        })
    }

    fn load_audit_entries(&self, limit: usize) -> CoreResult<Vec<AuditEntry>> {
        let rows = self.0.load_audit_events(None, None, limit)?;
        Ok(rows
            .into_iter()
            .map(|r| AuditEntry {
                id: r.id,
                kind: r.kind,
                session_id: r.session_id,
                agent_id: r.agent_id,
                tool_name: r.tool_name,
                verdict: r.verdict,
                rationale: r.rationale,
                latency_ms: r.latency_ms,
                payload: serde_json::from_str(&r.payload_json).unwrap_or_else(|_| json!({})),
                created_at_ms: r.created_at_ms,
            })
            .collect())
    }
}

pub struct AcpTestModel {
    step: AtomicUsize,
}

impl AcpTestModel {
    pub fn new() -> Self {
        Self {
            step: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl SurfaceModelPort for AcpTestModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let last_user_text = last_text(messages);
        if last_user_text.contains("SLOW_CANCEL_TEST") {
            tokio::time::sleep(Duration::from_secs(5)).await;
            return Ok(text_reply("should-have-cancelled"));
        }
        let n = self.step.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "acp-call-1".into(),
                    name: "read".into(),
                    raw_arguments: json!({ "path": "notes.txt" }).to_string(),
                }],
                stream: vec![CompactStreamFrame::TextDelta {
                    text: "Reading notes...".into(),
                }],
                usage: None,
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            })
        } else {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "ACP complete: read notes successfully.".into(),
                }],
                tool_calls: vec![],
                stream: vec![CompactStreamFrame::TextDelta {
                    text: "ACP complete: read notes successfully.".into(),
                }],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    async fn stream_step(
        &self,
        req: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        if last_text(req.messages).contains("SLOW_CANCEL_TEST") {
            for _ in 0..100 {
                if cancel.is_some_and(LoopCancellation::is_cancelled) {
                    return Err(CoreError::Llm("cancelled by ACP client".into()));
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
        let out = self.generate_step(req.header, req.messages).await?;
        for frame in &out.stream {
            on_frame(frame.clone());
        }
        Ok(out)
    }
}

pub struct DistillScriptedModel;

#[async_trait]
impl SurfaceModelPort for DistillScriptedModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let joined = join_text(messages);
        Ok(text_reply(&format!(
            "Recorded user statement ({} chars).",
            joined.len()
        )))
    }

    async fn stream_step(
        &self,
        req: &ModelStepRequest<'_>,
        _on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        _cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        if !req.tools.iter().any(|t| t.name == "skip_distillation") {
            return self.generate_step(req.header, req.messages).await;
        }
        let body = join_text(req.messages);
        if body.contains("NO_FACTS_HERE") {
            return Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "distill-skip-1".into(),
                    name: "skip_distillation".into(),
                    raw_arguments: json!({
                        "rationale": "Small talk only; no durable engineering facts present."
                    })
                    .to_string(),
                }],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            });
        }
        Ok(ModelStepOutput {
            content: vec![],
            tool_calls: vec![
                ToolCallSpec {
                    call_id: "distill-mem-1".into(),
                    name: "memory_save".into(),
                    raw_arguments: json!({
                        "title": "PostgreSQL Composite Key",
                        "content": "Cloud PG store uses composite (tenant_id, project_id, session_id) primary keys.",
                        "tags": ["postgres", "schema"]
                    })
                    .to_string(),
                },
                ToolCallSpec {
                    call_id: "distill-graph-1".into(),
                    name: "graph_upsert".into(),
                    raw_arguments: json!({
                        "source": "PgStore",
                        "source_type": "Adapter",
                        "relation": "ENFORCES",
                        "target": "CompositeTenantPK",
                        "target_type": "Invariant",
                        "fact": "Every session row is scoped by tenant_id, project_id, session_id."
                    })
                    .to_string(),
                },
            ],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        })
    }
}

pub struct DynamicPingHost;

#[async_trait]
impl ToolHost for DynamicPingHost {
    fn list_tools(&self) -> Vec<String> {
        vec!["ext_ping".into()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == "ext_ping").then(|| {
            ToolDefinition::new(
                "ext_ping",
                "Dynamic extension ping tool",
                json!({
                    "type": "object",
                    "properties": { "msg": { "type": "string" } }
                }),
            )
        })
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        let args: Value = serde_json::from_str(input_json).unwrap_or_else(|_| json!({}));
        if tool == "ext_ping" {
            let msg = args.get("msg").and_then(Value::as_str).unwrap_or("ok");
            return Ok(format!("pong:{msg}"));
        }
        Err(CoreError::Tool(format!("unknown tool: {tool}")))
    }
}

pub struct DynamicToolCallerModel(pub AtomicUsize);

#[async_trait]
impl SurfaceModelPort for DynamicToolCallerModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "dyn-1".into(),
                    name: "ext_ping".into(),
                    raw_arguments: json!({ "msg": "hot-mounted" }).to_string(),
                }],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            })
        } else {
            Ok(text_reply(&format!(
                "Observed tool output: {}",
                last_text(messages)
            )))
        }
    }
}

pub struct RouterScriptedModel;

#[async_trait]
impl SurfaceModelPort for RouterScriptedModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        _messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        Ok(ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "route-1".into(),
                name: "route_request".into(),
                raw_arguments: json!({
                    "target_id": "fast-target",
                    "rationale": "Selected fast-target for cached summary turn."
                })
                .to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        })
    }
}

pub struct UsageReportingModel;

#[async_trait]
impl SurfaceModelPort for UsageReportingModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        _messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "cached-reply".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: Some(TokenUsage {
                prompt_tokens: 1000,
                completion_tokens: 200,
                cached_tokens: 750,
                cache_write_tokens: 100,
            }),
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

pub struct SupervisorVerdictModel;

#[async_trait]
impl SurfaceModelPort for SupervisorVerdictModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        _messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        Ok(ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "sup-1".into(),
                name: "submit_supervisor_verdict".into(),
                raw_arguments: json!({
                    "health": "healthy",
                    "next": "continue",
                    "rationale": "Agent is making steady progress across steps."
                })
                .to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        })
    }
}

fn text_reply(text: &str) -> ModelStepOutput {
    ModelStepOutput {
        content: vec![ContentBlock::Text {
            text: text.to_string(),
        }],
        tool_calls: vec![],
        stream: vec![],
        usage: None,
        stop_reason: Some(StopReason::EndTurn),
        resolved_route: None,
    }
}

fn last_text(messages: &[DerivedModelMessage]) -> String {
    messages
        .iter()
        .rev()
        .find_map(|m| {
            m.content.iter().find_map(|b| match b {
                ContentBlock::Text { text } => Some(text.clone()),
                _ => None,
            })
        })
        .unwrap_or_default()
}

fn join_text(messages: &[DerivedModelMessage]) -> String {
    messages
        .iter()
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}
