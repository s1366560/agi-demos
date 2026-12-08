//! SQLite-backed `MemoryRepository`, `VectorIndexPort`, and `petgraph`-backed `GraphStore`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use agistack_core::model::{
    GraphEntity, GraphExport, GraphStats, GraphStatsScope, Memory, Relationship, Subgraph,
};
use agistack_core::ports::legacy_memory::{
    LegacyMemoryScope, LegacyMemoryWriteLease, LocalMemoryWriteLease,
};
use agistack_core::ports::{
    CoreError, CoreResult, GraphStore, MemoryRepository, ScoredId, VectorIndexPort,
};
use async_trait::async_trait;
use petgraph::graph::DiGraph;
use rusqlite::{params, Connection, OptionalExtension};

#[derive(Clone)]
pub struct SqliteMemoryStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteMemoryStore {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn }
    }
}

#[async_trait]
impl MemoryRepository for SqliteMemoryStore {
    async fn begin_legacy_write(
        &self,
        project_id: &str,
        _memory_id: Option<&str>,
    ) -> CoreResult<Box<dyn LegacyMemoryWriteLease>> {
        Ok(Box::new(LocalMemoryWriteLease(LegacyMemoryScope {
            project_id: project_id.to_string(),
            tenant_id: None,
        })))
    }

    async fn close_write_admission(&self) {}

    async fn save(&self, memory: Memory) -> CoreResult<Memory> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let json = serde_json::to_string(&memory)
            .map_err(|e| CoreError::Storage(format!("serialize memory: {e}")))?;
        conn.execute(
            "INSERT INTO memories (id, project_id, title, content, payload_json, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
               title = excluded.title,
               content = excluded.content,
               payload_json = excluded.payload_json,
               updated_at_ms = excluded.updated_at_ms",
            params![
                memory.id,
                memory.project_id,
                memory.title,
                memory.content,
                json,
                memory.created_at_ms,
                memory.created_at_ms,
            ],
        )
        .map_err(|e| CoreError::Storage(e.to_string()))?;
        Ok(memory)
    }

    async fn find_by_id(&self, id: &str) -> CoreResult<Option<Memory>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM memories WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        match raw {
            Some(s) => Ok(Some(
                serde_json::from_str(&s).map_err(|e| CoreError::Storage(e.to_string()))?,
            )),
            None => Ok(None),
        }
    }

    async fn list_by_project(
        &self,
        project_id: &str,
        limit: usize,
        offset: usize,
    ) -> CoreResult<Vec<Memory>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let lim = i64::try_from(limit).unwrap_or(i64::MAX);
        let off = i64::try_from(offset).unwrap_or(0);
        let mut stmt = conn
            .prepare(
                "SELECT payload_json FROM memories
                 WHERE project_id = ?1
                 ORDER BY updated_at_ms DESC, id ASC
                 LIMIT ?2 OFFSET ?3",
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![project_id, lim, off], |r| r.get::<_, String>(0))
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            let raw = row.map_err(|e| CoreError::Storage(e.to_string()))?;
            out.push(serde_json::from_str(&raw).map_err(|e| CoreError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    async fn delete(&self, id: &str) -> CoreResult<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let changed = conn
            .execute("DELETE FROM memories WHERE id = ?1", params![id])
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        Ok(changed > 0)
    }
}

