//! Multi-tenant PostgreSQL `MemoryRepository` and `VectorIndexPort`.

use agistack_core::model::Memory;
use agistack_core::ports::legacy_memory::{
    LegacyMemoryScope, LegacyMemoryWriteLease, LocalMemoryWriteLease,
};
use agistack_core::ports::{CoreError, CoreResult, MemoryRepository, ScoredId, VectorIndexPort};
use async_trait::async_trait;
use sqlx::{PgPool, Row};

#[derive(Clone)]
pub struct PgMemoryStore {
    pool: PgPool,
    tenant_id: String,
}

impl PgMemoryStore {
    pub fn new(pool: PgPool, tenant_id: impl Into<String>) -> Self {
        Self {
            pool,
            tenant_id: tenant_id.into(),
        }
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
            tenant_id: Some(self.tenant_id.clone()),
        })))
    }

    async fn close_write_admission(&self) {}

    async fn save(&self, memory: Memory) -> CoreResult<Memory> {
        let payload = serde_json::to_value(&memory)
            .map_err(|e| CoreError::Storage(format!("serialize memory: {e}")))?;
        sqlx::query(
            "INSERT INTO memories
             (id, tenant_id, project_id, title, content, payload_json, created_at_ms, updated_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (id) DO UPDATE SET
               title = EXCLUDED.title,
               content = EXCLUDED.content,
               payload_json = EXCLUDED.payload_json,
               updated_at_ms = EXCLUDED.updated_at_ms",
        )
        .bind(&memory.id)
        .bind(&self.tenant_id)
        .bind(&memory.project_id)
        .bind(&memory.title)
        .bind(&memory.content)
        .bind(payload)
        .bind(memory.created_at_ms)
        .bind(memory.created_at_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg save memory: {e}")))?;
        Ok(memory)
    }

    async fn find_by_id(&self, id: &str) -> CoreResult<Option<Memory>> {
        let row = sqlx::query("SELECT payload_json FROM memories WHERE id = $1 AND tenant_id = $2")
            .bind(id)
            .bind(&self.tenant_id)
            .fetch_optional(&self.pool)
            .await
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

    async fn list_by_project(
        &self,
        project_id: &str,
        limit: usize,
        offset: usize,
    ) -> CoreResult<Vec<Memory>> {
        let rows = sqlx::query(
            "SELECT payload_json FROM memories
             WHERE tenant_id = $1 AND project_id = $2
             ORDER BY updated_at_ms DESC, id ASC
             LIMIT $3 OFFSET $4",
        )
        .bind(&self.tenant_id)
        .bind(project_id)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .bind(i64::try_from(offset).unwrap_or(0))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list memories: {e}")))?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let val: serde_json::Value = r.get("payload_json");
            out.push(serde_json::from_value(val).map_err(|e| CoreError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    async fn delete(&self, id: &str) -> CoreResult<bool> {
        let res = sqlx::query("DELETE FROM memories WHERE id = $1 AND tenant_id = $2")
            .bind(id)
            .bind(&self.tenant_id)
            .execute(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("pg delete memory: {e}")))?;
        Ok(res.rows_affected() > 0)
    }
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom == 0.0 {
        0.0
    } else {
        dot / denom
    }
}

#[async_trait]
impl VectorIndexPort for PgMemoryStore {
    async fn upsert(&self, project_id: &str, id: &str, vector: &[f32]) -> CoreResult<()> {
        sqlx::query(
            "UPDATE memories SET embedding = $4
             WHERE id = $1 AND tenant_id = $2 AND project_id = $3",
        )
        .bind(id)
        .bind(&self.tenant_id)
        .bind(project_id)
        .bind(vector)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Vector(format!("pg upsert vector: {e}")))?;
        Ok(())
    }

    async fn query(&self, project_id: &str, vector: &[f32], k: usize) -> CoreResult<Vec<ScoredId>> {
        if k == 0 {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT id, embedding FROM memories
             WHERE tenant_id = $1 AND project_id = $2 AND embedding IS NOT NULL",
        )
        .bind(&self.tenant_id)
        .bind(project_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Vector(format!("pg query vectors: {e}")))?;
        let mut hits: Vec<ScoredId> = rows
            .into_iter()
            .filter_map(|r| {
                let id: String = r.get("id");
                let emb: Option<Vec<f32>> = r.get("embedding");
                emb.map(|v| ScoredId {
                    id,
                    score: cosine(vector, &v),
                })
            })
            .collect();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
        hits.truncate(k);
        Ok(hits)
    }

    async fn remove(&self, project_id: &str, id: &str) -> CoreResult<()> {
        sqlx::query(
            "UPDATE memories SET embedding = NULL
             WHERE id = $1 AND tenant_id = $2 AND project_id = $3",
        )
        .bind(id)
        .bind(&self.tenant_id)
        .bind(project_id)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Vector(format!("pg remove vector: {e}")))?;
        Ok(())
    }
}
