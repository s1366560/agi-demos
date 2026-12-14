//! Projection of trusted protocol outcomes. Never infer effects from model prose.
use super::*;
use agistack_contracts::recovery::{EffectStatus, FailureDomain, FailureInfo, RecoveryAction};

impl Job {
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
                | "PROVIDER_FAILURE" => detail,
                "Bot inference timed out" | "Operation timed out" => "MODEL_TIMEOUT",
                "Execution budget exhausted" => "BUDGET_EXHAUSTED",
                "Deadline exceeded" => "DEADLINE_EXCEEDED",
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
