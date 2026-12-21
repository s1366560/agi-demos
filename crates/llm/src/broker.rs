//! Agent-First `AutoBroker` for multi-provider model routing.
//!
//! Strictly obeys the repository's **Agent First** architectural rule:
//! - Deterministic checks handle only structural capability constraints
//!   (explicit target id membership, static `supports_vision` / `supports_tools`
//!   capability flags declared at configuration time).
//! - Any subjective selection among multiple eligible targets is performed by a
//!   dedicated router model emitting a structured `route_request(target_id, rationale)`
//!   tool-call, audited with input, output, rationale, and latency.
//! - Zero regexes, zero keyword lists, zero hardcoded prompt-length heuristics.

use std::sync::Arc;
use std::time::{Duration, Instant};

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, ResolvedModelRoute, StepRoute,
    SurfaceModelPort,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader,
};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::aborted_error;

const DEFAULT_ROUTER_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelTargetMeta {
    pub id: String,
    pub provider: String,
    pub model: String,
    pub description: String,
    pub supports_vision: bool,
    pub supports_tools: bool,
    pub max_context_tokens: u64,
}

pub struct ModelTarget {
    pub meta: ModelTargetMeta,
    pub port: Arc<dyn SurfaceModelPort>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingAuditRecord {
    pub chosen_target_id: String,
    pub rationale: String,
    pub delegated_to_router_agent: bool,
    pub latency_ms: u64,
}

const MAX_RATIONALE_CHARS: usize = 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteToolArgs {
    target_id: String,
    rationale: String,
}

pub type RoutingAuditHook = Arc<dyn Fn(&RoutingAuditRecord) + Send + Sync>;

/// Multi-provider model broker supporting explicit targeting, static capability
/// filtering, and Agent-First router-agent selection via `route_request`.
pub struct AutoBroker {
    targets: Vec<ModelTarget>,
    default_target_id: String,
    router_agent: Option<Arc<dyn SurfaceModelPort>>,
    router_header: Option<EpochHeader>,
    router_timeout: Duration,
    audit_hook: Option<RoutingAuditHook>,
}

impl AutoBroker {
    pub fn new(
        targets: Vec<ModelTarget>,
        default_target_id: impl Into<String>,
    ) -> CoreResult<Self> {
        let default_target_id = default_target_id.into();
        if !targets.iter().any(|t| t.meta.id == default_target_id) {
            return Err(CoreError::Llm(format!(
                "default broker target '{default_target_id}' is not registered"
            )));
        }
        Ok(Self {
            targets,
            default_target_id,
            router_agent: None,
            router_header: None,
            router_timeout: DEFAULT_ROUTER_TIMEOUT,
            audit_hook: None,
        })
    }

    pub fn with_router_agent(
        mut self,
        router: Arc<dyn SurfaceModelPort>,
        header: EpochHeader,
    ) -> Self {
        self.router_agent = Some(router);
        self.router_header = Some(header);
        self
    }

    pub fn with_router_timeout(mut self, timeout: Duration) -> Self {
        self.router_timeout = timeout.max(Duration::from_millis(50));
        self
    }

    pub fn with_audit_hook(mut self, hook: RoutingAuditHook) -> Self {
        self.audit_hook = Some(hook);
        self
    }

    pub fn targets(&self) -> Vec<&ModelTargetMeta> {
        self.targets.iter().map(|t| &t.meta).collect()
    }

