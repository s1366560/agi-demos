//! Journal storage shares the Host's WAL readers and serialized writer.
use crate::{pool::SqliteDb, SqliteStore};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_runtime::{
    journal::{DueKey, JournalBatch, JournalEntry, JournalQuery, JournalScope},
    RuntimeError, RuntimeResult, ScopedJournalPort,
};
use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

pub(crate) fn migrate(c: &mut Connection) -> CoreResult<()> {
    let mut run = || -> rusqlite::Result<()> {
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version >= 6 {
            return Ok(());
        }
        tx.execute_batch(include_str!("journal_v6.sql"))?;
        for (table, new, columns) in [
            (
                "bot_accounts_v1",
                "plugin_journal_state",
                "tenant,owner,rev,due,body",
            ),
            (
                "bot_journal_v2",
                "plugin_journal_entries",
                "tenant,owner,category,seq,channel,item,body",
            ),
        ] {
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                [table],
                |row| row.get::<_, bool>(0),
            )? {
                tx.execute_batch(&format!("INSERT INTO {new}(plugin_id,{columns}) SELECT 'agistack.bot',{columns} FROM {table}"))?;
                for op in ["INSERT", "UPDATE", "DELETE"] {
                    tx.execute_batch(&format!("CREATE TRIGGER retired_{table}_{op} BEFORE {op} ON {table} BEGIN SELECT RAISE(ABORT,'legacy journal is read-only after migration'); END;"))?;
                }
            }
        }
        tx.pragma_update(None, "user_version", 6)?;
        tx.commit()
    };
    run().map_err(db_error)
}

fn db_error(e: rusqlite::Error) -> CoreError {
    CoreError::Storage(format!("SQLite journal: {e}"))
}
fn failure(e: CoreError) -> RuntimeError {
    tracing::warn!(%e,"SQLite journal failed");
    RuntimeError::Other("storage unavailable".into())
}
fn check(scope: &JournalScope) -> CoreResult<()> {
    if !(scope.check)() {
        return Err(CoreError::Storage("journal grant revoked".into()));
    }
    Ok(())
}

