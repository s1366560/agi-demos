//! Exercise the packaged registry and embedded profiles together. Persisted
//! observations are replayed through fresh kernels, never synthetic handlers.

use std::time::Duration;

use agistack_harness::event_contracts::{TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_PLAN_MODE_GET};
use agistack_runtime::{EventEnvelope, HostKernel, PrincipalContext, RuntimeError};
use serde_json::{json, Value};

use super::cloud_hardening_tests::call_plugin_json;
use super::dev_workspace::DEV_WORKSPACE_PLUGIN_ID;
use super::test_support::boot_packaged_profile;
use crate::cli::HostProfile;

#[tokio::test]
async fn snapshot_packaged_profiles_keep_their_own_scopes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut observations = json!({});
    for profile in [
        HostProfile::Cloud,
        HostProfile::Desktop,
        HostProfile::Headless,
        HostProfile::Acp,
    ] {
        let manager = boot_packaged_profile(profile, &root).await;
        let kernel = manager.kernel();
        let events = kernel.events();
        let mode = events
            .request(EventEnvelope::new(
                TOPIC_PLAN_MODE_GET,
                "host",
                &PrincipalContext::system(),
                json!({"session_id":"profile-check"}),
            ))
            .await
            .unwrap();
        let assembly = manager.ui_assembly().await;
        observations[profile.as_str()] = json!({
            "mode":mode["mode"],
            "manager":events.has_handler("tools.invoke.plugin_manager"),
            "workspace":events.has_handler("workspace.snapshot"),
            "delegation":events.has_handler("bot.agent.v1"),
            "bot_view":assembly.views.iter().any(|v| v.full_view_id == "agistack.bot:workspace"),
        });
        // ACP shares the headless YAML, but not its persisted override.
        if profile == HostProfile::Headless {
            manager
                .toggle_plugin("agistack.plugin-tools", false, false)
                .await
                .unwrap();
            assert!(!events.has_handler("tools.invoke.plugin_manager"));
        }
        kernel.dispose().await;
    }
    assert_eq!(
        observations,
        json!({
            "cloud":{"mode":"execute","manager":false,"workspace":false,"delegation":true,"bot_view":true},
            "desktop":{"mode":"execute","manager":true,"workspace":true,"delegation":true,"bot_view":true},
            "headless":{"mode":"execute","manager":true,"workspace":false,"delegation":false,"bot_view":false},
            "acp":{"mode":"execute","manager":true,"workspace":false,"delegation":false,"bot_view":false},
        })
    );
    let reopened = boot_packaged_profile(HostProfile::Headless, &root).await;
    assert!(!reopened
        .kernel()
        .events()
        .has_handler("tools.invoke.plugin_manager"));
    reopened.kernel().dispose().await;
}

#[tokio::test]
async fn snapshot_desktop_switch_survives_restart_and_rejects_stale_write() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let next = root.join("second");
    std::fs::create_dir(&next).unwrap();
    let switched = {
        let manager = boot_packaged_profile(HostProfile::Desktop, &root).await;
        let kernel = manager.kernel();
        let (status, prior) =
            call_plugin_json(kernel, DEV_WORKSPACE_PLUGIN_ID, "GET", "/workspace", None).await;
        assert_eq!(status, 200);
        assert_eq!(prior["current_root"], json!(root.join("workspace")));
        let (status, switched) = call_plugin_json(
            kernel,
            DEV_WORKSPACE_PLUGIN_ID,
            "POST",
            "/workspace/switch",
            Some(json!({"path":next,"revision":prior["revision"]})),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(switched["current_root"], json!(next));
        assert!(switched["revision"].as_u64().unwrap() > prior["revision"].as_u64().unwrap());
        kernel.dispose().await;
        switched
    };

    let reopened = boot_packaged_profile(HostProfile::Desktop, &root).await;
    let kernel = reopened.kernel();
    let (stale, _) = call_plugin_json(
        kernel,
        DEV_WORKSPACE_PLUGIN_ID,
        "POST",
        "/workspace/switch",
        Some(json!({"path":root.join("workspace"),"revision":switched["revision"]})),
    )
    .await;
    assert_eq!(stale, 409);
    let active = kernel
        .events()
        .request_to(
            DEV_WORKSPACE_PLUGIN_ID,
            EventEnvelope::new(
                "workspace.snapshot",
                "agistack.tools-workspace",
                &PrincipalContext::system(),
                json!({}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(active["roots"], json!([next]));
    assert!(active["revision"].as_u64().unwrap() > switched["revision"].as_u64().unwrap());
    kernel.dispose().await;
}

async fn delegate(kernel: &HostKernel, who: &PrincipalContext, action: &str) -> Value {
    kernel
        .events()
        .request_to(
            "agistack.bot-agent-bridge",
            EventEnvelope::new(
                "bot.agent.v1",
                "agistack.bot",
                who,
                json!({
                    "task_id":"recover-private-task","target":"agent:default",
                    "action":action,"message":"private-payload",
                }),
            ),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn snapshot_cloud_delegation_replays_only_for_the_originating_tenant() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let alice = PrincipalContext {
        tenant_id: "alpha".into(),
        user_id: "shared-id".into(),
        role: "member".into(),
        auth_method: "jwt".into(),
        permissions: Default::default(),
        email: String::new(),
    };
    let other = PrincipalContext {
        tenant_id: "beta".into(),
        ..alice.clone()
    };
    let answer = {
        let manager = boot_packaged_profile(HostProfile::Cloud, &root).await;
        let kernel = manager.kernel();
        let authorize = |who: &PrincipalContext| {
            EventEnvelope::new(
                TOPIC_AGENT_CMD_AUTHORIZE,
                "agistack.plan-todo",
                who,
                json!({"session_id":"tenant-private","create_if_missing":true}),
            )
        };
        let owner = kernel.events().request(authorize(&alice)).await.unwrap();
        assert_eq!(owner["tenant_id"], "alpha");
        assert!(matches!(
            kernel.events().request(authorize(&other)).await,
            Err(RuntimeError::PermissionDenied { .. })
        ));
        assert_eq!(delegate(kernel, &alice, "start").await["status"], "running");
        let answer = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let update = delegate(kernel, &alice, "poll").await;
                if update["status"] != "running" {
                    break update;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(answer["status"], "completed", "{answer}");
        assert!(answer["text"].as_str().unwrap().contains("private-payload"));
        kernel.dispose().await;
        answer
    };
    let reopened = boot_packaged_profile(HostProfile::Cloud, &root).await;
    let kernel = reopened.kernel();
    let foreign = delegate(kernel, &other, "poll").await;
    assert_eq!(foreign["status"], "unknown");
    assert!(!foreign.to_string().contains("private-payload"));
    assert_eq!(delegate(kernel, &alice, "poll").await, answer);
    kernel.dispose().await;
}