    fn route_tool_definition(eligible_ids: &[&str]) -> ToolDefinition {
        ToolDefinition::new(
            "route_request",
            "Select the most appropriate model target from the eligible set and explain why.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["target_id", "rationale"],
                "properties": {
                    "target_id": {
                        "type": "string",
                        "enum": eligible_ids,
                    },
                    "rationale": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_RATIONALE_CHARS,
                    }
                }
            }),
        )
    }

    /// Select a concrete target and emit an audit record.
    pub async fn select_target(
        &self,
        request: &ModelStepRequest<'_>,
    ) -> CoreResult<(&ModelTarget, RoutingAuditRecord)> {
        self.select_target_with_cancel(request, None).await
    }

    /// Select a concrete target honoring cooperative `LoopCancellation` during router-agent calls.
    pub async fn select_target_with_cancel(
        &self,
        request: &ModelStepRequest<'_>,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<(&ModelTarget, RoutingAuditRecord)> {
        self.select_for_attempt(request, cancel, &StepRoute::default())
            .await
    }

    async fn select_for_attempt(
        &self,
        request: &ModelStepRequest<'_>,
        cancel: Option<&LoopCancellation>,
        _route: &StepRoute,
    ) -> CoreResult<(&ModelTarget, RoutingAuditRecord)> {
        if cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Err(aborted_error());
        }
        let started = Instant::now();

        // 1. Structural check: explicit model match in EpochHeader.
        if let Some(exact) = self
            .targets
            .iter()
            .find(|t| t.meta.id == request.header.model || t.meta.model == request.header.model)
        {
            let record = RoutingAuditRecord {
                chosen_target_id: exact.meta.id.clone(),
                rationale: "explicitly requested by session header".into(),
                delegated_to_router_agent: false,
                latency_ms: started.elapsed().as_millis() as u64,
            };
            return Ok((exact, record));
        }

        // 2. Structural capability filter (static metadata facts, not semantic judgment).
        let needs_vision = request.messages.iter().any(|m| {
            m.content.iter().any(|b| {
                matches!(
                    b,
                    ContentBlock::ImageRef {
                        offloaded: false,
                        ..
                    }
                )
            })
        });
        let needs_tools = !request.tools.is_empty();

        let eligible: Vec<&ModelTarget> = self
            .targets
            .iter()
            .filter(|t| {
                (!needs_vision || t.meta.supports_vision) && (!needs_tools || t.meta.supports_tools)
            })
            .collect();

        if eligible.is_empty() {
            return Err(CoreError::Llm(
                "no configured model target satisfies required structural capabilities".into(),
            ));
        }

        // 3. Single eligible target or no router agent -> deterministic default selection.
        let (Some(router), Some(router_header)) = (&self.router_agent, &self.router_header) else {
            let chosen = eligible
                .iter()
                .copied()
                .find(|t| t.meta.id == self.default_target_id)
                .unwrap_or(eligible[0]);
            let record = RoutingAuditRecord {
                chosen_target_id: chosen.meta.id.clone(),
                rationale: "default eligible target (no router agent configured)".into(),
                delegated_to_router_agent: false,
                latency_ms: started.elapsed().as_millis() as u64,
            };
            return Ok((chosen, record));
        };

        if eligible.len() == 1 {
            let chosen = eligible[0];
            let record = RoutingAuditRecord {
                chosen_target_id: chosen.meta.id.clone(),
                rationale: "sole eligible target after static capability filter".into(),
                delegated_to_router_agent: false,
                latency_ms: started.elapsed().as_millis() as u64,
            };
            return Ok((chosen, record));
        }

        // 4. Subjective routing delegated to router agent via structured `route_request` tool call.
        let eligible_ids: Vec<&str> = eligible.iter().map(|t| t.meta.id.as_str()).collect();
        let catalog_json =
            serde_json::to_string_pretty(&eligible.iter().map(|t| &t.meta).collect::<Vec<_>>())
                .unwrap_or_default();
        let last_user_snippet = request
            .messages
            .iter()
            .rev()
            .find(|m| m.role == DerivedRole::User)
            .map(|m| {
                m.content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(500)
                    .collect::<String>()
            })
            .unwrap_or_default();

        let routing_messages = vec![
            DerivedModelMessage {
                seq: 0,
                role: DerivedRole::System,
                content: vec![ContentBlock::Text {
                    text: "You are a model routing agent. Call `route_request` once with the best target_id and a brief rationale.".into(),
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
                        "Eligible targets:\n{catalog_json}\n\nLatest user message:\n{last_user_snippet}"
                    ),
                }],
                tool_calls: vec![],
                call_id: None,
                is_error: false,
            },
        ];

        let route_tool = [Self::route_tool_definition(&eligible_ids)];
        let route_req = ModelStepRequest {
            header: router_header,
            messages: &routing_messages,
            tools: &route_tool,
            cache_hints: Vec::new(),
            turn: request.turn,
            step: request.step,
        };

        let router_result = tokio::time::timeout(
            self.router_timeout,
            router.stream_step(&route_req, &|_| {}, cancel),
        )
        .await;
        if cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Err(aborted_error());
        }
        let out = match router_result {
            Ok(Ok(out)) => out,
            Ok(Err(err)) if err.is_cancelled() => return Err(err),
            Ok(Err(err)) => {
                return Ok(self.fallback_on_router_failure(
                    eligible,
                    request,
                    started,
                    format!("router error fallback: {err}"),
                ));
            }
            Err(_) => {
                return Ok(self.fallback_on_router_failure(
                    eligible,
                    request,
                    started,
                    format!(
                        "router timeout fallback after {}ms",
                        self.router_timeout.as_millis()
                    ),
                ));
            }
        };
        let invalid =
            || CoreError::Llm("router agent did not emit a valid route_request tool call".into());
        let [call] = out.tool_calls.as_slice() else {
            if out.tool_calls.is_empty() {
                return Ok(self.fallback_on_router_failure(
                    eligible,
                    request,
                    started,
                    "router omitted route_request tool call; fallback to default target".into(),
                ));
            }
            return Err(invalid());
        };
        if call.name != "route_request" || call.call_id.trim().is_empty() {
            return Err(invalid());
        }
        // Decode directly into the strict schema. A Value round-trip would
        // silently collapse duplicate target_id keys in an ambiguous response.
        let parsed: RouteToolArgs =
            serde_json::from_str(&call.raw_arguments).map_err(|_| invalid())?;
        let rationale_chars = parsed.rationale.chars().count();
        if parsed.rationale.trim().is_empty() || rationale_chars > MAX_RATIONALE_CHARS {
            return Err(invalid());
        }
        let chosen = eligible
            .into_iter()
            .find(|t| t.meta.id == parsed.target_id)
            .ok_or_else(|| CoreError::Llm("router agent selected a non-eligible target".into()))?;

        let latency_ms = started.elapsed().as_millis() as u64;
        tracing::info!(
            target: "agistack.audit.judgment",
            agent_id = "auto_broker_router",
            tool_name = "route_request",
            chosen_target_id = %chosen.meta.id,
            turn = request.turn,
            step = request.step,
            rationale_chars,
            latency_ms = latency_ms,
            "model routing judgment recorded"
        );

        Ok((
            chosen,
            RoutingAuditRecord {
                chosen_target_id: chosen.meta.id.clone(),
                rationale: parsed.rationale,
                delegated_to_router_agent: true,
                latency_ms,
            },
        ))
    }

    fn fallback_on_router_failure<'a>(
        &'a self,
        eligible: Vec<&'a ModelTarget>,
        request: &ModelStepRequest<'_>,
        started: Instant,
        rationale: String,
    ) -> (&'a ModelTarget, RoutingAuditRecord) {
        let chosen = eligible
            .iter()
            .copied()
            .find(|t| t.meta.id == self.default_target_id)
            .unwrap_or(eligible[0]);
        let latency_ms = started.elapsed().as_millis() as u64;
        tracing::warn!(
            target: "agistack.audit.judgment",
            agent_id = "auto_broker_router",
            chosen_target_id = %chosen.meta.id,
            turn = request.turn,
            step = request.step,
            latency_ms,
            fallback_reason = %rationale,
            "router agent unavailable; circuit-breaker fallback to default target"
        );
        (
            chosen,
            RoutingAuditRecord {
                chosen_target_id: chosen.meta.id.clone(),
                rationale,
                delegated_to_router_agent: false,
                latency_ms,
            },
        )
    }
}

