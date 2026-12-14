//! Exercises the same migrate() call used by the Cloud preflight.
use agistack_core::agent::session::{SessionPersistencePort, SessionVisibility};
use agistack_runtime::journal::{JournalBatch, JournalEntry, JournalQuery, ScopedJournal};
use agistack_storage_pg::{PgStore, INITIAL_SCHEMA_SQL};
use sqlx::{postgres::PgPoolOptions, Executor};
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn legacy_journal_and_session_ownership_are_migrated_once() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let schema = format!("journal_{}", Uuid::new_v4().simple());
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    admin
        .execute(format!("CREATE SCHEMA {schema}").as_str())
        .await
        .unwrap();
    let s = schema.clone();
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _| {
            let schema = s.clone();
            Box::pin(async move {
                conn.execute(format!("SET search_path TO {schema}").as_str())
                    .await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .unwrap();
    let db = PgStore::from_pool(pool);
    db.pool().execute(INITIAL_SCHEMA_SQL).await.unwrap();
    db.pool().execute(r#"
      CREATE TABLE bot_accounts_v1(tenant TEXT,owner TEXT,rev BIGINT,due BIGINT,body TEXT);
      CREATE TABLE bot_journal_v2(tenant TEXT,owner TEXT,category TEXT,seq BIGINT,channel TEXT,item TEXT,body TEXT);
      INSERT INTO bot_accounts_v1 VALUES ('org','alice',23,42,'{"jobs":{}}');
      INSERT INTO bot_accounts_v1 VALUES
        ('org','peer-acp',11,NULL,'{"jobs":{"j":{"phase":"Idle","task":{"state":"waiting_approval","target":"acp:x"}}}}'),
        ('org','peer-agent',12,NULL,'{"jobs":{"j":{"phase":{"Bridge":"poll"},"task":{"state":"waiting_approval","target":"agent:x","changes":null}}}}'),
        ('org','local',13,NULL,'{"jobs":{"j":{"phase":"Idle","task":{"state":"waiting_approval","target":"bot:x"}}}}'),
        ('org','changes',14,NULL,'{"jobs":{"j":{"phase":"Idle","task":{"state":"waiting_approval","target":"acp:x","changes":[]}}}}'),
        ('org','scheduled',15,99,'{"jobs":{"j":{"phase":"Idle","task":{"state":"waiting_approval","target":"acp:x"}}}}'),
        ('org','sent',17,NULL,'{"jobs":{"j":{"phase":{"Bridge":"approve"},"task":{"state":"waiting_approval","target":"acp:x"}}}}'),
        ('org','invalid',18,NULL,'{"state":"waiting_approval"'),
        ('org','closed',16,NULL,'{"jobs":{"j":{"phase":"Idle","task":{"state":"completed","target":"agent:x"}}}}');
      INSERT INTO bot_journal_v2 VALUES ('org','alice','closed',17,'room','msg-1','{"task":{"task_id":"task-1","target":"agent:x"}}');
    "#).await.unwrap();
    let legacy_id = |role: &str| {
        format!(
            "delegated-v1-{}",
            Uuid::new_v5(
                &Uuid::NAMESPACE_OID,
                serde_json::json!(["org", role, "task-1", "agent:x"])
                    .to_string()
                    .as_bytes()
            )
        )
    };
    let known = legacy_id("alice");
    let unknown = legacy_id("missing");
    for (id, parent, time) in [
        ("delegated-v1-public", None, 1i64),
        (&known, None, 20),
        (&unknown, None, 21),
        ("private-child", Some(known.as_str()), 25),
        ("private-descendant", Some("private-child"), 30),
        ("orphan-child", Some(unknown.as_str()), 31),
    ] {
        sqlx::query("INSERT INTO session_headers(tenant_id,project_id,session_id,parent_session_id,created_at_ms,updated_at_ms) VALUES ('org','project',$1,$2,$3,$3)")
            .bind(id).bind(parent).bind(time).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO session_events(tenant_id,project_id,session_id,seq,timestamp_ms,envelope_json,search_text)
           VALUES('org','project',$1,1,$2,'{}','needle')")
            .bind(id).bind(time).execute(db.pool()).await.unwrap();
    }
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    let journal = ScopedJournal::owned("agistack.bot", Arc::new(db.journal()));
    assert_eq!(
        journal.load("org", "alice").await.unwrap(),
        Some((23, r#"{"jobs":{}}"#.into()))
    );
    assert!(journal.load("other", "alice").await.unwrap().is_none());
    assert!(journal.load("org", "other").await.unwrap().is_none());
    let other = ScopedJournal::owned("another.plugin", Arc::new(db.journal()));
    assert!(other.load("org", "alice").await.unwrap().is_none());
    let (batch, _) = journal.due(100, None).await.unwrap();
    assert_eq!(
        batch
            .iter()
            .map(|(key, _)| (key.user.as_str(), key.due))
            .collect::<Vec<_>>(),
        [
            ("peer-acp", 0),
            ("peer-agent", 0),
            ("alice", 42),
            ("scheduled", 99)
        ]
    );
    let (rev, body) = journal.load("org", "peer-acp").await.unwrap().unwrap();
    assert_eq!(rev, 11);
    assert_eq!(
        body,
        r#"{"jobs":{"j":{"phase":"Idle","task":{"state":"waiting_approval","target":"acp:x"}}}}"#
    );
    // A later commit can clear the due time. Reopening must not re-index it.
    assert!(journal
        .compare_and_append(
            "org",
            "peer-acp",
            JournalBatch {
                expected_revision: rev,
                body,
                ..Default::default()
            }
        )
        .await
        .unwrap());
    let query = || JournalQuery {
        category: "closed".into(),
        item: "msg-1".into(),
        channel: "room".into(),
        through: 20,
        limit: 2,
        ..Default::default()
    };
    assert_eq!(
        journal.page("org", "alice", query()).await.unwrap()[0].seq,
        17
    );
    assert!(db
        .pool()
        .execute("DELETE FROM bot_accounts_v1")
        .await
        .is_err());
    assert!(db.pool().execute("TRUNCATE bot_journal_v2").await.is_err());
    let expired = JournalBatch {
        expected_revision: 23,
        expires_at: Some(1),
        body: "stale".into(),
        append: vec![JournalEntry {
            category: "closed".into(),
            item: "msg-1".into(),
            channel: "room".into(),
            seq: 18,
            body: "stale".into(),
        }],
        ..Default::default()
    };
    assert!(!journal
        .compare_and_append("org", "alice", expired)
        .await
        .unwrap());
    assert_eq!(
        journal.page("org", "alice", query()).await.unwrap().len(),
        1
    );
    let write = || {
        journal.compare_and_append(
            "org",
            "alice",
            JournalBatch {
                expected_revision: 23,
                body: "next".into(),
                ..Default::default()
            },
        )
    };
    let (first, second) = tokio::join!(write(), write());
    assert_ne!(first.unwrap(), second.unwrap());
    db.migrate().await.unwrap();
    let (pending, _) = journal.due(0, None).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0.user, "peer-agent");
    assert_eq!(
        journal.load("org", "alice").await.unwrap(),
        Some((24, "next".into()))
    );
    let sessions = db.sessions("org", "project");
    for sid in [known.as_str(), "private-child", "private-descendant"] {
        let h = sessions.read_header(sid).await.unwrap().unwrap();
        assert_eq!(
            h.visibility,
            SessionVisibility::PluginPrivate {
                plugin_id: "agistack.bot-agent-bridge".into(),
                user_id: "alice".into()
            }
        );
    }
    for sid in [unknown.as_str(), "orphan-child"] {
        let h = sessions.read_header(sid).await.unwrap().unwrap();
        assert_eq!(h.visibility, SessionVisibility::LegacyUnresolved);
    }
    assert_eq!(
        sessions.list_session_ids().await.unwrap(),
        ["delegated-v1-public"]
    );
    assert_eq!(sessions.list_session_headers().await.unwrap().len(), 1);
    // The newest hits are all private. Applying LIMIT before filtering would
    // return an empty page or disclose one of the private descendants.
    let hits = sessions
        .search_sessions_for_tenant("needle", "org", 1)
        .await
        .unwrap();
    assert_eq!(hits[0].0, "delegated-v1-public");
    let global = db.multi_tenant_sessions("project");
    assert_eq!(
        global.list_session_ids().await.unwrap(),
        ["delegated-v1-public"]
    );
    assert_eq!(
        global.search_sessions("needle", 1).await.unwrap()[0].session_id,
        "delegated-v1-public"
    );
    db.pool().close().await;
    admin
        .execute(format!("DROP SCHEMA {schema} CASCADE").as_str())
        .await
        .unwrap();
}
