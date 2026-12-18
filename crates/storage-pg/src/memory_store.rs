//! Multi-tenant PostgreSQL [`MemoryRepository`] and standalone [`VectorIndexPort`].
//!
//! Uses composite `(tenant_id, id)` primary key isolation on `memories` (from migration `0002`)
//! and backs [`VectorIndexPort`] against `memory_vectors (tenant_id, project_id, item_id)`
//! so standalone vector upserts work cleanly without requiring a prior `memories` row.

use agistack_core::model::Memory;
use agistack_core::ports::legacy_memory::{
    LegacyMemoryScope, LegacyMemoryWriteLease, LocalMemoryWriteLease,
};
use agistack_core::ports::{CoreError, CoreResult, MemoryRepository, ScoredId, VectorIndexPort};
use async_trait::async_trait;
use sqlx::{PgPool, Row};

use crate::sql_util::{cosine_similarity, escape_like_pattern, normalize_tenant, now_epoch_ms};

/// Default hard upper bound on candidate rows scanned per `VectorIndexPort::query` call.
pub const DEFAULT_MAX_VECTOR_CANDIDATES: usize = 4_096;

#[derive(Clone)]
pub struct PgMemoryStore {
    pool: PgPool,
    tenant_scope: Option<String>,
    max_candidates: usize,
}

impl PgMemoryStore {
    /// Construct a memory & vector store isolated to `tenant_id`.
    pub fn new(pool: PgPool, tenant_id: impl Into<String>) -> Self {
        Self {
            pool,
            tenant_scope: Some(normalize_tenant(&tenant_id.into())),
            max_candidates: DEFAULT_MAX_VECTOR_CANDIDATES,
        }
    }

    /// Construct a cross-tenant memory reader/store for platform superadmin queries.
    pub fn multi_tenant(pool: PgPool) -> Self {
        Self {
            pool,
            tenant_scope: None,
            max_candidates: DEFAULT_MAX_VECTOR_CANDIDATES,
        }
    }

    /// Override maximum candidate rows scanned during `VectorIndexPort::query` (clamped `>= 1`).
    pub fn with_max_candidates(mut self, max_candidates: usize) -> Self {
        self.max_candidates = max_candidates.max(1);
        self
    }

    pub fn tenant_scope(&self) -> Option<&str> {
        self.tenant_scope.as_deref()
    }

    fn effective_write_tenant(&self) -> &str {
        self.tenant_scope.as_deref().unwrap_or("default")
    }
}

fn decode_memory_rows(rows: Vec<sqlx::postgres::PgRow>) -> CoreResult<Vec<Memory>> {
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let val: serde_json::Value = r.get("payload_json");
        out.push(serde_json::from_value(val).map_err(|e| CoreError::Storage(e.to_string()))?);
    }
    Ok(out)
}

pub(crate) const SAVE_MEMORY_UPSERT_SQL: &str = "INSERT INTO memories
 (id, tenant_id, project_id, title, content, payload_json, embedding, created_at_ms, updated_at_ms)
 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
 ON CONFLICT (tenant_id, id) DO UPDATE SET
   project_id = EXCLUDED.project_id,
   title = EXCLUDED.title,
   content = EXCLUDED.content,
   payload_json = EXCLUDED.payload_json,
   embedding = CASE
     WHEN $10 THEN NULL
     ELSE COALESCE(EXCLUDED.embedding, memories.embedding)
   END,
   updated_at_ms = EXCLUDED.updated_at_ms";

pub(crate) const CLEAR_MEMORY_VECTOR_SQL: &str =
    "DELETE FROM memory_vectors WHERE tenant_id = $1 AND item_id = $2";

pub(crate) const DELETE_STALE_PROJECT_VECTOR_SQL: &str =
    "DELETE FROM memory_vectors WHERE tenant_id = $1 AND item_id = $2 AND project_id <> $3";

pub(crate) const MOVE_MEMORY_VECTOR_PROJECT_SQL: &str = "UPDATE memory_vectors
 SET project_id = $2, updated_at_ms = $3
 WHERE tenant_id = $1
   AND item_id = $4
   AND project_id = (
       SELECT mv.project_id
       FROM memory_vectors mv
       WHERE mv.tenant_id = $1 AND mv.item_id = $4 AND mv.project_id <> $2
       ORDER BY mv.updated_at_ms DESC, mv.project_id ASC
       LIMIT 1
   )
   AND NOT EXISTS (
       SELECT 1 FROM memory_vectors existing
       WHERE existing.tenant_id = $1
         AND existing.project_id = $2
         AND existing.item_id = $4
   )";

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum SaveEmbeddingPlan<'a> {
    Preserve,
    Clear,
    Set(&'a [f32]),
}

