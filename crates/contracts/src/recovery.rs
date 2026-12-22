//! Public, redacted recovery data. Actions are hints, never authorization.
use serde::{Deserialize, Serialize};
use ts_rs::TS;

macro_rules! vocabulary {
    ($name:ident { $($item:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
        #[serde(rename_all = "snake_case")]
        #[ts(export, export_to = "../../../packages/plugin-contracts/src/generated/")]
        pub enum $name { $($item),+ }
    }
}
vocabulary!(FailureDomain {
    Model,
    Transport,
    Tool,
    Workspace,
    Coordination,
    Storage,
    Authentication,
    Permission,
    Configuration,
    Plugin,
    Client
});
vocabulary!(FailureSeverity {
    Info,
    Warning,
    Error
});
vocabulary!(EffectStatus {
    None,
    Applied,
    Unknown
});
vocabulary!(RecoveryAction {
    Reassess,
    SkipOnce,
    Guide,
    EndTask,
    RetrySafe,
    Reconcile,
    Resume,
    ConfirmRetry,
    OpenSettings,
    Reauthenticate,
    ReviewEvidence,
    StopTracking,
    CopyDiagnostic
});
vocabulary!(SupervisionAction {
    Reassess,
    SkipOnce,
    Guide,
    EndTask
});
vocabulary!(OperationStatus {
    Accepted,
    Running,
    Completed,
    Failed,
    Cancelled,
    Unknown,
    Rejected,
    NotFound,
    Pending,
    Cancelling,
    AwaitingUser
});
vocabulary!(AgentToolReviewAction {
    ReviewEvidence,
    StopTracking
});
vocabulary!(AgentToolOutcome {
    Verified,
    Unsatisfactory,
    NotExecuted,
    Uncertain
});

/// An account-scoped observation. It does not authorize a tool call.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct AgentToolReviewRequest {
    pub session_id: String,
    pub review_id: String,
    #[ts(type = "number")]
    pub expected_revision: u64,
    pub call_id: String,
    // The original tool result sequence. Legacy requests must match one call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub seq: Option<u64>,
    pub action: AgentToolReviewAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub outcome: Option<AgentToolOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub evidence: Option<String>,
}

/// Safe to render in a receipt. Raw evidence stays in the scoped journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct AgentToolReview {
    pub call_id: String,
    pub tracking_stopped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub outcome: Option<AgentToolOutcome>,
    pub evidence_chars: u32,
}

/// Identity is the result's immutable position within a specific session instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct AgentToolReviewItem {
    pub turn: u32,
    pub step: u32,
    #[ts(type = "number")]
    pub seq: u64,
    #[serde(flatten)]
    pub summary: AgentToolReview,
}

/// Discovery returns only the fields required for reauthorization and navigation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PendingToolReview {
    pub session_id: String,
    #[ts(type = "number")]
    pub session_created_at_ms: u64,
    pub operation_id: String,
    #[ts(type = "number")]
    pub revision: u64,
    pub turn: u32,
    pub step: u32,
    #[ts(type = "number")]
    pub seq: u64,
    pub call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub outcome: Option<AgentToolOutcome>,
}

/// A cursor counts scanned receipts, so an empty page may have a successor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PendingToolReviewPage {
    pub items: Vec<PendingToolReview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub next_cursor: Option<String>,
}

