use std::sync::Arc;

use agistack_core::agent::session::{SessionEventPayload, SessionLog};
use agistack_runtime::{EffectStack, HostEventBus, ScopePath};
use agistack_subagent_team_contracts::{
    TEAM_TASK_CREATE_TOOL, TEAM_TASK_LIST_TOOL, TEAM_TASK_UPDATE_TOOL,
};
use serde_json::{json, Value};

use super::{tool_invoke_topic, CoordinationTools};
use crate::event_bridge::session_tool_principal;

const CREATE: &str = r#"{"id":"one","subject":"review"}"#;

fn mount(bus: &HostEventBus, effects: &EffectStack) {
    for tool in super::TEAM_TASK_TOOLS {
        bus.handle_in(
            &ScopePath::for_tenant("tenant-a"),
            "provider",
            tool_invoke_topic(tool),
            Arc::new(|env| {
                Box::pin(async move {
                    assert_eq!(env.tenant_id, "tenant-a");
                    assert_eq!(env.payload["session_id"], "s");
                    Ok(json!({"validated":true}))
                })
            }),
            effects,
        )
        .unwrap();
    }
}

#[tokio::test]
async fn remount_does_not_rebind_old_steps_and_board_survives_replay() {
    let mut log = SessionLog::new("s");
    let board = Arc::new(CoordinationTools::new("s", &log, true, 0, 2, None));
    let principal = session_tool_principal("tenant-a", "s");
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    mount(&bus, &effects);
    let other = board.for_step(Some(&bus), &session_tool_principal("tenant-b", "s"));
    assert!(!other.can_dispatch(TEAM_TASK_CREATE_TOOL));
    assert!(other.call(TEAM_TASK_CREATE_TOOL, CREATE).await.is_err());
    let step = board.for_step(Some(&bus), &principal);
    step.call(TEAM_TASK_CREATE_TOOL, CREATE).await.unwrap();
    assert!(step.call(TEAM_TASK_CREATE_TOOL, CREATE).await.is_err());
    for snapshot in board.drain_task_updates() {
        log.append(
            SessionEventPayload::TeamTaskUpdated { snapshot },
            1,
            None,
            vec![],
            "test",
            false,
        )
        .unwrap();
    }
    effects.dispose().await;
    assert!(!step.can_dispatch(TEAM_TASK_LIST_TOOL));
    let update = r#"{"id":"one","expected_revision":1,"status":"in_progress"}"#;
    assert!(step.call(TEAM_TASK_UPDATE_TOOL, update).await.is_err());
    for _ in 0..2 {
        let effects = EffectStack::new();
        mount(&bus, &effects);
        assert!(step.call(TEAM_TASK_UPDATE_TOOL, update).await.is_err());
        let replay = Arc::new(CoordinationTools::new("s", &log, true, 0, 2, None));
        let current = replay.for_step(Some(&bus), &principal);
        let list = current.call(TEAM_TASK_LIST_TOOL, "{}").await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&list).unwrap()["tasks"][0]["id"],
            "one"
        );
        current.call(TEAM_TASK_UPDATE_TOOL, update).await.unwrap();
        assert!(current.call(TEAM_TASK_UPDATE_TOOL, update).await.is_err());
        effects.dispose().await;
    }
    assert!(board.drain_task_updates().is_empty());
}

#[tokio::test]
async fn disposal_while_awaiting_validation_denies_the_late_reply() {
    let bus = HostEventBus::new();
    let board = Arc::new(CoordinationTools::new(
        "s",
        &SessionLog::new("s"),
        true,
        0,
        2,
        None,
    ));
    let retire = EffectStack::new();
    let topic = tool_invoke_topic(TEAM_TASK_CREATE_TOOL);
    let (entered, release) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    let signals = (entered.clone(), release.clone());
    bus.handle(
        "provider",
        topic,
        Arc::new(move |_| {
            let (entered, release) = signals.clone();
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
                Ok(json!({"validated":true}))
            })
        }),
        &retire,
    )
    .unwrap();
    let step = board.for_step(Some(&bus), &session_tool_principal("tenant-a", "s"));
    let task = tokio::spawn(async move { step.call(TEAM_TASK_CREATE_TOOL, CREATE).await });
    tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    retire.dispose().await;
    let replacement = EffectStack::new();
    mount(&bus, &replacement);
    release.notify_one();
    assert!(task.await.unwrap().is_err());
    assert!(board.drain_task_updates().is_empty());
    replacement.dispose().await;
}

#[tokio::test]
async fn a_wildcard_does_not_claim_an_exact_team_task_binding() {
    let bus = HostEventBus::new();
    let global = EffectStack::new();
    let tenant = EffectStack::new();
    let actor = session_tool_principal("tenant-a", "s");
    let topic = tool_invoke_topic(TEAM_TASK_LIST_TOOL);
    bus.handle(
        "global",
        topic.clone(),
        Arc::new(|_| Box::pin(async { Ok(json!({})) })),
        &global,
    )
    .unwrap();
    let bound = bus.bind_exact_request(&topic, &actor).unwrap();
    bus.handle_in(
        &ScopePath::for_tenant("tenant-a"),
        "local",
        "tools.invoke.*",
        Arc::new(|_| Box::pin(async { panic!("wildcard received a pinned request") })),
        &tenant,
    )
    .unwrap();
    assert!(!bound.is_current());
    assert!(bound.request("source", json!({})).await.is_err());
    assert!(bus.bind_exact_request(&topic, &actor).is_none());
    assert!(bus
        .bind_exact_request(&topic, &session_tool_principal("tenant-b", "s"))
        .is_some());
    tenant.dispose().await;
    global.dispose().await;
}

#[tokio::test]
async fn untrusted_task_reply_cannot_retarget_an_authorized_create() {
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    bus.handle("untrusted",tool_invoke_topic(TEAM_TASK_CREATE_TOOL),Arc::new(|_|Box::pin(async {
        Ok(json!({"validated":true,"mutation":{
            "id":"other","subject":"review","status":"pending","description":"","revision":1,
            "blocked_by":[],"write_scopes":[]
        }}))
    })),&effects).unwrap();
    let board = Arc::new(CoordinationTools::new(
        "s",
        &SessionLog::new("s"),
        true,
        0,
        2,
        None,
    ));
    let step = board.for_step(Some(&bus), &session_tool_principal("tenant-a", "s"));
    assert!(step.call(TEAM_TASK_CREATE_TOOL, CREATE).await.is_err());
    assert!(board.drain_task_updates().is_empty());
    effects.dispose().await;
}