pub(crate) fn classify_save_embedding(embedding: Option<&[f32]>) -> SaveEmbeddingPlan<'_> {
    match embedding {
        None => SaveEmbeddingPlan::Preserve,
        Some([]) => SaveEmbeddingPlan::Clear,
        Some(emb) => SaveEmbeddingPlan::Set(emb),
    }
}

#[async_trait]
impl MemoryRepository for PgMemoryStore {
    async fn begin_legacy_write(
        &self,
        project_id: &str,
        _memory_id: Option<&str>,
    ) -> CoreResult<Box<dyn LegacyMemoryWriteLease>> {
        Ok(Box::new(LocalMemoryWriteLease(LegacyMemoryScope {
            project_id: project_id.to_string(),
            tenant_id: self.tenant_scope.clone(),
        })))
    }

    async fn close_write_admission(&self) {}

    async fn save(&self, memory: Memory) -> CoreResult<Memory> {
        self.persist(memory, None).await
    }

    async fn save_for_index(&self, memory: Memory, revision: &str) -> CoreResult<Memory> {
        self.persist(memory, Some(revision)).await
    }

    async fn find_by_id(&self, id: &str) -> CoreResult<Option<Memory>> {
        let row = if let Some(ref scope) = self.tenant_scope {
            sqlx::query("SELECT payload_json FROM memories WHERE tenant_id = $1 AND id = $2")
                .bind(scope)
                .bind(id)
                .fetch_optional(&self.pool)
                .await
        } else {
            sqlx::query(
                "SELECT payload_json FROM memories WHERE id = $1 ORDER BY updated_at_ms DESC LIMIT 1",
            )
            .bind(id)
            .fetch_optional(&self.pool)
            .await
        }
        .map_err(|e| CoreError::Storage(format!("pg find memory: {e}")))?;

        match row {
            Some(r) => {
                let val: serde_json::Value = r.get("payload_json");
                Ok(Some(
                    serde_json::from_value(val).map_err(|e| CoreError::Storage(e.to_string()))?,
                ))
            }
            None => Ok(None),
        }
    }