/// A read-only action reference. Display text, placement and navigation stay with
/// the host. The opaque id is returned only to the current owning plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PendingNoticeDto {
    pub id: String,
    pub reason: String,
    #[ts(type = "number")]
    pub revision: u64,
    #[ts(type = "number")]
    pub sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub view_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub created_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PendingNoticePageDto {
    pub items: Vec<PendingNoticeDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct FailureInfo {
    pub code: String,
    pub domain: FailureDomain,
    pub severity: FailureSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub operation_id: Option<String>,
    pub diagnostic_id: String,
    pub effect: EffectStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub retry_after_ms: Option<u64>,
    pub actions: Vec<RecoveryAction>,
}

impl FailureInfo {
    /// Only for pre-turn admission failures, before any model or tool ran.
    /// Reusing an operation ID still returns its original receipt.
    pub fn model_unavailable() -> Self {
        use RecoveryAction::*;
        Self {
            effect: EffectStatus::None,
            actions: vec![OpenSettings, RetrySafe, CopyDiagnostic],
            ..Self::new(FailureDomain::Model, "MODEL_UNAVAILABLE")
        }
    }

    /// Accept machine codes only. Raw provider responses and errors must never
    /// become the diagnostic payload, including on an unclassified failure.
    pub fn new(domain: FailureDomain, code: &str) -> Self {
        use RecoveryAction::*;
        let code = if (1..=64).contains(&code.len())
            && code
                .bytes()
                .all(|x| x.is_ascii_uppercase() || x.is_ascii_digit() || x == b'_')
        {
            code
        } else {
            "UNCLASSIFIED"
        };
        let updating = domain == FailureDomain::Plugin && code == "PLUGIN_UPDATING";
        let mut actions = match (domain, code) {
            _ if updating => vec![RetrySafe],
            (FailureDomain::Authentication, _) => vec![Reauthenticate],
            (FailureDomain::Configuration, _)
            | (
                FailureDomain::Model,
                "SSRF_DENIED" | "NETWORK_DENIED" | "INSUFFICIENT_QUOTA" | "AUTH_ERROR"
                | "MODEL_NETWORK",
            ) => vec![OpenSettings],
            (
                FailureDomain::Model,
                "STREAM_INTERRUPTED"
                | "STREAM_IDLE_TIMEOUT"
                | "FIRST_TOKEN_TIMEOUT"
                | "OUTPUT_LIMIT"
                | "INCOMPLETE_TOOL_CALL"
                | "INVALID_STREAM",
            ) => vec![ConfirmRetry],
            (FailureDomain::Permission, _) => vec![],
            _ => vec![Reconcile],
        };
        actions.push(CopyDiagnostic);
        Self {
            code: code.into(),
            domain,
            severity: FailureSeverity::Error,
            operation_id: None,
            diagnostic_id: uuid::Uuid::new_v4().to_string(),
            effect: if updating {
                EffectStatus::None
            } else {
                EffectStatus::Unknown
            },
            retry_after_ms: updating.then_some(1000),
            actions,
        }
    }

    pub fn operation(mut self, id: impl Into<String>) -> Self {
        self.operation_id = Some(id.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SupervisionTarget {
    pub provider: String,
    pub model: String,
    pub binding: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub enum SupervisionRestriction {
    History,
    Budget,
    Effects,
    Binding,
    Access,
    Approval,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct OperationReceipt {
    pub operation_id: String,
    pub status: OperationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub successor_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub failure: Option<FailureInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub tool_review: Option<AgentToolReview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub supervision_target: Option<SupervisionTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub supervision_restriction: Option<SupervisionRestriction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reserved_supervision_action: Option<SupervisionAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub tool_reviews: Option<Vec<AgentToolReviewItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub session_created_at_ms: Option<u64>,
}

impl OperationReceipt {
    pub fn new(operation_id: impl Into<String>, status: OperationStatus) -> Self {
        Self {
            operation_id: operation_id.into(),
            status,
            session_id: None,
            message_id: None,
            request_id: None,
            task_id: None,
            successor_id: None,
            revision: None,
            failure: None,
            tool_review: None,
            supervision_target: None,
            supervision_restriction: None,
            reserved_supervision_action: None,
            tool_reviews: None,
            session_created_at_ms: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct AgentResumeRequest {
    pub session_id: String,
    pub request_id: String,
    #[ts(type = "number")]
    pub expected_revision: u64,
}

/// One decision against an immutable, authenticated supervisor pause.
#[derive(Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct AgentSupervisionRequest {
    pub session_id: String,
    pub request_id: String,
    #[ts(type = "number")]
    pub expected_revision: u64,
    pub action: SupervisionAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub guidance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub confirmed_binding: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_failure_never_becomes_a_code_or_an_automatic_retry() {
        let info = FailureInfo::new(FailureDomain::Model, "unexpected body: confidential");
        assert_eq!(info.code, "UNCLASSIFIED");
        assert_eq!(info.effect, EffectStatus::Unknown);
        assert!(!info.actions.contains(&RecoveryAction::RetrySafe));
        assert!(!serde_json::to_string(&info)
            .unwrap()
            .contains("confidential"));
        assert!(!FailureInfo::new(FailureDomain::Permission, "DENIED")
            .actions
            .contains(&RecoveryAction::ConfirmRetry));
    }
}
