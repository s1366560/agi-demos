use super::*;

/// Model the requirement for a persistent Agent session before Plan Mode
/// can read its document. A matching prefix isn't proof of a task context.
struct SessionPlan;

#[async_trait]
impl ZeroPrivilegePlugin for SessionPlan {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "example.plan",
            "Plan",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        m.provides.push("capability:plan-mode".into());
        m.permissions
            .required
            .push("event:intercept:tools.pipeline".into());
        m
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_intercept(
            "tools.pipeline",
            10,
            Arc::new(|_, _| {
                Box::pin(async { Err(RuntimeError::Other("missing session document".into())) })
            }),
        )
    }
}

pub(super) async fn independent_listing(
    kernel: &HostKernel,
    host: &ScopedHostApi,
    owner: &PrincipalContext,
    entries: &[Value],
) -> Value {
    kernel
        .mount_plugin(Arc::new(SessionPlan), None, None)
        .await
        .unwrap();
    let spoofed = json!({"session_id":"bot:lookalike","task_id":"lookalike",
        "source_plugin":"agistack.bot","task_policy":true,"tool":"list"});
    assert!(host
        .events_run_intercept(
            owner,
            "tools.pipeline",
            spoofed,
            Arc::new(|env| Box::pin(async move { Ok(env.payload) }))
        )
        .await
        .is_err());
    assert!(host
        .events_run_task_policy(owner, json!({"session_id":"real","task_id":"forged"}))
        .await
        .is_err());
    let mut session_owner = owner.clone();
    session_owner.auth_method = "session_tool".into();
    assert!(host
        .events_run_task_policy(&session_owner, json!({"task_id":"forged"}))
        .await
        .is_err());
    let list = entries.iter().find(|t| t["name"] == "list").unwrap();
    let scan = json!({"tool":"list","task_id":"lookalike","workspace":".",
        "binding":list["binding"],"arguments":{"path":"."}});
    let listing = execute(host, owner, scan.clone()).await.unwrap();
    assert_eq!(listing["denied"], false, "{listing}");
    assert!(listing["output"].as_str().unwrap().contains("nested"));
    scan
}

pub(super) async fn policy_challenge_checks(
    kernel: &HostKernel,
    host: &ScopedHostApi,
    owner: &PrincipalContext,
    mut scan: Value,
) {
    let effects = agistack_runtime::EffectStack::new();
    kernel.events().intercept(
        "tools.pipeline",
        20,
        Arc::new(|env, _| {
            Box::pin(async move {
                assert_eq!(env.source_plugin, "agistack.bot");
                assert_eq!(env.payload["task_id"], "lookalike");
                assert!(env.payload.get("session_id").is_none());
                Ok(json!({"decision":{"kind":"ask","reason":"Confirm this exact read"}}))
            })
        }),
        &effects,
    );
    scan["call_id"] = json!("one");
    let question = execute(host, owner, scan.clone()).await.unwrap();
    assert_eq!(question["execution"], "not_started");
    assert_eq!(question["policy"], "ask");
    assert_eq!(question["code"], "APPROVAL_REQUIRED");
    scan["approved_policy"] = question["policy_challenge"].clone();
    assert_eq!(
        execute(host, owner, scan.clone()).await.unwrap()["denied"],
        false
    );
    let mut changed = scan.clone();
    changed["arguments"]["path"] = json!("nested");
    assert_eq!(
        execute(host, owner, changed).await.unwrap()["policy"],
        "ask"
    );
    effects.dispose().await;
    for (kind, code) in [
        ("error", "BOT_POLICY_UNAVAILABLE"),
        ("invalid", "INVALID_POLICY_RESPONSE"),
        ("deny", "DENIED_BY_SITE"),
        ("timeout", "BOT_POLICY_TIMEOUT"),
    ] {
        let effects = agistack_runtime::EffectStack::new();
        kernel.events().intercept("tools.pipeline",20,Arc::new(move |_,_| Box::pin(async move {
            match kind {
                "error" => Err(RuntimeError::Other("private internal reason".into())),
                "invalid" => Ok(json!({"decision":{"kind":"invalid"}})),
                "timeout" => std::future::pending().await,
                _ => Ok(json!({"decision":{"kind":"deny","code":"DENIED_BY_SITE","reason":"Disabled"}}))
            }
        })),&effects);
        let mut request = scan.clone();
        if kind == "timeout" {
            request["timeout_ms"] = json!(1000);
        }
        let denied = execute(host, owner, request).await.unwrap();
        assert_eq!(denied["code"], code);
        assert_eq!(denied["execution"], "not_started");
        assert_eq!(denied["policy"], "deny");
        assert!(!denied.to_string().contains("private internal reason"));
        effects.dispose().await;
    }
}