#[derive(Clone)]
pub struct SqliteVectorIndex {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteVectorIndex {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn }
    }
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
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
impl VectorIndexPort for SqliteVectorIndex {
    async fn upsert(&self, project_id: &str, id: &str, vector: &[f32]) -> CoreResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Vector("sqlite lock poisoned".into()))?;
        let raw = serde_json::to_string(vector).map_err(|e| CoreError::Vector(e.to_string()))?;
        conn.execute(
            "INSERT INTO memory_vectors (project_id, item_id, vector_json)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id, item_id) DO UPDATE SET vector_json = excluded.vector_json",
            params![project_id, id, raw],
        )
        .map_err(|e| CoreError::Vector(e.to_string()))?;
        Ok(())
    }

    async fn query(&self, project_id: &str, vector: &[f32], k: usize) -> CoreResult<Vec<ScoredId>> {
        if k == 0 {
            return Ok(Vec::new());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Vector("sqlite lock poisoned".into()))?;
        let mut stmt = conn
            .prepare("SELECT item_id, vector_json FROM memory_vectors WHERE project_id = ?1")
            .map_err(|e| CoreError::Vector(e.to_string()))?;
        let rows = stmt
            .query_map(params![project_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| CoreError::Vector(e.to_string()))?;
        let mut hits = Vec::new();
        for row in rows {
            let (id, raw) = row.map_err(|e| CoreError::Vector(e.to_string()))?;
            let stored: Vec<f32> =
                serde_json::from_str(&raw).map_err(|e| CoreError::Vector(e.to_string()))?;
            hits.push(ScoredId {
                id,
                score: cosine_similarity(vector, &stored),
            });
        }
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
        hits.truncate(k);
        Ok(hits)
    }

    async fn remove(&self, project_id: &str, id: &str) -> CoreResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Vector("sqlite lock poisoned".into()))?;
        conn.execute(
            "DELETE FROM memory_vectors WHERE project_id = ?1 AND item_id = ?2",
            params![project_id, id],
        )
        .map_err(|e| CoreError::Vector(e.to_string()))?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct SqliteGraphStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteGraphStore {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn }
    }

    fn load_project_graph(
        conn: &Connection,
        project_id: &str,
    ) -> CoreResult<(BTreeMap<String, GraphEntity>, Vec<Relationship>)> {
        let mut entities = BTreeMap::new();
        {
            let mut stmt = conn
                .prepare("SELECT payload_json FROM graph_entities WHERE project_id = ?1")
                .map_err(|e| CoreError::Graph(e.to_string()))?;
            let rows = stmt
                .query_map(params![project_id], |r| r.get::<_, String>(0))
                .map_err(|e| CoreError::Graph(e.to_string()))?;
            for row in rows {
                let raw = row.map_err(|e| CoreError::Graph(e.to_string()))?;
                let entity: GraphEntity =
                    serde_json::from_str(&raw).map_err(|e| CoreError::Graph(e.to_string()))?;
                entities.insert(entity.uuid.clone(), entity);
            }
        }
        let mut rels = Vec::new();
        {
            let mut stmt = conn
                .prepare("SELECT payload_json FROM graph_relationships WHERE project_id = ?1")
                .map_err(|e| CoreError::Graph(e.to_string()))?;
            let rows = stmt
                .query_map(params![project_id], |r| r.get::<_, String>(0))
                .map_err(|e| CoreError::Graph(e.to_string()))?;
            for row in rows {
                let raw = row.map_err(|e| CoreError::Graph(e.to_string()))?;
                let rel: Relationship =
                    serde_json::from_str(&raw).map_err(|e| CoreError::Graph(e.to_string()))?;
                rels.push(rel);
            }
        }
        Ok((entities, rels))
    }

    fn scope_projects(conn: &Connection, scope: &GraphStatsScope) -> CoreResult<Vec<String>> {
        match scope {
            GraphStatsScope::Projects(ids) => Ok(ids.clone()),
            GraphStatsScope::All => {
                let mut stmt = conn
                    .prepare(
                        "SELECT DISTINCT project_id FROM graph_entities
                         UNION
                         SELECT DISTINCT project_id FROM graph_relationships",
                    )
                    .map_err(|e| CoreError::Graph(e.to_string()))?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(|e| CoreError::Graph(e.to_string()))?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row.map_err(|e| CoreError::Graph(e.to_string()))?);
                }
                Ok(out)
            }
        }
    }
}

