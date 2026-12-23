//! Disposable PostgreSQL integration test verifying `PgAttachmentMetadataStore::insert`
//! attributes `attachments.tenant_id` on write without misattributing ambiguous sessions.

use agistack_storage_pg::{PgAttachmentMetadataStore, PgStore, StoredPgAttachment};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;

async fn isolated_pool(base_url: &str, schema: &str) -> PgPool {
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(base_url)
        .await
        .expect("connect base TEST_DATABASE_URL");
    sqlx::query(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .execute(&admin)
        .await
        .expect("drop schema");
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .expect("create schema");
    admin.close().await;

    let schema_owned = schema.to_string();
    PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _meta| {
            let s = schema_owned.clone();
            Box::pin(async move {
                sqlx::query(&format!("SET search_path TO {s}, public"))
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(base_url)
        .await
        .expect("connect schema pool")
}

fn sample_attachment(id: &str, session_id: &str, byte_size: u64, now: i64) -> StoredPgAttachment {
    StoredPgAttachment {
        id: id.to_string(),
        session_id: session_id.to_string(),
        filename: format!("{id}.bin"),
        mime_type: "application/octet-stream".to_string(),
        byte_size,
        sha256: format!("sha-{id}"),
        object_key: format!("blobs/{id}"),
        created_at_ms: now,
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn pg_attachment_insert_attributes_tenant_unambiguously() {
    let base_url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let schema = format!(
        "att_tid_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    );
    let pool = isolated_pool(&base_url, &schema).await;

    let store = PgStore::from_pool(pool.clone());
    store.migrate().await.expect("run migrations 0001..0015");

    let now = chrono::Utc::now().timestamp_millis();
    for (tid, sid) in [
        ("tenant-alpha", "sess-alpha-only"),
        ("tenant-alpha", "sess-shared-ambig"),
        ("tenant-beta", "sess-shared-ambig"),
    ] {
        sqlx::query(
            "INSERT INTO session_headers (tenant_id, project_id, session_id, created_at_ms, updated_at_ms) \
             VALUES ($1, 'proj-1', $2, $3, $3)",
        )
        .bind(tid)
        .bind(sid)
        .bind(now)
        .execute(&pool)
        .await
        .expect("seed session_header");
    }

    let meta = PgAttachmentMetadataStore::new(pool.clone(), "proj-1");

    // 1. Default insert on unambiguous session automatically populates tenant_id.
    meta.insert(&sample_attachment(
        "att-auto-alpha",
        "sess-alpha-only",
        1024,
        now,
    ))
    .await
    .expect("insert unambiguous attachment");

    // 2. Default insert on ambiguous shared session leaves tenant_id NULL rather than guessing.
    meta.insert(&sample_attachment(
        "att-ambig-null",
        "sess-shared-ambig",
        2048,
        now,
    ))
    .await
    .expect("insert ambiguous attachment");

    // 3. Explicit tenant-scoped store sets tenant_id even on shared session_id.
    meta.clone()
        .with_tenant("tenant-beta")
        .insert(&sample_attachment(
            "att-explicit-beta",
            "sess-shared-ambig",
            4096,
            now,
        ))
        .await
        .expect("insert explicit tenant attachment");

    let auto_tid: Option<String> =
        sqlx::query_scalar("SELECT tenant_id FROM attachments WHERE id = 'att-auto-alpha'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let ambig_tid: Option<String> =
        sqlx::query_scalar("SELECT tenant_id FROM attachments WHERE id = 'att-ambig-null'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let explicit_tid: Option<String> =
        sqlx::query_scalar("SELECT tenant_id FROM attachments WHERE id = 'att-explicit-beta'")
            .fetch_one(&pool)
            .await
            .unwrap();

    assert_eq!(auto_tid.as_deref(), Some("tenant-alpha"));
    assert_eq!(ambig_tid, None);
    assert_eq!(explicit_tid.as_deref(), Some("tenant-beta"));

    sqlx::query(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .execute(&pool)
        .await
        .unwrap();
}