#[async_trait]
impl SurfaceModelPort for AutoBroker {
    fn supervision_binding(&self) -> Option<String> {
        let mut targets = Vec::with_capacity(self.targets.len());
        for target in &self.targets {
            targets.push((
                &target.meta.id,
                &target.meta.provider,
                &target.meta.model,
                target.meta.supports_tools,
                target.port.supervision_binding()?,
            ));
        }
        targets.sort_unstable();
        let router = match &self.router_agent {
            Some(port) => Some(port.supervision_binding()?),
            None => None,
        };
        let identity = json!([
            "broker-endpoints.v1",
            self.default_target_id,
            targets,
            router
        ]);
        agistack_core::ports::permission_input_digest(&identity.to_string()).ok()
    }

    async fn generate_step(
        &self,
        header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let req = ModelStepRequest {
            header,
            messages,
            tools: &[],
            cache_hints: Vec::new(),
            turn: 1,
            step: 1,
        };
        self.stream_step(&req, &|_| {}, None).await
    }

    async fn stream_step(
        &self,
        request: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        self.stream_attempt(request, on_frame, cancel, &StepRoute::default())
            .await
    }

    async fn stream_attempt(
        &self,
        request: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
        route: &StepRoute,
    ) -> CoreResult<ModelStepOutput> {
        if cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Err(aborted_error());
        }
        let cached = route
            .target_id
            .lock()
            .map_err(|_| CoreError::Llm("route unavailable".into()))?
            .clone();
        let target = if let Some(expected) = &route.supervisor_target {
            // Reconstruct the target only if the original selection identifies
            // a unique, currently capable entry. Never send evidence to the router.
            let unavailable = || CoreError::Llm("SUPERVISOR_ROUTE_UNAVAILABLE".into());
            let mut matches = self
                .targets
                .iter()
                .filter(|t| t.meta.provider == expected.provider && t.meta.model == expected.model);
            let target = matches.next().ok_or_else(unavailable)?;
            if matches.next().is_some()
                || !target.meta.supports_tools
                || cached.as_ref().is_some_and(|id| id != &target.meta.id)
            {
                return Err(unavailable());
            }
            target
        } else if let Some(id) = cached {
            // Lookup in the current catalog, never retain the authorized port.
            // The HTTP adapter still rechecks the live network grant for each send.
            self.targets
                .iter()
                .find(|t| t.meta.id == id)
                .ok_or_else(|| CoreError::Llm("route unavailable".into()))?
        } else {
            let (target, audit) = self.select_for_attempt(request, cancel, route).await?;
            if let Some(hook) = &self.audit_hook {
                hook(&audit);
            }
            *route
                .target_id
                .lock()
                .map_err(|_| CoreError::Llm("route unavailable".into()))? =
                Some(audit.chosen_target_id);
            route
                .partial_decision
                .store(false, std::sync::atomic::Ordering::Release);
            target
        };
        if cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Err(aborted_error());
        }
        let mut routed_header = request.header.clone();
        routed_header.provider = target.meta.provider.clone();
        routed_header.model = target.meta.model.clone();
        let routed_req = ModelStepRequest {
            header: &routed_header,
            messages: request.messages,
            tools: request.tools,
            cache_hints: request.cache_hints.clone(),
            turn: request.turn,
            step: request.step,
        };
        let mut out = target
            .port
            .stream_step(&routed_req, on_frame, cancel)
            .await?;
        out.resolved_route = Some(ResolvedModelRoute {
            provider: target.meta.provider.clone(),
            model: target.meta.model.clone(),
            context_window: (target.meta.max_context_tokens > 0)
                .then_some(target.meta.max_context_tokens),
        });
        Ok(out)
    }
}
