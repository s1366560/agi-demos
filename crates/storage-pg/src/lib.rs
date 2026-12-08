//! `agistack-storage-pg`: clean greenfield 15-table PostgreSQL storage layer.

pub mod memory_store;
pub mod session_store;

use agistack_core::ports::{CoreError, CoreResult};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;

pub use memory_store::PgMemoryStore;
pub use session_store::{PgSessionLease, PgSessionSearchHit, PgSessionStore};

/// Static SQL for the 15-table clean greenfield Postgres schema.
pub const INITIAL_SCHEMA_SQL: &str = include_str!("../migrations/0001_initial_schema.sql");

/// Connection handle to the clean 15-table AGI Stack Postgres database.
#[derive(Clone)]
pub struct PgStore {
    pool: PgPool,
}

impl PgStore {
    pub async fn connect(database_url: &str, max_connections: u32) -> CoreResult<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(max_connections.max(2))
            .connect(database_url)
            .await
            .map_err(|e| CoreError::Storage(format!("connect postgres: {e}")))?;
        Ok(Self { pool })
    }

    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Run embedded SQLx migrations against the connected Postgres database.
    pub async fn migrate(&self) -> CoreResult<()> {
        sqlx::migrate!("./migrations")
            .run(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("run pg migrations: {e}")))
    }

    pub fn sessions(&self, tenant_id: &str, project_id: &str) -> PgSessionStore {
        PgSessionStore::new(self.pool.clone(), tenant_id, project_id)
    }

    pub fn memories(&self, tenant_id: &str) -> PgMemoryStore {
        PgMemoryStore::new(self.pool.clone(), tenant_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_greenfield_migration_defines_exactly_fifteen_tables() {
        let create_count = INITIAL_SCHEMA_SQL
            .lines()
            .filter(|line| line.trim_start().starts_with("CREATE TABLE IF NOT EXISTS "))
            .count();
        assert_eq!(
            create_count, 15,
            "blueprint specifies clean 15-table PG schema"
        );
        assert!(INITIAL_SCHEMA_SQL.contains("PRIMARY KEY (tenant_id, project_id, session_id)"));
        assert!(!INITIAL_SCHEMA_SQL.contains("account_id"));
    }
}