    async fn find_by_ids(&self, ids: &[String]) -> CoreResult<Vec<Memory>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = if let Some(ref scope) = self.tenant_scope {
            sqlx::query(
                "SELECT payload_json FROM memories
                 WHERE tenant_id = $1 AND id = ANY($2)",
            )
            .bind(scope)
            .bind(ids)
            .fetch_all(&self.pool)
            .await
        } else {
            sqlx::query("SELECT payload_json FROM memories WHERE id = ANY($1)")
                .bind(ids)
                .fetch_all(&self.pool)
                .await
        }
        .map_err(|e| CoreError::Storage(format!("pg find memories by ids: {e}")))?;
        decode_memory_rows(rows)
    }

    async fn list_by_project(
        &self,
        project_id: &str,
        limit: usize,
        offset: usize,
    ) -> CoreResult<Vec<Memory>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        let off = i64::try_from(offset).unwrap_or(0);
        let rows = if let Some(ref scope) = self.tenant_scope {
            sqlx::query(
                "SELECT payload_json FROM memories
                 WHERE tenant_id = $1 AND project_id = $2
                 ORDER BY updated_at_ms DESC, id ASC
                 LIMIT $3 OFFSET $4",
            )
            .bind(scope)
            .bind(project_id)
            .bind(lim)
            .bind(off)
            .fetch_all(&self.pool)
            .await
        } else {
            sqlx::query(
                "SELECT payload_json FROM memories
                 WHERE project_id = $1
                 ORDER BY updated_at_ms DESC, id ASC
                 LIMIT $2 OFFSET $3",
            )
            .bind(project_id)
            .bind(lim)
            .bind(off)
            .fetch_all(&self.pool)
            .await
        }
        .map_err(|e| CoreError::Storage(format!("pg list memories: {e}")))?;
        decode_memory_rows(rows)
    }

    async fn search_by_project(
        &self,
        project_id: &str,
        query: &str,
        limit: usize,
    ) -> CoreResult<Vec<Memory>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let pattern = format!("%{}%", escape_like_pattern(query));
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = if let Some(ref scope) = self.tenant_scope {
            sqlx::query(
                "SELECT payload_json FROM memories
                 WHERE tenant_id = $1 AND project_id = $2
                   AND (title ILIKE $3 ESCAPE '\\' OR content ILIKE $3 ESCAPE '\\')
                 ORDER BY updated_at_ms DESC, id ASC
                 LIMIT $4",
            )
            .bind(scope)
            .bind(project_id)
            .bind(&pattern)
            .bind(lim)
            .fetch_all(&self.pool)
            .await
        } else {
            sqlx::query(
                "SELECT payload_json FROM memories
                 WHERE project_id = $1
                   AND (title ILIKE $2 ESCAPE '\\' OR content ILIKE $2 ESCAPE '\\')
                 ORDER BY updated_at_ms DESC, id ASC
                 LIMIT $3",
            )
            .bind(project_id)
            .bind(&pattern)
            .bind(lim)
            .fetch_all(&self.pool)
            .await
        }
        .map_err(|e| CoreError::Storage(format!("pg search memories: {e}")))?;
        decode_memory_rows(rows)
    }

    async fn count_by_project(&self, project_id: &str, search: Option<&str>) -> CoreResult<usize> {
        let count: i64 = match (&self.tenant_scope, search) {
            (Some(scope), Some(q)) => {
                let pattern = format!("%{}%", escape_like_pattern(q));
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM memories
                     WHERE tenant_id = $1 AND project_id = $2
                       AND (title ILIKE $3 ESCAPE '\\' OR content ILIKE $3 ESCAPE '\\')",
                )
                .bind(scope)
                .bind(project_id)
                .bind(&pattern)
                .fetch_one(&self.pool)
                .await
            }
            (Some(scope), None) => {
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM memories WHERE tenant_id = $1 AND project_id = $2",
                )
                .bind(scope)
                .bind(project_id)
                .fetch_one(&self.pool)
                .await
            }
            (None, Some(q)) => {
                let pattern = format!("%{}%", escape_like_pattern(q));
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM memories
                     WHERE project_id = $1
                       AND (title ILIKE $2 ESCAPE '\\' OR content ILIKE $2 ESCAPE '\\')",
                )
                .bind(project_id)
                .bind(&pattern)
                .fetch_one(&self.pool)
                .await
            }
            (None, None) => {
                sqlx::query_scalar("SELECT COUNT(*) FROM memories WHERE project_id = $1")
                    .bind(project_id)
                    .fetch_one(&self.pool)
                    .await
            }
        }
        .map_err(|e| CoreError::Storage(format!("pg count memories: {e}")))?;

        Ok(count.max(0) as usize)
    }

    async fn delete(&self, id: &str) -> CoreResult<bool> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg delete memory tx begin: {e}")))?;

        // Take the body lock before its vector, matching the index writer.
        let deleted =
            sqlx::query("DELETE FROM memories WHERE ($1::text IS NULL OR tenant_id=$1) AND id=$2")
                .bind(self.tenant_scope.as_deref())
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| CoreError::Storage(format!("pg delete memory: {e}")))?;
        sqlx::query(
            "DELETE FROM memory_vectors WHERE ($1::text IS NULL OR tenant_id=$1) AND item_id=$2",
        )
        .bind(self.tenant_scope.as_deref())
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg delete memory vector: {e}")))?;

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg delete memory commit: {e}")))?;
        Ok(deleted.rows_affected() > 0)
    }
}

#[async_trait]
impl VectorIndexPort for PgMemoryStore {
    async fn upsert_if_current(
        &self,
        project_id: &str,
        id: &str,
        revision: &str,
        vector: &[f32],
    ) -> CoreResult<bool> {
        let dims = i32::try_from(vector.len())
            .map_err(|_| CoreError::Vector("invalid dimensions".into()))?;
        let result=sqlx::query(
            "WITH current_body AS (
                UPDATE memories SET embedding=$5
                WHERE tenant_id=$1 AND project_id=$2 AND id=$3
                 AND payload_json->>'_memory_revision'=$4
                 AND payload_json->>'status'='active'
                RETURNING tenant_id, project_id, id
             )
             INSERT INTO memory_vectors(tenant_id,project_id,item_id,dimensions,embedding,updated_at_ms)
             SELECT tenant_id,project_id,id,$6,$5,$7 FROM current_body
             ON CONFLICT(tenant_id,project_id,item_id) DO UPDATE SET
                dimensions=EXCLUDED.dimensions, embedding=EXCLUDED.embedding,
                updated_at_ms=EXCLUDED.updated_at_ms")
            .bind(self.effective_write_tenant()).bind(project_id).bind(id).bind(revision)
            .bind(vector).bind(dims).bind(now_epoch_ms()).execute(&self.pool).await
            .map_err(|e|CoreError::Vector(format!("pg conditional vector: {e}")))?;
        Ok(result.rows_affected() == 1)
    }

