//! Unit tests for SQL-backed `SqliteGraphStore` and pre-filtered bounded
//! `SqliteVectorIndex`.

use agistack_core::model::{GraphEntity, GraphStatsScope, Relationship};
use agistack_core::ports::{CoreError, GraphStore, VectorIndexPort};
use rusqlite::params;

use crate::SqliteStore;

fn entity(
    project: &str,
    uuid: &str,
    name: &str,
    etype: &str,
    summary: &str,
    ts: i64,
) -> GraphEntity {
    GraphEntity {
        uuid: uuid.into(),
        name: name.into(),
        entity_type: etype.into(),
        summary: summary.into(),
        project_id: project.into(),
        tenant_id: None,
        created_at_ms: ts,
        name_embedding: None,
    }
}

fn rel(project: &str, uuid: &str, src: &str, dst: &str) -> Relationship {
    Relationship {
        uuid: uuid.into(),
        source_uuid: src.into(),
        target_uuid: dst.into(),
        relation_type: "LINKS".into(),
        fact: format!("{src} -> {dst}"),
        score: 1.0,
        project_id: project.into(),
        created_at_ms: 100,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sql_graph_search_stats_and_episode_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("graph_sql.db")).unwrap();
    let g = store.graph();

    g.upsert_entity(entity(
        "p1",
        "e1",
        "Alpha_100%",
        "Entity",
        "core\\engine",
        10,
    ))
    .await
    .unwrap();
    g.upsert_entity(entity("p1", "e2", "AlphaX1000", "Community", "cluster", 20))
        .await
        .unwrap();
    g.upsert_entity(entity("p1", "e3", "OldEp", "Episodic", "first episode", 50))
        .await
        .unwrap();
    g.upsert_entity(entity(
        "p1",
        "e4",
        "NewEp",
        "Episodic",
        "recent episode",
        500,
    ))
    .await
    .unwrap();
    g.upsert_entity(entity(
        "p2",
        "e1",
        "Alpha_100%",
        "Entity",
        "other project",
        10,
    ))
    .await
    .unwrap();

    // Valid edge + dangling edge (pointing to nonexistent node) + episode edge.
    g.upsert_relationship(rel("p1", "r1", "e1", "e2"))
        .await
        .unwrap();
    g.upsert_relationship(rel("p1", "r-dangling", "e1", "missing"))
        .await
        .unwrap();
    g.upsert_relationship(rel("p1", "r-ep", "e3", "e1"))
        .await
        .unwrap();

    // Wildcard escaping: `_`, `%`, `\` must match literally.
    let lit_pct = g.search_entities("p1", "Alpha_100%", 10).await.unwrap();
    assert_eq!(lit_pct.len(), 1);
    assert_eq!(lit_pct[0].uuid, "e1");

    let lit_bs = g.search_entities("p1", "core\\engine", 10).await.unwrap();
    assert_eq!(lit_bs.len(), 1);
    assert_eq!(lit_bs[0].uuid, "e1");

    // Case-insensitive match + limit=0 + limit=1 + limit=usize::MAX.
    assert!(g
        .search_entities("p1", "alpha", 0)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(g.search_entities("p1", "alpha", 1).await.unwrap().len(), 1);
    assert_eq!(
        g.search_entities("p1", "alpha", usize::MAX)
            .await
            .unwrap()
            .len(),
        2
    );

    // Stats: empty Projects, deduplicated duplicate project IDs, dangling edge excluded.
    let empty_stats = g.stats(GraphStatsScope::Projects(vec![])).await.unwrap();
    assert_eq!(empty_stats.total_nodes, 0);
    assert_eq!(empty_stats.relationships, 0);

    let p1_stats = g
        .stats(GraphStatsScope::Projects(vec!["p1".into(), "p1".into()]))
        .await
        .unwrap();
    assert_eq!(p1_stats.entities, 1);
    assert_eq!(p1_stats.communities, 1);
    assert_eq!(p1_stats.episodes, 2);
    assert_eq!(p1_stats.total_nodes, 4);
    assert_eq!(
        p1_stats.relationships, 2,
        "dangling relationship must be excluded from stats"
    );

    let all_stats = g.stats(GraphStatsScope::All).await.unwrap();
    assert_eq!(all_stats.entities, 2);
    assert_eq!(all_stats.total_nodes, 5);
    assert_eq!(all_stats.relationships, 2);

    // Count & delete old episodes atomically (also cleans touching edges).
    assert_eq!(
        g.count_episodes_older_than(GraphStatsScope::Projects(vec!["p1".into()]), 100)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        g.delete_episodes_older_than(GraphStatsScope::Projects(vec!["p1".into()]), 100)
            .await
            .unwrap(),
        1
    );
    assert!(g.get_entity("p1", "e3").await.unwrap().is_none());
    let (_, slice_rels) = g.project_slice("p1").await.unwrap();
    assert_eq!(slice_rels.len(), 1);
    assert_eq!(slice_rels[0].uuid, "r1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sql_graph_neighbors_and_bounded_bfs_subgraph_handle_cycles_diamonds_and_depth_zero() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("graph_bfs.db")).unwrap();
    let g = store.graph();

    // Diamond + cycle + self-loop + incoming-only + disconnected + dangling edge.
    for id in ["a", "b", "c", "d", "in_only", "iso1", "iso2"] {
        g.upsert_entity(entity("p1", id, id, "Entity", "", 1))
            .await
            .unwrap();
    }
    g.upsert_entity(entity("p2", "b", "b-other", "Entity", "", 1))
        .await
        .unwrap();

    // Diamond: a -> b, a -> c, b -> d, c -> d
    g.upsert_relationship(rel("p1", "r1", "a", "b"))
        .await
        .unwrap();
    g.upsert_relationship(rel("p1", "r2", "a", "c"))
        .await
        .unwrap();
    g.upsert_relationship(rel("p1", "r3", "b", "d"))
        .await
        .unwrap();
    g.upsert_relationship(rel("p1", "r4", "c", "d"))
        .await
        .unwrap();
    // Cycle back-edge: d -> a, plus self-loop a -> a
    g.upsert_relationship(rel("p1", "r5", "d", "a"))
        .await
        .unwrap();
    g.upsert_relationship(rel("p1", "r6", "a", "a"))
        .await
        .unwrap();
    // Incoming-only edge to a, disconnected edge, dangling edge
    g.upsert_relationship(rel("p1", "r7", "in_only", "a"))
        .await
        .unwrap();
    g.upsert_relationship(rel("p1", "r8", "iso1", "iso2"))
        .await
        .unwrap();
    g.upsert_relationship(rel("p1", "r9", "a", "nonexistent"))
        .await
        .unwrap();

    // Missing seed -> empty.
    let missing = g.subgraph("p1", "ghost", 3).await.unwrap();
    assert!(missing.entities.is_empty());
    assert!(missing.relationships.is_empty());

    // max_depth == 0 -> seed ONLY, zero relationships (even with self-loop!).
    let d0 = g.subgraph("p1", "a", 0).await.unwrap();
    assert_eq!(d0.entities.len(), 1);
    assert_eq!(d0.entities[0].uuid, "a");
    assert!(d0.relationships.is_empty());

    // neighbors -> direct outgoing excluding self and dangling.
    let nb: Vec<String> = g
        .neighbors("p1", "a")
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.uuid)
        .collect();
    assert_eq!(nb, vec!["b", "c"]);

    // depth = 1 -> {a, b, c} and outgoing edges from a (r1, r2, r6).
    let d1 = g.subgraph("p1", "a", 1).await.unwrap();
    let d1_ids: Vec<&str> = d1.entities.iter().map(|e| e.uuid.as_str()).collect();
    assert_eq!(d1_ids, vec!["a", "b", "c"]);
    assert_eq!(d1.relationships.len(), 3);

    // Large depth with cycle terminates cleanly, visits diamond node `d` once, collects all 6 edges once.
    let d_max = g.subgraph("p1", "a", usize::MAX).await.unwrap();
    let ids: Vec<&str> = d_max.entities.iter().map(|e| e.uuid.as_str()).collect();
    assert_eq!(ids, vec!["a", "b", "c", "d"]);
    assert_eq!(d_max.relationships.len(), 6);

    // Deleting an entity removes both entity and touching edges atomically without touching p2.
    g.delete_entity("p1", "b").await.unwrap();
    assert!(g.get_entity("p1", "b").await.unwrap().is_none());
    assert!(g.get_entity("p2", "b").await.unwrap().is_some());
    let nb_after: Vec<String> = g
        .neighbors("p1", "a")
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.uuid)
        .collect();
    assert_eq!(nb_after, vec!["c"]);
}

