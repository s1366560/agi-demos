//! SQLite-backed `VectorIndexPort` with SQL project + dimension pre-filtering,
//! bounded candidate scanning, little-endian `f32` blob decoding (with legacy
//! JSON fallback), and NaN/Inf-safe cosine similarity over WAL readers.

use std::sync::{Arc, Mutex};

use agistack_core::ports::{CoreError, CoreResult, ScoredId, VectorIndexPort};
use async_trait::async_trait;
use rusqlite::{params, Connection};

use crate::pool::SqliteDb;
use crate::sql_util::unix_epoch_ms;

/// Default hard upper bound on candidate rows scanned per `query` call.
pub const DEFAULT_MAX_VECTOR_CANDIDATES: usize = 4_096;

#[derive(Clone)]
pub struct SqliteVectorIndex {
    db: SqliteDb,
    max_candidates: usize,
}

impl SqliteVectorIndex {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self {
            db: SqliteDb::from_writer(conn),
            max_candidates: DEFAULT_MAX_VECTOR_CANDIDATES,
        }
    }

    pub(crate) fn from_db(db: SqliteDb) -> Self {
        Self {
            db,
            max_candidates: DEFAULT_MAX_VECTOR_CANDIDATES,
        }
    }

    /// Override the maximum candidate rows scanned during `query` (clamped `>= 1`).
    pub fn with_max_candidates(mut self, max_candidates: usize) -> Self {
        self.max_candidates = max_candidates.max(1);
        self
    }
}

fn encode_f32_le(vector: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vector.len() * 4);
    for &v in vector {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn decode_vector(blob: Option<&[u8]>, json: &str, expected_dims: usize) -> CoreResult<Vec<f32>> {
    if let Some(bytes) = blob {
        if bytes.len() == expected_dims * 4 {
            let mut out = Vec::with_capacity(expected_dims);
            for chunk in bytes.chunks_exact(4) {
                out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
            }
            return Ok(out);
        }
        if !bytes.is_empty() && bytes.len() % 4 == 0 {
            let mut out = Vec::with_capacity(bytes.len() / 4);
            for chunk in bytes.chunks_exact(4) {
                out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
            }
            return Ok(out);
        }
    }
    serde_json::from_str(json).map_err(|e| CoreError::Vector(e.to_string()))
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return 0.0;
        }
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if !denom.is_finite() || denom == 0.0 {
        return 0.0;
    }
    let score = dot / denom;
    if score.is_finite() {
        score
    } else {
        0.0
    }
}

#[async_trait]
impl VectorIndexPort for SqliteVectorIndex {
    async fn upsert_if_current(
        &self,
        project_id: &str,
        id: &str,
        revision: &str,
        vector: &[f32],
    ) -> CoreResult<bool> {
        self.persist(project_id, id, vector, Some(revision)).await
    }

    async fn upsert(&self, project_id: &str, id: &str, vector: &[f32]) -> CoreResult<()> {
        self.persist(project_id, id, vector, None).await.map(|_| ())
    }

    async fn query(&self, project_id: &str, vector: &[f32], k: usize) -> CoreResult<Vec<ScoredId>> {
        if k == 0 || vector.is_empty() {
            return Ok(Vec::new());
        }
        let project_id = project_id.to_string();
        let query_vec = vector.to_vec();
        let max_candidates = self.max_candidates.max(1);
        self.db
            .read_async(move |conn| {
                let expected_dims = query_vec.len();
                let dims_param = i64::try_from(expected_dims).unwrap_or(0);
                let limit_param = i64::try_from(max_candidates).unwrap_or(i64::MAX);
                let mut stmt = conn
                    .prepare(
                        "SELECT item_id, vector_blob, vector_json
                         FROM memory_vectors
                         WHERE project_id = ?1
                           AND dimensions IN (?2, 0)
                         ORDER BY updated_at_ms DESC, item_id ASC
                         LIMIT ?3",
                    )
                    .map_err(|e| CoreError::Vector(e.to_string()))?;
                let rows = stmt
                    .query_map(params![project_id, dims_param, limit_param], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<Vec<u8>>>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })
                    .map_err(|e| CoreError::Vector(e.to_string()))?;
                let mut hits = Vec::new();
                for row in rows {
                    let (id, blob, raw) = row.map_err(|e| CoreError::Vector(e.to_string()))?;
                    let stored = decode_vector(blob.as_deref(), &raw, expected_dims)?;
                    if stored.len() != expected_dims {
                        continue;
                    }
                    hits.push(ScoredId {
                        id,
                        score: cosine_similarity(&query_vec, &stored),
                    });
                }
                hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
                hits.truncate(k.min(max_candidates));
                Ok(hits)
            })
            .await
    }

    async fn remove(&self, project_id: &str, id: &str) -> CoreResult<()> {
        let project_id = project_id.to_string();
        let id = id.to_string();
        self.db
            .write_async(move |conn| {
                conn.execute(
                    "DELETE FROM memory_vectors WHERE project_id = ?1 AND item_id = ?2",
                    params![project_id, id],
                )
                .map_err(|e| CoreError::Vector(e.to_string()))?;
                Ok(())
            })
            .await
    }
}

impl SqliteVectorIndex {
    async fn persist(
        &self,
        project_id: &str,
        id: &str,
        vector: &[f32],
        revision: Option<&str>,
    ) -> CoreResult<bool> {
        let revision = revision.map(str::to_string);
        let project_id = project_id.to_string();
        let id = id.to_string();
        let vec_owned = vector.to_vec();
        self.db
            .write_async(move |conn| {
                let raw = serde_json::to_string(&vec_owned)
                    .map_err(|e| CoreError::Vector(e.to_string()))?;
                let dims = i64::try_from(vec_owned.len()).unwrap_or(0);
                let blob = encode_f32_le(&vec_owned);
                let now_ms = unix_epoch_ms();
                let result = conn
                    .execute(
                        "INSERT INTO memory_vectors
                        (project_id, item_id, vector_json, dimensions, updated_at_ms, vector_blob)
                     SELECT ?1, ?2, ?3, ?4, ?5, ?6
                     WHERE ?7 IS NULL OR EXISTS (
                        SELECT 1 FROM memories WHERE project_id=?1 AND id=?2
                         AND json_extract(payload_json,'$._memory_revision')=?7
                         AND json_extract(payload_json,'$.status')='active'
                     )
                     ON CONFLICT(project_id, item_id) DO UPDATE SET
                       vector_json = excluded.vector_json,
                       dimensions = excluded.dimensions,
                       updated_at_ms = excluded.updated_at_ms,
                       vector_blob = excluded.vector_blob",
                        params![project_id, id, raw, dims, now_ms, blob, revision],
                    )
                    .map_err(|e| CoreError::Vector(e.to_string()))?;
                Ok(result == 1)
            })
            .await
    }
}
