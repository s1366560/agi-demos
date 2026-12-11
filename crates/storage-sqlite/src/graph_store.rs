//! SQL-backed `GraphStore` over SQLite WAL readers (zero full-graph materialization,
//! zero `petgraph` dependency).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use agistack_core::model::{
    GraphEntity, GraphExport, GraphStats, GraphStatsScope, Relationship, Subgraph,
};
use agistack_core::ports::{CoreError, CoreResult, GraphStore};
use async_trait::async_trait;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, TransactionBehavior};

use crate::pool::SqliteDb;
use crate::sql_util::escape_like_pattern;

const MAX_SUBGRAPH_DEPTH: usize = 16;
const MAX_SUBGRAPH_NODES: usize = 2_000;
const MAX_SUBGRAPH_EDGES: usize = 10_000;
const SQL_IN_CHUNK_SIZE: usize = 500;

#[derive(Clone)]
pub struct SqliteGraphStore {
    db: SqliteDb,
}

impl SqliteGraphStore {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self {
            db: SqliteDb::from_writer(conn),
        }
    }

    pub(crate) fn from_db(db: SqliteDb) -> Self {
        Self { db }
    }
}

fn placeholders(start_idx: usize, count: usize) -> String {
    (0..count)
        .map(|i| format!("?{}", start_idx + i))
        .collect::<Vec<_>>()
        .join(", ")
}

