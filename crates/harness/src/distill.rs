//! Agent-First Session Memory & Knowledge Graph Distillation + Telemetry Aggregation.
//!
//! Strictly obeys the Agent-First invariant: subjective extraction of what facts
//! or relationships merit long-term storage is NEVER performed by regex or
//! keyword heuristics — it is delegated to the active model via structured tool
//! calls (`memory_save`, `graph_upsert`, `skip_distillation`) with full audit logging.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use agistack_core::agent::loop_driver::ModelStepRequest;
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, SessionEventPayload,
};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_memory_graph_contracts::DistillPlan;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audit_log::AuditRecordInput;
use crate::session_actor::HarnessRuntime;
use crate::session_ops::normalize_tenant_id;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DistillOutcome {
    pub session_id: String,
    pub memories_saved: usize,
    #[serde(default)]
    pub index_failures: usize,
    pub graph_edges_upserted: usize,
    pub skipped: bool,
    pub rationale: String,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetrySummary {
    pub total_sessions: usize,
    pub total_turns: u32,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub kv_cache_hit_rate: f64,
    pub audit_events_count: usize,
    pub dynamic_providers: Vec<String>,
}

fn skip_distillation_tool(description: &str) -> ToolDefinition {
    ToolDefinition::new(
        "skip_distillation",
        description,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["rationale"],
            "properties": {
                "rationale": { "type": "string", "minLength": 1 }
            }
        }),
    )
}

impl HarnessRuntime {
    /// Invoke the active model with structured `memory_save`, `graph_upsert`, and
    /// `skip_distillation` tools to distill durable facts from `session_id` into
    /// project memory & knowledge graph, recording an Agent-First audit entry.
    pub async fn distill_session_memory(&self, session_id: &str) -> CoreResult<DistillOutcome> {
        self.distill_session_memory_inner(session_id, None, DistillPlan::default())
            .await
    }

    /// Tenant-fenced variant of [`Self::distill_session_memory`] rejecting concurrent
    /// deletion or cross-tenant reclaim before loading the transcript and before
    /// persisting distilled memories, graph edges, or audit entries.
    pub async fn distill_session_memory_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<DistillOutcome> {
        self.distill_session_memory_with_plan(session_id, expected_tenant, DistillPlan::default())
            .await
    }

    pub async fn distill_session_memory_with_plan(
        &self,
        session_id: &str,
        expected_tenant: &str,
        plan: DistillPlan,
    ) -> CoreResult<DistillOutcome> {
        if !plan.valid() {
            return Err(CoreError::Tool("invalid memory distillation policy".into()));
        }
        self.distill_session_memory_inner(session_id, Some(expected_tenant), plan)
            .await
    }

