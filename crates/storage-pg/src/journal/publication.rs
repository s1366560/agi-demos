//! Serialize a signed package publication with admissions without holding a
//! pool connection across a filesystem operation. Only the profile owning
//! the exact durable ticket can settle its prepared rows.
use super::*;
use std::collections::BTreeMap;

fn invalid() -> RuntimeError {
    RuntimeError::Other("policy publication unresolved".into())
}

fn receipt_key(plugin: &str, spec: &JournalRetention, ticket: &str) -> RuntimeResult<String> {
    if ticket.len() != 64 || !ticket.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    Ok(format!(
        ":publication:{}",
        serde_json::json!([plugin, spec.project, ticket])
    ))
}

async fn insert(conn: &mut sqlx::PgConnection, key: &str, body: &str) -> RuntimeResult<bool> {
    Ok(sqlx::query(
        "INSERT INTO plugin_journal_state(plugin_id,tenant,owner,rev,body)
        VALUES ($1,'','',1,$2) ON CONFLICT DO NOTHING",
    )
    .bind(key)
    .bind(body)
    .execute(conn)
    .await
    .map_err(failure)?
    .rows_affected()
        == 1)
}

async fn lock(conn: &mut sqlx::PgConnection, key: &str) -> RuntimeResult<String> {
    sqlx::query_scalar(
        "SELECT body FROM plugin_journal_state
        WHERE plugin_id=$1 AND tenant='' AND owner='' FOR UPDATE",
    )
    .bind(key)
    .fetch_one(conn)
    .await
    .map_err(failure)
}

async fn replace(
    conn: &mut sqlx::PgConnection,
    key: &str,
    old: &str,
    new: &str,
) -> RuntimeResult<()> {
    let n = sqlx::query(
        "UPDATE plugin_journal_state SET body=$3,rev=rev+1
        WHERE plugin_id=$1 AND tenant='' AND owner='' AND body=$2",
    )
    .bind(key)
    .bind(old)
    .bind(new)
    .execute(conn)
    .await
    .map_err(failure)?
    .rows_affected();
    if n != 1 {
        return Err(invalid());
    }
    Ok(())
}

impl PgJournal {
    pub(super) async fn prepare(
        &self,
        plugin: &str,
        spec: &JournalRetention,
        retire: &[String],
        install: Option<&str>,
        ticket: &str,
    ) -> RuntimeResult<bool> {
        let receipt = receipt_key(plugin, spec, ticket)?;
        let mut tx = self.0.begin().await.map_err(failure)?;
        if !insert(&mut tx, &receipt, "preparing").await? {
            return Err(invalid());
        }
        let mut changes = BTreeMap::new();
        for artifact in retire.iter().map(String::as_str).chain(install) {
            let key = policy_key(plugin, spec.project.as_deref(), artifact)?;
            let next = if install == Some(artifact) {
                "open"
            } else {
                "retired"
            };
            if changes.insert(key, next.to_owned()).is_some() {
                return Err(invalid());
            }
        }
        if changes.is_empty() {
            return Err(invalid());
        }
        // Stable order across both uninstall slots. A competing owner of
        // any slot aborts the whole transaction, never just one row.
        for (key, target) in &mut changes {
            insert(&mut tx, key, "open").await?;
            let old = lock(&mut tx, key).await?;
            if !matches!(old.as_str(), "open" | "retired") {
                return Err(invalid());
            }
            *target = format!("pending:{ticket}:{old}:{target}");
            replace(&mut tx, key, &old, target).await?;
        }
        for artifact in retire {
            if referenced(&mut tx, plugin, spec, artifact).await? {
                return Ok(false);
            }
        }
        let body = serde_json::to_string(&changes).map_err(|_| invalid())?;
        replace(&mut tx, &receipt, "preparing", &body).await?;
        tx.commit().await.map_err(failure)?;
        Ok(true)
    }

    pub(super) async fn settle(
        &self,
        plugin: &str,
        spec: &JournalRetention,
        ticket: &str,
        committed: bool,
    ) -> RuntimeResult<()> {
        let receipt = receipt_key(plugin, spec, ticket)?;
        let mut tx = self.0.begin().await.map_err(failure)?;
        // A lost prepare response can arrive after the local undo. Serialize
        // against that transaction even if it has not yet inserted its row.
        if !committed {
            insert(&mut tx, &receipt, "aborted").await?;
        }
        let state = lock(&mut tx, &receipt).await?;
        let final_state = if committed { "committed" } else { "aborted" };
        if state != final_state {
            let changes: BTreeMap<String, String> =
                serde_json::from_str(&state).map_err(|_| invalid())?;
            if changes.is_empty() {
                return Err(invalid());
            }
            sqlx::query("SELECT set_config('agistack.policy_nonce',$1,true)")
                .bind(ticket)
                .execute(&mut *tx)
                .await
                .map_err(failure)?;
            for (key, expected) in changes {
                let parts: Vec<_> = expected.split(':').collect();
                let ["pending", owner, old, target] = parts.as_slice() else {
                    return Err(invalid());
                };
                if *owner != ticket
                    || !matches!(*old, "open" | "retired")
                    || !matches!(*target, "open" | "retired")
                {
                    return Err(invalid());
                }
                replace(
                    &mut tx,
                    &key,
                    &expected,
                    if committed { target } else { old },
                )
                .await?;
            }
            replace(&mut tx, &receipt, &state, final_state).await?;
        }
        tx.commit().await.map_err(failure)?;
        Ok(())
    }
}
