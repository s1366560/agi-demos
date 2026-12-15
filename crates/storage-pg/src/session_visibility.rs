use agistack_storage_migrations::{encode, LegacySessions, HISTORY};
use futures::TryStreamExt;
use sqlx::PgPool;

pub(crate) async fn migrate(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let candidates=sqlx::query_as::<_,(String,String,String)>(
        "SELECT tenant_id,project_id,session_id FROM session_headers
         WHERE visibility='pending' AND session_id LIKE 'delegated-v1-%' ORDER BY tenant_id,project_id,session_id FOR UPDATE"
    ).fetch_all(&mut *tx).await?;
    if !candidates.is_empty() {
        let mut legacy = LegacySessions::default();
        // Large accounts can have years of journal entries. Release each
        // payload once its ownership evidence has been read.
        {
            let mut rows = sqlx::query_as::<_, (String, String, String)>(HISTORY).fetch(&mut *tx);
            while let Some((tenant, owner, body)) = rows.try_next().await? {
                legacy.observe(&tenant, &owner, &body);
            }
        }
        for (tenant, project, id) in candidates {
            let visibility = legacy.resolve(&tenant, &id);
            if visibility.is_public() {
                continue;
            }
            // Legacy records lack a project key. Multiple matches remain quarantined.
            sqlx::query("WITH RECURSIVE descendants(id) AS (
                SELECT $1::text UNION SELECT h.session_id FROM session_headers h JOIN descendants d
                ON h.parent_session_id=d.id WHERE h.tenant_id=$2 AND h.project_id=$3
            ) UPDATE session_headers SET visibility=$4
            WHERE tenant_id=$2 AND project_id=$3 AND session_id IN (SELECT id FROM descendants)
              AND visibility='pending' AND (SELECT count(*) FROM session_headers WHERE tenant_id=$2 AND session_id=$1)=1")
            .bind(&id).bind(&tenant).bind(&project).bind(encode(&visibility)).execute(&mut *tx).await?;
        }
        sqlx::query(
            "UPDATE session_headers SET visibility='unresolved' WHERE visibility='pending'",
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}
