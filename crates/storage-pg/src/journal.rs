//! Generic plugin state on the same preflighted pool as the other Cloud stores.
use crate::PgStore;
use agistack_runtime::{
    journal::{DueKey, JournalBatch, JournalEntry, JournalQuery, JournalScope},
    RuntimeError, RuntimeResult, ScopedJournalPort,
};
use async_trait::async_trait;
use sqlx::PgPool;

fn failure(e: sqlx::Error) -> RuntimeError {
    tracing::warn!(%e,"PostgreSQL journal failed");
    RuntimeError::Other("storage unavailable".into())
}
fn check(scope: &JournalScope) -> RuntimeResult<()> {
    if !(scope.check)() {
        return Err(RuntimeError::Other("journal grant revoked".into()));
    }
    Ok(())
}

#[derive(Clone)]
pub struct PgJournal(PgPool);
impl PgStore {
    pub fn journal(&self) -> PgJournal {
        PgJournal(self.pool.clone())
    }
}
#[async_trait]
impl ScopedJournalPort for PgJournal {
    fn shared_scheduling(&self) -> bool {
        true
    }

    async fn load(&self, k: JournalScope) -> RuntimeResult<Option<(i64, String)>> {
        check(&k)?;
        sqlx::query_as("SELECT rev,body FROM plugin_journal_state WHERE plugin_id=$1 AND tenant=$2 AND owner=$3")
            .bind(k.plugin).bind(k.tenant).bind(k.user).fetch_optional(&self.0).await.map_err(failure)
    }

    async fn page(&self, k: JournalScope, q: JournalQuery) -> RuntimeResult<Vec<JournalEntry>> {
        check(&k)?;
        let order = if q.reverse { "DESC" } else { "ASC" };
        let rows: Vec<(String, i64, String, String, String)> = sqlx::query_as(&format!(
            "SELECT category,seq,channel,item,body FROM plugin_journal_entries
            WHERE plugin_id=$1 AND tenant=$2 AND owner=$3 AND category IN ($4,$5)
            AND ($6='' OR channel=$6) AND ($7='' OR item=$7) AND seq>$8 AND seq<=$9
            ORDER BY seq {order}, category LIMIT $10"
        ))
        .bind(k.plugin)
        .bind(k.tenant)
        .bind(k.user)
        .bind(q.category)
        .bind(q.second_category)
        .bind(q.channel)
        .bind(q.item)
        .bind(q.after)
        .bind(q.through)
        .bind(q.limit)
        .fetch_all(&self.0)
        .await
        .map_err(failure)?;
        Ok(rows
            .into_iter()
            .map(|(category, seq, channel, item, body)| JournalEntry {
                category,
                seq,
                channel,
                item,
                body,
            })
            .collect())
    }

    async fn due(
        &self,
        plugin: &str,
        now: i64,
        after: Option<DueKey>,
    ) -> RuntimeResult<Vec<DueKey>> {
        let a = after.unwrap_or(DueKey {
            due: i64::MIN,
            tenant: String::new(),
            user: String::new(),
        });
        let rows:Vec<(i64,String,String)>=sqlx::query_as("SELECT due,tenant,owner FROM plugin_journal_state WHERE plugin_id=$1
            AND due<=LEAST($2,FLOOR(EXTRACT(EPOCH FROM clock_timestamp())*1000)::BIGINT) AND (due,tenant,owner)>($3,$4,$5)
            ORDER BY due,tenant,owner LIMIT 128").bind(plugin).bind(now).bind(a.due).bind(a.tenant).bind(a.user)
            .fetch_all(&self.0).await.map_err(failure)?;
        Ok(rows
            .into_iter()
            .map(|(due, tenant, user)| DueKey { due, tenant, user })
            .collect())
    }

    async fn compare_and_append(&self, k: JournalScope, b: JournalBatch) -> RuntimeResult<bool> {
        let mut tx = self.0.begin().await.map_err(failure)?;
        check(&k)?;
        if let Some(ticket) = &b.publication {
            let valid=sqlx::query_scalar::<_,i64>("SELECT rev FROM plugin_journal_state WHERE plugin_id=$1 AND tenant='' AND owner='' AND body=$2 FOR SHARE")
                .bind(ticket.namespace()).bind(ticket.code()).fetch_optional(&mut *tx).await.map_err(failure)?;
            if valid != Some(ticket.revision()) {
                return Err(RuntimeError::Other("worker publication changed".into()));
            }
        }
        let q=if b.expected_revision==0 {
            sqlx::query("INSERT INTO plugin_journal_state(plugin_id,tenant,owner,rev,due,body) VALUES ($1,$2,$3,1,$4,$5)
                ON CONFLICT(plugin_id,tenant,owner) DO NOTHING")
        }else{
            sqlx::query("UPDATE plugin_journal_state SET rev=rev+1,due=$4,body=$5 WHERE plugin_id=$1 AND tenant=$2 AND owner=$3 AND rev=$6")
        }.bind(&k.plugin).bind(&k.tenant).bind(&k.user).bind(b.due).bind(b.body);
        let q = if b.expected_revision == 0 {
            q
        } else {
            q.bind(b.expected_revision)
        };
        if q.execute(&mut *tx).await.map_err(failure)?.rows_affected() != 1 {
            return Ok(false);
        }
        check(&k)?;
        for (category, channel, seq) in b.trim {
            sqlx::query("DELETE FROM plugin_journal_entries WHERE plugin_id=$1 AND tenant=$2 AND owner=$3 AND category=$4 AND channel=$5 AND seq<=$6")
                .bind(&k.plugin).bind(&k.tenant).bind(&k.user).bind(category).bind(channel).bind(seq)
                .execute(&mut *tx).await.map_err(failure)?;
        }
        for e in b.append {
            sqlx::query("INSERT INTO plugin_journal_entries(plugin_id,tenant,owner,category,seq,channel,item,body)
                VALUES ($1,$2,$3,$4,$5,$6,$7,$8)").bind(&k.plugin).bind(&k.tenant).bind(&k.user)
                .bind(e.category).bind(e.seq).bind(e.channel).bind(e.item).bind(e.body)
                .execute(&mut *tx).await.map_err(failure)?;
        }
        check(&k)?;
        if let Some(expiry) = b.expires_at {
            if !sqlx::query_scalar::<_, bool>(
                "SELECT FLOOR(EXTRACT(EPOCH FROM clock_timestamp())*1000)::BIGINT < $1",
            )
            .bind(expiry)
            .fetch_one(&mut *tx)
            .await
            .map_err(failure)?
            {
                return Ok(false);
            }
        }
        tx.commit().await.map_err(failure)?;
        Ok(true)
    }
}
