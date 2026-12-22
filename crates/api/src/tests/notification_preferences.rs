use super::*;
use axum::response::Response;

const PLUGIN: &str = "demo.notifier";
const ENDPOINT: &str = "/api/v1/auth/me/notification-preferences";

struct Notifier;

#[async_trait]
impl ZeroPrivilegePlugin for Notifier {
    fn manifest(&self) -> PluginManifestV2 {
        let mut manifest =
            PluginManifestV2::new(PLUGIN, "Notifier", "1.0.0", PluginRuntimeKind::NativeModule);
        manifest.schema_version = "2.1".into();
        manifest.permissions.optional.push("ui:notify".into());
        manifest.ui = serde_json::from_value(json!({
            "isolation":"sandbox", "notifications": {"types":["notice"]}
        }))
        .unwrap();
        manifest
    }

    async fn activate(&self, _: &ScopedHostApi) -> RuntimeResult<()> {
        Ok(())
    }
}

async fn send(app: &axum::Router, key: &str, body: Option<Value>) -> Response {
    let mut builder = Request::builder().uri(ENDPOINT).header("x-api-key", key);
    let body = if let Some(value) = body {
        builder = builder
            .method("PUT")
            .header(header::CONTENT_TYPE, "application/json");
        Body::from(value.to_string())
    } else {
        Body::empty()
    };
    app.clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap()
}

async fn data(response: Response) -> Value {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn notification_preferences_are_private_and_updates_require_a_live_grant_and_fresh_revision()
{
    let dir = std::env::temp_dir().join(format!("agistack-prefs-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    kernel
        .mount_plugin(Arc::new(Notifier), None, Some(vec!["ui:notify".into()]))
        .await
        .unwrap();
    let store = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let (user, _) = store
        .create_user(
            "prefs@example.test",
            "Me",
            &uuid::Uuid::new_v4().to_string(),
            "default",
            TenantRole::Member,
        )
        .unwrap();
    store.ensure_tenant("other", "Other").unwrap();
    store
        .assign_membership("other", &user.id, TenantRole::Member)
        .unwrap();
    let key = |tenant| {
        store
            .mint_tenant_api_key(tenant, &user.id, "browser", TenantRole::Member)
            .unwrap()
            .1
            .plaintext_once
    };
    let first = key("default");
    let second = key("default");
    let other = key("other");
    let app = build_router(
        ApiState::new("cloud", kernel.clone(), pm, store).with_require_auth(true),
        None,
    );
    assert_eq!(
        send(&app, "", None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let mute = json!({
        "expected_tenant_id":"default", "expected_user_id":user.id,
        "plugin_id":PLUGIN, "enabled":false, "expected_revision":0,
    });
    let mut extra = mute.clone();
    extra["evidence"] = json!("not accepted");
    assert_eq!(
        send(&app, &first, Some(extra)).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        send(&app, &other, Some(mute.clone())).await.status(),
        StatusCode::CONFLICT
    );
    let snapshot = data(send(&app, &first, Some(mute.clone())).await).await;
    assert_eq!(
        snapshot,
        json!({
            "tenant_id":"default", "user_id":user.id,
            "preferences":[{"plugin_id":PLUGIN,"enabled":false,"revision":1}]
        })
    );
    assert_eq!(data(send(&app, &second, None).await).await, snapshot);
    assert_eq!(
        data(send(&app, &other, None).await).await["preferences"],
        json!([])
    );
    assert_eq!(
        send(&app, &second, Some(mute.clone())).await.status(),
        StatusCode::CONFLICT
    );
    kernel.permissions().revoke_plugin_grants(PLUGIN);
    let mut unmute = mute;
    unmute["enabled"] = json!(true);
    unmute["expected_revision"] = json!(1);
    assert_eq!(
        send(&app, &second, Some(unmute)).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(data(send(&app, &first, None).await).await, snapshot);
    kernel.dispose().await;
    std::fs::remove_dir_all(dir).unwrap();
}
