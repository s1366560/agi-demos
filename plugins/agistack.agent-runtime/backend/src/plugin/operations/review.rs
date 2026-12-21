//! Human evidence is a separate, append-only observation. It cannot settle
//! an Agent turn, alter the original tool event, or authorize a replay.
use super::{
    attempts, error, valid_operation_id, FailureDomain, FailureInfo, OperationReceipt, Operations,
    Record, Status, Store,
};
use agistack_contracts::recovery::{
    AgentToolReview as Summary, AgentToolReviewAction as Action, AgentToolReviewItem as Item,
    AgentToolReviewRequest as Request, RecoveryAction,
};
use agistack_plugin_sdk::native::{
    journal::{JournalBatch, JournalEntry, JournalQuery},
    RuntimeResult,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const FIRST: &str = "operation.review.v1";
const ADDITIONAL: &str = "operation.review.v2";

#[derive(Serialize, Deserialize)]
struct Observation {
    request: Request,
    summary: Summary,
    // Legacy requests deny unknown fields. Keep the primary result position
    // on the envelope, which old readers already accept additional fields on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seq: Option<u64>,
}

impl Observation {
    fn decode(row: &JournalEntry) -> RuntimeResult<Self> {
        let mut obs: Self =
            serde_json::from_str(&row.body).map_err(|_| error("OPERATION_STORAGE"))?;
        obs.request.seq = obs.seq.or(obs.request.seq);
        if obs.request.call_id != obs.summary.call_id {
            return Err(error("OPERATION_STORAGE"));
        }
        Ok(obs)
    }
}

pub(super) fn valid_call_id(id: &str) -> bool {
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

fn apply(receipt: &mut OperationReceipt, items: Vec<Item>) {
    if let Some(failure) = receipt.failure.as_mut() {
        failure.actions = if items.iter().any(|i| !i.summary.tracking_stopped) {
            vec![
                RecoveryAction::ReviewEvidence,
                RecoveryAction::StopTracking,
                RecoveryAction::CopyDiagnostic,
            ]
        } else {
            vec![RecoveryAction::CopyDiagnostic]
        };
    }
    receipt.tool_review = items.first().map(|i| i.summary.clone());
    receipt.tool_reviews = Some(items);
}

impl Store {
    async fn observations(
        &self,
        id: &str,
        review_id: &str,
        through: i64,
        limit: i64,
    ) -> RuntimeResult<Vec<JournalEntry>> {
        self.journal
            .page(
                &self.principal.tenant_id,
                &self.principal.user_id,
                JournalQuery {
                    category: FIRST.into(),
                    second_category: Some(ADDITIONAL.into()),
                    channel: self.channel(id),
                    item: review_id.into(),
                    through,
                    reverse: true,
                    limit,
                    ..Default::default()
                },
            )
            .await
    }

    /// v1 always describes the first actual attempt. Other attempts are
    /// independent, even if the provider reused a call id in a later step.
    pub(super) async fn restore_reviews(
        &self,
        record: &Record,
        mut attempts: attempts::Attempts,
    ) -> RuntimeResult<OperationReceipt> {
        let mut receipt = record.receipt.clone();
        receipt.status = Status::Unknown;
        receipt.session_created_at_ms = Some(record.session_created);
        if receipt
            .failure
            .as_ref()
            .is_none_or(|f| f.code != "TOOL_OUTCOME_UNKNOWN")
        {
            let mut failure = FailureInfo::new(FailureDomain::Tool, "TOOL_OUTCOME_UNKNOWN")
                .operation(&receipt.operation_id);
            failure.diagnostic_id = record.attempt.clone();
            receipt.failure = Some(failure);
        }
        let mut seen = BTreeSet::new();
        let mut through = i64::MAX;
        const BATCH: i64 = 64;
        while seen.len() < attempts.items.len() {
            let rows = self
                .observations(&receipt.operation_id, "", through, BATCH)
                .await?;
            for row in &rows {
                let obs = Observation::decode(row)?;
                let index = if row.category == FIRST {
                    0
                } else {
                    let seq = obs.request.seq.ok_or_else(|| error("OPERATION_STORAGE"))?;
                    attempts
                        .items
                        .binary_search_by_key(&seq, |i| i.seq)
                        .ok()
                        .filter(|&i| i != 0)
                        .ok_or_else(|| error("OPERATION_STORAGE"))?
                };
                let item = &mut attempts.items[index];
                if receipt.session_id.as_ref() != Some(&obs.request.session_id)
                    || item.summary.call_id != obs.request.call_id
                    || obs.request.seq.is_some_and(|seq| seq != item.seq)
                {
                    return Err(error("OPERATION_STORAGE"));
                }
                if seen.insert(index) {
                    item.summary = obs.summary;
                    receipt.revision = receipt.revision.max(Some(row.seq as u64));
                }
                through = row.seq - 1;
            }
            if rows.len() < BATCH as usize {
                break;
            }
        }
        apply(&mut receipt, attempts.items);
        Ok(receipt)
    }
}

fn select(items: &[Item], request: &Request) -> RuntimeResult<usize> {
    let mut matching = items.iter().enumerate().filter(|(_, item)| {
        item.summary.call_id == request.call_id && request.seq.is_none_or(|seq| seq == item.seq)
    });
    // Old clients can only see the first result. Never infer a target for
    // a duplicate call id, even if only one of the attempts is still open.
    match (matching.next(), matching.next()) {
        (Some((i, _)), None) if i == 0 || request.seq.is_some() => Ok(i),
        _ => Err(error("STALE_OPERATION")),
    }
}

impl Operations {
    pub(super) async fn session_visible(
        &self,
        store: &Store,
        sid: &str,
        owner: &str,
        created: u64,
    ) -> RuntimeResult<bool> {
        let p = &store.principal;
        Ok(self
            .rt
            .read_session_header(sid)
            .await
            .map_err(|_| error("OPERATION_STORAGE"))?
            .is_some_and(|h| {
                h.visibility.is_public()
                    && h.created_at_ms == created
                    && h.tenant_id == owner
                    && (p.is_platform_superadmin() || owner == p.tenant_id)
            }))
    }

    // A session may disappear or be re-created while the event and
    // observation pages are in flight. Check the same instance at egress.
    async fn check_review_scope(&self, store: &Store, record: &Record) -> RuntimeResult<()> {
        let sid = record
            .receipt
            .session_id
            .as_deref()
            .ok_or_else(|| error("OPERATION_STORAGE"))?;
        if !self
            .session_visible(store, sid, &record.session_owner, record.session_created)
            .await?
            || !store.authorized()
        {
            return Err(error("STALE_OPERATION"));
        }
        Ok(())
    }

    pub(super) async fn current_reviews(
        &self,
        store: &Store,
        record: &Record,
        attempts: attempts::Attempts,
    ) -> RuntimeResult<OperationReceipt> {
        let receipt = store.restore_reviews(record, attempts).await?;
        self.check_review_scope(store, record).await?;
        Ok(receipt)
    }

    pub(super) async fn review(
        &self,
        store: &Store,
        id: &str,
        mut request: Request,
    ) -> RuntimeResult<OperationReceipt> {
        validate(&mut request)?;
        if !valid_operation_id(id) {
            return Err(error("INVALID_OPERATION"));
        }
        let p = &store.principal;
        // Read journal revision before the scoped receipt so a racing update
        // either wins the observation lookup or invalidates this transaction.
        for _ in 0..32 {
            let (revision, body) = store
                .journal
                .load(&p.tenant_id, &p.user_id)
                .await?
                .unwrap_or_else(|| (0, "{}".into()));
            let sid = &request.session_id;
            let (owner, created) = self.session(store, sid, false).await?;
            let record = store
                .lookup(id)
                .await?
                .filter(|r| {
                    attempts::candidate(r)
                        && r.receipt.session_id.as_deref() == Some(sid)
                        && r.session_created == created
                        && r.session_owner == owner
                })
                .ok_or_else(|| error("STALE_OPERATION"))?;
            let attempts = self.attempts(store, sid, &[&record]).await?.remove(0);
            if attempts.items.is_empty() {
                return Err(error("STALE_OPERATION"));
            }
            let mut receipt = store.restore_reviews(&record, attempts).await?;
            if let Some(row) = store
                .observations(id, &request.review_id, i64::MAX, 1)
                .await?
                .first()
            {
                if Observation::decode(row)?.request != request {
                    return Err(error("OPERATION_CONFLICT"));
                }
                if Some(row.seq as u64) > receipt.revision {
                    continue;
                }
                self.check_review_scope(store, &record).await?;
                return Ok(receipt);
            }
            let items = receipt
                .tool_reviews
                .as_mut()
                .ok_or_else(|| error("STALE_OPERATION"))?;
            let index = select(items, &request)?;
            let summary = &mut items[index].summary;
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
            let mut observed = Observation {
                request: request.clone(),
                summary: summary.clone(),
                seq: None,
            };
            if index == 0 {
                observed.seq = observed.request.seq.take();
            }
            let batch = JournalBatch {
                due: super::recovery::due(&body)?,
                expected_revision: revision,
                body,
                append: vec![JournalEntry {
                    category: if index == 0 { FIRST } else { ADDITIONAL }.into(),
                    seq,
                    channel: store.channel(id),
                    item: request.review_id.clone(),
                    body: serde_json::to_string(&observed)
                        .map_err(|_| error("OPERATION_STORAGE"))?,
                }],
                ..Default::default()
            };
            self.check_review_scope(store, &record).await?;
            if store
                .journal
                .compare_and_append(&p.tenant_id, &p.user_id, batch)
                .await?
            {
                receipt.revision = Some(seq as u64);
                let updated = std::mem::take(items);
                apply(&mut receipt, updated);
                self.check_review_scope(store, &record).await?;
                return Ok(receipt);
            }
        }
        Err(error("OPERATION_STORAGE"))
    }
}
