//! Human evidence is a separate, append-only observation. It cannot settle
//! an Agent turn, alter the original tool event, or authorize a replay.
use super::{error, valid_operation_id, OperationReceipt, Operations, Status, Store};
use agistack_contracts::recovery::{
    AgentToolReview as Summary, AgentToolReviewAction as Action, AgentToolReviewRequest as Request,
    RecoveryAction,
};
use agistack_plugin_sdk::native::{
    journal::{JournalBatch, JournalEntry, JournalQuery},
    RuntimeResult,
};
use serde::{Deserialize, Serialize};

const REVIEWS: &str = "operation.review.v1";

#[derive(Serialize, Deserialize)]
struct Observation {
    request: Request,
    summary: Summary,
}

fn valid_call_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 512 && !id.chars().any(char::is_control)
}

fn validate(input: &mut Request) -> RuntimeResult<()> {
    if !valid_operation_id(&input.review_id) || !valid_call_id(&input.call_id) {
        return Err(error("INVALID_OPERATION"));
    }
    match (input.action, input.outcome, input.evidence.as_mut()) {
        (Action::StopTracking, None, None) => Ok(()),
        (Action::ReviewEvidence, Some(_), Some(text)) => {
            *text = text.trim().to_owned();
            if !(1..=2000).contains(&text.chars().count()) || text.contains('\0') {
                return Err(error("INVALID_OPERATION"));
            }
            Ok(())
        }
        _ => Err(error("INVALID_OPERATION")),
    }
}

fn apply_summary(receipt: &mut OperationReceipt, summary: Summary) {
    if let Some(failure) = receipt.failure.as_mut() {
        failure.actions = if summary.tracking_stopped {
            vec![RecoveryAction::CopyDiagnostic]
        } else {
            vec![
                RecoveryAction::ReviewEvidence,
                RecoveryAction::StopTracking,
                RecoveryAction::CopyDiagnostic,
            ]
        };
    }
    receipt.tool_review = Some(summary);
}

impl Store {
    async fn observation(
        &self,
        id: &str,
        review_id: &str,
    ) -> RuntimeResult<Option<(u64, Observation)>> {
        let rows = self
            .journal
            .page(
                &self.principal.tenant_id,
                &self.principal.user_id,
                JournalQuery {
                    category: REVIEWS.into(),
                    channel: self.channel(id),
                    item: review_id.into(),
                    through: i64::MAX,
                    reverse: true,
                    limit: 1,
                    ..Default::default()
                },
            )
            .await?;
        rows.first()
            .map(|row| {
                let obs: Observation =
                    serde_json::from_str(&row.body).map_err(|_| error("OPERATION_STORAGE"))?;
                Ok((row.seq as u64, obs))
            })
            .transpose()
    }

    pub(super) async fn restore_review(
        &self,
        receipt: &mut OperationReceipt,
        call_id: String,
    ) -> RuntimeResult<()> {
        if !valid_call_id(&call_id) {
            return Ok(());
        }
        let summary = if let Some((seq, obs)) = self.observation(&receipt.operation_id, "").await? {
            if receipt.session_id.as_ref() != Some(&obs.request.session_id)
                || obs.summary.call_id != call_id
            {
                return Err(error("OPERATION_STORAGE"));
            }
            receipt.revision = receipt.revision.max(Some(seq));
            obs.summary
        } else {
            Summary {
                call_id,
                tracking_stopped: false,
                outcome: None,
                evidence_chars: 0,
            }
        };
        apply_summary(receipt, summary);
        Ok(())
    }
}

impl Operations {
    pub(super) async fn review(
        &self,
        store: &Store,
        id: &str,
        mut request: Request,
    ) -> RuntimeResult<OperationReceipt> {
        validate(&mut request)?;
        let p = &store.principal;
        // Read journal revision before the scoped receipt so a racing update
        // either wins the observation lookup or invalidates this transaction.
        for _ in 0..32 {
            let (revision, body) = store
                .journal
                .load(&p.tenant_id, &p.user_id)
                .await?
                .unwrap_or_else(|| (0, "{}".into()));
            let mut receipt = self.query(store, &request.session_id, id).await?;
            let mut summary = receipt
                .tool_review
                .clone()
                .filter(|s| receipt.status == Status::Unknown && s.call_id == request.call_id)
                .ok_or_else(|| error("STALE_OPERATION"))?;
            if let Some((seq, old)) = store.observation(id, &request.review_id).await? {
                if old.request != request {
                    return Err(error("OPERATION_CONFLICT"));
                }
                if Some(seq) > receipt.revision {
                    continue;
                }
                return Ok(receipt);
            }
            if summary.tracking_stopped || receipt.revision != Some(request.expected_revision) {
                return Err(error("STALE_OPERATION"));
            }
            match request.action {
                Action::StopTracking => summary.tracking_stopped = true,
                Action::ReviewEvidence => {
                    summary.outcome = request.outcome;
                    summary.evidence_chars = request
                        .evidence
                        .as_deref()
                        .map_or(0, |s| s.chars().count() as u32);
                }
            }
            let seq = revision
                .checked_add(1)
                .ok_or_else(|| error("OPERATION_STORAGE"))?;
            let observed = Observation {
                request: request.clone(),
                summary,
            };
            let batch = JournalBatch {
                due: super::recovery::due(&body)?,
                expected_revision: revision,
                body,
                append: vec![JournalEntry {
                    category: REVIEWS.into(),
                    seq,
                    channel: store.channel(id),
                    item: request.review_id.clone(),
                    body: serde_json::to_string(&observed)
                        .map_err(|_| error("OPERATION_STORAGE"))?,
                }],
                ..Default::default()
            };
            if store
                .journal
                .compare_and_append(&p.tenant_id, &p.user_id, batch)
                .await?
            {
                receipt.revision = Some(seq as u64);
                apply_summary(&mut receipt, observed.summary);
                return Ok(receipt);
            }
        }
        Err(error("OPERATION_STORAGE"))
    }
}
