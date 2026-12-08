//! Agent-First `LlmSupervisor` implementing `SupervisorPort` via structured
//! `submit_supervisor_verdict(health, next, rationale)` tool-call with full
//! audit logging (agent_id, tool_name, input, output, rationale, latency_ms).

use std::sync::Arc;
use std::time::Instant;

use agistack_core::agent::doom_loop::{
    Health, NextAction, SupervisorPort, SupervisorVerdict, TriggerReason,
};
use agistack_core::agent::loop_driver::{ModelStepRequest, SurfaceModelPort};
use agistack_core::agent::session::{ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader};
use agistack_core::agent::types::TranscriptEntry;
use agistack_core::ports::{CoreError, CoreResult};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct VerdictArgs {
    health: Health,
    next: NextAction,
    rationale: String,
}

#[derive(Debug, Clone)]
pub struct SupervisorAuditRecord {
    pub agent_id: String,
    pub trigger_reason: String,
    pub round: u64,
    pub health: Health,
    pub next: NextAction,
    pub rationale: String,
    pub latency_ms: u64,
}

pub type SupervisorAuditHook = Arc<dyn Fn(&SupervisorAuditRecord) + Send + Sync>;

/// Agent-First supervisor that delegates every semantic verdict (`healthy |
/// stalled | looping | goal_drift`) and next action (`continue | reassign |
/// escalate`) to a structured LLM tool-call rather than hardcoded heuristics.
pub struct LlmSupervisor {
    agent_id: String,
    model: Arc<dyn SurfaceModelPort>,
    header: EpochHeader,
    audit_hook: Option<SupervisorAuditHook>,
}

impl LlmSupervisor {
    pub fn new(
        agent_id: impl Into<String>,
        model: Arc<dyn SurfaceModelPort>,
        header: EpochHeader,
    ) -> Self {
        Self {
            agent_id: agent_id.into(),
            model,
            header,
            audit_hook: None,
        }
    }

    pub fn with_audit_hook(mut self, hook: SupervisorAuditHook) -> Self {
        self.audit_hook = Some(hook);
        self
    }

    pub fn verdict_tool_definition() -> ToolDefinition {
        ToolDefinition::new(
            "submit_supervisor_verdict",
            "Emit a structured health diagnosis and next action after a deterministic circuit-breaker trigger.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["health", "next", "rationale"],
                "properties": {
                    "health": {
                        "type": "string",
                        "enum": ["healthy", "stalled", "looping", "goal_drift"]
                    },
                    "next": {
                        "type": "string",
                        "enum": ["continue", "reassign", "escalate"]
                    },
                    "rationale": {
                        "type": "string",
                        "minLength": 1
                    }
                }
            }),
        )
    }
}

#[async_trait]
impl SupervisorPort for LlmSupervisor {
    async fn review(
        &self,
        reason: TriggerReason,
        round: u64,
        transcript: &[TranscriptEntry],
    ) -> CoreResult<SupervisorVerdict> {
        let started = Instant::now();
        let transcript_text = transcript
            .iter()
            .map(|e| format!("[r{} {:?}] {}", e.round, e.role, e.content))
            .collect::<Vec<_>>()
            .join("\n");

        let messages = vec![
            DerivedModelMessage {
                seq: 0,
                role: DerivedRole::System,
                content: vec![ContentBlock::Text {
                    text: "You are a runtime supervisor auditing an agent execution trace after a circuit-breaker trigger. Call `submit_supervisor_verdict` once with your diagnosis and next action.".into(),
                }],
                tool_calls: vec![],
                call_id: None,
                is_error: false,
            },
            DerivedModelMessage {
                seq: 1,
                role: DerivedRole::User,
                content: vec![ContentBlock::Text {
                    text: format!(
                        "Trigger: {reason:?}\nRound: {round}\n\nRecent transcript:\n{transcript_text}"
                    ),
                }],
                tool_calls: vec![],
                call_id: None,
                is_error: false,
            },
        ];

        let tools = [Self::verdict_tool_definition()];
        let req = ModelStepRequest {
            header: &self.header,
            messages: &messages,
            tools: &tools,
            cache_hints: Vec::new(),
            turn: 0,
            step: round as u32,
        };

        let out = self.model.stream_step(&req, &|_| {}, None).await?;
        let args: VerdictArgs = out
            .tool_calls
            .iter()
            .find(|c| c.name == "submit_supervisor_verdict")
            .and_then(|c| serde_json::from_str::<Value>(&c.raw_arguments).ok())
            .and_then(|v| serde_json::from_value(v).ok())
            .ok_or_else(|| {
                CoreError::Llm(
                    "supervisor agent failed to emit valid submit_supervisor_verdict tool call"
                        .into(),
                )
            })?;

        let verdict = SupervisorVerdict::new(args.health, args.next, args.rationale);
        let latency_ms = started.elapsed().as_millis() as u64;

        tracing::info!(
            target: "agistack.audit.judgment",
            agent_id = %self.agent_id,
            tool_name = "submit_supervisor_verdict",
            trigger = ?reason,
            round = round,
            transcript_entries = transcript.len(),
            health = ?verdict.health,
            next = ?verdict.next,
            rationale = %verdict.rationale,
            latency_ms = latency_ms,
            "supervisor judgment recorded"
        );
        if let Some(hook) = &self.audit_hook {
            hook(&SupervisorAuditRecord {
                agent_id: self.agent_id.clone(),
                trigger_reason: format!("{reason:?}"),
                round,
                health: verdict.health,
                next: verdict.next,
                rationale: verdict.rationale.clone(),
                latency_ms,
            });
        }

        Ok(verdict)
    }
}
