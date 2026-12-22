//! Multi-tenant PostgreSQL [`GraphStore`] backed by `graph_entities` and `graph_edges`
//! (`0001_initial_schema.sql`).
//!
//! Mirrors `SqliteGraphStore` semantics (project-scoped isolation within `tenant_id`,
//! outgoing-edge BFS traversal with depth/node/edge caps, cascading entity deletes,
//! case-insensitive substring search, stats/export, and episodic cleanup).

use std::collections::{BTreeMap, BTreeSet};

use agistack_core::model::{
    GraphEntity, GraphExport, GraphStats, GraphStatsScope, Relationship, Subgraph,
};
use agistack_core::ports::{CoreError, CoreResult, GraphStore};
use async_trait::async_trait;
use serde_json::Value;
use sqlx::{PgPool, Row};

use crate::sql_util::{escape_like_pattern, normalize_tenant};

const MAX_SUBGRAPH_DEPTH: usize = 16;
const MAX_SUBGRAPH_NODES: usize = 2_000;
const MAX_SUBGRAPH_EDGES: usize = 10_000;

/// Tenant-scoped PostgreSQL knowledge graph store implementing [`GraphStore`].
#[derive(Clone)]
pub struct PgGraphStore {
    pool: PgPool,
    tenant_id: String,
}

impl PgGraphStore {
    pub fn new(pool: PgPool, tenant_id: impl Into<String>) -> Self {
        Self {
            pool,
            tenant_id: normalize_tenant(&tenant_id.into()),
        }
    }

    pub fn tenant_id(&self) -> &str {
        &self.tenant_id
    }
}

fn dedup_projects(ids: &[String]) -> Vec<String> {
    ids.iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn decode_entity(val: Value) -> CoreResult<GraphEntity> {
    serde_json::from_value(val).map_err(|e| CoreError::Graph(e.to_string()))
}

fn decode_rel(val: Value) -> CoreResult<Relationship> {
    serde_json::from_value(val).map_err(|e| CoreError::Graph(e.to_string()))
}

async fn begin_read_snapshot(pool: &PgPool) -> CoreResult<sqlx::Transaction<'_, sqlx::Postgres>> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| CoreError::Graph(format!("pg graph read snapshot begin: {e}")))?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Graph(format!("pg graph read snapshot isolation: {e}")))?;
    Ok(tx)
}