fn dedup_projects(ids: &[String]) -> Vec<String> {
    ids.iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[async_trait]
impl GraphStore for SqliteGraphStore {
    async fn upsert_entity(&self, entity: GraphEntity) -> CoreResult<()> {
        self.db
            .write_async(move |conn| {
                let raw =
                    serde_json::to_string(&entity).map_err(|e| CoreError::Graph(e.to_string()))?;
                conn.execute(
                    "INSERT INTO graph_entities
                     (project_id, uuid, name, entity_type, summary, created_at_ms, payload_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(project_id, uuid) DO UPDATE SET
                       name = excluded.name,
                       entity_type = excluded.entity_type,
                       summary = excluded.summary,
                       payload_json = excluded.payload_json",
                    params![
                        entity.project_id,
                        entity.uuid,
                        entity.name,
                        entity.entity_type,
                        entity.summary,
                        entity.created_at_ms,
                        raw,
                    ],
                )
                .map_err(|e| CoreError::Graph(e.to_string()))?;
                Ok(())
            })
            .await
    }

    async fn upsert_relationship(&self, rel: Relationship) -> CoreResult<()> {
        self.db
            .write_async(move |conn| {
                let raw =
                    serde_json::to_string(&rel).map_err(|e| CoreError::Graph(e.to_string()))?;
                conn.execute(
                    "INSERT INTO graph_relationships
                     (project_id, uuid, source_uuid, target_uuid, relation_type, payload_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(project_id, uuid) DO UPDATE SET
                       source_uuid = excluded.source_uuid,
                       target_uuid = excluded.target_uuid,
                       relation_type = excluded.relation_type,
                       payload_json = excluded.payload_json",
                    params![
                        rel.project_id,
                        rel.uuid,
                        rel.source_uuid,
                        rel.target_uuid,
                        rel.relation_type,
                        raw,
                    ],
                )
                .map_err(|e| CoreError::Graph(e.to_string()))?;
                Ok(())
            })
            .await
    }

    async fn delete_entity(&self, project_id: &str, uuid: &str) -> CoreResult<()> {
        let project_id = project_id.to_string();
        let uuid = uuid.to_string();
        self.db
            .write_async(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| CoreError::Graph(e.to_string()))?;
                tx.execute(
                    "DELETE FROM graph_entities WHERE project_id = ?1 AND uuid = ?2",
                    params![&project_id, &uuid],
                )
                .map_err(|e| CoreError::Graph(e.to_string()))?;
                tx.execute(
                    "DELETE FROM graph_relationships
                     WHERE project_id = ?1 AND source_uuid = ?2",
                    params![&project_id, &uuid],
                )
                .map_err(|e| CoreError::Graph(e.to_string()))?;
                tx.execute(
                    "DELETE FROM graph_relationships
                     WHERE project_id = ?1 AND target_uuid = ?2",
                    params![&project_id, &uuid],
                )
                .map_err(|e| CoreError::Graph(e.to_string()))?;
                tx.commit().map_err(|e| CoreError::Graph(e.to_string()))?;
                Ok(())
            })
            .await
    }

    async fn delete_relationship(&self, project_id: &str, uuid: &str) -> CoreResult<()> {
        let project_id = project_id.to_string();
        let uuid = uuid.to_string();
        self.db
            .write_async(move |conn| {
                conn.execute(
                    "DELETE FROM graph_relationships WHERE project_id = ?1 AND uuid = ?2",
                    params![project_id, uuid],
                )
                .map_err(|e| CoreError::Graph(e.to_string()))?;
                Ok(())
            })
            .await
    }

    async fn get_entity(&self, project_id: &str, uuid: &str) -> CoreResult<Option<GraphEntity>> {
        let project_id = project_id.to_string();
        let uuid = uuid.to_string();
        self.db
            .read_async(move |conn| {
                let raw: Option<String> = conn
                    .query_row(
                        "SELECT payload_json FROM graph_entities WHERE project_id = ?1 AND uuid = ?2",
                        params![project_id, uuid],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| CoreError::Graph(e.to_string()))?;
                match raw {
                    Some(s) => Ok(Some(
                        serde_json::from_str(&s).map_err(|e| CoreError::Graph(e.to_string()))?,
                    )),
                    None => Ok(None),
                }
            })
            .await
    }

    async fn neighbors(&self, project_id: &str, uuid: &str) -> CoreResult<Vec<GraphEntity>> {
        let project_id = project_id.to_string();
        let uuid = uuid.to_string();
        self.db
            .read_async(move |conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT e.payload_json
                         FROM graph_entities e
                         WHERE e.project_id = ?1
                           AND e.uuid != ?2
                           AND EXISTS (
                               SELECT 1 FROM graph_entities s
                               WHERE s.project_id = ?1 AND s.uuid = ?2
                           )
                           AND e.uuid IN (
                               SELECT r.target_uuid
                               FROM graph_relationships r
                               WHERE r.project_id = ?1 AND r.source_uuid = ?2
                           )
                         ORDER BY e.uuid ASC",
                    )
                    .map_err(|e| CoreError::Graph(e.to_string()))?;
                let rows = stmt
                    .query_map(params![project_id, uuid], |r| r.get::<_, String>(0))
                    .map_err(|e| CoreError::Graph(e.to_string()))?;
                let mut out = Vec::new();
                for row in rows {
                    let raw = row.map_err(|e| CoreError::Graph(e.to_string()))?;
                    out.push(
                        serde_json::from_str(&raw).map_err(|e| CoreError::Graph(e.to_string()))?,
                    );
                }
                Ok(out)
            })
            .await
    }

    async fn subgraph(
        &self,
        project_id: &str,
        uuid: &str,
        max_depth: usize,
    ) -> CoreResult<Subgraph> {
        let project_id = project_id.to_string();
        let seed_uuid = uuid.to_string();
        self.db
            .read_snapshot_async(move |conn| {
                let seed_raw: Option<String> = conn
                    .query_row(
                        "SELECT payload_json FROM graph_entities WHERE project_id = ?1 AND uuid = ?2",
                        params![&project_id, &seed_uuid],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| CoreError::Graph(e.to_string()))?;
                let Some(seed_json) = seed_raw else {
                    return Ok(Subgraph {
                        entities: Vec::new(),
                        relationships: Vec::new(),
                    });
                };
                let seed: GraphEntity = serde_json::from_str(&seed_json)
                    .map_err(|e| CoreError::Graph(e.to_string()))?;
                let mut visited: BTreeMap<String, GraphEntity> = BTreeMap::new();
                visited.insert(seed.uuid.clone(), seed);
                if max_depth == 0 {
                    return Ok(Subgraph {
                        entities: visited.into_values().collect(),
                        relationships: Vec::new(),
                    });
                }

                let depth_cap = max_depth.min(MAX_SUBGRAPH_DEPTH);
                let mut frontier: Vec<String> = vec![seed_uuid];
                let mut collected_rels: BTreeMap<String, Relationship> = BTreeMap::new();

                for _ in 0..depth_cap {
                    if frontier.is_empty() || visited.len() >= MAX_SUBGRAPH_NODES {
                        break;
                    }
                    let mut next_frontier = Vec::new();
                    for chunk in frontier.chunks(SQL_IN_CHUNK_SIZE) {
                        let sql = format!(
                            "SELECT r.uuid, r.target_uuid, r.payload_json, e.payload_json
                             FROM graph_relationships r
                             INNER JOIN graph_entities e
                               ON e.project_id = r.project_id AND e.uuid = r.target_uuid
                             WHERE r.project_id = ?1
                               AND r.source_uuid IN ({})
                             ORDER BY +r.uuid ASC",
                            placeholders(2, chunk.len())
                        );
                        let mut bind: Vec<&str> = Vec::with_capacity(1 + chunk.len());
                        bind.push(&project_id);
                        bind.extend(chunk.iter().map(String::as_str));

                        let mut stmt = conn
                            .prepare(&sql)
                            .map_err(|e| CoreError::Graph(e.to_string()))?;
                        let rows = stmt
                            .query_map(params_from_iter(bind), |r| {
                                Ok((
                                    r.get::<_, String>(0)?,
                                    r.get::<_, String>(1)?,
                                    r.get::<_, String>(2)?,
                                    r.get::<_, String>(3)?,
                                ))
                            })
                            .map_err(|e| CoreError::Graph(e.to_string()))?;
                        for row in rows {
                            let (rel_uuid, target_uuid, rel_json, target_json) =
                                row.map_err(|e| CoreError::Graph(e.to_string()))?;
                            if visited.contains_key(&target_uuid) {
                                if collected_rels.len() < MAX_SUBGRAPH_EDGES
                                    && !collected_rels.contains_key(&rel_uuid)
                                {
                                    let rel: Relationship = serde_json::from_str(&rel_json)
                                        .map_err(|e| CoreError::Graph(e.to_string()))?;
                                    collected_rels.insert(rel_uuid, rel);
                                }
                            } else if visited.len() < MAX_SUBGRAPH_NODES {
                                let target: GraphEntity = serde_json::from_str(&target_json)
                                    .map_err(|e| CoreError::Graph(e.to_string()))?;
                                visited.insert(target_uuid.clone(), target);
                                next_frontier.push(target_uuid);
                                if collected_rels.len() < MAX_SUBGRAPH_EDGES
                                    && !collected_rels.contains_key(&rel_uuid)
                                {
                                    let rel: Relationship = serde_json::from_str(&rel_json)
                                        .map_err(|e| CoreError::Graph(e.to_string()))?;
                                    collected_rels.insert(rel_uuid, rel);
                                }
                            }
                        }
                    }
                    frontier = next_frontier;
                }

                Ok(Subgraph {
                    entities: visited.into_values().collect(),
                    relationships: collected_rels.into_values().collect(),
                })
            })
            .await
    }

    async fn project_slice(
        &self,
        project_id: &str,
    ) -> CoreResult<(Vec<GraphEntity>, Vec<Relationship>)> {
        let project_id = project_id.to_string();
        self.db
            .read_snapshot_async(move |conn| {
                let mut entities = Vec::new();
                {
                    let mut stmt = conn
                        .prepare(
                            "SELECT payload_json FROM graph_entities
                             WHERE project_id = ?1
                             ORDER BY uuid ASC",
                        )
                        .map_err(|e| CoreError::Graph(e.to_string()))?;
                    let rows = stmt
                        .query_map(params![&project_id], |r| r.get::<_, String>(0))
                        .map_err(|e| CoreError::Graph(e.to_string()))?;
                    for row in rows {
                        let raw = row.map_err(|e| CoreError::Graph(e.to_string()))?;
                        entities.push(
                            serde_json::from_str(&raw)
                                .map_err(|e| CoreError::Graph(e.to_string()))?,
                        );
                    }
                }
                let mut rels = Vec::new();
                {
                    let mut stmt = conn
                        .prepare(
                            "SELECT r.payload_json
                             FROM graph_relationships r
                             WHERE r.project_id = ?1
                               AND EXISTS (
                                   SELECT 1 FROM graph_entities s
                                   WHERE s.project_id = r.project_id AND s.uuid = r.source_uuid
                               )
                               AND EXISTS (
                                   SELECT 1 FROM graph_entities t
                                   WHERE t.project_id = r.project_id AND t.uuid = r.target_uuid
                               )
                             ORDER BY r.uuid ASC",
                        )
                        .map_err(|e| CoreError::Graph(e.to_string()))?;
                    let rows = stmt
                        .query_map(params![&project_id], |r| r.get::<_, String>(0))
                        .map_err(|e| CoreError::Graph(e.to_string()))?;
                    for row in rows {
                        let raw = row.map_err(|e| CoreError::Graph(e.to_string()))?;
                        rels.push(
                            serde_json::from_str(&raw)
                                .map_err(|e| CoreError::Graph(e.to_string()))?,
                        );
                    }
                }
                Ok((entities, rels))
            })
            .await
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
        let project_id = project_id.to_string();
        let pattern = format!("%{}%", escape_like_pattern(&query.to_ascii_lowercase()));
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db
            .read_async(move |conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT payload_json
                         FROM graph_entities
                         WHERE project_id = ?1
                           AND (LOWER(name) LIKE ?2 ESCAPE '\\' OR LOWER(summary) LIKE ?2 ESCAPE '\\')
                         ORDER BY uuid ASC
                         LIMIT ?3",
                    )
                    .map_err(|e| CoreError::Graph(e.to_string()))?;
                let rows = stmt
                    .query_map(params![project_id, pattern, lim], |r| r.get::<_, String>(0))
                    .map_err(|e| CoreError::Graph(e.to_string()))?;
                let mut hits = Vec::new();
                for row in rows {
                    let raw = row.map_err(|e| CoreError::Graph(e.to_string()))?;
                    hits.push(
                        serde_json::from_str(&raw).map_err(|e| CoreError::Graph(e.to_string()))?,
                    );
                }
                Ok(hits)
            })
            .await
    }

    async fn stats(&self, scope: GraphStatsScope) -> CoreResult<GraphStats> {
        self.db
            .read_snapshot_async(move |conn| {
                let mut stats = GraphStats::default();
                match scope {
                    GraphStatsScope::All => {
                        let mut stmt = conn
                            .prepare(
                                "SELECT entity_type, COUNT(*)
                                 FROM graph_entities
                                 GROUP BY entity_type",
                            )
                            .map_err(|e| CoreError::Graph(e.to_string()))?;
                        let rows = stmt
                            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                            .map_err(|e| CoreError::Graph(e.to_string()))?;
                        for row in rows {
                            let (etype, count) =
                                row.map_err(|e| CoreError::Graph(e.to_string()))?;
                            stats.add_entity_type(&etype, count.max(0) as usize);
                        }
                        let rel_count: i64 = conn
                            .query_row(
                                "SELECT COUNT(*)
                                 FROM graph_relationships r
                                 WHERE EXISTS (
                                     SELECT 1 FROM graph_entities s
                                     WHERE s.project_id = r.project_id AND s.uuid = r.source_uuid
                                 )
                                 AND EXISTS (
                                     SELECT 1 FROM graph_entities t
                                     WHERE t.project_id = r.project_id AND t.uuid = r.target_uuid
                                 )",
                                [],
                                |r| r.get(0),
                            )
                            .map_err(|e| CoreError::Graph(e.to_string()))?;
                        stats.add_relationships(rel_count.max(0) as usize);
                    }
                    GraphStatsScope::Projects(ids) => {
                        let unique = dedup_projects(&ids);
                        for chunk in unique.chunks(SQL_IN_CHUNK_SIZE) {
                            let ph = placeholders(1, chunk.len());
                            let entity_sql = format!(
                                "SELECT entity_type, COUNT(*)
                                 FROM graph_entities
                                 WHERE project_id IN ({ph})
                                 GROUP BY entity_type"
                            );
                            let mut stmt = conn
                                .prepare(&entity_sql)
                                .map_err(|e| CoreError::Graph(e.to_string()))?;
                            let rows = stmt
                                .query_map(
                                    params_from_iter(chunk.iter().map(String::as_str)),
                                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                                )
                                .map_err(|e| CoreError::Graph(e.to_string()))?;
                            for row in rows {
                                let (etype, count) =
                                    row.map_err(|e| CoreError::Graph(e.to_string()))?;
                                stats.add_entity_type(&etype, count.max(0) as usize);
                            }

                            let rel_sql = format!(
                                "SELECT COUNT(*)
                                 FROM graph_relationships r
                                 WHERE r.project_id IN ({ph})
                                   AND EXISTS (
                                       SELECT 1 FROM graph_entities s
                                       WHERE s.project_id = r.project_id AND s.uuid = r.source_uuid
                                   )
                                   AND EXISTS (
                                       SELECT 1 FROM graph_entities t
                                       WHERE t.project_id = r.project_id AND t.uuid = r.target_uuid
                                   )"
                            );
                            let rel_count: i64 = conn
                                .query_row(
                                    &rel_sql,
                                    params_from_iter(chunk.iter().map(String::as_str)),
                                    |r| r.get(0),
                                )
                                .map_err(|e| CoreError::Graph(e.to_string()))?;
                            stats.add_relationships(rel_count.max(0) as usize);
                        }
                    }
                }
                Ok(stats)
            })
            .await
    }

    async fn export(&self, scope: GraphStatsScope) -> CoreResult<GraphExport> {
        self.db
            .read_snapshot_async(move |conn| {
                let mut out = GraphExport::default();
                match scope {
                    GraphStatsScope::All => {
                        let mut stmt = conn
                            .prepare(
                                "SELECT payload_json FROM graph_entities
                                 ORDER BY project_id ASC, uuid ASC",
                            )
                            .map_err(|e| CoreError::Graph(e.to_string()))?;
                        let rows = stmt
                            .query_map([], |r| r.get::<_, String>(0))
                            .map_err(|e| CoreError::Graph(e.to_string()))?;
                        for row in rows {
                            let raw = row.map_err(|e| CoreError::Graph(e.to_string()))?;
                            out.entities.push(
                                serde_json::from_str(&raw)
                                    .map_err(|e| CoreError::Graph(e.to_string()))?,
                            );
                        }

                        let mut rstmt = conn
                            .prepare(
                                "SELECT r.payload_json
                                 FROM graph_relationships r
                                 WHERE EXISTS (
                                     SELECT 1 FROM graph_entities s
                                     WHERE s.project_id = r.project_id AND s.uuid = r.source_uuid
                                 )
                                 AND EXISTS (
                                     SELECT 1 FROM graph_entities t
                                     WHERE t.project_id = r.project_id AND t.uuid = r.target_uuid
                                 )
                                 ORDER BY r.project_id ASC, r.uuid ASC",
                            )
                            .map_err(|e| CoreError::Graph(e.to_string()))?;
                        let rrows = rstmt
                            .query_map([], |r| r.get::<_, String>(0))
                            .map_err(|e| CoreError::Graph(e.to_string()))?;
                        for row in rrows {
                            let raw = row.map_err(|e| CoreError::Graph(e.to_string()))?;
                            out.relationships.push(
                                serde_json::from_str(&raw)
                                    .map_err(|e| CoreError::Graph(e.to_string()))?,
                            );
                        }
                    }
                    GraphStatsScope::Projects(ids) => {
                        let unique = dedup_projects(&ids);
                        for chunk in unique.chunks(SQL_IN_CHUNK_SIZE) {
                            let ph = placeholders(1, chunk.len());
                            let esql = format!(
                                "SELECT payload_json FROM graph_entities
                                 WHERE project_id IN ({ph})
                                 ORDER BY project_id ASC, uuid ASC"
                            );
                            let mut stmt = conn
                                .prepare(&esql)
                                .map_err(|e| CoreError::Graph(e.to_string()))?;
                            let rows = stmt
                                .query_map(
                                    params_from_iter(chunk.iter().map(String::as_str)),
                                    |r| r.get::<_, String>(0),
                                )
                                .map_err(|e| CoreError::Graph(e.to_string()))?;
                            for row in rows {
                                let raw = row.map_err(|e| CoreError::Graph(e.to_string()))?;
                                out.entities.push(
                                    serde_json::from_str(&raw)
                                        .map_err(|e| CoreError::Graph(e.to_string()))?,
                                );
                            }

                            let rsql = format!(
                                "SELECT r.payload_json
                                 FROM graph_relationships r
                                 WHERE r.project_id IN ({ph})
                                   AND EXISTS (
                                       SELECT 1 FROM graph_entities s
                                       WHERE s.project_id = r.project_id AND s.uuid = r.source_uuid
                                   )
                                   AND EXISTS (
                                       SELECT 1 FROM graph_entities t
                                       WHERE t.project_id = r.project_id AND t.uuid = r.target_uuid
                                   )
                                 ORDER BY r.project_id ASC, r.uuid ASC"
                            );
                            let mut rstmt = conn
                                .prepare(&rsql)
                                .map_err(|e| CoreError::Graph(e.to_string()))?;
                            let rrows = rstmt
                                .query_map(
                                    params_from_iter(chunk.iter().map(String::as_str)),
                                    |r| r.get::<_, String>(0),
                                )
                                .map_err(|e| CoreError::Graph(e.to_string()))?;
                            for row in rrows {
                                let raw = row.map_err(|e| CoreError::Graph(e.to_string()))?;
                                out.relationships.push(
                                    serde_json::from_str(&raw)
                                        .map_err(|e| CoreError::Graph(e.to_string()))?,
                                );
                            }
                        }
                    }
                }
                Ok(out)
            })
            .await
    }

    async fn count_episodes_older_than(
        &self,
        scope: GraphStatsScope,
        cutoff_ms: i64,
    ) -> CoreResult<usize> {
        self.db
            .read_snapshot_async(move |conn| {
                let mut total = 0usize;
                match scope {
                    GraphStatsScope::All => {
                        let count: i64 = conn
                            .query_row(
                                "SELECT COUNT(*) FROM graph_entities
                                 WHERE entity_type = 'Episodic' AND created_at_ms < ?1",
                                params![cutoff_ms],
                                |r| r.get(0),
                            )
                            .map_err(|e| CoreError::Graph(e.to_string()))?;
                        total += count.max(0) as usize;
                    }
                    GraphStatsScope::Projects(ids) => {
                        let unique = dedup_projects(&ids);
                        for chunk in unique.chunks(SQL_IN_CHUNK_SIZE) {
                            let sql = format!(
                                "SELECT COUNT(*) FROM graph_entities
                                 WHERE entity_type = 'Episodic'
                                   AND created_at_ms < ?1
                                   AND project_id IN ({})",
                                placeholders(2, chunk.len())
                            );
                            let mut bind: Vec<rusqlite::types::Value> =
                                Vec::with_capacity(1 + chunk.len());
                            bind.push(rusqlite::types::Value::Integer(cutoff_ms));
                            bind.extend(chunk.iter().cloned().map(rusqlite::types::Value::Text));
                            let count: i64 = conn
                                .query_row(&sql, params_from_iter(bind), |r| r.get(0))
                                .map_err(|e| CoreError::Graph(e.to_string()))?;
                            total += count.max(0) as usize;
                        }
                    }
                }
                Ok(total)
            })
            .await
    }

    async fn delete_episodes_older_than(
        &self,
        scope: GraphStatsScope,
        cutoff_ms: i64,
    ) -> CoreResult<usize> {
        self.db
            .write_async(move |conn| {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| CoreError::Graph(e.to_string()))?;
                let mut deleted = 0usize;
                match scope {
                    GraphStatsScope::All => {
                        tx.execute(
                            "DELETE FROM graph_relationships
                             WHERE EXISTS (
                                 SELECT 1 FROM graph_entities e
                                 WHERE e.project_id = graph_relationships.project_id
                                   AND e.entity_type = 'Episodic'
                                   AND e.created_at_ms < ?1
                                   AND (e.uuid = graph_relationships.source_uuid
                                     OR e.uuid = graph_relationships.target_uuid)
                             )",
                            params![cutoff_ms],
                        )
                        .map_err(|e| CoreError::Graph(e.to_string()))?;
                        deleted += tx
                            .execute(
                                "DELETE FROM graph_entities
                                 WHERE entity_type = 'Episodic' AND created_at_ms < ?1",
                                params![cutoff_ms],
                            )
                            .map_err(|e| CoreError::Graph(e.to_string()))?;
                    }
                    GraphStatsScope::Projects(ids) => {
                        let unique = dedup_projects(&ids);
                        for chunk in unique.chunks(SQL_IN_CHUNK_SIZE) {
                            let ph = placeholders(2, chunk.len());
                            let mut bind: Vec<rusqlite::types::Value> =
                                Vec::with_capacity(1 + chunk.len());
                            bind.push(rusqlite::types::Value::Integer(cutoff_ms));
                            bind.extend(chunk.iter().cloned().map(rusqlite::types::Value::Text));

                            let rel_sql = format!(
                                "DELETE FROM graph_relationships
                                 WHERE project_id IN ({ph})
                                   AND EXISTS (
                                       SELECT 1 FROM graph_entities e
                                       WHERE e.project_id = graph_relationships.project_id
                                         AND e.entity_type = 'Episodic'
                                         AND e.created_at_ms < ?1
                                         AND (e.uuid = graph_relationships.source_uuid
                                           OR e.uuid = graph_relationships.target_uuid)
                                   )"
                            );
                            tx.execute(&rel_sql, params_from_iter(bind.iter().cloned()))
                                .map_err(|e| CoreError::Graph(e.to_string()))?;

                            let ent_sql = format!(
                                "DELETE FROM graph_entities
                                 WHERE entity_type = 'Episodic'
                                   AND created_at_ms < ?1
                                   AND project_id IN ({ph})"
                            );
                            deleted += tx
                                .execute(&ent_sql, params_from_iter(bind))
                                .map_err(|e| CoreError::Graph(e.to_string()))?;
                        }
                    }
                }
                tx.commit().map_err(|e| CoreError::Graph(e.to_string()))?;
                Ok(deleted)
            })
            .await
    }
}
