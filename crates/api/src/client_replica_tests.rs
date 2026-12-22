//! Cross-replica HTTP tests for shared AssetTicketBackend, UiLeaseBackend,
//! and deterministic plugin generation tokens.
use super::*;

#[derive(Default)]
struct MockAssetTicketBackend {
    rows: std::sync::Mutex<
        std::collections::BTreeMap<String, crate::client_tickets::StoredAssetTicket>,
    >,
}

impl crate::client_tickets::AssetTicketBackend for MockAssetTicketBackend {
    fn insert(
        &self,
        ticket: crate::client_tickets::StoredAssetTicket,
        now_secs: u64,
    ) -> Result<(), String> {
        let mut guard = self.rows.lock().unwrap();
        guard.retain(|_, row| row.valid_until_secs > now_secs);
        guard.insert(ticket.ticket_hash.clone(), ticket);
        Ok(())
    }

    fn lookup(
        &self,
        ticket_hash: &str,
        now_secs: u64,
    ) -> Result<Option<crate::client_tickets::StoredAssetTicket>, String> {
        let guard = self.rows.lock().unwrap();
        Ok(guard
            .get(ticket_hash)
            .filter(|row| row.valid_until_secs > now_secs)
            .cloned())
    }

    fn revoke_for_session(
        &self,
        user_id: &str,
        session_id: &str,
        tenant_id: &str,
        lease_id: Option<&str>,
        now_secs: u64,
    ) -> Result<Vec<Option<String>>, String> {
        let mut guard = self.rows.lock().unwrap();
        let mut expired = std::collections::BTreeSet::new();
        expired.insert(lease_id.map(str::to_owned));
        guard.retain(|_, row| {
            let remove = row.session.user_id == user_id
                && row.session.session_id == session_id
                && row.session.tenant_id == tenant_id
                && (lease_id.is_none() || row.lease_id.as_deref() == lease_id);
            if remove {
                expired.insert(row.lease_id.clone());
            }
            !remove
        });
        if lease_id.is_none() {
            for row in guard
                .values()
                .filter(|r| r.valid_until_secs > now_secs && r.lease_id.is_some())
            {
                expired.remove(&row.lease_id);
            }
        }
        Ok(expired.into_iter().collect())
    }
}

#[derive(Default)]
struct MockUiLeaseBackend {
    rows: std::sync::Mutex<std::collections::BTreeMap<String, Value>>,
}

impl agistack_plugins::ui::UiLeaseBackend for MockUiLeaseBackend {
    fn load_all(&self) -> Result<std::collections::BTreeMap<String, Value>, String> {
        Ok(self.rows.lock().unwrap().clone())
    }

    fn replace_all(&self, rows: &std::collections::BTreeMap<String, Value>) -> Result<(), String> {
        *self.rows.lock().unwrap() = rows.clone();
        Ok(())
    }

    fn transact(&self, mutate: agistack_plugins::ui::UiLeaseTxnFn<'_>) -> Result<(), String> {
        let mut guard = self.rows.lock().unwrap();
        if let Some(updated) = mutate(guard.clone())? {
            *guard = updated;
        }
        Ok(())
    }
}