    async fn distill_session_memory_inner(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        plan: DistillPlan,
    ) -> CoreResult<DistillOutcome> {
        let started = Instant::now();

        // Snapshot phase: hold the per-session turn slot ONLY while verifying
        // ownership and reading the transcript so slow LLM calls never block
        // turns or deletes.
        let (session_tenant, lines, source_slot, created_at) = {
            let (slot, _turn_guard) = self.acquire_live_slot(session_id).await;
            let (session_tenant, created_at) = match expected_tenant {
                Some(exp) => {
                    let hdr = match self.verify_session_tenant(session_id, exp).await {
                        Ok(h) => h,
                        Err(e) => {
                            if self.persistence.read_header(session_id).await?.is_none() {
                                self.evict_slot_if_current(session_id, &slot).await;
                            }
                            return Err(e);
                        }
                    };
                    (normalize_tenant_id(exp), hdr.created_at_ms)
                }
                None => {
                    let Some(hdr) = self.persistence.read_header(session_id).await? else {
                        self.evict_slot_if_current(session_id, &slot).await;
                        return Err(CoreError::Storage(format!(
                            "session '{session_id}' was deleted"
                        )));
                    };
                    (normalize_tenant_id(&hdr.tenant_id), hdr.created_at_ms)
                }
            };
            let log = self.load_session(session_id).await?;

            let mut lines = Vec::new();
            for ev in log.iter_events() {
                match &ev.payload {
                    SessionEventPayload::UserMessage { content, .. } => {
                        let txt = flatten_text(content);
                        if !txt.is_empty() {
                            lines.push(format!("[User #{}] {txt}", ev.seq));
                        }
                    }
                    SessionEventPayload::AssistantMessage { content, .. } => {
                        let txt = flatten_text(content);
                        if !txt.is_empty() {
                            lines.push(format!("[Assistant #{}] {txt}", ev.seq));
                        }
                    }
                    _ => {}
                }
            }
            if lines.len() > plan.message_window {
                let start = lines.len() - plan.message_window;
                lines = lines.split_off(start);
            }
            if lines.is_empty() {
                let outcome = DistillOutcome {
                    session_id: session_id.to_string(),
                    memories_saved: 0,
                    index_failures: 0,
                    graph_edges_upserted: 0,
                    skipped: true,
                    rationale: "Session transcript has no user/assistant messages to distill."
                        .into(),
                    latency_ms: started.elapsed().as_millis() as u64,
                };
                self.audit.record(AuditRecordInput {
                    kind: "memory_distill".into(),
                    session_id: Some(session_id.to_string()),
                    agent_id: "memory-distiller".into(),
                    tool_name: "skip_distillation".into(),
                    verdict: "skipped_empty".into(),
                    rationale: outcome.rationale.clone(),
                    latency_ms: outcome.latency_ms,
                    payload: json!({ "memories_saved": 0, "graph_edges_upserted": 0 }),
                });
                return Ok(outcome);
            }
            (session_tenant, lines, slot, created_at)
        };

        // Gather real `memory_save` and `graph_upsert` definitions from mounted providers
        // and active EventBus plugins strictly under the pinned `session_tenant`.
        let mut providers = self.all_tool_providers();
        if let Some(bus) = &self.event_bus {
            // Discovery and invocation must share the exact session principal.
            // The memory provider authorizes the originating session again.
            let distill_principal =
                crate::event_bridge::session_tool_principal(&session_tenant, session_id);
            let eb_host = crate::event_bridge::EventBusToolHost::discover(
                session_id,
                bus.clone(),
                distill_principal,
            )
            .await;
            providers.push(Arc::new(eb_host));
        }
        let mut tools = Vec::new();
        let mut mem_provider: Option<Arc<dyn ToolHost>> = None;
        let mut graph_provider: Option<Arc<dyn ToolHost>> = None;

        for p in &providers {
            if mem_provider.is_none() {
                if let Some(def) = p.tool_definition("memory_save") {
                    tools.push(def);
                    mem_provider = Some(Arc::clone(p));
                }
            }
            if graph_provider.is_none() {
                if let Some(def) = p.tool_definition("graph_upsert") {
                    tools.push(def);
                    graph_provider = Some(Arc::clone(p));
                }
            }
        }
        tools.push(skip_distillation_tool(&plan.skip_description));

        let selected = self.turn_model()?;
        let (provider, model_name, model) = (selected.provider, selected.name, selected.port);
        let header = EpochHeader {
            provider,
            model: model_name,
            reasoning_effort: None,
            max_tokens: Some(plan.max_tokens),
            tool_names: tools.iter().map(|t| t.name.clone()).collect(),
        };

        let messages = vec![
            DerivedModelMessage {
                seq: 0,
                role: DerivedRole::System,
                content: vec![ContentBlock::Text {
                    text: plan.instruction,
                }],
                tool_calls: vec![],
                call_id: None,
                is_error: false,
            },
            DerivedModelMessage {
                seq: 1,
                role: DerivedRole::User,
                content: vec![ContentBlock::Text {
                    text: format!("Session `{session_id}` transcript:\n\n{}", lines.join("\n")),
                }],
                tool_calls: vec![],
                call_id: None,
                is_error: false,
            },
        ];

        let req = ModelStepRequest {
            header: &header,
            messages: &messages,
            tools: &tools,
            cache_hints: Vec::new(),
            turn: 1,
            step: 1,
        };
        let step_out = model.stream_step(&req, &|_| {}, None).await?;

        // Commit phase: serialize briefly against concurrent session deletion or
        // cross-tenant reclaim before persisting memories, graph edges, or audit rows.
        let (slot, _commit_guard) = self.acquire_live_slot(session_id).await;
        let current = match self
            .verify_session_tenant(session_id, &session_tenant)
            .await
        {
            Ok(header) => header,
            Err(e) => {
                if self.persistence.read_header(session_id).await?.is_none() {
                    self.evict_slot_if_current(session_id, &slot).await;
                }
                return Err(e);
            }
        };
        if current.created_at_ms != created_at || !Arc::ptr_eq(&slot, &source_slot) {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' was deleted or replaced"
            )));
        }

        let mut index_failures = 0usize;
        let mut memories_saved = 0usize;
        let mut graph_edges_upserted = 0usize;
        let mut skipped = false;
        let mut rationale = String::new();

        for call in &step_out.tool_calls {
            match call.name.as_str() {
                "memory_save" => {
                    if let Some(host) = &mem_provider {
                        if let Ok(output) = host.call("memory_save", &call.raw_arguments).await {
                            memories_saved += 1;
                            if serde_json::from_str::<Value>(&output).is_ok_and(|v| {
                                matches!(
                                    v["index_status"].as_str(),
                                    Some("embedding_failed" | "index_failed")
                                )
                            }) {
                                index_failures += 1;
                            }
                        }
                    }
                }
                "graph_upsert" => {
                    if let Some(host) = &graph_provider {
                        if host.call("graph_upsert", &call.raw_arguments).await.is_ok() {
                            graph_edges_upserted += 1;
                        }
                    }
                }
                "skip_distillation" => {
                    skipped = true;
                    if let Ok(v) = serde_json::from_str::<Value>(&call.raw_arguments) {
                        if let Some(r) = v.get("rationale").and_then(Value::as_str) {
                            rationale = r.to_string();
                        }
                    }
                }
                _ => {}
            }
        }

        if rationale.is_empty() {
            if memories_saved > 0 || graph_edges_upserted > 0 {
                rationale = format!(
                    "Distilled {memories_saved} memories and {graph_edges_upserted} graph relationships via structured tool calls."
                );
            } else {
                skipped = true;
                rationale = flatten_text(&step_out.content);
                if rationale.is_empty() {
                    rationale = "Model emitted no distillation tool calls.".into();
                }
            }
        }

        let latency_ms = started.elapsed().as_millis() as u64;
        let verdict = if skipped && memories_saved == 0 && graph_edges_upserted == 0 {
            "skipped".to_string()
        } else {
            format!("saved:{memories_saved},edges:{graph_edges_upserted}")
        };
        self.audit.record(AuditRecordInput {
            kind: "memory_distill".into(),
            session_id: Some(session_id.to_string()),
            agent_id: "memory-distiller".into(),
            tool_name: if skipped && memories_saved == 0 && graph_edges_upserted == 0 {
                "skip_distillation".into()
            } else {
                "memory_save+graph_upsert".into()
            },
            verdict,
            rationale: rationale.clone(),
            latency_ms,
            payload: json!({
                "memories_saved": memories_saved,
                "index_failures":index_failures,
                "graph_edges_upserted": graph_edges_upserted,
                "skipped": skipped,
            }),
        });

        Ok(DistillOutcome {
            session_id: session_id.to_string(),
            memories_saved,
            index_failures,
            graph_edges_upserted,
            skipped,
            rationale,
            latency_ms,
        })
    }

    /// Aggregate KV-cache hit rate, token consumption, audit count, and mounted
    /// optional tool providers across persisted sessions.
    pub async fn telemetry_summary(&self) -> CoreResult<TelemetrySummary> {
        let session_ids = self.persistence.list_session_ids().await?;
        let mut total_turns = 0u32;
        let mut prompt_tokens = 0u64;
        let mut completion_tokens = 0u64;
        let mut cached_tokens = 0u64;
        let mut cache_write_tokens = 0u64;

        for sid in session_ids.iter().take(100) {
            if let Ok(snap) = self.snapshot(sid).await {
                total_turns = total_turns.saturating_add(snap.current_turn);
                prompt_tokens = prompt_tokens.saturating_add(snap.total_usage.prompt_tokens);
                completion_tokens =
                    completion_tokens.saturating_add(snap.total_usage.completion_tokens);
                cached_tokens = cached_tokens.saturating_add(snap.total_usage.cached_tokens);
                cache_write_tokens =
                    cache_write_tokens.saturating_add(snap.total_usage.cache_write_tokens);
            }
        }

        let denom = if cached_tokens > prompt_tokens {
            prompt_tokens.saturating_add(cached_tokens)
        } else {
            prompt_tokens
        };
        let kv_cache_hit_rate = if denom == 0 {
            0.0
        } else {
            (cached_tokens as f64 / denom as f64).clamp(0.0, 1.0)
        };

        Ok(TelemetrySummary {
            total_sessions: session_ids.len(),
            total_turns,
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            cache_write_tokens,
            kv_cache_hit_rate,
            audit_events_count: self.audit.count(),
            dynamic_providers: self.list_dynamic_tool_providers(),
        })
    }

    /// Aggregate KV-cache hit rate, token consumption, and audit count strictly
    /// scoped to persisted sessions owned by `tenant_id`.
    pub async fn telemetry_summary_for_tenant(
        &self,
        tenant_id: &str,
    ) -> CoreResult<TelemetrySummary> {
        let target = normalize_tenant_id(tenant_id);
        let headers = self.list_session_headers().await?;
        let owned_ids: Vec<String> = headers
            .into_iter()
            .filter(|h| normalize_tenant_id(&h.tenant_id) == target)
            .map(|h| h.session_id)
            .collect();
        let owned_set: BTreeSet<&str> = owned_ids.iter().map(String::as_str).collect();

        let mut total_turns = 0u32;
        let mut prompt_tokens = 0u64;
        let mut completion_tokens = 0u64;
        let mut cached_tokens = 0u64;
        let mut cache_write_tokens = 0u64;

        for sid in owned_ids.iter().take(100) {
            if let Ok(snap) = self.snapshot(sid).await {
                total_turns = total_turns.saturating_add(snap.current_turn);
                prompt_tokens = prompt_tokens.saturating_add(snap.total_usage.prompt_tokens);
                completion_tokens =
                    completion_tokens.saturating_add(snap.total_usage.completion_tokens);
                cached_tokens = cached_tokens.saturating_add(snap.total_usage.cached_tokens);
                cache_write_tokens =
                    cache_write_tokens.saturating_add(snap.total_usage.cache_write_tokens);
            }
        }

        let denom = if cached_tokens > prompt_tokens {
            prompt_tokens.saturating_add(cached_tokens)
        } else {
            prompt_tokens
        };
        let kv_cache_hit_rate = if denom == 0 {
            0.0
        } else {
            (cached_tokens as f64 / denom as f64).clamp(0.0, 1.0)
        };

        let audit_events_count = self
            .audit
            .list(None, None, 500)
            .into_iter()
            .filter(|entry| {
                entry
                    .session_id
                    .as_deref()
                    .is_some_and(|sid| owned_set.contains(sid))
            })
            .count();

        Ok(TelemetrySummary {
            total_sessions: owned_ids.len(),
            total_turns,
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            cache_write_tokens,
            kv_cache_hit_rate,
            audit_events_count,
            dynamic_providers: self.list_dynamic_tool_providers(),
        })
    }
}

fn flatten_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}
