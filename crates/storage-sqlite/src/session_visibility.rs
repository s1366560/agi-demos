use agistack_storage_migrations::{encode, LegacySessions, HISTORY};
use rusqlite::{params, Connection, TransactionBehavior};

pub(crate) fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? >= 7 {
        return Ok(());
    }
    tx.execute_batch("ALTER TABLE session_headers ADD COLUMN visibility TEXT NOT NULL DEFAULT ''")?;
    let mut q = tx.prepare(
        "SELECT tenant_id, session_id FROM session_headers WHERE session_id GLOB 'delegated-v1-*'",
    )?;
    let candidates = q
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(q);
    if !candidates.is_empty() {
        let mut legacy = LegacySessions::default();
        let mut q = tx.prepare(HISTORY)?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            legacy.observe(
                &r.get::<_, String>(0)?,
                &r.get::<_, String>(1)?,
                &r.get::<_, String>(2)?,
            );
        }
        for (tenant, id) in candidates {
            let visibility = legacy.resolve(&tenant, &id);
            if !visibility.is_public() {
                tx.execute("WITH RECURSIVE descendants(id) AS (
                    SELECT ?1 UNION SELECT h.session_id FROM session_headers h JOIN descendants d
                    ON h.parent_session_id=d.id WHERE h.tenant_id=?2
                ) UPDATE session_headers SET visibility=?3 WHERE tenant_id=?2 AND session_id IN (SELECT id FROM descendants)",
                params![id,tenant,encode(&visibility)])?;
            }
        }
    }
    tx.pragma_update(None, "user_version", 7)?;
    tx.commit()
}

#[test]
fn upgrade_recovers_only_proven_owners_and_inherits_visibility() {
    use agistack_core::agent::session::SessionVisibility;
    use agistack_storage_migrations::decode;
    use serde_json::json;
    use uuid::Uuid;
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(crate::schema::BASE_SCHEMA_V3_SQL).unwrap();
    db.execute_batch(
        "PRAGMA application_id=0x41474953; PRAGMA user_version=5;
        CREATE TABLE bot_accounts_v1(tenant TEXT,owner TEXT,rev INTEGER,due INTEGER,body TEXT);",
    )
    .unwrap();
    let key = |id: &str| {
        let tuple = json!(["team", "person", id, "agent:default"]);
        format!(
            "delegated-v1-{}",
            Uuid::new_v5(&Uuid::NAMESPACE_OID, tuple.to_string().as_bytes())
        )
    };
    let known = key("known");
    let unknown = key("unconfirmed");
    for (id, parent) in [
        (known.as_str(), None),
        ("child", Some(known.as_str())),
        ("grandchild", Some("child")),
        (unknown.as_str(), None),
        ("unconfirmed-child", Some(unknown.as_str())),
        ("delegated-v1-not-an-id", None),
    ] {
        db.execute("INSERT INTO session_headers (tenant_id,session_id,parent_session_id,created_at_ms,updated_at_ms)
            VALUES ('team',?1,?2,1,1)",params![id,parent]).unwrap();
    }
    let body = json!({"jobs":{"known":{"task":{"task_id":"known","target":"agent:default"}}}});
    db.execute(
        "INSERT INTO bot_accounts_v1 VALUES ('team','person',3,42,?1)",
        [body.to_string()],
    )
    .unwrap();
    for _ in 0..2 {
        crate::schema::init_schema(&mut db).unwrap();
        let lookup = |id: &str| {
            decode(
                &db.query_row(
                    "SELECT visibility FROM session_headers WHERE session_id=?1",
                    [id],
                    |r| r.get::<_, String>(0),
                )
                .unwrap(),
            )
        };
        for id in [known.as_str(), "child", "grandchild"] {
            assert_eq!(
                lookup(id),
                SessionVisibility::PluginPrivate {
                    plugin_id: "agistack.bot-agent-bridge".into(),
                    user_id: "person".into()
                }
            );
        }
        for id in [unknown.as_str(), "unconfirmed-child"] {
            assert_eq!(lookup(id), SessionVisibility::LegacyUnresolved);
        }
        assert!(lookup("delegated-v1-not-an-id").is_public());
    }
}
