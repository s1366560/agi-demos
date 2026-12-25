//! Memory & Knowledge Graph first-party tools (`memory_save`, `memory_search`,
//! `graph_query`, `graph_upsert`) with Hybrid Vector + Keyword RRF recall.

use std::collections::HashMap;
use std::sync::Arc;

use agistack_core::graph::{rrf_fuse, KEYWORD_WEIGHT, RRF_K, VECTOR_WEIGHT};
use agistack_core::model::{GraphEntity, Memory, Relationship};
use agistack_core::ports::{
    CoreError, CoreResult, EmbeddingPort, GraphStore, MemoryRepository, VectorIndexPort,
};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemorySaveArgs {
    title: String,
    content: String,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemorySearchArgs {
    query: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphQueryArgs {
    query: String,
    #[serde(default = "default_depth")]
    depth: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphUpsertArgs {
    source: String,
    relation: String,
    target: String,
    #[serde(default)]
    source_type: Option<String>,
    #[serde(default)]
    target_type: Option<String>,
    #[serde(default)]
    fact: Option<String>,
}

fn default_limit() -> usize {
    10
}
fn default_depth() -> usize {
    1
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn stable_slug(project_id: &str, name: &str) -> String {
    let mut out = String::from("ent-");
    for ch in project_id
        .chars()
        .chain(std::iter::once('-'))
        .chain(name.chars())
    {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

pub async fn tool_memory_save(
    project_id: &str,
    repo: &Arc<dyn MemoryRepository>,
    vectors: Option<&Arc<dyn VectorIndexPort>>,
    embedder: Option<&Arc<dyn EmbeddingPort>>,
    input_json: &str,
) -> CoreResult<String> {
    let args: MemorySaveArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid memory_save args: {e}")))?;
    let text = format!("{}\n{}", args.title, args.content);
    let memory = Memory {
        id: format!("mem-{}", uuid::Uuid::new_v4()),
        project_id: project_id.to_string(),
        title: args.title,
        content: args.content,
        author_id: "agent".into(),
        content_type: "text".into(),
        tags: args.tags,
        entities: Vec::new(),
        version: 1,
        status: "active".into(),
        created_at_ms: now_millis(),
        embedding: None,
    };
    let (saved, status) =
        save_prepared(memory, repo, vectors, embedder, Some(&text), || true).await?;
    Ok(json!({
        "id": saved.id, "title":saved.title, "project_id":saved.project_id,
        "indexed_vector":status=="indexed","index_status":status,
    })
    .to_string())
}

/// Save a prepared body before awaiting a remote embedding. A failed index
/// never rolls the body back or causes a second write to an edited record.
pub async fn save_prepared(
    memory: Memory,
    repo: &Arc<dyn MemoryRepository>,
    vectors: Option<&Arc<dyn VectorIndexPort>>,
    embedder: Option<&Arc<dyn EmbeddingPort>>,
    text: Option<&str>,
    authorized: impl Fn() -> bool + Send + Sync,
) -> CoreResult<(Memory, &'static str)> {
    if !authorized() {
        return Err(CoreError::Tool("memory write denied".into()));
    }
    let revision = uuid::Uuid::new_v4().to_string();
    let saved = repo.save_for_index(memory, &revision).await?;
    let (Some(index), Some(embedder), Some(text)) = (vectors, embedder, text) else {
        return Ok((saved, "disabled"));
    };
    if !authorized() {
        return Ok((saved, "index_failed"));
    }
    let vector = match embedder.embed(text).await {
        Ok(v) if !v.is_empty() && v.iter().all(|n| n.is_finite()) => v,
        _ => return Ok((saved, "embedding_failed")),
    };
    if !authorized() {
        return Ok((saved, "index_failed"));
    }
    let status = match index
        .upsert_if_current(&saved.project_id, &saved.id, &revision, &vector)
        .await
    {
        Ok(true) => "indexed",
        Ok(false) => "superseded",
        Err(_) => "index_failed",
    };
    Ok((saved, status))
}

pub async fn tool_memory_search(
    project_id: &str,
    repo: &Arc<dyn MemoryRepository>,
    vectors: Option<&Arc<dyn VectorIndexPort>>,
    embedder: Option<&Arc<dyn EmbeddingPort>>,
    input_json: &str,
) -> CoreResult<String> {
    let args: MemorySearchArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid memory_search args: {e}")))?;
    let limit = args.limit.clamp(1, 50);
    let keyword_hits = repo
        .search_by_project(project_id, &args.query, limit.saturating_mul(2))
        .await?;

    let mut by_id: HashMap<String, Memory> = keyword_hits
        .iter()
        .cloned()
        .map(|m| (m.id.clone(), m))
        .collect();
    let keyword_ids: Vec<String> = keyword_hits.iter().map(|m| m.id.clone()).collect();

    let mut vector_ids = Vec::new();
    let mut hybrid_used = false;
    if let (Some(vec_index), Some(emb)) = (vectors, embedder) {
        if let Ok(q_vec) = emb.embed(&args.query).await {
            if let Ok(scored) = vec_index
                .query(project_id, &q_vec, limit.saturating_mul(2))
                .await
            {
                hybrid_used = !scored.is_empty();
                let mut missing = Vec::new();
                for hit in scored {
                    if hit.score > 0.0 {
                        if !by_id.contains_key(&hit.id) {
                            missing.push(hit.id.clone());
                        }
                        vector_ids.push(hit.id);
                    }
                }
                if !missing.is_empty() {
                    if let Ok(hydrated) = repo.find_by_ids(&missing).await {
                        for mem in hydrated {
                            if mem.project_id == project_id {
                                by_id.insert(mem.id.clone(), mem);
                            }
                        }
                    }
                }
            }
        }
    }

    let (ordered_memories, scores): (Vec<Memory>, HashMap<String, f64>) = if !vector_ids.is_empty()
    {
        let fused = rrf_fuse(
            &vector_ids,
            &keyword_ids,
            VECTOR_WEIGHT,
            KEYWORD_WEIGHT,
            RRF_K,
        );
        let mut out = Vec::with_capacity(limit.min(fused.len()));
        let mut score_map = HashMap::new();
        for ranked in fused.into_iter().take(limit) {
            if let Some(mem) = by_id.remove(&ranked.id) {
                score_map.insert(mem.id.clone(), ranked.score);
                out.push(mem);
            }
        }
        (out, score_map)
    } else {
        (
            keyword_hits.into_iter().take(limit).collect(),
            HashMap::new(),
        )
    };

    Ok(serde_json::to_string(&json!({
        "query": args.query,
        "hybrid": hybrid_used,
        "keyword_hits": keyword_ids.len(),
        "vector_hits": vector_ids.len(),
        "count": ordered_memories.len(),
        "scores": scores,
        "memories": ordered_memories,
    }))
    .unwrap_or_default())
}

pub async fn tool_graph_query(
    project_id: &str,
    graph: &Arc<dyn GraphStore>,
    input_json: &str,
) -> CoreResult<String> {
    let args: GraphQueryArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid graph_query args: {e}")))?;
    let seeds = graph
        .search_entities(project_id, &args.query, args.limit.clamp(1, 20))
        .await?;
    let mut subgraphs = Vec::new();
    for seed in seeds.iter().take(5) {
        let sub = graph
            .subgraph(project_id, &seed.uuid, args.depth.min(3))
            .await?;
        subgraphs.push(sub);
    }
    Ok(serde_json::to_string(&json!({
        "query": args.query,
        "seed_count": seeds.len(),
        "subgraphs": subgraphs,
    }))
    .unwrap_or_default())
}

pub async fn tool_graph_upsert(
    project_id: &str,
    graph: &Arc<dyn GraphStore>,
    input_json: &str,
) -> CoreResult<String> {
    let args: GraphUpsertArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid graph_upsert args: {e}")))?;
    let src_name = args.source.trim();
    let dst_name = args.target.trim();
    let rel_name = args.relation.trim();
    if src_name.is_empty() || dst_name.is_empty() || rel_name.is_empty() {
        return Err(CoreError::ToolRejected(
            "graph_upsert requires non-empty source, relation, and target".into(),
        ));
    }

    let now_ms = now_millis();
    let src_uuid = stable_slug(project_id, src_name);
    let dst_uuid = stable_slug(project_id, dst_name);
    let rel_uuid = format!(
        "rel-{:x}",
        fnv1a_32(format!("{project_id}:{src_uuid}:{rel_name}:{dst_uuid}").as_bytes())
    );
    let fact = args
        .fact
        .unwrap_or_else(|| format!("{src_name} {rel_name} {dst_name}"));

    graph
        .upsert_entity(GraphEntity {
            uuid: src_uuid.clone(),
            name: src_name.to_string(),
            entity_type: args.source_type.unwrap_or_else(|| "Concept".into()),
            summary: fact.clone(),
            project_id: project_id.to_string(),
            tenant_id: None,
            created_at_ms: now_ms,
            name_embedding: None,
        })
        .await?;
    graph
        .upsert_entity(GraphEntity {
            uuid: dst_uuid.clone(),
            name: dst_name.to_string(),
            entity_type: args.target_type.unwrap_or_else(|| "Concept".into()),
            summary: fact.clone(),
            project_id: project_id.to_string(),
            tenant_id: None,
            created_at_ms: now_ms,
            name_embedding: None,
        })
        .await?;
    graph
        .upsert_relationship(Relationship {
            uuid: rel_uuid.clone(),
            source_uuid: src_uuid.clone(),
            target_uuid: dst_uuid.clone(),
            relation_type: rel_name.to_string(),
            fact: fact.clone(),
            score: 1.0,
            project_id: project_id.to_string(),
            created_at_ms: now_ms,
        })
        .await?;

    Ok(json!({
        "relationship_uuid": rel_uuid,
        "source_uuid": src_uuid,
        "target_uuid": dst_uuid,
        "relation": rel_name,
        "fact": fact,
    })
    .to_string())
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c9dc5;
    for &b in bytes {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x01000193);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_adapters_mem::{InMemoryGraphStore, InMemoryMemoryRepository};

    #[tokio::test]
    async fn invalid_memory_and_graph_args_return_tool_rejected_without_touching_storage() {
        let repo: Arc<dyn MemoryRepository> = Arc::new(InMemoryMemoryRepository::new());
        let graph: Arc<dyn GraphStore> = Arc::new(InMemoryGraphStore::new());

        assert!(matches!(
            tool_memory_save("default", &repo, None, None, "{}")
                .await
                .unwrap_err(),
            CoreError::ToolRejected(_)
        ));
        assert!(matches!(
            tool_memory_search("default", &repo, None, None, "{}")
                .await
                .unwrap_err(),
            CoreError::ToolRejected(_)
        ));
        assert!(matches!(
            tool_graph_query("default", &graph, "{}").await.unwrap_err(),
            CoreError::ToolRejected(_)
        ));
        assert!(matches!(
            tool_graph_upsert("default", &graph, "{}")
                .await
                .unwrap_err(),
            CoreError::ToolRejected(_)
        ));
        assert!(matches!(
            tool_graph_upsert(
                "default",
                &graph,
                r#"{"source":" ","relation":"rel","target":"b"}"#
            )
            .await
            .unwrap_err(),
            CoreError::ToolRejected(_)
        ));
        assert!(repo
            .list_by_project("default", 10, 0)
            .await
            .unwrap()
            .is_empty());
        let (entities, rels) = graph.project_slice("default").await.unwrap();
        assert!(entities.is_empty() && rels.is_empty());
    }
}