#[async_trait]
impl GraphStore for SqliteGraphStore {
    async fn upsert_entity(&self, entity: GraphEntity) -> CoreResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Graph("sqlite lock poisoned".into()))?;
        let raw = serde_json::to_string(&entity).map_err(|e| CoreError::Graph(e.to_string()))?;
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
    }

    async fn upsert_relationship(&self, rel: Relationship) -> CoreResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Graph("sqlite lock poisoned".into()))?;
        let raw = serde_json::to_string(&rel).map_err(|e| CoreError::Graph(e.to_string()))?;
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
    }

    async fn delete_entity(&self, project_id: &str, uuid: &str) -> CoreResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Graph("sqlite lock poisoned".into()))?;
        conn.execute(
            "DELETE FROM graph_entities WHERE project_id = ?1 AND uuid = ?2",
            params![project_id, uuid],
        )
        .map_err(|e| CoreError::Graph(e.to_string()))?;
        conn.execute(
            "DELETE FROM graph_relationships WHERE project_id = ?1 AND (source_uuid = ?2 OR target_uuid = ?2)",
            params![project_id, uuid],
        )
        .map_err(|e| CoreError::Graph(e.to_string()))?;
        Ok(())
    }

    async fn delete_relationship(&self, project_id: &str, uuid: &str) -> CoreResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Graph("sqlite lock poisoned".into()))?;
        conn.execute(
            "DELETE FROM graph_relationships WHERE project_id = ?1 AND uuid = ?2",
            params![project_id, uuid],
        )
        .map_err(|e| CoreError::Graph(e.to_string()))?;
        Ok(())
    }

    async fn get_entity(&self, project_id: &str, uuid: &str) -> CoreResult<Option<GraphEntity>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Graph("sqlite lock poisoned".into()))?;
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
    }

    async fn neighbors(&self, project_id: &str, uuid: &str) -> CoreResult<Vec<GraphEntity>> {
        let sub = self.subgraph(project_id, uuid, 1).await?;
        Ok(sub
            .entities
            .into_iter()
            .filter(|e| e.uuid != uuid)
            .collect())
    }

    async fn subgraph(
        &self,
        project_id: &str,
        uuid: &str,
        max_depth: usize,
    ) -> CoreResult<Subgraph> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Graph("sqlite lock poisoned".into()))?;
        let (entities_map, rels) = Self::load_project_graph(&conn, project_id)?;
        let Some(seed) = entities_map.get(uuid) else {
            return Ok(Subgraph {
                entities: Vec::new(),
                relationships: Vec::new(),
            });
        };

        // Build directed petgraph for clean outgoing traversal.
        let mut graph = DiGraph::<String, Relationship>::new();
        let mut idx_by_uuid = BTreeMap::new();
        for id in entities_map.keys() {
            idx_by_uuid.insert(id.clone(), graph.add_node(id.clone()));
        }
        for rel in rels {
            if let (Some(&src), Some(&dst)) = (
                idx_by_uuid.get(&rel.source_uuid),
                idx_by_uuid.get(&rel.target_uuid),
            ) {
                graph.add_edge(src, dst, rel);
            }
        }

        let mut visited_ids = BTreeSet::new();
        let mut collected_rels = Vec::new();
        let mut queue = VecDeque::new();
        visited_ids.insert(seed.uuid.clone());
        queue.push_back((idx_by_uuid[uuid], 0usize));

        while let Some((node_idx, depth)) = queue.pop_front() {
            if depth >= max_depth {
                continue;
            }
            for edge in graph.edges(node_idx) {
                let target_idx = petgraph::visit::EdgeRef::target(&edge);
                let target_uuid = &graph[target_idx];
                collected_rels.push(edge.weight().clone());
                if visited_ids.insert(target_uuid.clone()) {
                    queue.push_back((target_idx, depth + 1));
                }
            }
        }

        let entities = visited_ids
            .into_iter()
            .filter_map(|id| entities_map.get(&id).cloned())
            .collect();
        Ok(Subgraph {
            entities,
            relationships: collected_rels,
        })
    }

    async fn project_slice(
        &self,
        project_id: &str,
    ) -> CoreResult<(Vec<GraphEntity>, Vec<Relationship>)> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Graph("sqlite lock poisoned".into()))?;
        let (entities_map, rels) = Self::load_project_graph(&conn, project_id)?;
        let filtered_rels = rels
            .into_iter()
            .filter(|r| {
                entities_map.contains_key(&r.source_uuid)
                    && entities_map.contains_key(&r.target_uuid)
            })
            .collect();
        Ok((entities_map.into_values().collect(), filtered_rels))
    }

    async fn search_entities(
        &self,
        project_id: &str,
        query: &str,
        limit: usize,
    ) -> CoreResult<Vec<GraphEntity>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Graph("sqlite lock poisoned".into()))?;
        let (entities_map, _) = Self::load_project_graph(&conn, project_id)?;
        let needle = query.to_lowercase();
        let mut hits: Vec<GraphEntity> = entities_map
            .into_values()
            .filter(|e| {
                e.name.to_lowercase().contains(&needle)
                    || e.summary.to_lowercase().contains(&needle)
            })
            .collect();
        hits.truncate(limit);
        Ok(hits)
    }

    async fn stats(&self, scope: GraphStatsScope) -> CoreResult<GraphStats> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Graph("sqlite lock poisoned".into()))?;
        let projects = Self::scope_projects(&conn, &scope)?;
        let mut stats = GraphStats::default();
        for pid in projects {
            let (entities, rels) = Self::load_project_graph(&conn, &pid)?;
            for entity in entities.values() {
                stats.add_entity_type(&entity.entity_type, 1);
            }
            stats.add_relationships(rels.len());
        }
        Ok(stats)
    }

    async fn export(&self, scope: GraphStatsScope) -> CoreResult<GraphExport> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Graph("sqlite lock poisoned".into()))?;
        let projects = Self::scope_projects(&conn, &scope)?;
        let mut out = GraphExport::default();
        for pid in projects {
            let (entities, rels) = Self::load_project_graph(&conn, &pid)?;
            out.entities.extend(entities.into_values());
            out.relationships.extend(rels);
        }
        Ok(out)
    }

    async fn count_episodes_older_than(
        &self,
        scope: GraphStatsScope,
        cutoff_ms: i64,
    ) -> CoreResult<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Graph("sqlite lock poisoned".into()))?;
        let projects = Self::scope_projects(&conn, &scope)?;
        let mut total = 0usize;
        for pid in projects {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM graph_entities
                     WHERE project_id = ?1 AND entity_type = 'Episodic' AND created_at_ms < ?2",
                    params![pid, cutoff_ms],
                    |r| r.get(0),
                )
                .map_err(|e| CoreError::Graph(e.to_string()))?;
            total += count as usize;
        }
        Ok(total)
    }

    async fn delete_episodes_older_than(
        &self,
        scope: GraphStatsScope,
        cutoff_ms: i64,
    ) -> CoreResult<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Graph("sqlite lock poisoned".into()))?;
        let projects = Self::scope_projects(&conn, &scope)?;
        let mut deleted = 0usize;
        for pid in projects {
            let mut stmt = conn
                .prepare(
                    "SELECT uuid FROM graph_entities
                     WHERE project_id = ?1 AND entity_type = 'Episodic' AND created_at_ms < ?2",
                )
                .map_err(|e| CoreError::Graph(e.to_string()))?;
            let ids: Vec<String> = stmt
                .query_map(params![&pid, cutoff_ms], |r| r.get(0))
                .map_err(|e| CoreError::Graph(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Graph(e.to_string()))?;
            for id in ids {
                conn.execute(
                    "DELETE FROM graph_entities WHERE project_id = ?1 AND uuid = ?2",
                    params![&pid, &id],
                )
                .map_err(|e| CoreError::Graph(e.to_string()))?;
                conn.execute(
                    "DELETE FROM graph_relationships WHERE project_id = ?1 AND (source_uuid = ?2 OR target_uuid = ?2)",
                    params![&pid, &id],
                )
                .map_err(|e| CoreError::Graph(e.to_string()))?;
                deleted += 1;
            }
        }
        Ok(deleted)
    }
}
