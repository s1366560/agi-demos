//! The journal retains unread notices. This small projection tracks their
//! counts by conversation and originating Bot. Changing mute is a read filter.
use super::{Account, Owner, Result, Store};
use agistack_runtime::journal::JournalQuery;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Unread(BTreeMap<String, Conversation>);

#[derive(Default, Serialize, Deserialize)]
struct Conversation {
    latest: i64,
    sources: BTreeMap<String, u64>,
}

impl Unread {
    pub(super) fn add(&mut self, channel: &str, source: &str, seq: i64) {
        let conversation = self.0.entry(channel.into()).or_default();
        conversation.latest = conversation.latest.max(seq);
        *conversation.sources.entry(source.into()).or_default() += 1;
    }

    pub(crate) fn count(&self, a: &Account) -> u32 {
        self.0
            .values()
            .flat_map(|v| &v.sources)
            .filter(|(source, _)| a.bots.get(*source).is_none_or(|b| b.muted != Some(true)))
            .fold(0u32, |total, (_, count)| {
                total.saturating_add(u32::try_from(*count).unwrap_or(u32::MAX))
            })
    }

    pub(crate) fn by_conversation(&self, a: &Account) -> BTreeMap<String, u32> {
        let mut out = BTreeMap::new();
        for (channel, conv) in &self.0 {
            let total = conv
                .sources
                .iter()
                .filter(|(source, _)| a.bots.get(*source).is_none_or(|b| b.muted != Some(true)))
                .fold(0u32, |acc, (_, count)| {
                    acc.saturating_add(u32::try_from(*count).unwrap_or(u32::MAX))
                });
            if total > 0 {
                out.insert(channel.clone(), total);
            }
        }
        out
    }

    // A legacy account can be read by several workers at once. The enclosing
    // compare-and-append commits these pages only for the revision we loaded.
    pub(super) async fn rebuild(store: &Store, key: &Owner, a: &Account) -> Result<Self> {
        let mut index = Self::default();
        store
            .visit_notices(key, "", 0, a.journal_seq, |channel, source, seq| {
                if seq > a.read.get(channel).copied().unwrap_or_default() {
                    index.add(channel, source, seq);
                }
            })
            .await?;
        Ok(index)
    }

    pub(super) async fn advance(
        &mut self,
        store: &Store,
        key: &Owner,
        channel: &str,
        after: i64,
        through: i64,
    ) -> Result<()> {
        let Some(current) = self.0.get_mut(channel) else {
            return Ok(());
        };
        if through >= current.latest {
            self.0.remove(channel);
            return Ok(());
        }
        store
            .visit_notices(key, channel, after, through, |_, source, _| {
                if let Some(count) = current.sources.get_mut(source) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        current.sources.remove(source);
                    }
                }
            })
            .await
    }
}

impl Store {
    async fn visit_notices(
        &self,
        key: &Owner,
        channel: &str,
        mut after: i64,
        through: i64,
        mut visit: impl FnMut(&str, &str, i64),
    ) -> Result<()> {
        while after < through {
            let rows = self
                .journal_rows(
                    key,
                    JournalQuery {
                        category: "notice".into(),
                        channel: channel.into(),
                        after,
                        through,
                        limit: 256,
                        ..Default::default()
                    },
                )
                .await?;
            let full = rows.len() == 256;
            for row in rows {
                after = row.seq;
                visit(&row.channel, &row.body, row.seq);
            }
            if !full {
                break;
            }
        }
        Ok(())
    }
}
