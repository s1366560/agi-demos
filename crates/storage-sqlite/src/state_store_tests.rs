//! Unit tests for `SqliteStateStore` including indexed KV lookups, escaped
//! prefix queries, physical deletes, and query plan verification.

use super::*;
use crate::sql_util::{escape_like_prefix, prefix_upper_bound};
use crate::SqliteStore;

#[test]
fn sqlite_state_store_roundtrips_settings_plans_todos_deliverables_goals_and_workflows() {
    let store = SqliteStore::open_in_memory().unwrap();
    let st = store.state();

    st.save_setting("llm", r#"{"provider":"ollama"}"#, 100)
        .unwrap();
    assert_eq!(st.load_settings().unwrap().len(), 1);

    st.save_plan(&StoredPlanRow {
        session_id: "s1".into(),
        mode: "plan".into(),
        version: 2,
        title: Some("Refactor".into()),
        content_markdown: Some("1. Do X".into()),
        status: Some("pending_approval".into()),
        updated_at_ms: 200,
    })
    .unwrap();
    assert_eq!(st.load_plans().unwrap()[0].version, 2);

    st.save_todos(
        "s1",
        r#"[{"id":"1","content":"test","status":"completed"}]"#,
        300,
    )
    .unwrap();
    assert_eq!(st.load_todos().unwrap().len(), 1);

    st.insert_deliverable(&StoredDeliverableRow {
        id: "d1".into(),
        session_id: "s1".into(),
        title: "Report".into(),
        kind: "markdown".into(),
        content: "# OK".into(),
        path: None,
        created_at_ms: 400,
    })
    .unwrap();
    assert_eq!(st.load_deliverables().unwrap().len(), 1);

    st.save_goal(&StoredGoalRow {
        session_id: "s1".into(),
        title: "Ship v0.6".into(),
        criteria_json: r#"["ci green"]"#.into(),
        updated_at_ms: 500,
    })
    .unwrap();
    assert_eq!(st.load_goals().unwrap()[0].title, "Ship v0.6");
    st.delete_goal("s1").unwrap();
    assert!(st.load_goals().unwrap().is_empty());

    st.save_workflow(&StoredWorkflowRow {
        id: "wf1".into(),
        name: "Lint".into(),
        description: "Run checks".into(),
        steps_json: "[]".into(),
        updated_at_ms: 600,
    })
    .unwrap();
    st.insert_workflow_run(&StoredWorkflowRunRow {
        run_id: "run-1".into(),
        workflow_id: "wf1".into(),
        session_id: "s1".into(),
        status: "completed".into(),
        steps_json: "[]".into(),
        created_at_ms: 700,
    })
    .unwrap();
    assert_eq!(st.load_workflows().unwrap().len(), 1);
    assert_eq!(st.load_workflow_runs(10).unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn indexed_kv_operations_escape_wildcards_enforce_case_and_physically_delete() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("kv.db")).unwrap();
    let st = store.state();

    st.save_setting_async("kv:t1:plugin_a:alpha".into(), "\"v1\"".into(), 10)
        .await
        .unwrap();
    st.save_setting_async("kv:t1:pluginXa:alpha".into(), "\"other\"".into(), 11)
        .await
        .unwrap();
    st.save_setting_async("kv:t1:plugin_a:100%ok".into(), "\"pct\"".into(), 12)
        .await
        .unwrap();
    st.save_setting_async("kv:t1:plugin_a:100xyz".into(), "\"nope\"".into(), 13)
        .await
        .unwrap();
    st.save_setting_async("kv:t1:plugin_a:a\\b".into(), "\"bs\"".into(), 14)
        .await
        .unwrap();
    st.save_setting_async("kv:T1:plugin_a:Foo".into(), "\"upper\"".into(), 15)
        .await
        .unwrap();
    st.save_setting_async("kv:t1:plugin_a:foo".into(), "\"lower\"".into(), 16)
        .await
        .unwrap();
    st.save_setting_async("kv:t1:plugin_a:Foo".into(), "\"mixed\"".into(), 17)
        .await
        .unwrap();

    // Direct PK lookup hit & miss.
    let hit = st
        .get_setting_async("kv:t1:plugin_a:alpha".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hit.value_json, "\"v1\"");
    assert!(st
        .get_setting_async("kv:t1:plugin_a:missing".into())
        .await
        .unwrap()
        .is_none());

    // Underscore in plugin_id must NOT match pluginXa.
    let plugin_a_rows = st
        .list_settings_prefix_async("kv:t1:plugin_a:".into())
        .await
        .unwrap();
    let keys: Vec<&str> = plugin_a_rows.iter().map(|r| r.namespace.as_str()).collect();
    assert!(!keys.contains(&"kv:t1:pluginXa:alpha"));
    assert!(!keys.contains(&"kv:T1:plugin_a:Foo"));
    assert!(keys.contains(&"kv:t1:plugin_a:alpha"));
    assert!(keys.contains(&"kv:t1:plugin_a:100%ok"));

    // Percent & backslash wildcards treated literally.
    let pct_rows = st
        .list_settings_prefix_async("kv:t1:plugin_a:100%".into())
        .await
        .unwrap();
    assert_eq!(pct_rows.len(), 1);
    assert_eq!(pct_rows[0].namespace, "kv:t1:plugin_a:100%ok");

    let bs_rows = st
        .list_settings_prefix_async("kv:t1:plugin_a:a\\".into())
        .await
        .unwrap();
    assert_eq!(bs_rows.len(), 1);
    assert_eq!(bs_rows[0].namespace, "kv:t1:plugin_a:a\\b");

    // Case-sensitive prefix match.
    let upper_only = st
        .list_settings_prefix_async("kv:t1:plugin_a:Foo".into())
        .await
        .unwrap();
    assert_eq!(upper_only.len(), 1);
    assert_eq!(upper_only[0].namespace, "kv:t1:plugin_a:Foo");

    // Physical DELETE returns true first time, false second time, and removes row completely.
    assert!(st
        .delete_setting_async("kv:t1:plugin_a:alpha".into())
        .await
        .unwrap());
    assert!(!st
        .delete_setting_async("kv:t1:plugin_a:alpha".into())
        .await
        .unwrap());
    assert!(st
        .get_setting_async("kv:t1:plugin_a:alpha".into())
        .await
        .unwrap()
        .is_none());

    // Verify EXPLAIN QUERY PLAN uses the PRIMARY KEY B-tree index (SEARCH, not SCAN).
    let prefix = "kv:t1:plugin_a:";
    let upper = prefix_upper_bound(prefix).unwrap();
    let like_pat = escape_like_prefix(prefix);
    let plan: Vec<String> = st
        .db
        .read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "EXPLAIN QUERY PLAN
                     SELECT namespace, value_json, updated_at_ms
                     FROM runtime_settings
                     WHERE namespace >= ?1
                       AND namespace < ?2
                       AND namespace LIKE ?3 ESCAPE '\\'
                       AND substr(namespace, 1, length(?1)) = ?1
                     ORDER BY namespace ASC",
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![prefix, upper, like_pat], |r| r.get::<_, String>(3))
                .map_err(|e| CoreError::Storage(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(rows)
        })
        .unwrap();
    assert!(
        plan.iter()
            .any(|line| line.contains("SEARCH runtime_settings")),
        "expected index SEARCH query plan, got {plan:?}"
    );

    // UTF-8 prefix bound edge cases: surrogate gap and all-char::MAX.
    assert_eq!(prefix_upper_bound("\u{D7FF}"), Some("\u{E000}".to_string()));
    assert_eq!(prefix_upper_bound("\u{10FFFF}\u{10FFFF}"), None);
    st.save_setting_async("\u{10FFFF}a".into(), "\"max\"".into(), 20)
        .await
        .unwrap();
    let max_rows = st
        .list_settings_prefix_async("\u{10FFFF}".into())
        .await
        .unwrap();
    assert_eq!(max_rows.len(), 1);
    assert_eq!(max_rows[0].namespace, "\u{10FFFF}a");
}