#[test]
fn sql_graph_subgraph_and_delete_entity_query_plans_use_relationship_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("graph_eqp.db")).unwrap();

    // 1. Exact `subgraph` BFS hop query (using `ORDER BY +r.uuid ASC`) must seek `idx_graph_rel_source`.
    let bfs_plan: Vec<String> = store
        .db
        .read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "EXPLAIN QUERY PLAN
                     SELECT r.uuid, r.target_uuid, r.payload_json, e.payload_json
                     FROM graph_relationships r
                     INNER JOIN graph_entities e
                       ON e.project_id = r.project_id AND e.uuid = r.target_uuid
                     WHERE r.project_id = ?1
                       AND r.source_uuid IN (?2, ?3)
                     ORDER BY +r.uuid ASC",
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params!["p1", "a", "b"], |r| r.get::<_, String>(3))
                .map_err(|e| CoreError::Storage(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(rows)
        })
        .unwrap();
    assert!(
        bfs_plan
            .iter()
            .any(|line| line.contains("idx_graph_rel_source") && line.contains("source_uuid")),
        "subgraph BFS hop query must use idx_graph_rel_source, got: {bfs_plan:?}"
    );

    // 2. Split `delete_entity` relationship deletes must seek both `idx_graph_rel_source`
    //    and `idx_graph_rel_target`.
    let del_src_plan: Vec<String> = store
        .db
        .read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "EXPLAIN QUERY PLAN
                     DELETE FROM graph_relationships
                     WHERE project_id = ?1 AND source_uuid = ?2",
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params!["p1", "a"], |r| r.get::<_, String>(3))
                .map_err(|e| CoreError::Storage(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(rows)
        })
        .unwrap();
    assert!(
        del_src_plan
            .iter()
            .any(|line| line.contains("idx_graph_rel_source") && line.contains("source_uuid")),
        "delete_entity source delete must use idx_graph_rel_source, got: {del_src_plan:?}"
    );

    let del_tgt_plan: Vec<String> = store
        .db
        .read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "EXPLAIN QUERY PLAN
                     DELETE FROM graph_relationships
                     WHERE project_id = ?1 AND target_uuid = ?2",
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params!["p1", "a"], |r| r.get::<_, String>(3))
                .map_err(|e| CoreError::Storage(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(rows)
        })
        .unwrap();
    assert!(
        del_tgt_plan
            .iter()
            .any(|line| line.contains("idx_graph_rel_target") && line.contains("target_uuid")),
        "delete_entity target delete must use idx_graph_rel_target, got: {del_tgt_plan:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vector_index_prefilters_dimensions_caps_candidates_handles_legacy_json_and_nan() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("vec.db")).unwrap();
    let idx = store.vectors();

    // Mixed dimensions + project isolation + tie-break + NaN safety.
    idx.upsert("p1", "v-b", &[1.0, 0.0]).await.unwrap();
    idx.upsert("p1", "v-a", &[1.0, 0.0]).await.unwrap();
    idx.upsert("p1", "v-4d", &[1.0, 0.0, 0.0, 0.0])
        .await
        .unwrap();
    idx.upsert("p1", "v-zero", &[0.0, 0.0]).await.unwrap();
    idx.upsert("p2", "v-other", &[1.0, 0.0]).await.unwrap();

    // Insert a pre-v5 legacy row (dimensions = 0, vector_blob = NULL, vector_json only)
    // plus a NaN row to verify safe scoring and legacy JSON fallback.
    store
        .db
        .write_sync(|conn| {
            conn.execute(
                "INSERT INTO memory_vectors (project_id, item_id, vector_json, dimensions, updated_at_ms, vector_blob)
                 VALUES ('p1', 'v-legacy', '[0.9, 0.1]', 0, 1, NULL)",
                [],
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
            let nan_blob: Vec<u8> = [f32::NAN, 1.0f32]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect();
            conn.execute(
                "INSERT INTO memory_vectors (project_id, item_id, vector_json, dimensions, updated_at_ms, vector_blob)
                 VALUES ('p1', 'v-nan', '[0.0, 1.0]', 2, 2, ?1)",
                params![nan_blob],
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(())
        })
        .unwrap();

    // k = 0 and empty vector return empty.
    assert!(idx.query("p1", &[1.0, 0.0], 0).await.unwrap().is_empty());
    assert!(idx.query("p1", &[], 5).await.unwrap().is_empty());

    let hits = idx.query("p1", &[1.0, 0.0], 10).await.unwrap();
    let hit_ids: Vec<&str> = hits.iter().map(|h| h.id.as_str()).collect();
    // 4-dim vector and p2 vector must be excluded; v-a beats v-b via deterministic id ASC tie-break;
    // v-legacy decoded from JSON; v-nan clamped to 0.0 (never sorts above 1.0!).
    assert!(!hit_ids.contains(&"v-4d"));
    assert!(!hit_ids.contains(&"v-other"));
    assert_eq!(hit_ids[0], "v-a");
    assert_eq!(hit_ids[1], "v-b");
    assert_eq!(hit_ids[2], "v-legacy");
    assert!(hits.iter().all(|h| h.score.is_finite()));

    // Verify hard candidate cap via `with_max_candidates(3)` over 10 inserted rows.
    for i in 0..10usize {
        store
            .db
            .write_sync(|conn| {
                let blob: Vec<u8> = [1.0f32, 0.0f32]
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect();
                conn.execute(
                    "INSERT INTO memory_vectors (project_id, item_id, vector_json, dimensions, updated_at_ms, vector_blob)
                     VALUES ('p-cap', ?1, '[1.0, 0.0]', 2, ?2, ?3)",
                    params![format!("item-{i:02}"), (1000 + i) as i64, blob],
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
                Ok(())
            })
            .unwrap();
    }
    let capped = store.vectors().with_max_candidates(3);
    let capped_hits = capped.query("p-cap", &[1.0, 0.0], 10).await.unwrap();
    assert_eq!(capped_hits.len(), 3);
    let capped_ids: Vec<&str> = capped_hits.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(capped_ids, vec!["item-07", "item-08", "item-09"]);
}
