//! Compatibility re-export facade for SQLite memory, vector, and SQL graph stores.

pub use crate::graph_store::SqliteGraphStore;
pub use crate::memory_store::SqliteMemoryStore;
pub use crate::vector_index::{SqliteVectorIndex, DEFAULT_MAX_VECTOR_CANDIDATES};
