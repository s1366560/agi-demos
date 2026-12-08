//! Memory & Knowledge Graph first-party tools (`memory_save`, `memory_search`, `graph_query`).

use std::sync::Arc;

use agistack_core::model::Memory;
use agistack_core::ports::{CoreError, CoreResult, GraphStore, MemoryRepository};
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

fn default_limit() -> usize {
    10
}
fn default_depth() -> usize {
    1
}

pub async fn tool_memory_save(
    project_id: &str,
    repo: &Arc<dyn MemoryRepository>,
    input_json: &str,
) -> CoreResult<String> {
    let args: MemorySaveArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid memory_save args: {e}")))?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let id = format!("mem-{now_ms}-{}", args.title.len());
    let memory = Memory {
        id: id.clone(),
        project_id: project_id.to_string(),
        title: args.title,
        content: args.content,
        author_id: "agent".into(),
        content_type: "text".into(),
        tags: args.tags,
        entities: Vec::new(),
        version: 1,
        status: "active".into(),
        created_at_ms: now_ms,
        embedding: None,
    };
    let saved = repo.save(memory).await?;
    Ok(json!({ "id": saved.id, "title": saved.title, "project_id": saved.project_id }).to_string())
}

pub async fn tool_memory_search(
    project_id: &str,
    repo: &Arc<dyn MemoryRepository>,
    input_json: &str,
) -> CoreResult<String> {
    let args: MemorySearchArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid memory_search args: {e}")))?;
    let hits = repo
        .search_by_project(project_id, &args.query, args.limit.clamp(1, 50))
        .await?;
    Ok(serde_json::to_string(&json!({
        "query": args.query,
        "count": hits.len(),
        "memories": hits,
    }))
    .unwrap_or_default())
}

pub async fn tool_graph_query(
    project_id: &str,
    graph: &Arc<dyn GraphStore>,
    input_json: &str,
) -> CoreResult<String> {
    let args: GraphQueryArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid graph_query args: {e}")))?;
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
