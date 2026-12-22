use super::*;
use agistack_api::{build_router, ApiState};
use agistack_core::{
    agent::session::{SessionEventEnvelope, SessionHeader},
    ports::CoreResult,
};
use agistack_vault_auth::{TenantRole, TenantUserStore};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

async fn http(
    addr: std::net::SocketAddr,
    key: &str,
    method: &str,
    path: &str,
    body: &str,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "{method} /api/v1/p/{AGENT_RUNTIME_PLUGIN_ID}/operations/{path} HTTP/1.1\r\n\
        Host: {addr}\r\nX-Api-Key: {key}\r\nContent-Type: application/json\r\n\
        Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    (
        response.split_whitespace().nth(1).unwrap().parse().unwrap(),
        response,
    )
}

#[tokio::test]
async fn real_http_review_read_and_write_grants_follow_live_membership() {
    let dir = tempfile::tempdir().unwrap();
    let (kernel, pm, _, sqlite) =
        boot_cloud_agent_stack(dir.path(), &dir.path().join("http.db")).await;
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let tenant = "tenant-a";
    identity.ensure_tenant(tenant, "A").unwrap();
    let (user, _) = identity
        .create_user(
            "reader@example.test",
            "Reader",
            &uuid::Uuid::new_v4().to_string(),
            tenant,
            TenantRole::Member,
        )
        .unwrap();
    let mut p = make_principal(tenant, "member");
    p.user_id = user.id.clone();
    let key = |role| {
        identity
            .mint_tenant_api_key(tenant, &user.id, "review", role)
            .unwrap()
            .1
            .plaintext_once
    };
    let write = key(TenantRole::Member);
    let read = key(TenantRole::Viewer);
    kernel.attach_identity_port(Arc::new(crate::HostIdentity {
        desktop: false,
        identity: identity.clone(),
    }));
    kernel.attach_journal_port(Arc::new(LostAck {
        inner: sqlite.journal(),
        before_dispatch: true,
    }));
    assert_eq!(submit(&kernel, &p, "hello").await.0, 503);
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    let mut log = SessionLog::new("demo");
    attempts(&mut log, 1, "op123", &["readable"]);
    sqlite
        .sessions()
        .append_events("demo", log.events())
        .await
        .unwrap();
    let receipt = lookup(&kernel, &p).await.1;
    let body = observe(&receipt, 0, "review", "verified").to_string();
    let state =
        ApiState::new("cloud", kernel.clone(), pm, identity.clone()).with_require_auth(true);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, build_router(state, None))
            .await
            .unwrap()
    });
    let path = "pending?view=tool-reviews";
    let (status, page) = http(addr, &write, "GET", path, "").await;
    assert_eq!(status, 200);
    assert!(page.contains("readable") && page.contains("no-store") && !page.contains("private"));
    let (status, summary) = http(addr, &write, "GET", "pending-notices", "").await;
    assert_eq!(status, 200);
    assert!(summary.contains("tool_outcome_unknown") && summary.contains("no-store"));
    assert!(!summary.contains("readable") && !summary.contains("private"));
    let lookup_path = "op123?session_id=demo&view=pending-notice";
    let (status, item) = http(addr, &write, "GET", lookup_path, "").await;
    assert_eq!(status, 200);
    assert!(item.contains("readable") && !item.contains("private"));
    assert_eq!(
        http(
            addr,
            &write,
            "GET",
            "pending?view=tool-reviews&session_id=demo",
            ""
        )
        .await
        .0,
        400
    );
    identity
        .assign_membership(tenant, &user.id, TenantRole::Viewer)
        .unwrap();
    assert!(matches!(
        http(addr, &write, "GET", path, "").await.0,
        401 | 403
    ));
    let (status, page) = http(addr, &read, "GET", path, "").await;
    assert_eq!(status, 200);
    assert!(page.contains("readable"));
    assert!(matches!(
        http(addr, &write, "GET", "pending-notices", "").await.0,
        401 | 403
    ));
    assert_eq!(http(addr, &read, "GET", "pending-notices", "").await.0, 200);
    assert_eq!(http(addr, &read, "GET", lookup_path, "").await.0, 200);
    assert_eq!(
        http(addr, &read, "POST", "op123/review", &body).await.0,
        403
    );
    assert!(http(addr, &read, "GET", path, "")
        .await
        .1
        .contains("readable"));
    identity
        .assign_membership(tenant, &user.id, TenantRole::Member)
        .unwrap();
    assert_eq!(
        http(addr, &write, "POST", "op123/review", &body).await.0,
        200
    );
    let (status, page) = http(addr, &write, "GET", path, "").await;
    assert_eq!(status, 200);
    assert!(!page.contains("readable"));
    let (status, summary) = http(addr, &write, "GET", "pending-notices", "").await;
    assert_eq!(status, 200);
    assert!(summary.contains("\"items\":[]") && !summary.contains("private"));
    server.abort();
    kernel.dispose().await;
}