#[derive(Clone)]
pub struct SqliteJournal(SqliteDb);
impl SqliteStore {
    pub fn journal(&self) -> SqliteJournal {
        SqliteJournal(self.db.clone())
    }
}
#[async_trait]
impl ScopedJournalPort for SqliteJournal {
    async fn load(&self, k: JournalScope) -> RuntimeResult<Option<(i64, String)>> {
        self.0.read_async(move|db|{
            check(&k)?;
            db.query_row("SELECT rev,body FROM plugin_journal_state WHERE plugin_id=?1 AND tenant=?2 AND owner=?3",
                params![k.plugin,k.tenant,k.user],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(db_error)
        }).await.map_err(failure)
    }

    async fn page(&self, k: JournalScope, q: JournalQuery) -> RuntimeResult<Vec<JournalEntry>> {
        self.0
            .read_async(move |db| {
                check(&k)?;
                let order = if q.reverse { "DESC" } else { "ASC" };
                let mut stmt = db
                    .prepare(&format!(
                        "SELECT category,seq,channel,item,body FROM plugin_journal_entries
                WHERE plugin_id=?1 AND tenant=?2 AND owner=?3 AND category IN (?4,?5)
                AND (?6='' OR channel=?6) AND (?7='' OR item=?7) AND seq>?8 AND seq<=?9
                ORDER BY seq {order}, category LIMIT ?10"
                    ))
                    .map_err(db_error)?;
                let rows = stmt
                    .query_map(
                        params![
                            k.plugin,
                            k.tenant,
                            k.user,
                            q.category,
                            q.second_category,
                            q.channel,
                            q.item,
                            q.after,
                            q.through,
                            q.limit
                        ],
                        |r| {
                            Ok(JournalEntry {
                                category: r.get(0)?,
                                seq: r.get(1)?,
                                channel: r.get(2)?,
                                item: r.get(3)?,
                                body: r.get(4)?,
                            })
                        },
                    )
                    .map_err(db_error)?;
                rows.collect::<rusqlite::Result<_>>().map_err(db_error)
            })
            .await
            .map_err(failure)
    }

    async fn due(
        &self,
        plugin: &str,
        now: i64,
        after: Option<DueKey>,
    ) -> RuntimeResult<Vec<DueKey>> {
        let plugin = plugin.to_string();
        self.0.read_async(move|db|{
            let mut stmt=db.prepare("SELECT due,tenant,owner FROM plugin_journal_state WHERE plugin_id=?1
                AND due<=min(?2,CAST(unixepoch('subsec')*1000 AS INTEGER)) AND (due,tenant,owner)>(?3,?4,?5)
                ORDER BY due,tenant,owner LIMIT 128").map_err(db_error)?;
            let a=after.unwrap_or(DueKey{due:i64::MIN,tenant:String::new(),user:String::new()});
            let rows=stmt.query_map(params![plugin,now,a.due,a.tenant,a.user],
                |r|Ok(DueKey{ due:r.get(0)?,tenant:r.get(1)?,user:r.get(2)? })).map_err(db_error)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db_error)
        }).await.map_err(failure)
    }

    async fn compare_and_append(&self, k: JournalScope, b: JournalBatch) -> RuntimeResult<bool> {
        self.0.write_async(move|db|{
            let tx=db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_error)?;
            check(&k)?;
            if let Some(ticket)=&b.publication {
                let valid=tx.query_row("SELECT rev FROM plugin_journal_state WHERE plugin_id=?1 AND tenant='' AND owner='' AND body=?2",
                    params![ticket.namespace(),ticket.code()],|r|r.get::<_,i64>(0)).optional().map_err(db_error)?;
                if valid!=Some(ticket.revision()){return Err(CoreError::Storage("worker publication changed".into()));}
            }
            let changed=if b.expected_revision==0 {
                tx.execute("INSERT INTO plugin_journal_state(plugin_id,tenant,owner,rev,due,body) VALUES (?1,?2,?3,1,?4,?5)
                    ON CONFLICT(plugin_id,tenant,owner) DO NOTHING", params![k.plugin,k.tenant,k.user,b.due,b.body])
            }else{
                tx.execute("UPDATE plugin_journal_state SET rev=rev+1,due=?4,body=?5 WHERE plugin_id=?1 AND tenant=?2 AND owner=?3 AND rev=?6",
                    params![k.plugin,k.tenant,k.user,b.due,b.body,b.expected_revision])
            }.map_err(db_error)?;
            if changed!=1 {return Ok(false)}
            for (category,channel,seq) in b.trim {
                tx.execute("DELETE FROM plugin_journal_entries WHERE plugin_id=?1 AND tenant=?2 AND owner=?3 AND category=?4 AND channel=?5 AND seq<=?6",
                    params![k.plugin,k.tenant,k.user,category,channel,seq]).map_err(db_error)?;
            }
            {
                let mut stmt=tx.prepare("INSERT INTO plugin_journal_entries(plugin_id,tenant,owner,category,seq,channel,item,body)
                    VALUES (?1,?2,?3,?4,?5,?6,?7,?8)").map_err(db_error)?;
                for e in b.append {
                    stmt.execute(params![k.plugin,k.tenant,k.user,e.category,e.seq,e.channel,e.item,e.body]).map_err(db_error)?;
                }
            }
            check(&k)?;
            if let Some(expiry)=b.expires_at {
                if !tx.query_row("SELECT CAST(unixepoch('subsec')*1000 AS INTEGER) < ?1",[expiry],|row|row.get::<_,bool>(0)).map_err(db_error)? {
                    return Ok(false)
                }
            }
            tx.commit().map_err(db_error)?;
            Ok(true)
        }).await.map_err(failure)
    }
}
