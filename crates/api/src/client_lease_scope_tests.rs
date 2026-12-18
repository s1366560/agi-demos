//! Scope recovery, per-version settings and panel assembly.
use super::*;

#[tokio::test]
async fn recovery_is_account_scoped_and_final_release_wins_over_a_racing_renewal() {
    let (state, dir) = make_api_state("cloud", true);
    let first = session(&state);
    let app = build_router(state.clone(), None);
    publish(&state, &dir, PANEL, "red", &[], true).await;
    let (old, ticket) = open(&app, &first, "window-1").await;
    let key = old["lease_id"].as_str().unwrap();
    let renew = format!("/{key}/renew");
    let release = format!("/{key}");
    let mut claims = agistack_vault_auth::verify_session_token(
        first.strip_prefix("Bearer ").unwrap(),
        &state.jwt_secret,
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap();
    let bearer = |claims: &AuthClaims| {
        format!(
            "Bearer {}",
            sign_session_token(claims, &state.jwt_secret).unwrap()
        )
    };
    claims.session_id = uuid::Uuid::new_v4().to_string();
    let next = bearer(&claims);
    state.identity.ensure_tenant("other", "other").unwrap();
    state
        .identity
        .assign_membership("other", &claims.user_id, claims.role)
        .unwrap();
    claims.tenant_id = "other".into();
    let other = bearer(&claims);
    for token in [&next, &other] {
        assert_eq!(parse(fetch(&app, BASE, token).await).await, json!([]));
        assert_eq!(
            manage(&app, token, "POST", &renew, json!({}))
                .await
                .status(),
            404
        );
        assert_eq!(
            manage(&app, token, "DELETE", &release, json!({}))
                .await
                .status(),
            404
        );
    }
    let (separate, independent) = open(&app, &other, "window-1").await;
    assert_ne!(separate["lease_id"], key);
    let invalid = json!({"plugin_id":PANEL,"scope":"window-1","entry":"/foreign.mjs"});
    assert_eq!(manage(&app, &next, "POST", "", invalid).await.status(), 409);
    assert_eq!(
        fetch(&app, old["entry"].as_str().unwrap(), &ticket)
            .await
            .status(),
        200
    );
    let mut request = open_request(&app, &next, "window-1").await;
    request["expected_lease_id"] = separate["lease_id"].clone();
    assert_eq!(
        manage(&app, &next, "POST", "", request.clone())
            .await
            .status(),
        404
    );
    request["expected_lease_id"] = json!(key);
    let response = manage(&app, &next, "POST", "", request.clone()).await;
    assert_eq!(response.status(), 200);
    let current = cookie(&response);
    let resumed = parse(response).await;
    assert_eq!(resumed["lease_id"], key);
    let entry = resumed["entry"].as_str().unwrap();
    assert_eq!(fetch(&app, entry, &ticket).await.status(), 404);
    let previous = manage(&app, &first, "POST", "/logout", json!({})).await;
    assert_eq!(previous.status(), 204);
    assert!(previous
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .all(|v| !v
            .to_str()
            .unwrap()
            .starts_with(&format!("agistack_modules_{key}="))));
    assert_eq!(fetch(&app, entry, &current).await.status(), 200);
    let (renewed, released) = tokio::join!(
        manage(&app, &next, "POST", &renew, json!({})),
        manage(&app, &next, "DELETE", &release, json!({})),
    );
    assert!(matches!(renewed.status().as_u16(), 200 | 404));
    assert_eq!(released.status(), 204);
    assert_eq!(manage(&app, &next, "POST", "", request).await.status(), 404);
    assert_eq!(
        manage(&app, &next, "POST", &renew, json!({}))
            .await
            .status(),
        404
    );
    assert_eq!(fetch(&app, entry, &current).await.status(), 401);
    if renewed.status().is_success() {
        assert_eq!(fetch(&app, entry, &cookie(&renewed)).await.status(), 401);
    }
    assert_eq!(fetch(&app, entry, &next).await.status(), 404);
    assert_eq!(
        fetch(&app, separate["entry"].as_str().unwrap(), &independent)
            .await
            .status(),
        200
    );
    state.kernel.dispose().await;
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn imported_artifact_changes_the_consumer_revision_and_old_corruption_is_isolated() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    let app = build_router(state.clone(), None);
    publish(&state, &dir, "ext.lib", "red", &["react"], true).await;
    publish(&state, &dir, PANEL, "green", &["ext.lib"], true).await;
    let pm = &state.plugin_manager;
    let artifact = pm.parallel_entry("ext.lib").unwrap().0;
    let rev = pm.client_modules(PANEL).unwrap().revision;
    let (old, a) = open(&app, &jwt, "a").await;
    publish(&state, &dir, "ext.lib", "blue", &["react"], true).await;
    let (new, b) = open(&app, &jwt, "b").await;
    assert_ne!(pm.client_modules(PANEL).unwrap().revision, rev);
    assert_ne!(
        new["graph"]["plugins"][1]["rev"],
        old["graph"]["plugins"][1]["rev"]
    );
    let chunk = |row: &Value| {
        row["graph"]["plugins"][0]["entries"][0]
            .as_str()
            .unwrap()
            .replace("main.mjs", "part.mjs")
    };
    assert!(content(&app, &chunk(&old), &a).await.contains("red"));
    let path = dir
        .join("profiles/cloud/artifacts")
        .join(artifact)
        .join("ui/part.mjs");
    fs::write(&path, "broken").unwrap();
    assert_eq!(fetch(&app, &chunk(&old), &a).await.status(), 404);
    assert!(content(&app, &chunk(&new), &b).await.contains("blue"));
    pm.toggle_plugin("ext.lib", false, false).await.unwrap();
    pm.toggle_plugin("ext.lib", true, false).await.unwrap();
    assert_eq!(fetch(&app, &chunk(&new), &b).await.status(), 404);
    state.kernel.dispose().await;
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn panel_configuration_is_redacted_for_the_caller_and_frozen_per_graph() {
    use agistack_runtime::SettingsScopeKey;
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    let principal = state
        .resolve_principal(Some(&jwt), None, None, BASE)
        .unwrap();
    let app = build_router(state.clone(), None);
    publish(&state, &dir, "ext.lib", "green", &[], false).await;
    publish(&state, &dir, PANEL, "red", &["ext.lib"], true).await;
    let configure = |id: &str, color: &str| {
        let settings = state.kernel.context().settings();
        let namespace = format!("plugin:{id}");
        for tenant in ["other", "demo"] {
            settings
                .set_scoped_override(
                    &namespace,
                    SettingsScopeKey::Tenant {
                        tenant_id: tenant.into(),
                    },
                    json!({"color":"other","shape":if tenant=="demo" {"square"} else {"circle"}}),
                )
                .unwrap();
        }
        settings
            .set_scoped_override(
                &namespace,
                SettingsScopeKey::User {
                    tenant_id: principal.tenant_id.clone(),
                    user_id: principal.user_id.clone(),
                },
                json!({"color":color,"token":"hidden-value","nested":{"private":"private-value"}}),
            )
            .unwrap();
    };
    configure("ext.lib", "green");
    configure(PANEL, "red");
    let (old, _) = open(&app, &jwt, "one").await;
    let default = parse(fetch(&app, "/api/v1/ui/boot-graph", &jwt).await).await;
    let config = |color: &str| json!({"color":color,"shape":"square","token":"[REDACTED]","nested":{"private":"[REDACTED]"}});
    for (index, color) in ["green", "red"].into_iter().enumerate() {
        assert_eq!(default["plugins"][index]["config"], config(color));
        assert_eq!(old["graph"]["plugins"][index]["config"], config(color));
    }
    let file = dir.join("profiles/cloud/ui-leases.json");
    let text = fs::read_to_string(&file).unwrap();
    for forbidden in [
        "hidden-value",
        "private-value",
        principal.tenant_id.as_str(),
        principal.user_id.as_str(),
        principal.email.as_str(),
        jwt.trim_start_matches("Bearer "),
    ] {
        assert!(!text.contains(forbidden));
    }
    let key = old["lease_id"].as_str().unwrap();
    let renew = format!("/{key}/renew");
    publish(&state, &dir, PANEL, "blue", &["ext.lib"], true).await;
    configure("ext.lib", "purple");
    configure(PANEL, "blue");
    let (new, _) = open(&app, &jwt, "two").await;
    assert_eq!(new["graph"]["plugins"][0]["config"], config("purple"));
    assert_eq!(new["graph"]["plugins"][1]["config"], config("blue"));
    let restored = parse(manage(&app, &jwt, "POST", &renew, json!({})).await).await;
    assert_eq!(restored["graph"], old["graph"]);
    let mut saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    saved[key].as_object_mut().unwrap().remove("configs");
    fs::write(&file, saved.to_string()).unwrap();
    let restored = parse(manage(&app, &jwt, "POST", &renew, json!({})).await).await;
    assert_eq!(restored["graph"]["plugins"][0]["config"], json!({}));
    assert_eq!(restored["graph"]["plugins"][1]["config"], json!({}));
    state.kernel.permissions().revoke_plugin_grants("ext.lib");
    assert_eq!(
        manage(&app, &jwt, "POST", &renew, json!({})).await.status(),
        404
    );
    assert_eq!(parse(fetch(&app, BASE, &jwt).await).await, json!([]));
    state.kernel.dispose().await;
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn panel_lease_only_pairs_individually_authorized_title_and_body_for_the_same_tab() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    let app = build_router(state.clone(), None);
    let stage = stage_package(&dir, PANEL, "red", &[], true);
    let spec_path = stage.join("agistack-plugin.json");
    let mut spec: Value = serde_json::from_slice(&fs::read(&spec_path).unwrap()).unwrap();
    spec["permissions"]["required"] = json!([
        "ui:client_module",
        "ui:slot:rightbar.tab.body",
        "ui:slot:rightbar.tab.title"
    ]);
    spec["ui"]["slots"] = json!([
        {"id":"test","slot":"rightbar.tab.body","title":"Body","renderer":"client_module","scope":"session","entry":"ui/main.mjs","tab":{"locations":["right"]}},
        {"id":"test","slot":"rightbar.tab.title","title":"Title","renderer":"client_module","scope":"session","entry":"ui/title.mjs"},
        {"id":"other","order":500,"slot":"rightbar.tab.body","title":"Body","renderer":"client_module","scope":"session","entry":"ui/other.mjs","tab":{"locations":["right"]}}
    ]);
    fs::write(stage.join("ui/title.mjs"), "export default 'title'").unwrap();
    fs::write(stage.join("ui/other.mjs"), "export default 'other'").unwrap();
    fs::write(spec_path, spec.to_string()).unwrap();
    let result = submit(
        &state,
        &stage,
        &dir.join("paired.agipkg"),
        &dir.join("ui.key"),
    )
    .await;
    assert_eq!(result.status, PluginTaskStatus::Done, "{result:?}");
    let (bound, ticket) = open(&app, &jwt, "pair").await;
    let body = bound["entry"].as_str().unwrap();
    assert!(body.ends_with("main.mjs"));
    let title = body.replace("main.mjs", "title.mjs");
    assert_eq!(
        bound["graph"]["plugins"][0]["entries"],
        json!([body, title])
    );
    assert_eq!(bound["assembly"]["slots"][1]["module_url"], title);
    assert_eq!(bound["assembly"]["slots"].as_array().unwrap().len(), 2);
    assert_eq!(fetch(&app, &title, &ticket).await.status(), 200);
    assert_eq!(
        fetch(&app, &body.replace("main.mjs", "other.mjs"), &ticket)
            .await
            .status(),
        404
    );
    state.kernel.permissions().set_plugin_grants(
        PANEL,
        [
            "ui:client_module".into(),
            "ui:slot:rightbar.tab.body".into(),
        ],
    );
    assert_eq!(fetch(&app, &title, &ticket).await.status(), 404);
    assert_eq!(fetch(&app, body, &ticket).await.status(), 200);
    state.kernel.dispose().await;
    fs::remove_dir_all(dir).unwrap();
}
