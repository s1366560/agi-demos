use super::{GraphEdgeDto, GraphNodeDto, MemoryItemDto};
use agistack_core::model::{GraphEntity, Memory, Relationship};

impl From<Memory> for MemoryItemDto {
    fn from(m: Memory) -> Self {
        Self {
            id: m.id,
            project_id: m.project_id,
            title: m.title,
            content: m.content,
            tags: m.tags,
            created_at_ms: m.created_at_ms,
        }
    }
}

impl From<GraphEntity> for GraphNodeDto {
    fn from(e: GraphEntity) -> Self {
        Self {
            uuid: e.uuid,
            name: e.name,
            entity_type: e.entity_type,
            summary: e.summary,
        }
    }
}

impl From<Relationship> for GraphEdgeDto {
    fn from(r: Relationship) -> Self {
        Self {
            uuid: r.uuid,
            source_uuid: r.source_uuid,
            target_uuid: r.target_uuid,
            relation_type: r.relation_type,
            fact: r.fact,
        }
    }
}
