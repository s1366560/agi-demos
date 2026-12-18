use super::*;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn pg_index_fences_deletion_recreation_edits_and_tenant_identity() {
    let Some((store, schema)) = setup_isolated_pg_store().await else {
        return;
    };
    let a = store.memories("tenant-a");
    let b = store.memories("tenant-b");
    let mut memory = Memory {
        id: "shared".into(),
        project_id: "p".into(),
        title: "title".into(),
        content: "old".into(),
        author_id: "user".into(),
        content_type: "text".into(),
        tags: vec![],
        entities: vec![],
        version: 1,
        status: "active".into(),
        created_at_ms: 1,
        embedding: None,
    };
    let vector = [1.0, 0.0];
    a.save_for_index(memory.clone(), "v1").await.unwrap();
    b.save_for_index(memory.clone(), "other").await.unwrap();
    assert!(b
        .upsert_if_current("p", "shared", "other", &vector)
        .await
        .unwrap());
    assert!(!b
        .upsert_if_current("p", "shared", "v1", &vector)
        .await
        .unwrap());
    assert!(!a
        .upsert_if_current("other", "shared", "v1", &vector)
        .await
        .unwrap());
    assert!(a
        .upsert_if_current("p", "shared", "v1", &vector)
        .await
        .unwrap());
    a.delete("shared").await.unwrap();
    assert!(!a
        .upsert_if_current("p", "shared", "v1", &vector)
        .await
        .unwrap());
    assert!(a.query("p", &vector, 5).await.unwrap().is_empty());
    assert_eq!(b.query("p", &vector, 5).await.unwrap().len(), 1);
    a.save_for_index(memory.clone(), "v2").await.unwrap();
    assert!(!a
        .upsert_if_current("p", "shared", "v1", &vector)
        .await
        .unwrap());
    assert!(a
        .upsert_if_current("p", "shared", "v2", &vector)
        .await
        .unwrap());
    memory.content = "new".into();
    memory.version += 1;
    a.save(memory).await.unwrap();
    assert!(!a
        .upsert_if_current("p", "shared", "v2", &vector)
        .await
        .unwrap());
    assert!(a.query("p", &vector, 5).await.unwrap().is_empty());
    assert_eq!(
        a.find_by_id("shared").await.unwrap().unwrap().content,
        "new"
    );
    teardown_schema(&store, &schema).await;
}
