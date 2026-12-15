//! Projection of trusted protocol outcomes. Never infer effects from model prose.
use super::*;
use agistack_contracts::recovery::{EffectStatus, FailureDomain, FailureInfo, RecoveryAction};

impl Job {
    // A failed model request alone never requires a payment dialog. Only
    // omit confirmation if the whole execution history supports that choice.
    pub(super) fn project_retry(&mut self) {
        self.task.retry_requires_confirmation = (self.task.state == BotState::Failed).then(|| {
            self.external()
                || self.task.changes.is_some()
                || self.task.outcome.is_some()
                || self.task.retry_of.is_some()
                || self.task.routine_id.is_some()
                || self.task.failure.is_none()
                || !self.reviews.is_empty()
                || self
                    .context
                    .archives
                    .values()
                    .any(|a| !is_workspace_read(&a.tool))
                || self.audit.iter().any(|row| {
                    matches!(
                        row["action"].as_str(),
                        Some("delegate" | "message" | "schedule" | "steer")
                    ) || (row["action"] == "tool" || row["tool"].is_string())
                        && !row["tool"].as_str().is_some_and(is_workspace_read)
                })
        });
    }

    pub(super) fn record_failure(&mut self, state: BotState, detail: &str) {
        use FailureDomain::*;
        if !matches!(state, BotState::Failed | BotState::Unknown) {
            return;
        }
        let (domain, code) = match &self.phase {
            Phase::Bridge(_) => (Coordination, "DELEGATION_FAILED"),
            Phase::Tool(_) => (Tool, "TOOL_FAILED"),
            _ if self.external() => (Coordination, "DELEGATION_FAILED"),
            _ if self.task.outcome.is_some() => (Coordination, "MANUAL_REVIEW"),
            _ => (Model, "DECISION_FAILED"),
        };
        let mut failure = FailureInfo::new(domain, code).operation(self.task.request_id.clone());
        if state == BotState::Unknown {
            failure.code = "OUTCOME_UNKNOWN".into();
            failure.actions = vec![
                RecoveryAction::ReviewEvidence,
                RecoveryAction::StopTracking,
                RecoveryAction::CopyDiagnostic,
            ];
        } else if domain == Model {
            let code = match detail {
                "CONTEXT_WINDOW_EXCEEDED"
                | "IMAGE_OFFLOAD_REQUIRED"
                | "RATE_LIMITED"
                | "AUTH_ERROR"
                | "INSUFFICIENT_QUOTA"
                | "STREAM_INTERRUPTED"
                | "INVALID_STREAM"
                | "INCOMPLETE_TOOL_CALL"
                | "FIRST_TOKEN_TIMEOUT"
                | "OUTPUT_LIMIT"
                | "STREAM_IDLE_TIMEOUT"
                | "EMPTY_RESPONSE"
                | "ABORTED"
                | "MODEL_REFUSAL"
                | "NO_DECISION_CALL"
                | "MULTIPLE_DECISION_CALLS"
                | "MODEL_BINDING_CHANGED"
                | "PROVIDER_UNAVAILABLE"
                | "PROVIDER_REQUEST_REJECTED"
                | "PROVIDER_STREAM_REJECTED"
                | "TLS_FAILED"
                | "DNS_LOOKUP_FAILED"
                | "CONNECT_FAILED"
                | "TRANSPORT_FAILED"
                | "PROVIDER_GATEWAY_UNAVAILABLE"
                | "PROVIDER_GATEWAY_TIMEOUT"
                | "PROVIDER_OVERLOADED"
                | "MODEL_CLIENT_UNAVAILABLE"
                | "PROVIDER_SERVER_FAILED"
                | "PROVIDER_INVALID_STATUS"
                | "PROVIDER_REDIRECT"
                | "MODEL_PORT_FAILED"
                | "PROVIDER_FAILURE" => detail,
                "Bot inference timed out" | "Operation timed out" => "MODEL_TIMEOUT",
                _ if detail.starts_with("SSRF_DENIED: ") => "SSRF_DENIED",
                _ => code,
            };
            failure = FailureInfo::new(Model, code).operation(self.task.request_id.clone());
            if code == "SSRF_DENIED" {
                failure.effect = EffectStatus::None;
                if let Some(id) = detail
                    .rsplit_once("; diag=")
                    .map(|(_, id)| id)
                    .filter(|id| {
                        id.strip_prefix("NET-").is_some_and(|hex| {
                            hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit())
                        })
                    })
                {
                    failure.diagnostic_id = id.to_string();
                }
            } else if !failure.actions.contains(&RecoveryAction::OpenSettings) {
                failure.actions =
                    vec![RecoveryAction::ConfirmRetry, RecoveryAction::CopyDiagnostic];
            }
        } else if matches!(self.phase, Phase::Tool(_)) && !self.phase.effect() {
            failure.effect = EffectStatus::None;
        }
        if self.task.outcome == Some(BotOutcome::NotExecuted) {
            failure.effect = EffectStatus::None;
        }
        if self.task.outcome == Some(BotOutcome::Unsatisfactory) {
            failure.effect = EffectStatus::Applied;
        }
        self.task.failure = Some(failure);
    }
}