fn scope(p: &PrincipalContext) -> JournalScope {
    JournalScope {
        plugin: AGENT_RUNTIME_PLUGIN_ID.into(),
        tenant: p.tenant_id.clone(),
        user: p.user_id.clone(),
        check: Arc::new(|| true),
    }
}

/// Simulate persisted receipts written by an older binary. The session log is
/// the authoritative source of tool attempts even when the whole turn settled.
#[tokio::test]
async fn stale_terminal_receipts_bound_continuations_and_session_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let (kernel, _pm, rt, sqlite) =
        boot_cloud_agent_stack(dir.path(), &dir.path().join("old.db")).await;
    let p = make_principal("tenant-a", "member");
    kernel.attach_identity_port(Arc::new(Members));
    let journal = sqlite.journal();
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    rt.create_session_header_for_tenant("demo", &p.tenant_id, None, None, None)
        .await
        .unwrap();
    let mut header = rt.read_session_header("demo").await.unwrap().unwrap();
    let mut log = SessionLog::new("demo");
    for (i, (id, status)) in [
        ("op123", "completed"),
        ("continuation", "failed"),
        ("cancel", "cancelled"),
        ("unbound", "failed"),
        ("blocked", "completed"),
        ("steer", "completed"),
    ]
    .iter()
    .enumerate()
    {
        let seq = i as i64 + 1;
        let channel = format!("{}:{id}", rt.session_project_id());
        let message = (*id != "cancel").then(|| format!("op-{id}"));
        let record = json!({
            "session_created":header.created_at_ms,"session_owner":p.tenant_id,
            "receipt":{"operation_id":id,"revision":seq,"status":status,"session_id":"demo","message_id":message},
            "digest":"legacy","attempt":id,"floor":0,
            "parent":(*id=="continuation").then_some("op123"),
            "cancel_turn":(*id=="cancel").then_some(1),
        });
        assert!(journal
            .compare_and_append(
                scope(&p),
                JournalBatch {
                    expected_revision: seq - 1,
                    body: "{}".into(),
                    append: vec![JournalEntry {
                        category: "operation.v1".into(),
                        channel,
                        item: "demo".into(),
                        seq,
                        body: record.to_string(),
                    }],
                    ..Default::default()
                }
            )
            .await
            .unwrap());
    }
    attempts(&mut log, 1, "op123", &["first", "second"]);
    let mut resumed = SessionLog::new("demo");
    attempts(&mut resumed, 2, "continuation", &["resumed"]);
    for row in resumed.events() {
        let mut event = row.payload.clone();
        if let Event::PluginCustom { payload, .. } = &mut event {
            payload["parent"] = json!({"message":"op-op123","turn":1});
        }
        if !matches!(&event, Event::UserMessage { .. }) {
            push(&mut log, event);
        }
    }
    attempts(&mut log, 3, "blocked", &["blocked"]);
    let mut other = SessionLog::new("demo");
    attempts(&mut other, 4, "not-owned", &["another"]);
    for row in other.events() {
        push(&mut log, row.payload.clone());
        if matches!(row.payload, Event::UserMessage { .. }) {
            push(
                &mut log,
                Event::UserMessage {
                    message_id: "op-steer".into(),
                    content: vec![],
                    source: MessageSource::User,
                },
            );
        }
    }
    sqlite
        .sessions()
        .append_events("demo", log.events())
        .await
        .unwrap();
    let (_, page) = pending(&kernel, &p, None, 20).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 3);
    assert_eq!(page["items"][0]["call_id"], "resumed");
    assert_eq!(page["items"][0]["operation_id"], "continuation");
    let receipt = lookup(&kernel, &p).await.1;
    assert_eq!(receipt["status"], "unknown");
    assert_eq!(receipt["tool_reviews"].as_array().unwrap().len(), 2);
    let input = observe(&receipt, 0, "legacy", "unsatisfactory");
    let (status, updated) = review(&kernel, &p, input).await;
    assert_eq!(status, 200);
    assert_eq!(updated["tool_review"]["outcome"], "unsatisfactory");
    let later = observe(&updated, 1, "additional", "uncertain");
    let (_, after) = review(&kernel, &p, later).await;
    let rows = journal
        .page(
            scope(&p),
            JournalQuery {
                category: "operation.review.v1".into(),
                through: i64::MAX,
                reverse: true,
                limit: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let legacy: Value = serde_json::from_str(&rows[0].body).unwrap();
    assert!(legacy["request"].get("seq").is_none());
    assert_eq!(legacy["summary"], after["tool_review"]);
    // A downgraded writer sees only the primary summary and its v1 revision.
    // On upgrade, retain its stop alongside the newer secondary observation.
    let rollback = json!({
        "session_id":"demo","review_id":"rollback","expected_revision":rows[0].seq,
        "call_id":"first","action":"stop_tracking"
    });
    let mut stopped = legacy["summary"].clone();
    stopped["tracking_stopped"] = json!(true);
    let (revision, body) = journal.load(scope(&p)).await.unwrap().unwrap();
    assert!(journal
        .compare_and_append(
            scope(&p),
            JournalBatch {
                expected_revision: revision,
                body,
                append: vec![JournalEntry {
                    category: "operation.review.v1".into(),
                    channel: rows[0].channel.clone(),
                    seq: revision + 1,
                    item: "rollback".into(),
                    body: json!({"request":rollback,"summary":stopped}).to_string(),
                }],
                ..Default::default()
            }
        )
        .await
        .unwrap());
    let upgraded = lookup(&kernel, &p).await.1;
    assert_eq!(upgraded["revision"], revision + 1);
    assert_eq!(upgraded["tool_review"], stopped);
    assert_eq!(upgraded["tool_reviews"][1], after["tool_reviews"][1]);
    assert_eq!(review(&kernel, &p, rollback).await.1, upgraded);
    let replay = observe(&upgraded, 1, "rollback", "verified");
    assert_eq!(
        review(&kernel, &p, replay).await.1["error"],
        "OPERATION_CONFLICT"
    );
    assert_eq!(
        pending(&kernel, &p, None, 20).await.1["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(rt.delete_session("demo").await.unwrap());
    assert_eq!(pending(&kernel, &p, None, 20).await.1["items"], json!([]));
    header.created_at_ms += 1;
    sqlite.sessions().write_header(&header).await.unwrap();
    sqlite
        .sessions()
        .append_events("demo", log.events())
        .await
        .unwrap();
    assert_eq!(pending(&kernel, &p, None, 20).await.1["items"], json!([]));
    assert_eq!(lookup(&kernel, &p).await.1["status"], "not_found");
    assert_eq!(
        review(&kernel, &p, observe(&after, 1, "wrong", "verified"))
            .await
            .0,
        409
    );
    kernel.dispose().await;
}

async fn submitted_attempt(sqlite: &SqliteStore, p: &PrincipalContext) -> Value {
    let rows = sqlite
        .journal()
        .page(
            scope(p),
            JournalQuery {
                category: "operation.v1".into(),
                through: i64::MAX,
                reverse: true,
                limit: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let record: Value = serde_json::from_str(&rows[0].body).unwrap();
    assert!(record["attempt"].is_string());
    record["attempt"].clone()
}

#[tokio::test]
async fn review_matches_the_attempt_and_follows_its_upgrade_across_pages() {
    let dir = tempfile::tempdir().unwrap();
    let (kernel, _pm, _, sqlite) =
        boot_cloud_agent_stack(dir.path(), &dir.path().join("binding.db")).await;
    let p = make_principal("tenant-a", "member");
    kernel.attach_identity_port(Arc::new(Members));
    kernel.attach_journal_port(Arc::new(LostAck {
        inner: sqlite.journal(),
        before_dispatch: true,
    }));
    assert_eq!(submit(&kernel, &p, "initial").await.0, 503);
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    let attempt = submitted_attempt(&sqlite, &p).await;
    let mut log = SessionLog::new("demo");
    bound_calls(
        &mut log,
        1,
        "op123",
        &["foreign"],
        json!({"operation_attempt":"other-user"}),
    );
    bound_calls(
        &mut log,
        2,
        "op123",
        &[],
        json!({"operation_attempt":attempt}),
    );
    sqlite
        .sessions()
        .append_events("demo", log.events())
        .await
        .unwrap();
    assert_eq!(pending(&kernel, &p, None, 10).await.1["items"], json!([]));
    assert!(lookup(&kernel, &p).await.1.get("tool_reviews").is_none());
    let before = log.events().len();
    for _ in 0..260 {
        push(
            &mut log,
            Event::PluginCustom {
                plugin_id: AGENT_RUNTIME_PLUGIN_ID.into(),
                event_type: "fixture".into(),
                payload: json!({}),
            },
        );
    }
    bound_calls(
        &mut log,
        3,
        "op123",
        &["resumed"],
        json!({"operation_attempt":attempt,"parent":{"message":"op-op123","turn":2}}),
    );
    sqlite
        .sessions()
        .append_events("demo", &log.events()[before..])
        .await
        .unwrap();
    let items = pending(&kernel, &p, None, 10).await.1["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["call_id"], "resumed");
    let receipt = lookup(&kernel, &p).await.1;
    assert_eq!(receipt["tool_reviews"][0]["call_id"], "resumed");
    let mut forged = observe(&receipt, 0, "foreign-check", "verified");
    forged["call_id"] = json!("foreign");
    assert_ne!(review(&kernel, &p, forged).await.0, 200);
    assert_eq!(
        review(&kernel, &p, observe(&receipt, 0, "checked", "verified"))
            .await
            .0,
        200
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn delayed_recovery_uses_the_original_turn_and_cannot_claim_a_later_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (kernel, _pm, _, sqlite) =
        boot_cloud_agent_stack(dir.path(), &dir.path().join("late.db")).await;
    let p = make_principal("tenant-a", "member");
    kernel.attach_identity_port(Arc::new(Members));
    kernel.attach_journal_port(Arc::new(LostAck {
        inner: sqlite.journal(),
        before_dispatch: true,
    }));
    assert_eq!(submit(&kernel, &p, "initial").await.0, 503);
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    let mut log = SessionLog::new("demo");
    bound_calls(
        &mut log,
        1,
        "op123",
        &["no-result"],
        json!({"operation_attempt":submitted_attempt(&sqlite,&p).await}),
    );
    sqlite
        .sessions()
        .append_events("demo", log.events())
        .await
        .unwrap();
    assert_eq!(pending(&kernel, &p, None, 10).await.1["items"], json!([]));
    let before = log.events().len();
    push(
        &mut log,
        Event::ToolResult {
            turn: 1,
            step: 1,
            call_id: "no-result".into(),
            is_error: true,
            content: vec![],
            meta: None,
            error: Some(ToolErrorInfo {
                name: "error".into(),
                code: "TOOL_CALL_INTERRUPTED".into(),
                reason: None,
                effect: None,
            }),
        },
    );
    // A separate account in the same tenant can reuse an operation ID.
    bound_calls(
        &mut log,
        2,
        "op123",
        &["unrelated"],
        json!({"operation_attempt":"other-user"}),
    );
    sqlite
        .sessions()
        .append_events("demo", &log.events()[before..])
        .await
        .unwrap();
    let page = pending(&kernel, &p, None, 10).await.1;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["call_id"], "no-result");
    assert_eq!(
        lookup(&kernel, &p).await.1["tool_review"]["call_id"],
        "no-result"
    );
    kernel.dispose().await;
}

/// A real SQLite re-creation between the authorization check and the response.
struct ReplacingSessions(SqliteStore);

#[async_trait::async_trait]
impl SessionPersistencePort for ReplacingSessions {
    async fn append_events(&self, _: &str, _: &[SessionEventEnvelope]) -> CoreResult<()> {
        panic!("reading a review must not append events")
    }
    async fn read_header(&self, sid: &str) -> CoreResult<Option<SessionHeader>> {
        SessionPersistencePort::read_header(&self.0.sessions(), sid).await
    }
    async fn load_events(&self, sid: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        self.0.sessions().load_events(sid).await
    }
    async fn load_events_range(
        &self,
        sid: &str,
        start: u64,
        end: Option<u64>,
    ) -> CoreResult<Vec<SessionEventEnvelope>> {
        let sessions = self.0.sessions();
        let rows = sessions.load_events_range(sid, start, end).await?;
        let mut header = self.read_header(sid).await?.unwrap();
        assert!(sessions.delete_session(sid).await?);
        header.created_at_ms += 1;
        sessions.write_header(&header).await?;
        Ok(rows)
    }
    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        self.0.sessions().list_session_ids().await
    }
}

#[tokio::test]
async fn replacement_during_read_hides_stale_reviews() {
    let p = make_principal("tenant-a", "member");
    for list in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (kernel, _pm, _, db) =
            boot_cloud_agent_stack(dir.path(), &dir.path().join("replacement.db")).await;
        kernel.attach_identity_port(Arc::new(Members));
        kernel.attach_journal_port(Arc::new(LostAck {
            inner: db.journal(),
            before_dispatch: true,
        }));
        assert_eq!(submit(&kernel, &p, "hello").await.0, 503);
        let mut log = SessionLog::new("demo");
        attempts(&mut log, 1, "op123", &["old-call"]);
        db.sessions()
            .append_events("demo", log.events())
            .await
            .unwrap();
        kernel.dispose().await;
        let other = tempfile::tempdir().unwrap();
        let (k, _pm) = operation_host(
            other.path(),
            Arc::new(ReplacingSessions(db.clone())),
            Arc::new(db.journal()),
        )
        .await;
        if list {
            assert_eq!(pending(&k, &p, None, 10).await.1["items"], json!([]));
        } else {
            let (status, reply) = lookup(&k, &p).await;
            assert_eq!(status, 409);
            assert!(!reply.to_string().contains("old-call"));
        }
        k.dispose().await;
    }
}