fn copy_profile_without_leases(src: &std::path::Path, dst: &std::path::Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "ui-leases.json" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(name);
        if entry.file_type().unwrap().is_dir() {
            copy_profile_without_leases(&from, &to);
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

fn sign_member_jwt(state: &ApiState, user_id: &str, email: &str, session_id: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let token = sign_session_token(
        &AuthClaims {
            user_id: user_id.into(),
            tenant_id: "demo".into(),
            email: email.into(),
            role: TenantRole::Member,
            session_id: session_id.into(),
            issued_at_secs: now,
            expires_at_secs: now + 90,
        },
        &state.jwt_secret,
    )
    .unwrap();
    format!("Bearer {token}")
}

async fn install_versioned_actions(state: &ApiState, dir: &std::path::Path, version: &str) {
    let pkg = dir.join(format!("fixture-ext.actions-{version}"));
    let _ = std::fs::remove_dir_all(&pkg);
    std::fs::create_dir_all(pkg.join("ui")).unwrap();
    std::fs::write(
        pkg.join("ui/main.mjs"),
        format!("export const version = '{version}';"),
    )
    .unwrap();
    let spec = json!({
        "schema_version": "2.1",
        "id": "ext.actions",
        "name": "Actions",
        "version": version,
        "runtime": { "kind": "declarative" },
        "permissions": {
            "required": [
                "ui:view",
                "ui:client_module",
                "ui:slot:header.actions",
                "event:publish:ext.actions.click"
            ],
            "declares": [
                { "id": "ext.actions:write", "description": "Click", "default_roles": ["member"] }
            ]
        },
        "events": {
            "publishes": [{ "topic": "ext.actions.click", "client_visible": true }]
        },
        "ui": {
            "slots": [{
                "slot": "header.actions",
                "id": "panel",
                "title": "Panel",
                "renderer": "client_module",
                "scope": "session_maybe",
                "entry": "ui/main.mjs",
                "export_name": "Panel",
                "match_key": "test"
            }],
            "commands": [
                { "id": "click", "title": "Click", "event_topic": "ext.actions.click" }
            ]
        },
        "assets": { "ui_dir": "ui" }
    });
    std::fs::write(pkg.join("agistack-plugin.json"), spec.to_string()).unwrap();
    let task = state
        .plugin_manager
        .enqueue_install(agistack_plugins::PluginInstallRequest {
            spec: pkg.to_string_lossy().into_owned(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let done = state
        .plugin_manager
        .tasks()
        .wait_for(&task.id, 10_000)
        .await
        .unwrap();
    assert_eq!(
        done.status,
        agistack_plugins::PluginTaskStatus::Done,
        "{done:?}"
    );
}

struct DualReplicaFixture {
    state_a: ApiState,
    state_b: ApiState,
    dir_a: std::path::PathBuf,
    dir_b: std::path::PathBuf,
    shared_tickets: Arc<MockAssetTicketBackend>,
    shared_leases: Arc<MockUiLeaseBackend>,
}

async fn setup_dual_replica_pinned_plugin(
    plugin_id: &str,
    deterministic_generations: bool,
) -> DualReplicaFixture {
    let shared_tickets = Arc::new(MockAssetTicketBackend::default());
    let shared_leases = Arc::new(MockUiLeaseBackend::default());
    let (state_a, dir_a) = make_api_state("cloud", true);
    let state_a = state_a
        .with_asset_ticket_backend(shared_tickets.clone())
        .with_deterministic_plugin_generations(deterministic_generations);
    state_a
        .plugin_manager
        .attach_ui_lease_backend(shared_leases.clone());

    let key = dir_a.join("ui.key");
    agistack_plugins::agipkg::keygen(&key).unwrap();
    let pub_key = std::fs::read_to_string(key.with_extension("pub")).unwrap();
    std::fs::write(
        dir_a.join("profiles/cloud/trusted_publishers.json"),
        json!([pub_key.trim()]).to_string(),
    )
    .unwrap();
    let stage = dir_a.join(format!("stage-{plugin_id}"));
    std::fs::create_dir_all(stage.join("ui")).unwrap();
    std::fs::write(
        stage.join("ui/main.mjs"),
        "export {Panel} from './part.mjs';",
    )
    .unwrap();
    std::fs::write(stage.join("ui/part.mjs"), "export function Panel(){}").unwrap();
    let spec = json!({
        "schema_version": "2.1",
        "id": plugin_id,
        "name": "Pinned",
        "version": "1.0.0",
        "runtime": { "kind": "declarative", "parallel": true },
        "permissions": { "required": ["ui:client_module", "ui:slot:header.actions"] },
        "ui": {
            "slots": [{
                "slot": "header.actions",
                "id": "panel",
                "title": "Pinned",
                "renderer": "client_module",
                "scope": "session_maybe",
                "entry": "ui/main.mjs",
                "export_name": "Panel",
                "match_key": "test"
            }]
        },
        "assets": { "ui_dir": "ui" }
    });
    std::fs::write(stage.join("agistack-plugin.json"), spec.to_string()).unwrap();
    let pkg = dir_a.join(format!("{plugin_id}.agipkg"));
    agistack_plugins::agipkg::pack(&stage, &pkg).unwrap();
    agistack_plugins::agipkg::sign(&pkg, &key).unwrap();
    let install_task = state_a
        .plugin_manager
        .enqueue_install(agistack_plugins::PluginInstallRequest {
            spec: pkg.display().to_string(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    assert_eq!(
        state_a
            .plugin_manager
            .tasks()
            .wait_for(&install_task.id, 10_000)
            .await
            .unwrap()
            .status,
        agistack_plugins::PluginTaskStatus::Done
    );

    let dir_b = std::env::temp_dir().join(format!("agistack-replica-b-{}", uuid::Uuid::new_v4()));
    copy_profile_without_leases(&dir_a.join("profiles/cloud"), &dir_b.join("profiles/cloud"));
    let kernel_b = HostKernel::new("cloud");
    let pm_b = PluginManager::new(
        "cloud",
        &dir_b,
        kernel_b.clone(),
        Arc::new(NoopWasmJsExecutor),
    );
    pm_b.bootstrap_all(&[]).await;
    pm_b.attach_ui_lease_backend(shared_leases.clone());
    let state_b = ApiState::new("cloud", kernel_b, pm_b, state_a.identity.clone())
        .with_require_auth(true)
        .with_jwt_secret(state_a.jwt_secret.clone())
        .with_asset_ticket_backend(shared_tickets.clone())
        .with_deterministic_plugin_generations(deterministic_generations);

    DualReplicaFixture {
        state_a,
        state_b,
        dir_a,
        dir_b,
        shared_tickets,
        shared_leases,
    }
}

#[tokio::test]
async fn asset_ticket_issued_on_replica_a_verifies_and_revokes_on_replica_b() {
    let DualReplicaFixture {
        state_a,
        state_b,
        dir_a,
        dir_b,
        shared_tickets,
        shared_leases: _,
    } = setup_dual_replica_pinned_plugin("ext.pinned", false).await;

    state_a.identity.ensure_tenant("demo", "demo").unwrap();
    let (user, _) = state_a
        .identity
        .create_user(
            "replica@example.test",
            "Replica",
            "secret-pass",
            "demo",
            TenantRole::Member,
        )
        .unwrap();
    let jwt_1 = sign_member_jwt(&state_a, &user.id, &user.email, "sess-1");
    let jwt_2 = sign_member_jwt(&state_a, &user.id, &user.email, "sess-2");

    let app_a = build_router(state_a.clone(), None);
    let app_b = build_router(state_b.clone(), None);

    // 1. Boot-graph cookie issued on A verifies on B and is stored hashed (never plaintext).
    let graph_resp = fetch(&app_a, "/api/v1/ui/boot-graph", &jwt_1).await;
    assert_eq!(graph_resp.status(), 200);
    let boot_cookie = graph_resp.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let raw_boot_token = boot_cookie.split_once('=').unwrap().1;
    assert!(!shared_tickets
        .rows
        .lock()
        .unwrap()
        .contains_key(raw_boot_token));
    let boot_entry = parse(graph_resp).await["plugins"][0]["entries"][0]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(fetch(&app_b, &boot_entry, &boot_cookie).await.status(), 200);

    // 2. Lease cookie issued on A verifies on B, then lease revocation on B rejects on both A and B.
    let assembly_a = parse(fetch(&app_a, "/api/v1/ui/assembly", &jwt_1).await).await;
    let slot_url = assembly_a["slots"][0]["module_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let open_req = Request::post("/api/v1/ui/leases")
        .header(header::AUTHORIZATION, &jwt_1)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"plugin_id": "ext.pinned", "entry": slot_url, "scope": "tab-1"}).to_string(),
        ))
        .unwrap();
    let open_resp = app_a.clone().oneshot(open_req).await.unwrap();
    assert_eq!(open_resp.status(), 200);
    let lease_cookie = open_resp.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let raw_lease_token = lease_cookie.split_once('=').unwrap().1;
    assert!(!shared_tickets
        .rows
        .lock()
        .unwrap()
        .contains_key(raw_lease_token));
    let lease_json = parse(open_resp).await;
    let lease_id = lease_json["lease_id"].as_str().unwrap().to_owned();
    let lease_entry = lease_json["entry"].as_str().unwrap().to_owned();
    assert!(lease_json["generation"]
        .as_str()
        .unwrap()
        .starts_with("cloud-"));

    assert_eq!(
        fetch(&app_b, &lease_entry, &lease_cookie).await.status(),
        200
    );

    let revoke_req = Request::delete(format!("/api/v1/ui/leases/{lease_id}"))
        .header(header::AUTHORIZATION, &jwt_1)
        .body(Body::empty())
        .unwrap();
    let revoke_resp = app_b.clone().oneshot(revoke_req).await.unwrap();
    assert_eq!(revoke_resp.status(), 204);
    assert_eq!(
        fetch(&app_a, &lease_entry, &lease_cookie).await.status(),
        401
    );
    assert_eq!(
        fetch(&app_b, &lease_entry, &lease_cookie).await.status(),
        401
    );

    // 3. Session logout revokes boot cookie across replicas while preserving transferred leases.
    let open_transfer = |app: &Router, jwt: &str| {
        let req = Request::post("/api/v1/ui/leases")
            .header(header::AUTHORIZATION, jwt)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"plugin_id": "ext.pinned", "entry": slot_url, "scope": "tab-transfer"})
                    .to_string(),
            ))
            .unwrap();
        app.clone().oneshot(req)
    };
    let t1_resp = open_transfer(&app_a, &jwt_1).await.unwrap();
    assert_eq!(t1_resp.status(), 200);
    let t1_cookie = t1_resp.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let t1_json = parse(t1_resp).await;
    let t_lease_id = t1_json["lease_id"].as_str().unwrap().to_owned();
    let t_entry = t1_json["entry"].as_str().unwrap().to_owned();

    let t2_resp = open_transfer(&app_b, &jwt_2).await.unwrap();
    assert_eq!(t2_resp.status(), 200);
    let t2_cookie = t2_resp.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(parse(t2_resp).await["lease_id"], t_lease_id);

    let logout_req = Request::post("/api/v1/ui/leases/logout")
        .header(header::AUTHORIZATION, &jwt_1)
        .body(Body::empty())
        .unwrap();
    let logout_resp = app_b.clone().oneshot(logout_req).await.unwrap();
    assert_eq!(logout_resp.status(), 204);
    let cleared: Vec<String> = logout_resp
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect();
    assert!(cleared.iter().all(|c| !c.contains(&t_lease_id)));
    assert_eq!(fetch(&app_a, &boot_entry, &boot_cookie).await.status(), 401);
    assert_eq!(fetch(&app_b, &boot_entry, &boot_cookie).await.status(), 401);
    assert_eq!(fetch(&app_a, &t_entry, &t1_cookie).await.status(), 401);
    assert_eq!(fetch(&app_a, &t_entry, &t2_cookie).await.status(), 200);

    state_a.kernel.dispose().await;
    state_b.kernel.dispose().await;
    std::fs::remove_dir_all(dir_a).unwrap();
    std::fs::remove_dir_all(dir_b).unwrap();
}

#[tokio::test]
async fn deterministic_plugin_generation_matches_across_replicas_and_changes_on_upgrade() {
    let (state_a, dir_a) = make_api_state("cloud", true);
    let state_a = state_a.with_deterministic_plugin_generations(true);
    let (state_b, dir_b) = make_api_state("cloud", true);
    let state_b = ApiState::new(
        "cloud",
        state_b.kernel.clone(),
        state_b.plugin_manager.clone(),
        state_a.identity.clone(),
    )
    .with_require_auth(true)
    .with_jwt_secret(state_a.jwt_secret.clone())
    .with_deterministic_plugin_generations(true);

    let (state_local, dir_local) = make_api_state("desktop", false);
    install_versioned_actions(&state_a, &dir_a, "0.2.0").await;
    install_versioned_actions(&state_b, &dir_b, "0.2.0").await;
    install_versioned_actions(&state_local, &dir_local, "0.2.0").await;

    let jwt = session(&state_a);
    let app_a = build_router(state_a.clone(), None);
    let app_b = build_router(state_b.clone(), None);
    let app_local = build_router(state_local.clone(), None);

    let gen_a = parse(fetch(&app_a, "/api/v1/ui/assembly", &jwt).await).await["plugin_generations"]
        ["ext.actions"]
        .as_str()
        .unwrap()
        .to_owned();
    let gen_b = parse(fetch(&app_b, "/api/v1/ui/assembly", &jwt).await).await["plugin_generations"]
        ["ext.actions"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(gen_a, gen_b);
    let digest_part = gen_a
        .strip_prefix("det-0.2.0-")
        .expect("deterministic generation must use det-{version}-{16-hex}");
    assert_eq!(digest_part.len(), 16);
    assert!(digest_part.bytes().all(|b| b.is_ascii_hexdigit()));

    // Default (deterministic_plugin_generations == false) preserves {BOOT}-{seq}.
    let gen_local = parse(fetch(&app_local, "/api/v1/ui/assembly", "").await).await
        ["plugin_generations"]["ext.actions"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!gen_local.starts_with("det-"));

    let send_event = |app: &Router, gen_hdr: &str| {
        let req = Request::post("/api/v1/ui/plugins/ext.actions/events")
            .header(header::AUTHORIZATION, &jwt)
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-agistack-plugin-generation", gen_hdr)
            .body(Body::from(
                json!({"topic": "ext.actions.click", "payload": {}}).to_string(),
            ))
            .unwrap();
        app.clone().oneshot(req)
    };

    // Generation obtained from replica A is accepted by replica B.
    assert_eq!(send_event(&app_b, &gen_a).await.unwrap().status(), 200);

    // Upgrading replica B to 0.2.1 changes generation so stale header returns 409 Conflict.
    install_versioned_actions(&state_b, &dir_b, "0.2.1").await;
    let gen_upgraded = parse(fetch(&app_b, "/api/v1/ui/assembly", &jwt).await).await
        ["plugin_generations"]["ext.actions"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(gen_upgraded.starts_with("det-0.2.1-"));
    assert_ne!(gen_upgraded, gen_a);
    assert_eq!(send_event(&app_b, &gen_a).await.unwrap().status(), 409);
    assert_eq!(
        send_event(&app_b, &gen_upgraded).await.unwrap().status(),
        200
    );

    // Native (non-disk) plugins fall back to canonical manifest JSON deterministically across pods.
    struct NativeStub(String);
    #[async_trait::async_trait]
    impl agistack_runtime::ZeroPrivilegePlugin for NativeStub {
        fn manifest(&self) -> agistack_runtime::PluginManifestV2 {
            agistack_runtime::PluginManifestV2::new(
                "demo.native",
                "Demo Native",
                &self.0,
                agistack_runtime::PluginRuntimeKind::NativeModule,
            )
        }
        async fn activate(
            &self,
            _host: &agistack_runtime::ScopedHostApi,
        ) -> agistack_runtime::RuntimeResult<()> {
            Ok(())
        }
    }
    state_a
        .kernel
        .mount_plugin(Arc::new(NativeStub("0.2.0".into())), None, Some(vec![]))
        .await
        .unwrap();
    state_b
        .kernel
        .mount_plugin(Arc::new(NativeStub("0.2.0".into())), None, Some(vec![]))
        .await
        .unwrap();
    let native_a = crate::plugin_events::generation(&state_a, "demo.native").unwrap();
    let native_b = crate::plugin_events::generation(&state_b, "demo.native").unwrap();
    assert_eq!(native_a, native_b);
    assert!(native_a.starts_with("det-0.2.0-"));
    state_b
        .kernel
        .unload_plugin("demo.native", false)
        .await
        .unwrap();
    assert!(crate::plugin_events::generation(&state_b, "demo.native").is_none());
    state_b
        .kernel
        .mount_plugin(Arc::new(NativeStub("0.2.1".into())), None, Some(vec![]))
        .await
        .unwrap();
    let native_b_v2 = crate::plugin_events::generation(&state_b, "demo.native").unwrap();
    assert!(native_b_v2.starts_with("det-0.2.1-"));
    assert_ne!(native_b_v2, native_a);

    state_a.kernel.dispose().await;
    state_b.kernel.dispose().await;
    state_local.kernel.dispose().await;
    std::fs::remove_dir_all(dir_a).unwrap();
    std::fs::remove_dir_all(dir_b).unwrap();
    std::fs::remove_dir_all(dir_local).unwrap();
}

#[tokio::test]
async fn dual_replica_normal_ui_lifecycle_and_concurrent_leases_stay_consistent() {
    let DualReplicaFixture {
        state_a,
        state_b,
        dir_a,
        dir_b,
        shared_tickets: _,
        shared_leases,
    } = setup_dual_replica_pinned_plugin("ext.lifecycle", true).await;

    state_a.identity.ensure_tenant("demo", "demo").unwrap();
    let (user, _) = state_a
        .identity
        .create_user(
            "lifecycle@example.test",
            "Lifecycle",
            "secret-pass",
            "demo",
            TenantRole::Member,
        )
        .unwrap();
    let jwt = sign_member_jwt(&state_a, &user.id, &user.email, "sess-main");

    let app_a = build_router(state_a.clone(), None);
    let app_b = build_router(state_b.clone(), None);

    // 1. Assembly and deterministic generation match across replicas; boot-graph cookie crosses pods.
    let assembly_a = parse(fetch(&app_a, "/api/v1/ui/assembly", &jwt).await).await;
    let assembly_b = parse(fetch(&app_b, "/api/v1/ui/assembly", &jwt).await).await;
    assert_eq!(
        assembly_a["plugin_generations"]["ext.lifecycle"],
        assembly_b["plugin_generations"]["ext.lifecycle"]
    );
    let slot_url = assembly_a["slots"][0]["module_url"]
        .as_str()
        .unwrap()
        .to_owned();

    let graph_a = fetch(&app_a, "/api/v1/ui/boot-graph", &jwt).await;
    assert_eq!(graph_a.status(), 200);
    let boot_cookie = graph_a.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let boot_entry = parse(graph_a).await["plugins"][0]["entries"][0]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(fetch(&app_b, &boot_entry, &boot_cookie).await.status(), 200);

    // 2. Concurrent multi-tab lease acquisitions across Replica A and Replica B preserve all leases.
    let open_on = |app: Router, jwt: String, slot_url: String, scope: String| async move {
        let req = Request::post("/api/v1/ui/leases")
            .header(header::AUTHORIZATION, jwt)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"plugin_id": "ext.lifecycle", "entry": slot_url, "scope": scope})
                    .to_string(),
            ))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), 200);
        let cookie = resp.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        (cookie, parse(resp).await)
    };
    let ((cookie_a, lease_a), (cookie_b, lease_b), (_, lease_c), (_, lease_d)) = tokio::join!(
        open_on(app_a.clone(), jwt.clone(), slot_url.clone(), "tab-a".into()),
        open_on(app_b.clone(), jwt.clone(), slot_url.clone(), "tab-b".into()),
        open_on(app_a.clone(), jwt.clone(), slot_url.clone(), "tab-c".into()),
        open_on(app_b.clone(), jwt.clone(), slot_url.clone(), "tab-d".into()),
    );
    let id_a = lease_a["lease_id"].as_str().unwrap().to_owned();
    let id_b = lease_b["lease_id"].as_str().unwrap().to_owned();
    let id_c = lease_c["lease_id"].as_str().unwrap().to_owned();
    let id_d = lease_d["lease_id"].as_str().unwrap().to_owned();
    let entry_a = lease_a["entry"].as_str().unwrap().to_owned();
    let entry_b = lease_b["entry"].as_str().unwrap().to_owned();
    let part_a = entry_a.replace("main.mjs", "part.mjs");

    // 3. Listing on Replica B sees all 4 leases; Replica B serves main and transitive ES modules for A's lease.
    let listed_b = parse(fetch(&app_b, "/api/v1/ui/leases", &jwt).await).await;
    let listed_ids: std::collections::BTreeSet<&str> = listed_b
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["lease_id"].as_str().unwrap())
        .collect();
    for id in [&id_a, &id_b, &id_c, &id_d] {
        assert!(
            listed_ids.contains(id.as_str()),
            "missing lease {id} on replica B"
        );
    }
    assert_eq!(fetch(&app_b, &entry_a, &cookie_a).await.status(), 200);
    assert_eq!(fetch(&app_b, &part_a, &cookie_a).await.status(), 200);
    assert_eq!(fetch(&app_a, &entry_b, &cookie_b).await.status(), 200);

    // 4. Cross-replica single renew and batch renew both succeed and extend/preserve active leases.
    let renew_req = Request::post(format!("/api/v1/ui/leases/{id_a}/renew"))
        .header(header::AUTHORIZATION, &jwt)
        .body(Body::empty())
        .unwrap();
    let renew_resp = app_b.clone().oneshot(renew_req).await.unwrap();
    assert_eq!(renew_resp.status(), 200);
    let renewed = parse(renew_resp).await;
    assert_eq!(renewed["lease_id"], id_a);
    assert!(
        renewed["expires_at_ms"].as_u64().unwrap() >= lease_a["expires_at_ms"].as_u64().unwrap()
    );

    let batch_req = Request::post("/api/v1/ui/leases/renew-batch")
        .header(header::AUTHORIZATION, &jwt)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"lease_ids": [id_a, id_b]}).to_string()))
        .unwrap();
    let batch_resp = app_a.clone().oneshot(batch_req).await.unwrap();
    assert_eq!(batch_resp.status(), 200);
    let batch_json = parse(batch_resp).await;
    let results = batch_json["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|r| r["status"] == 200));

    // 5. Release id_a on Replica A -> immediate 404 on Replica B without resurrection, while id_b remains healthy.
    let del_req = Request::delete(format!("/api/v1/ui/leases/{id_a}"))
        .header(header::AUTHORIZATION, &jwt)
        .body(Body::empty())
        .unwrap();
    assert_eq!(app_a.clone().oneshot(del_req).await.unwrap().status(), 204);

    let stale_renew = Request::post(format!("/api/v1/ui/leases/{id_a}/renew"))
        .header(header::AUTHORIZATION, &jwt)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app_b.clone().oneshot(stale_renew).await.unwrap().status(),
        404
    );

    let mixed_batch = Request::post("/api/v1/ui/leases/renew-batch")
        .header(header::AUTHORIZATION, &jwt)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"lease_ids": [id_a, id_b]}).to_string()))
        .unwrap();
    let mixed_json = parse(app_b.clone().oneshot(mixed_batch).await.unwrap()).await;
    let mixed = mixed_json["results"].as_array().unwrap();
    assert_eq!(mixed[0]["status"], 404);
    assert_eq!(mixed[1]["status"], 200);
    assert_eq!(fetch(&app_a, &entry_a, &cookie_a).await.status(), 401);
    assert_eq!(fetch(&app_b, &entry_a, &cookie_a).await.status(), 401);
    assert_eq!(fetch(&app_a, &entry_b, &cookie_b).await.status(), 200);
    assert_eq!(fetch(&app_b, &entry_b, &cookie_b).await.status(), 200);
    assert!(
        !shared_leases.rows.lock().unwrap().contains_key(&id_a),
        "released lease must never be resurrected by peer renew"
    );

    state_a.kernel.dispose().await;
    state_b.kernel.dispose().await;
    std::fs::remove_dir_all(dir_a).unwrap();
    std::fs::remove_dir_all(dir_b).unwrap();
}
