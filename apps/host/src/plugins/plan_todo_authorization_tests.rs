use super::*;

#[tokio::test]
async fn plan_todo_tool_reads_require_the_session_owners_authorization() {
    let s = Stack::boot().await;
    let owner = s.principal("tenant-a", "member");
    let other = s.principal("tenant-b", "member");
    let session = s.new_session(&owner, "Checklist").await;
    s.tool(
        "todo_write",
        &owner,
        json!({
            "session_id":session,
            "arguments":{"items":[{"id":"t","content":"owner-only","status":"pending"}]}
        }),
    )
    .await;
    let request = json!({"session_id":session, "arguments":{}});
    let read = s.tool("todo_read", &owner, request.clone()).await;
    assert!(read["output"].as_str().unwrap().contains("owner-only"));
    let result = s
        .kernel
        .events()
        .request(EventEnvelope::new(
            tool_invoke_topic("todo_read"),
            "test",
            &other,
            request,
        ))
        .await;
    assert!(matches!(result, Err(RuntimeError::PermissionDenied { .. })));
}