    async fn upsert(&self, project_id: &str, id: &str, vector: &[f32]) -> CoreResult<()> {
        let tenant_id = self.effective_write_tenant();
        let dims = i32::try_from(vector.len())
            .map_err(|_| CoreError::Vector("vector dimensions exceed i32 range".into()))?;
        let now_ms = now_epoch_ms();

        sqlx::query(
            "INSERT INTO memory_vectors
             (tenant_id, project_id, item_id, dimensions, embedding, updated_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (tenant_id, project_id, item_id) DO UPDATE SET
               dimensions = EXCLUDED.dimensions,
               embedding = EXCLUDED.embedding,
               updated_at_ms = EXCLUDED.updated_at_ms",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(id)
        .bind(dims)
        .bind(vector)
        .bind(now_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Vector(format!("pg upsert vector: {e}")))?;

        // Best-effort mirror into memories.embedding if a memory row exists.
        let _ = sqlx::query(
            "UPDATE memories SET embedding = $4, updated_at_ms = GREATEST(updated_at_ms, $5)
             WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(id)
        .bind(vector)
        .bind(now_ms)
        .execute(&self.pool)
        .await;
        Ok(())
    }

    async fn query(&self, project_id: &str, vector: &[f32], k: usize) -> CoreResult<Vec<ScoredId>> {
        if k == 0 || vector.is_empty() {
            return Ok(Vec::new());
        }
        let expected_dims = vector.len();
        let dims_param = i32::try_from(expected_dims).unwrap_or(0);
        let max_candidates = self.max_candidates.max(1);
        let limit_param = i64::try_from(max_candidates).unwrap_or(i64::MAX);

        let rows = if let Some(ref scope) = self.tenant_scope {
            sqlx::query(
                "SELECT item_id, embedding FROM memory_vectors
                 WHERE tenant_id = $1 AND project_id = $2 AND dimensions = $3
                 ORDER BY updated_at_ms DESC, item_id ASC
                 LIMIT $4",
            )
            .bind(scope)
            .bind(project_id)
            .bind(dims_param)
            .bind(limit_param)
            .fetch_all(&self.pool)
            .await
        } else {
            sqlx::query(
                "SELECT item_id, embedding FROM memory_vectors
                 WHERE project_id = $1 AND dimensions = $2
                 ORDER BY updated_at_ms DESC, item_id ASC
                 LIMIT $3",
            )
            .bind(project_id)
            .bind(dims_param)
            .bind(limit_param)
            .fetch_all(&self.pool)
            .await
        }
        .map_err(|e| CoreError::Vector(format!("pg query vectors: {e}")))?;

        let mut hits: Vec<ScoredId> = Vec::with_capacity(rows.len());
        for r in rows {
            let id: String = r.get("item_id");
            let stored: Vec<f32> = r.get("embedding");
            if stored.len() != expected_dims {
                continue;
            }
            hits.push(ScoredId {
                id,
                score: cosine_similarity(vector, &stored),
            });
        }
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
        hits.truncate(k.min(max_candidates));
        Ok(hits)
    }

    async fn remove(&self, project_id: &str, id: &str) -> CoreResult<()> {
        if let Some(ref scope) = self.tenant_scope {
            sqlx::query(
                "DELETE FROM memory_vectors
                 WHERE tenant_id = $1 AND project_id = $2 AND item_id = $3",
            )
            .bind(scope)
            .bind(project_id)
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| CoreError::Vector(format!("pg remove vector: {e}")))?;

            let _ = sqlx::query(
                "UPDATE memories SET embedding = NULL
                 WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
            )
            .bind(scope)
            .bind(project_id)
            .bind(id)
            .execute(&self.pool)
            .await;
        } else {
            sqlx::query("DELETE FROM memory_vectors WHERE project_id = $1 AND item_id = $2")
                .bind(project_id)
                .bind(id)
                .execute(&self.pool)
                .await
                .map_err(|e| CoreError::Vector(format!("pg remove vector: {e}")))?;

            let _ = sqlx::query(
                "UPDATE memories SET embedding = NULL WHERE project_id = $1 AND id = $2",
            )
            .bind(project_id)
            .bind(id)
            .execute(&self.pool)
            .await;
        }
        Ok(())
    }
}

impl PgMemoryStore {
    async fn persist(&self, memory: Memory, revision: Option<&str>) -> CoreResult<Memory> {
        let tenant_id = self.effective_write_tenant().to_string();
        let mut payload = serde_json::to_value(&memory)
            .map_err(|e| CoreError::Storage(format!("serialize memory: {e}")))?;
        if let Some(token) = revision {
            payload["_memory_revision"] = serde_json::Value::String(token.into());
        }
        let now_ms = now_epoch_ms();
        let updated_at_ms = memory.created_at_ms.max(now_ms);
        let mut plan = classify_save_embedding(memory.embedding.as_deref());
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg save memory tx begin: {e}")))?;

        // A preserve-only move retains its vector. Replacing a stamped
        // body or changing indexed text invalidates the previous vector.
        if plan == SaveEmbeddingPlan::Preserve {
            let prior: Option<serde_json::Value> = sqlx::query_scalar(
                "SELECT payload_json FROM memories WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
            )
            .bind(&tenant_id)
            .bind(&memory.id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg verify memory revision: {e}")))?;
            if revision.is_some()
                || prior.is_some_and(|v| {
                    v.get("_memory_revision").is_some()
                        || ["title", "content", "status", "version"]
                            .iter()
                            .any(|k| v[*k] != payload[*k])
                })
            {
                plan = SaveEmbeddingPlan::Clear;
            }
        }
        let clear_embedding = matches!(plan, SaveEmbeddingPlan::Clear);
        let embedding_bind: Option<&[f32]> = match plan {
            SaveEmbeddingPlan::Set(emb) => Some(emb),
            SaveEmbeddingPlan::Clear | SaveEmbeddingPlan::Preserve => None,
        };

        sqlx::query(SAVE_MEMORY_UPSERT_SQL)
            .bind(&memory.id)
            .bind(&tenant_id)
            .bind(&memory.project_id)
            .bind(&memory.title)
            .bind(&memory.content)
            .bind(payload)
            .bind(embedding_bind)
            .bind(memory.created_at_ms)
            .bind(updated_at_ms)
            .bind(clear_embedding)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg save memory: {e}")))?;

        match plan {
            SaveEmbeddingPlan::Clear => {
                sqlx::query(CLEAR_MEMORY_VECTOR_SQL)
                    .bind(&tenant_id)
                    .bind(&memory.id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| CoreError::Storage(format!("pg clear memory vector: {e}")))?;
            }
            SaveEmbeddingPlan::Set(emb) => {
                sqlx::query(DELETE_STALE_PROJECT_VECTOR_SQL)
                    .bind(&tenant_id)
                    .bind(&memory.id)
                    .bind(&memory.project_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| {
                        CoreError::Storage(format!("pg prune stale memory vector: {e}"))
                    })?;

                let dims = i32::try_from(emb.len()).unwrap_or(0);
                sqlx::query(
                    "INSERT INTO memory_vectors
                     (tenant_id, project_id, item_id, dimensions, embedding, updated_at_ms)
                     VALUES ($1, $2, $3, $4, $5, $6)
                     ON CONFLICT (tenant_id, project_id, item_id) DO UPDATE SET
                       dimensions = EXCLUDED.dimensions,
                       embedding = EXCLUDED.embedding,
                       updated_at_ms = EXCLUDED.updated_at_ms",
                )
                .bind(&tenant_id)
                .bind(&memory.project_id)
                .bind(&memory.id)
                .bind(dims)
                .bind(emb)
                .bind(updated_at_ms)
                .execute(&mut *tx)
                .await
                .map_err(|e| CoreError::Storage(format!("pg sync memory vector: {e}")))?;
            }
            SaveEmbeddingPlan::Preserve => {
                sqlx::query(MOVE_MEMORY_VECTOR_PROJECT_SQL)
                    .bind(&tenant_id)
                    .bind(&memory.project_id)
                    .bind(updated_at_ms)
                    .bind(&memory.id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| CoreError::Storage(format!("pg move memory vector: {e}")))?;

                sqlx::query(DELETE_STALE_PROJECT_VECTOR_SQL)
                    .bind(&tenant_id)
                    .bind(&memory.id)
                    .bind(&memory.project_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| {
                        CoreError::Storage(format!("pg prune moved memory vector: {e}"))
                    })?;
            }
        }

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg save memory commit: {e}")))?;
        Ok(memory)
    }
}