#[async_trait]
impl GraphStore for PgGraphStore {
    async fn upsert_entity(&self, entity: GraphEntity) -> CoreResult<()> {
        let payload = serde_json::to_value(&entity).map_err(|e| CoreError::Graph(e.to_string()))?;
        sqlx::query(
            "INSERT INTO graph_entities
                (tenant_id, project_id, uuid, name, entity_type, summary, created_at_ms, payload_json)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (tenant_id, project_id, uuid) DO UPDATE SET
               name = EXCLUDED.name,
               entity_type = EXCLUDED.entity_type,
               summary = EXCLUDED.summary,
               created_at_ms = EXCLUDED.created_at_ms,
               payload_json = EXCLUDED.payload_json",
        )
        .bind(&self.tenant_id)
        .bind(&entity.project_id)
        .bind(&entity.uuid)
        .bind(&entity.name)
        .bind(&entity.entity_type)
        .bind(&entity.summary)
        .bind(entity.created_at_ms)
        .bind(payload)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Graph(format!("pg upsert entity: {e}")))?;
        Ok(())
    }

    async fn upsert_relationship(&self, rel: Relationship) -> CoreResult<()> {
        let payload = serde_json::to_value(&rel).map_err(|e| CoreError::Graph(e.to_string()))?;
        sqlx::query(
            "INSERT INTO graph_edges
                (tenant_id, project_id, uuid, source_uuid, target_uuid, relation_type, fact, score, payload_json)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (tenant_id, project_id, uuid) DO UPDATE SET
               source_uuid = EXCLUDED.source_uuid,
               target_uuid = EXCLUDED.target_uuid,
               relation_type = EXCLUDED.relation_type,
               fact = EXCLUDED.fact,
               score = EXCLUDED.score,
               payload_json = EXCLUDED.payload_json",
        )
        .bind(&self.tenant_id)
        .bind(&rel.project_id)
        .bind(&rel.uuid)
        .bind(&rel.source_uuid)
        .bind(&rel.target_uuid)
        .bind(&rel.relation_type)
        .bind(&rel.fact)
        .bind(rel.score)
        .bind(payload)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Graph(format!("pg upsert relationship: {e}")))?;
        Ok(())
    }

    async fn delete_entity(&self, project_id: &str, uuid: &str) -> CoreResult<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Graph(format!("pg delete entity tx: {e}")))?;
        sqlx::query(
            "DELETE FROM graph_entities
             WHERE tenant_id = $1 AND project_id = $2 AND uuid = $3",
        )
        .bind(&self.tenant_id)
        .bind(project_id)
        .bind(uuid)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Graph(format!("pg delete entity: {e}")))?;

        sqlx::query(
            "DELETE FROM graph_edges
             WHERE tenant_id = $1 AND project_id = $2
               AND (source_uuid = $3 OR target_uuid = $3)",
        )
        .bind(&self.tenant_id)
        .bind(project_id)
        .bind(uuid)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Graph(format!("pg delete touching edges: {e}")))?;

        tx.commit()
            .await
            .map_err(|e| CoreError::Graph(format!("pg delete entity commit: {e}")))?;
        Ok(())
    }

    async fn delete_relationship(&self, project_id: &str, uuid: &str) -> CoreResult<()> {
        sqlx::query(
            "DELETE FROM graph_edges
             WHERE tenant_id = $1 AND project_id = $2 AND uuid = $3",
        )
        .bind(&self.tenant_id)
        .bind(project_id)
        .bind(uuid)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Graph(format!("pg delete relationship: {e}")))?;
        Ok(())
    }

    async fn get_entity(&self, project_id: &str, uuid: &str) -> CoreResult<Option<GraphEntity>> {
        let row: Option<(Value,)> = sqlx::query_as(
            "SELECT payload_json FROM graph_entities
             WHERE tenant_id = $1 AND project_id = $2 AND uuid = $3",
        )
        .bind(&self.tenant_id)
        .bind(project_id)
        .bind(uuid)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Graph(format!("pg get entity: {e}")))?;
        row.map(|(v,)| decode_entity(v)).transpose()
    }

    async fn neighbors(&self, project_id: &str, uuid: &str) -> CoreResult<Vec<GraphEntity>> {
        let rows: Vec<(Value,)> = sqlx::query_as(
            "SELECT e.payload_json
             FROM graph_entities e
             WHERE e.tenant_id = $1
               AND e.project_id = $2
               AND e.uuid <> $3
               AND EXISTS (
                   SELECT 1 FROM graph_entities s
                   WHERE s.tenant_id = $1 AND s.project_id = $2 AND s.uuid = $3
               )
               AND e.uuid IN (
                   SELECT r.target_uuid
                   FROM graph_edges r
                   WHERE r.tenant_id = $1 AND r.project_id = $2 AND r.source_uuid = $3
               )
             ORDER BY e.uuid ASC",
        )
        .bind(&self.tenant_id)
        .bind(project_id)
        .bind(uuid)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Graph(format!("pg neighbors: {e}")))?;

        rows.into_iter().map(|(v,)| decode_entity(v)).collect()
    }

    async fn subgraph(
        &self,
        project_id: &str,
        uuid: &str,
        max_depth: usize,
    ) -> CoreResult<Subgraph> {
        let mut tx = begin_read_snapshot(&self.pool).await?;
        let seed_row: Option<(Value,)> = sqlx::query_as(
            "SELECT payload_json FROM graph_entities
             WHERE tenant_id = $1 AND project_id = $2 AND uuid = $3",
        )
        .bind(&self.tenant_id)
        .bind(project_id)
        .bind(uuid)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| CoreError::Graph(format!("pg subgraph seed: {e}")))?;

        let Some((seed_val,)) = seed_row else {
            tx.commit()
                .await
                .map_err(|e| CoreError::Graph(format!("pg subgraph commit empty: {e}")))?;
            return Ok(Subgraph {
                entities: Vec::new(),
                relationships: Vec::new(),
            });
        };

        let seed = decode_entity(seed_val)?;
        let mut visited: BTreeMap<String, GraphEntity> = BTreeMap::new();
        visited.insert(seed.uuid.clone(), seed);
        if max_depth == 0 {
            tx.commit()
                .await
                .map_err(|e| CoreError::Graph(format!("pg subgraph commit depth0: {e}")))?;
            return Ok(Subgraph {
                entities: visited.into_values().collect(),
                relationships: Vec::new(),
            });
        }

        let depth_cap = max_depth.min(MAX_SUBGRAPH_DEPTH);
        let mut frontier: Vec<String> = vec![uuid.to_string()];
        let mut collected_rels: BTreeMap<String, Relationship> = BTreeMap::new();

        for _ in 0..depth_cap {
            if frontier.is_empty() || visited.len() >= MAX_SUBGRAPH_NODES {
                break;
            }
            let rows = sqlx::query(
                "SELECT r.uuid AS rel_uuid, r.target_uuid, r.payload_json AS rel_payload, e.payload_json AS target_payload
                 FROM graph_edges r
                 INNER JOIN graph_entities e
                   ON e.tenant_id = r.tenant_id
                  AND e.project_id = r.project_id
                  AND e.uuid = r.target_uuid
                 WHERE r.tenant_id = $1
                   AND r.project_id = $2
                   AND r.source_uuid = ANY($3)
                 ORDER BY r.uuid ASC",
            )
            .bind(&self.tenant_id)
            .bind(project_id)
            .bind(&frontier)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| CoreError::Graph(format!("pg subgraph hop: {e}")))?;

            let mut next_frontier = Vec::new();
            for row in rows {
                let rel_uuid: String = row.get("rel_uuid");
                let target_uuid: String = row.get("target_uuid");
                let rel_payload: Value = row.get("rel_payload");
                let target_payload: Value = row.get("target_payload");

                if visited.contains_key(&target_uuid) {
                    if collected_rels.len() < MAX_SUBGRAPH_EDGES
                        && !collected_rels.contains_key(&rel_uuid)
                    {
                        collected_rels.insert(rel_uuid, decode_rel(rel_payload)?);
                    }
                } else if visited.len() < MAX_SUBGRAPH_NODES {
                    visited.insert(target_uuid.clone(), decode_entity(target_payload)?);
                    next_frontier.push(target_uuid);
                    if collected_rels.len() < MAX_SUBGRAPH_EDGES
                        && !collected_rels.contains_key(&rel_uuid)
                    {
                        collected_rels.insert(rel_uuid, decode_rel(rel_payload)?);
                    }
                }
            }
            frontier = next_frontier;
        }

        tx.commit()
            .await
            .map_err(|e| CoreError::Graph(format!("pg subgraph commit: {e}")))?;
        Ok(Subgraph {
            entities: visited.into_values().collect(),
            relationships: collected_rels.into_values().collect(),
        })
    }

    async fn project_slice(
        &self,
        project_id: &str,
    ) -> CoreResult<(Vec<GraphEntity>, Vec<Relationship>)> {
        let mut tx = begin_read_snapshot(&self.pool).await?;
        let ent_rows: Vec<(Value,)> = sqlx::query_as(
            "SELECT payload_json FROM graph_entities
             WHERE tenant_id = $1 AND project_id = $2
             ORDER BY uuid ASC",
        )
        .bind(&self.tenant_id)
        .bind(project_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| CoreError::Graph(format!("pg project_slice entities: {e}")))?;

        let rel_rows: Vec<(Value,)> = sqlx::query_as(
            "SELECT r.payload_json
             FROM graph_edges r
             WHERE r.tenant_id = $1
               AND r.project_id = $2
               AND EXISTS (
                   SELECT 1 FROM graph_entities s
                   WHERE s.tenant_id = r.tenant_id
                     AND s.project_id = r.project_id
                     AND s.uuid = r.source_uuid
               )
               AND EXISTS (
                   SELECT 1 FROM graph_entities t
                   WHERE t.tenant_id = r.tenant_id
                     AND t.project_id = r.project_id
                     AND t.uuid = r.target_uuid
               )
             ORDER BY r.uuid ASC",
        )
        .bind(&self.tenant_id)
        .bind(project_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| CoreError::Graph(format!("pg project_slice edges: {e}")))?;

        tx.commit()
            .await
            .map_err(|e| CoreError::Graph(format!("pg project_slice commit: {e}")))?;

        let entities = ent_rows
            .into_iter()
            .map(|(v,)| decode_entity(v))
            .collect::<CoreResult<Vec<_>>>()?;
        let rels = rel_rows
            .into_iter()
            .map(|(v,)| decode_rel(v))
            .collect::<CoreResult<Vec<_>>>()?;
        Ok((entities, rels))
    }

    async fn search_entities(
        &self,
        project_id: &str,
        query: &str,
        limit: usize,
    ) -> CoreResult<Vec<GraphEntity>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let pattern = format!("%{}%", escape_like_pattern(&query.to_ascii_lowercase()));
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows: Vec<(Value,)> = sqlx::query_as(
            "SELECT payload_json
             FROM graph_entities
             WHERE tenant_id = $1
               AND project_id = $2
               AND (LOWER(name) LIKE $3 ESCAPE '\\' OR LOWER(summary) LIKE $3 ESCAPE '\\')
             ORDER BY uuid ASC
             LIMIT $4",
        )
        .bind(&self.tenant_id)
        .bind(project_id)
        .bind(&pattern)
        .bind(lim)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Graph(format!("pg search entities: {e}")))?;

        rows.into_iter().map(|(v,)| decode_entity(v)).collect()
    }

    async fn stats(&self, scope: GraphStatsScope) -> CoreResult<GraphStats> {
        let unique = match &scope {
            GraphStatsScope::All => None,
            GraphStatsScope::Projects(ids) => {
                let deduped = dedup_projects(ids);
                if deduped.is_empty() {
                    return Ok(GraphStats::default());
                }
                Some(deduped)
            }
        };

        let mut tx = begin_read_snapshot(&self.pool).await?;
        let mut stats = GraphStats::default();
        match unique {
            None => {
                let ent_counts: Vec<(String, i64)> = sqlx::query_as(
                    "SELECT entity_type, COUNT(*)
                     FROM graph_entities
                     WHERE tenant_id = $1
                     GROUP BY entity_type",
                )
                .bind(&self.tenant_id)
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| CoreError::Graph(format!("pg stats entities all: {e}")))?;
                for (etype, count) in ent_counts {
                    stats.add_entity_type(&etype, count.max(0) as usize);
                }

                let rel_count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*)
                     FROM graph_edges r
                     WHERE r.tenant_id = $1
                       AND EXISTS (
                           SELECT 1 FROM graph_entities s
                           WHERE s.tenant_id = r.tenant_id
                             AND s.project_id = r.project_id
                             AND s.uuid = r.source_uuid
                       )
                       AND EXISTS (
                           SELECT 1 FROM graph_entities t
                           WHERE t.tenant_id = r.tenant_id
                             AND t.project_id = r.project_id
                             AND t.uuid = r.target_uuid
                       )",
                )
                .bind(&self.tenant_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| CoreError::Graph(format!("pg stats edges all: {e}")))?;
                stats.add_relationships(rel_count.max(0) as usize);
            }
            Some(projects) => {
                let ent_counts: Vec<(String, i64)> = sqlx::query_as(
                    "SELECT entity_type, COUNT(*)
                     FROM graph_entities
                     WHERE tenant_id = $1 AND project_id = ANY($2)
                     GROUP BY entity_type",
                )
                .bind(&self.tenant_id)
                .bind(&projects)
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| CoreError::Graph(format!("pg stats entities projects: {e}")))?;
                for (etype, count) in ent_counts {
                    stats.add_entity_type(&etype, count.max(0) as usize);
                }

                let rel_count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*)
                     FROM graph_edges r
                     WHERE r.tenant_id = $1
                       AND r.project_id = ANY($2)
                       AND EXISTS (
                           SELECT 1 FROM graph_entities s
                           WHERE s.tenant_id = r.tenant_id
                             AND s.project_id = r.project_id
                             AND s.uuid = r.source_uuid
                       )
                       AND EXISTS (
                           SELECT 1 FROM graph_entities t
                           WHERE t.tenant_id = r.tenant_id
                             AND t.project_id = r.project_id
                             AND t.uuid = r.target_uuid
                       )",
                )
                .bind(&self.tenant_id)
                .bind(&projects)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| CoreError::Graph(format!("pg stats edges projects: {e}")))?;
                stats.add_relationships(rel_count.max(0) as usize);
            }
        }
        tx.commit()
            .await
            .map_err(|e| CoreError::Graph(format!("pg stats commit: {e}")))?;
        Ok(stats)
    }

    async fn export(&self, scope: GraphStatsScope) -> CoreResult<GraphExport> {
        let unique = match &scope {
            GraphStatsScope::All => None,
            GraphStatsScope::Projects(ids) => {
                let deduped = dedup_projects(ids);
                if deduped.is_empty() {
                    return Ok(GraphExport::default());
                }
                Some(deduped)
            }
        };

        let mut tx = begin_read_snapshot(&self.pool).await?;
        let (ent_rows, rel_rows): (Vec<(Value,)>, Vec<(Value,)>) = match unique {
            None => {
                let ents = sqlx::query_as(
                    "SELECT payload_json FROM graph_entities
                     WHERE tenant_id = $1
                     ORDER BY project_id ASC, uuid ASC",
                )
                .bind(&self.tenant_id)
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| CoreError::Graph(format!("pg export entities all: {e}")))?;

                let rels = sqlx::query_as(
                    "SELECT r.payload_json
                     FROM graph_edges r
                     WHERE r.tenant_id = $1
                       AND EXISTS (
                           SELECT 1 FROM graph_entities s
                           WHERE s.tenant_id = r.tenant_id
                             AND s.project_id = r.project_id
                             AND s.uuid = r.source_uuid
                       )
                       AND EXISTS (
                           SELECT 1 FROM graph_entities t
                           WHERE t.tenant_id = r.tenant_id
                             AND t.project_id = r.project_id
                             AND t.uuid = r.target_uuid
                       )
                     ORDER BY r.project_id ASC, r.uuid ASC",
                )
                .bind(&self.tenant_id)
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| CoreError::Graph(format!("pg export edges all: {e}")))?;
                (ents, rels)
            }
            Some(projects) => {
                let ents = sqlx::query_as(
                    "SELECT payload_json FROM graph_entities
                     WHERE tenant_id = $1 AND project_id = ANY($2)
                     ORDER BY project_id ASC, uuid ASC",
                )
                .bind(&self.tenant_id)
                .bind(&projects)
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| CoreError::Graph(format!("pg export entities projects: {e}")))?;

                let rels = sqlx::query_as(
                    "SELECT r.payload_json
                     FROM graph_edges r
                     WHERE r.tenant_id = $1
                       AND r.project_id = ANY($2)
                       AND EXISTS (
                           SELECT 1 FROM graph_entities s
                           WHERE s.tenant_id = r.tenant_id
                             AND s.project_id = r.project_id
                             AND s.uuid = r.source_uuid
                       )
                       AND EXISTS (
                           SELECT 1 FROM graph_entities t
                           WHERE t.tenant_id = r.tenant_id
                             AND t.project_id = r.project_id
                             AND t.uuid = r.target_uuid
                       )
                     ORDER BY r.project_id ASC, r.uuid ASC",
                )
                .bind(&self.tenant_id)
                .bind(&projects)
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| CoreError::Graph(format!("pg export edges projects: {e}")))?;
                (ents, rels)
            }
        };

        tx.commit()
            .await
            .map_err(|e| CoreError::Graph(format!("pg export commit: {e}")))?;

        let entities = ent_rows
            .into_iter()
            .map(|(v,)| decode_entity(v))
            .collect::<CoreResult<Vec<_>>>()?;
        let relationships = rel_rows
            .into_iter()
            .map(|(v,)| decode_rel(v))
            .collect::<CoreResult<Vec<_>>>()?;
        Ok(GraphExport {
            entities,
            relationships,
        })
    }

    async fn count_episodes_older_than(
        &self,
        scope: GraphStatsScope,
        cutoff_ms: i64,
    ) -> CoreResult<usize> {
        let count: i64 = match scope {
            GraphStatsScope::All => sqlx::query_scalar(
                "SELECT COUNT(*) FROM graph_entities
                 WHERE tenant_id = $1 AND entity_type = 'Episodic' AND created_at_ms < $2",
            )
            .bind(&self.tenant_id)
            .bind(cutoff_ms)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| CoreError::Graph(format!("pg count episodes all: {e}")))?,
            GraphStatsScope::Projects(ids) => {
                let unique = dedup_projects(&ids);
                if unique.is_empty() {
                    return Ok(0);
                }
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM graph_entities
                     WHERE tenant_id = $1
                       AND entity_type = 'Episodic'
                       AND created_at_ms < $2
                       AND project_id = ANY($3)",
                )
                .bind(&self.tenant_id)
                .bind(cutoff_ms)
                .bind(&unique)
                .fetch_one(&self.pool)
                .await
                .map_err(|e| CoreError::Graph(format!("pg count episodes projects: {e}")))?
            }
        };
        Ok(count.max(0) as usize)
    }

    async fn delete_episodes_older_than(
        &self,
        scope: GraphStatsScope,
        cutoff_ms: i64,
    ) -> CoreResult<usize> {
        let unique = match scope {
            GraphStatsScope::All => None,
            GraphStatsScope::Projects(ids) => {
                let deduped = dedup_projects(&ids);
                if deduped.is_empty() {
                    return Ok(0);
                }
                Some(deduped)
            }
        };

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Graph(format!("pg delete episodes tx: {e}")))?;

        let deleted = match unique {
            None => {
                sqlx::query(
                    "DELETE FROM graph_edges
                     WHERE tenant_id = $1
                       AND EXISTS (
                           SELECT 1 FROM graph_entities e
                           WHERE e.tenant_id = graph_edges.tenant_id
                             AND e.project_id = graph_edges.project_id
                             AND e.entity_type = 'Episodic'
                             AND e.created_at_ms < $2
                             AND (e.uuid = graph_edges.source_uuid OR e.uuid = graph_edges.target_uuid)
                       )",
                )
                .bind(&self.tenant_id)
                .bind(cutoff_ms)
                .execute(&mut *tx)
                .await
                .map_err(|e| CoreError::Graph(format!("pg delete episode edges all: {e}")))?;

                sqlx::query(
                    "DELETE FROM graph_entities
                     WHERE tenant_id = $1 AND entity_type = 'Episodic' AND created_at_ms < $2",
                )
                .bind(&self.tenant_id)
                .bind(cutoff_ms)
                .execute(&mut *tx)
                .await
                .map_err(|e| CoreError::Graph(format!("pg delete episodes all: {e}")))?
                .rows_affected()
            }
            Some(projects) => {
                sqlx::query(
                    "DELETE FROM graph_edges
                     WHERE tenant_id = $1
                       AND project_id = ANY($3)
                       AND EXISTS (
                           SELECT 1 FROM graph_entities e
                           WHERE e.tenant_id = graph_edges.tenant_id
                             AND e.project_id = graph_edges.project_id
                             AND e.entity_type = 'Episodic'
                             AND e.created_at_ms < $2
                             AND (e.uuid = graph_edges.source_uuid OR e.uuid = graph_edges.target_uuid)
                       )",
                )
                .bind(&self.tenant_id)
                .bind(cutoff_ms)
                .bind(&projects)
                .execute(&mut *tx)
                .await
                .map_err(|e| CoreError::Graph(format!("pg delete episode edges projects: {e}")))?;

                sqlx::query(
                    "DELETE FROM graph_entities
                     WHERE tenant_id = $1
                       AND entity_type = 'Episodic'
                       AND created_at_ms < $2
                       AND project_id = ANY($3)",
                )
                .bind(&self.tenant_id)
                .bind(cutoff_ms)
                .bind(&projects)
                .execute(&mut *tx)
                .await
                .map_err(|e| CoreError::Graph(format!("pg delete episodes projects: {e}")))?
                .rows_affected()
            }
        };

        tx.commit()
            .await
            .map_err(|e| CoreError::Graph(format!("pg delete episodes commit: {e}")))?;
        Ok(deleted as usize)
    }
}
