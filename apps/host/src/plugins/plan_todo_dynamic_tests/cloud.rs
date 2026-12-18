//! Run with a disposable TEST_DATABASE_URL. Closing only the document pool lets
//! session authorization continue and exercises the post-authorization failure.
use super::*;
use agistack_core::ports::session_document::SessionDocumentPort;
use agistack_harness::event_contracts::tool_invoke_topic;
use agistack_orchestration_plugin::{OrchestrationFactory, PLUGIN_ID as ORCH};
use agistack_plan_todo::PlanTodoFactory;
use agistack_plan_todo_contracts::{TOPIC_PLAN_GET, TOPIC_PLAN_MODE_GET, TOPIC_PLAN_MODE_SET};
use agistack_runtime::PluginFactory;
use agistack_storage_pg::PgStore;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn pg_plan_tools_and_approvals_share_one_authority() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let db = PgStore::connect(&url, 4).await.unwrap();
    db.migrate().await.unwrap();
    let docs = PgStore::connect(&url, 4).await.unwrap();
    let project = uuid::Uuid::new_v4().to_string();
    let sessions = Arc::new(db.multi_tenant_sessions(&project));
    let kernel = HostKernel::new("cloud");
    kernel.events().set_emit_spawner(|future| {
        tokio::spawn(future);
    });
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        sessions.clone(),
        Arc::new(LocalEchoModel),
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();
    let plans = PlanTodoFactory::with_documents(
        Arc::new(docs.session_documents(&project, "plans")),
        Arc::new(docs.session_documents(&project, "todos")),
    );
    let orchestration = OrchestrationFactory::with_documents(
        Arc::new(docs.session_documents(&project, "goals")),
        None,
    );
    for plugin in [
        TestLlmCapabilityFactory::passthrough().build(),
        Arc::new(test_agent(
            harness,
            PermissionPreset::FullAccess.as_str().into(),
        )),
        plans.build(),
        orchestration.build(),
    ] {
        kernel.mount_plugin(plugin, None, None).await.unwrap();
    }
    let member = PrincipalContext {
        tenant_id: "org".into(),
        role: "member".into(),
        user_id: "member".into(),
        permissions: kernel
            .permissions()
            .effective_permissions_for_role("member"),
        auth_method: "jwt".into(),
        email: String::new(),
    };
    let admin = PrincipalContext::system();
    let (status, created) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions",
        member.clone(),
        Some(json!({"title":"PG state"})),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let sid = created["session_id"].as_str().unwrap();
    let mode = format!("/sessions/{sid}/mode");
    let plan = format!("/sessions/{sid}/plan");
    let approve = format!("{plan}/approve");
    let todos = format!("/sessions/{sid}/todos");
    let goal = format!("/goals/{sid}");
    let event = |caller: &PrincipalContext, topic: &str, payload| {
        kernel.events().request(EventEnvelope::new(
            topic,
            AGENT_RUNTIME_PLUGIN_ID,
            caller,
            payload,
        ))
    };
    let invoke = |caller: &PrincipalContext, name: &str, args| {
        event(
            caller,
            &tool_invoke_topic(name),
            json!({"session_id":sid, "arguments":args}),
        )
    };
    let set_mode = |caller: &PrincipalContext| {
        call_route(
            &kernel,
            PLAN_PLUGIN_ID,
            "PUT",
            &mode,
            caller.clone(),
            Some(json!({"mode":"plan"})),
        )
    };
    let get =
        |plugin: &'static str, path| call_route(&kernel, plugin, "GET", path, member.clone(), None);
    let outsider = PrincipalContext {
        tenant_id: "other".into(),
        ..member.clone()
    };
    let (status, legacy) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions",
        member.clone(),
        Some(json!({"title":"Unresolved legacy plan"})),
    )
    .await;
    assert_eq!(status, 200);
    let legacy_id = legacy["session_id"].as_str().unwrap();
    let sqlite = SqliteStore::open_in_memory().unwrap();
    let unowned = agistack_storage_sqlite::StoredPlanRow {
        session_id: legacy_id.into(),
        mode: "execute".into(),
        version: 1,
        title: Some("old title".into()),
        content_markdown: Some("unattributed proposal".into()),
        status: Some("pending_approval".into()),
        updated_at_ms: 1,
    };
    sqlite.state().save_plan(&unowned).unwrap();
    crate::storage_wiring::protect_legacy_plans(&db, &project, &sqlite)
        .await
        .unwrap();
    let legacy_mode = format!("/sessions/{legacy_id}/mode");
    assert_eq!(get(PLAN_PLUGIN_ID, &legacy_mode).await.0, 503);
    let legacy_plan = format!("/sessions/{legacy_id}/plan");
    let (status, body) = get(PLAN_PLUGIN_ID, &legacy_plan).await;
    assert_eq!(status, 503);
    assert!(!body.to_string().contains("old title"));
    assert_eq!(
        call_route(
            &kernel,
            PLAN_PLUGIN_ID,
            "GET",
            &legacy_mode,
            outsider.clone(),
            None
        )
        .await
        .0,
        403
    );
    assert_eq!(
        call_route(
            &kernel,
            PLAN_PLUGIN_ID,
            "PUT",
            &legacy_mode,
            member.clone(),
            Some(json!({"mode":"execute"}))
        )
        .await
        .0,
        503
    );
    assert!(kernel
        .events()
        .run_intercept(
            EventEnvelope::new(
                TOPIC_TOOLS_PIPELINE,
                AGENT_RUNTIME_PLUGIN_ID,
                &member,
                json!({"session_id":legacy_id,"tool":"write","mutating":true})
            ),
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        )
        .await
        .is_err());
    assert_eq!(sqlite.state().load_plans().unwrap(), vec![unowned]);
    assert!(sessions.delete_session(legacy_id).await.unwrap());
    assert_eq!(set_mode(&outsider).await.0, 403);
    assert!(invoke(&outsider, "goal_get", json!({})).await.is_err());
    let delivered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = delivered.clone();
    kernel.events().subscribe(
        "test.notifications",
        "plan.*",
        "*",
        Arc::new(move |event| {
            seen.lock().unwrap().push((event.topic, event.tenant_id));
            Box::pin(async {})
        }),
        kernel.context().effects(),
    );
    assert_eq!(set_mode(&member).await.0, 200);
    assert_eq!(set_mode(&admin).await.0, 200);
    assert_eq!(
        *delivered.lock().unwrap(),
        [("plan.updated".to_owned(), "org".to_owned())]
    );
    assert_eq!(
        event(&admin, TOPIC_PLAN_MODE_GET, json!({"session_id":sid}))
            .await
            .unwrap()["mode"],
        "plan"
    );
    event(
        &admin,
        TOPIC_PLAN_MODE_SET,
        json!({"session_id":sid, "mode":"execute"}),
    )
    .await
    .unwrap();
    assert_eq!(delivered.lock().unwrap().len(), 1);
    assert_eq!(get(PLAN_PLUGIN_ID, &mode).await.1["mode"], "execute");
    for caller in [&member, &admin] {
        invoke(
            caller,
            "todo_write",
            json!({"items":[{"id":"1","content":"check","status":"pending"}]}),
        )
        .await
        .unwrap();
        invoke(
            caller,
            "goal_set",
            json!({"title":"publish","acceptance_criteria":["approved"]}),
        )
        .await
        .unwrap();
        invoke(
            caller,
            "submit_plan",
            json!({"title":"plan","content_markdown":"review"}),
        )
        .await
        .unwrap();
    }
    assert_eq!(get(PLAN_PLUGIN_ID, &todos).await.1[0]["content"], "check");
    assert_eq!(get(ORCH, &goal).await.1["title"], "publish");
    assert_eq!(get(PLAN_PLUGIN_ID, &plan).await.1["version"], 2);
    assert_eq!(
        event(&member, TOPIC_PLAN_GET, json!({"session_id":sid}))
            .await
            .unwrap()["plan"]["version"],
        2
    );
    let decide = |approve_plan| {
        call_route(
            &kernel,
            PLAN_PLUGIN_ID,
            "POST",
            &approve,
            admin.clone(),
            Some(json!({"version":2,"approve":approve_plan})),
        )
    };
    let (a, b) = tokio::join!(decide(true), decide(false));
    assert!(matches!((a.0, b.0), (200, 409) | (409, 200)), "{a:?} {b:?}");
    let result = if a.0 == 200 { &a.1 } else { &b.1 };
    assert!(result["turn"]["error"].is_null(), "{result}");
    assert_eq!(result["turn"]["session_id"], sid);
    assert!(result["turn"]["steps_executed"].as_u64().unwrap() > 0);
    assert_eq!(delivered.lock().unwrap().len(), 1);
    let durable = db.session_documents(&project, "plans");
    let committed = durable.read("org", sid).await.unwrap();
    assert_eq!(committed.revision.number, 6);
    for purpose in ["goals", "todos"] {
        assert_eq!(
            db.session_documents(&project, purpose)
                .read("org", sid)
                .await
                .unwrap()
                .revision
                .number,
            2
        );
    }
    docs.pool().close().await;
    assert_eq!(set_mode(&admin).await.0, 503);
    assert_eq!(get(PLAN_PLUGIN_ID, &mode).await.0, 503);
    assert_eq!(get(PLAN_PLUGIN_ID, &todos).await.0, 503);
    assert_eq!(get(ORCH, &goal).await.0, 503);
    for caller in [&member, &admin] {
        assert!(invoke(caller, "goal_get", json!({})).await.is_err());
        assert!(invoke(caller, "todo_read", json!({})).await.is_err());
        assert!(invoke(caller, "todo_write", json!({"items":[]}))
            .await
            .is_err());
        assert!(invoke(caller, "goal_set", json!({"title":"new"}))
            .await
            .is_err());
        assert!(invoke(
            caller,
            "submit_plan",
            json!({"title":"new","content_markdown":"new"})
        )
        .await
        .is_err());
        assert!(event(
            caller,
            TOPIC_PLAN_MODE_SET,
            json!({"session_id":sid,"mode":"plan"})
        )
        .await
        .is_err());
    }
    assert_eq!(durable.read("org", sid).await.unwrap(), committed);
    kernel.dispose().await;
    assert!(sessions.delete_session(sid).await.unwrap());
}
