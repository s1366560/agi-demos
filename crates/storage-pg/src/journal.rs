//! Generic plugin state on the same preflighted pool as the other Cloud stores.
use crate::{
    plugin_registry::artifacts::{lock_active_artifacts_for_admission, ArtifactAdmissionError},
    PgStore,
};
mod publication;
use agistack_runtime::{
    journal::{DueKey, JournalBatch, JournalEntry, JournalQuery, JournalRetention, JournalScope},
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

    async fn policy_in_use(
        &self,
        plugin: &str,
        spec: &JournalRetention,
        artifact: &str,
    ) -> RuntimeResult<bool> {
        let mut conn = self.0.acquire().await.map_err(failure)?;
        referenced(&mut conn, plugin, spec, artifact).await
    }

    async fn prepare_policies(
        &self,
        plugin: &str,
        spec: &JournalRetention,
        retire: &[String],
        install: Option<&str>,
        ticket: &str,
    ) -> RuntimeResult<bool> {
        self.prepare(plugin, spec, retire, install, ticket).await
    }
    async fn settle_policies(
        &self,
        plugin: &str,
        spec: &JournalRetention,
        ticket: &str,
        committed: bool,
    ) -> RuntimeResult<()> {
        self.settle(plugin, spec, ticket, committed).await
    }
    async fn transition_policies(
        &self,
        plugin: &str,
        spec: &JournalRetention,
        retire: &[String],
        install: Option<&str>,
    ) -> RuntimeResult<bool> {
        let mut tx = self.0.begin().await.map_err(failure)?;
        // Lock in deterministic order, including when both slots are removed.
        // A separate statement after the lock sees every first claim that won.
        let keys: std::collections::BTreeSet<_> =
            retire.iter().map(String::as_str).chain(install).collect();
        for artifact in keys {
            let state = if install == Some(artifact) {
                "open"
            } else {
                "retired"
            };
            sqlx::query("INSERT INTO plugin_journal_state(plugin_id,tenant,owner,rev,body) VALUES ($1,'','',1,$2)
                ON CONFLICT(plugin_id,tenant,owner) DO UPDATE SET body=EXCLUDED.body, rev=plugin_journal_state.rev+1")
                .bind(policy_key(plugin,spec.project.as_deref(),artifact)?).bind(state)
                .execute(&mut *tx).await.map_err(failure)?;
        }
        for artifact in retire {
            if referenced(&mut tx, plugin, spec, artifact).await? {
                return Ok(false);
            }
        }
        tx.commit().await.map_err(failure)?;
        Ok(true)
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
        if let Some((project, artifact)) = &b.policy_admission {
            if let Some(project_id) = project.as_deref() {
                lock_active_artifacts_for_admission(&mut tx, project_id, &[(&k.plugin, artifact)])
                    .await
                    .map_err(|err| match err {
                        ArtifactAdmissionError::NotActive { .. } => {
                            RuntimeError::Other("policy admission closed".into())
                        }
                        ArtifactAdmissionError::Storage(sql_err) => failure(sql_err),
                    })?;
            }
            let key = policy_key(&k.plugin, project.as_deref(), artifact)?;
            // A missing row is an existing deployment upgraded in place.
            sqlx::query("INSERT INTO plugin_journal_state(plugin_id,tenant,owner,rev,body) VALUES ($1,'','',1,'open')
                ON CONFLICT(plugin_id,tenant,owner) DO NOTHING")
                .bind(&key).execute(&mut *tx).await.map_err(failure)?;
            let state:String=sqlx::query_scalar("SELECT body FROM plugin_journal_state WHERE plugin_id=$1 AND tenant='' AND owner='' FOR SHARE")
                .bind(key).fetch_one(&mut *tx).await.map_err(failure)?;
            if state != "open" {
                // Release FOR SHARE before the caller starts reconciliation.
                tx.rollback().await.map_err(failure)?;
                return Err(RuntimeError::Other("policy admission closed".into()));
            }
        }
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

// Reserved host namespace, independent of owner CAS revisions and due work.
fn policy_key(plugin: &str, project: Option<&str>, artifact: &str) -> RuntimeResult<String> {
    if plugin.is_empty() || project == Some("") || artifact.is_empty() {
        return Err(RuntimeError::Other("invalid policy key".into()));
    }
    Ok(format!(
        ":policy:{}",
        serde_json::json!([plugin, project, artifact])
    ))
}

async fn referenced(
    conn: &mut sqlx::PgConnection,
    plugin: &str,
    spec: &JournalRetention,
    artifact: &str,
) -> RuntimeResult<bool> {
    use futures::TryStreamExt;
    let invalid = || RuntimeError::Other("invalid policy retention record".into());
    if artifact.is_empty() || spec.project.as_deref() == Some("") {
        return Err(invalid());
    }
    // One MVCC snapshot, independent of each owner's display history.
    // Pre-project records are considered in every project until superseded.
    // Both explicit null (unsigned) and signed checkpoints are supported.
    // Only retention metadata leaves the database. Definitions, prompts,
    // results and callers never leave the owner-scoped journal.
    let mut rows = sqlx::query_as::<_, (String, serde_json::Value)>(
        "WITH latest AS (
                SELECT DISTINCT ON (tenant, owner, channel, body::jsonb->>'project')
                       channel, body::jsonb AS entry
                FROM plugin_journal_entries j
                WHERE plugin_id = $1 AND category = $2
                  AND ($3::text IS NULL OR body::jsonb->>'project' IS NULL
                       OR body::jsonb->>'project' = $3)
                  AND (body::jsonb->>'project' IS NOT NULL OR NOT EXISTS (
                      SELECT 1 FROM plugin_journal_entries newer
                      WHERE (newer.plugin_id,newer.category,newer.tenant,newer.owner,newer.channel)
                          = (j.plugin_id,j.category,j.tenant,j.owner,j.channel)
                        AND newer.seq > j.seq))
                ORDER BY tenant, owner, channel, body::jsonb->>'project', seq DESC
             )
             SELECT channel, jsonb_build_object(
                 'run_id', entry->'run_id',
                 'status', entry->'status',
                 'unsigned', entry->'checkpoint' = 'null'::jsonb,
                 'artifact', entry->'checkpoint'->'artifact'
             ) FROM latest",
    )
    .bind(plugin)
    .bind(spec.category)
    .bind(spec.project.as_deref())
    .fetch(&mut *conn);
    while let Some((channel, row)) = rows.try_next().await.map_err(failure)? {
        if channel.is_empty() || row["run_id"] != channel {
            return Err(invalid());
        }
        if row["unsigned"] == true {
            continue;
        }
        let digest = row["artifact"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?;
        let status = row["status"].as_str().ok_or_else(invalid)?;
        if spec.active.contains(&status) {
            if digest == artifact {
                return Ok(true);
            }
        } else if !spec.terminal.contains(&status) {
            return Err(invalid());
        }
    }
    Ok(false)
}
