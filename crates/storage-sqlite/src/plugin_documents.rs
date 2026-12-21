//! A project-local SQLite session is the sole authority for its documents.
use agistack_core::ports::session_document::{
    DocumentAddress, DocumentMutation, PluginDocument, SessionDocumentError as Error,
    SessionDocumentStore, SessionRevision,
};
use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::{pool::SqliteDb, SqliteStore};

pub struct SqlitePluginDocuments(SqliteDb);

impl SqliteStore {
    pub fn plugin_documents(&self) -> SqlitePluginDocuments {
        SqlitePluginDocuments(self.db.clone())
    }
}

fn unavailable<E>(_: E) -> Error {
    Error::Unavailable
}

fn snapshot(conn: &Connection, key: &DocumentAddress) -> Result<PluginDocument, Error> {
    let sql =
        "SELECT h.tenant_id,h.created_at_ms,i.generation,d.revision,d.payload,b.artifact,b.revision,h.visibility
         FROM session_headers h INNER JOIN session_document_instances i USING(session_id)
         LEFT JOIN session_documents d ON d.generation=i.generation AND d.purpose=?2
         LEFT JOIN session_document_bindings b ON b.generation=i.generation AND b.plugin_id=?3
         WHERE h.session_id=?1";
    let (mut document, payload, visibility) = conn
        .query_row(
            sql,
            params![key.session_id, key.storage_key(), key.plugin],
            |r| {
                let row = PluginDocument {
                    owner: r.get(0)?,
                    created_at_ms: r.get(1)?,
                    revision: SessionRevision {
                        generation: r.get(2)?,
                        number: r.get::<_, Option<i64>>(3)?.unwrap_or_default(),
                    },
                    value: None,
                    artifact: r.get(5)?,
                    binding_revision: r.get::<_, Option<i64>>(6)?.unwrap_or_default(),
                };
                Ok((row, r.get::<_, Option<String>>(4)?, r.get::<_, String>(7)?))
            },
        )
        .optional()
        .map_err(unavailable)?
        .ok_or(Error::NotFound)?;
    key.verify_visibility(&agistack_storage_migrations::decode(&visibility))?;
    key.verify_owner(&document.owner)?;
    document.value = payload
        .map(|v| serde_json::from_str(&v))
        .transpose()
        .map_err(unavailable)?;
    Ok(document)
}

fn write(
    conn: &mut Connection,
    key: &DocumentAddress,
    change: DocumentMutation,
) -> Result<PluginDocument, Error> {
    let purpose = key.storage_key().ok_or(Error::Forbidden)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    let mut current = snapshot(&tx, key)?;
    let prior_binding = current.binding_revision;
    current.apply(change)?;
    let payload = serde_json::to_string(&current.value).map_err(unavailable)?;
    let generation = current.revision.generation;
    tx.execute(
        "INSERT INTO session_documents(generation,purpose,revision,payload)
         VALUES (?1,?2,?3,?4) ON CONFLICT(generation,purpose) DO UPDATE
         SET revision=excluded.revision,payload=excluded.payload",
        params![generation, purpose, current.revision.number, payload],
    )
    .map_err(unavailable)?;
    if current.binding_revision != prior_binding {
        tx.execute(
            "INSERT INTO session_document_bindings(generation,plugin_id,revision,artifact)
             VALUES (?1,?2,?3,?4) ON CONFLICT(generation,plugin_id) DO UPDATE
             SET revision=excluded.revision,artifact=excluded.artifact",
            params![
                generation,
                key.plugin,
                current.binding_revision,
                current.artifact
            ],
        )
        .map_err(unavailable)?;
    }
    tx.commit().map_err(unavailable)?;
    Ok(current)
}

#[async_trait]
impl SessionDocumentStore for SqlitePluginDocuments {
    fn project(&self) -> &str {
        "default"
    }
    async fn read(&self, key: DocumentAddress) -> Result<PluginDocument, Error> {
        self.0
            .read_async(move |conn| Ok(snapshot(conn, &key)))
            .await
            .map_err(unavailable)?
    }
    async fn compare_exchange(
        &self,
        key: DocumentAddress,
        change: DocumentMutation,
    ) -> Result<PluginDocument, Error> {
        self.0
            .write_async(move |conn| Ok(write(conn, &key, change)))
            .await
            .map_err(unavailable)?
    }
    async fn in_use(&self, plugin: &str, artifact: &str) -> Result<bool, Error> {
        let (plugin, artifact) = (plugin.to_owned(), artifact.to_owned());
        self.0
            .read_async(move |conn| {
                let sql = "SELECT EXISTS(SELECT 1 FROM session_document_bindings
                       WHERE plugin_id=?1 AND artifact=?2)";
                Ok(conn.query_row(sql, params![plugin, artifact], |row| row.get(0)))
            })
            .await
            .map_err(unavailable)?
            .map_err(unavailable)
    }
}
