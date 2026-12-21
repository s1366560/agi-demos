//! Read-only discovery. Never invoke command, remote status, recovery or
//! checkpoint paths. Pagination limits raw receipts, including filtered ones.
use super::{
    attempts, error, store::RECEIPT, valid_operation_id, Operations, Record, RuntimeResult, Sha256,
    Store,
};
use agistack_contracts::recovery::{AgentToolOutcome, PendingToolReview, PendingToolReviewPage};
use agistack_plugin_sdk::native::journal::JournalQuery;
use sha2::Digest;
use std::collections::BTreeMap;

impl Store {
    async fn clock(&self) -> RuntimeResult<i64> {
        Ok(self
            .journal
            .load(&self.principal.tenant_id, &self.principal.user_id)
            .await?
            .map_or(0, |(rev, _)| rev))
    }

    // The fingerprint catches stale cursors across account/project changes.
    // Access is always enforced independently by the journal and session.
    fn cursor(&self, clock: i64, through: i64) -> String {
        let p = &self.principal;
        let scope = serde_json::json!([p.tenant_id, p.user_id, self.project, clock, through]);
        format!("{clock}.{through}.{:x}", Sha256::digest(scope.to_string()))
    }

    fn through(&self, clock: i64, cursor: Option<&str>) -> RuntimeResult<i64> {
        let Some(cursor) = cursor else {
            return Ok(clock);
        };
        let invalid = || error("INVALID_OPERATION");
        let mut parts = cursor.split('.');
        let at = parts
            .next()
            .and_then(|v| v.parse::<i64>().ok())
            .ok_or_else(invalid)?;
        let through = parts
            .next()
            .and_then(|v| v.parse::<i64>().ok())
            .ok_or_else(invalid)?;
        if !(1..=at).contains(&through) || self.cursor(at, through) != cursor {
            return Err(invalid());
        }
        if at != clock {
            return Err(error("STALE_OPERATION"));
        }
        Ok(through)
    }
}

impl Operations {
    pub(super) async fn pending(
        &self,
        store: &Store,
        cursor: Option<&str>,
        limit: Option<&str>,
    ) -> RuntimeResult<PendingToolReviewPage> {
        let p = &store.principal;
        let limit = limit
            .unwrap_or("32")
            .parse::<i64>()
            .ok()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| error("INVALID_OPERATION"))?;
        let clock = store.clock().await?;
        let through = store.through(clock, cursor)?;
        let rows = store
            .journal
            .page(
                &p.tenant_id,
                &p.user_id,
                JournalQuery {
                    category: RECEIPT.into(),
                    through,
                    reverse: true,
                    limit: limit + 1,
                    ..Default::default()
                },
            )
            .await?;
        let next_cursor = rows
            .get(limit as usize)
            .map(|row| store.cursor(clock, row.seq));
        let mut groups = BTreeMap::<_, Vec<Record>>::new();
        for row in rows.into_iter().take(limit as usize) {
            let Some((project, id)) = row.channel.rsplit_once(':') else {
                continue;
            };
            if project != store.project || !valid_operation_id(id) {
                continue;
            }
            let record: Record =
                serde_json::from_str(&row.body).map_err(|_| error("OPERATION_STORAGE"))?;
            if record.receipt.operation_id != id
                || record.receipt.session_id.as_deref() != Some(&row.item)
                || record.receipt.revision != Some(row.seq as u64)
            {
                return Err(error("OPERATION_STORAGE"));
            }
            if attempts::candidate(&record) && record.sender.is_none() {
                groups
                    .entry((
                        row.item,
                        record.session_owner.clone(),
                        record.session_created,
                    ))
                    .or_default()
                    .push(record);
            }
        }
        let mut items = Vec::new();
        for ((sid, owner, created), records) in groups {
            if !self.session_visible(store, &sid, &owner, created).await? {
                continue;
            }
            let targets = records.iter().collect::<Vec<_>>();
            let results = self.attempts(store, &sid, &targets).await?;
            let start = items.len();
            for (record, attempts) in records.iter().zip(results) {
                if attempts.items.is_empty() {
                    continue;
                }
                let receipt = store.restore_reviews(record, attempts).await?;
                let revision = receipt.revision.ok_or_else(|| error("OPERATION_STORAGE"))?;
                for item in receipt.tool_reviews.into_iter().flatten() {
                    if item.summary.tracking_stopped
                        || !matches!(
                            item.summary.outcome,
                            None | Some(AgentToolOutcome::Uncertain)
                        )
                    {
                        continue;
                    }
                    items.push(PendingToolReview {
                        session_id: sid.clone(),
                        session_created_at_ms: created,
                        operation_id: receipt.operation_id.clone(),
                        revision,
                        turn: item.turn,
                        step: item.step,
                        seq: item.seq,
                        call_id: item.summary.call_id,
                        outcome: item.summary.outcome,
                    });
                }
            }
            if items.len() > start && !self.session_visible(store, &sid, &owner, created).await? {
                items.truncate(start);
            }
        }
        // Receipt settlement can replace and move a row past the cursor. A
        // changed revision invalidates this snapshot, avoiding silent gaps.
        if store.clock().await? != clock {
            return Err(error("STALE_OPERATION"));
        }
        Ok(PendingToolReviewPage { items, next_cursor })
    }
}
