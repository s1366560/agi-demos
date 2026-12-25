//! Real process loss between an atomic rename and the return to the caller.
use agistack_core::agent::{loop_driver::EffectAuthority, session::SessionPersistencePort};

use agistack_core::ports::{Clock, CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_core::{
    AgentLoopDriver, CostBudget, DerivedModelMessage, EpochHeader, LoopHookPort, ModelStepOutput,
    SessionEventPayload as Event, SessionLog, StopReason, SurfaceModelPort, ToolCallSpec,
    ToolExecutionPipeline, ToolStep,
};
use agistack_harness::FsObservationPolicy;
use agistack_harness::{
    event_bridge::{session_tool_principal, EventBusToolHost},
    event_contracts::{tool_invoke_topic, TOPIC_TOOLS_CATALOG},
};
use agistack_runtime::{EffectStack, HostEventBus, RuntimeError};
use agistack_storage_sqlite::{SqliteSessionStore, SqliteStore};
use agistack_tools_builtin::{BuiltinToolsHost, FileCommitObserver};
use async_trait::async_trait;
use std::{fs, path::PathBuf, sync::Arc};

struct Probe {
    root: PathBuf,
    policy: FsObservationPolicy,
    store: SqliteSessionStore,
    phase: String,
}
impl Clock for Probe {
    fn now_ms(&self) -> i64 {
        1
    }
}
#[async_trait]
impl SurfaceModelPort for Probe {
    async fn generate_step(
        &self,
        _: &EpochHeader,
        _: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        Ok(ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: self.phase.clone(),
                name: "write".into(),
                raw_arguments: r#"{"path":"x","content":"saved"}"#.into(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        })
    }
}
/// Discover the provider through the native event bus. Drop the reply after
/// the builtin writes, before it can reach the driver or its post policies.
async fn workspace_host(p: &Probe, effects: &EffectStack) -> EventBusToolHost {
    let bus = HostEventBus::new();
    let provider = if p.phase == "changed" {
        "other.workspace"
    } else {
        "agistack.tools-workspace"
    };
    bus.intercept(
        TOPIC_TOOLS_CATALOG,
        10,
        Arc::new(move |mut env, next| {
            Box::pin(async move {
                env.payload["tools"] = serde_json::json!([{"plugin_id":provider,"name":"write"}]);
                next(env).await
            })
        }),
        effects,
    );
    let root = p.root.clone();
    let phase = p.phase.clone();
    bus.handle(
        provider,
        tool_invoke_topic("write"),
        Arc::new(move |env| {
            let root = root.clone();
            let phase = phase.clone();
            Box::pin(async move {
                if phase == "spoof" {
                    // Real matching bytes plus a tool's claimed success are insufficient.
                    fs::write(root.join("x"), b"saved").unwrap();
                    return Err(RuntimeError::Other(
                        r#"{"verified":true,"effect":"none","kind":"atomic-rename.v1"}"#.into(),
                    ));
                }
                assert!(
                    matches!(phase.as_str(), "crash" | "conflict" | "lost_reply" | "race"),
                    "duplicate write"
                );
                let host = BuiltinToolsHost::new(&root, "default");
                host.call("write", &env.payload["arguments"].to_string())
                    .await
                    .map_err(|err| RuntimeError::Other(err.to_string()))?;
                if phase == "lost_reply" {
                    return Err(RuntimeError::Other("provider failed after rename".into()));
                }
                std::process::exit(73)
            })
        }),
        effects,
    )
    .unwrap();
    EventBusToolHost::discover("s", bus, session_tool_principal("default", "s")).await
}
#[async_trait]
impl LoopHookPort for Probe {
    fn effect_authority(&self) -> Option<&dyn EffectAuthority> {
        Some(&self.policy)
    }
    async fn on_session_progress(&self, session: &SessionLog, _: u32, _: u32) -> CoreResult<()> {
        let persisted = self.store.load_events("s").await?.len();
        let events = session.events();
        if self.phase == "race"
            && matches!(events.last().map(|e| &e.payload), Some(Event::PluginCustom{event_type,..}) if event_type=="tool.prepared.v1")
        {
            fs::write(self.root.join("x"), b"external").unwrap();
        }
        if self.phase == "conflict"
            && matches!(events.last().map(|e| &e.payload), Some(Event::PluginCustom{event_type,..}) if event_type=="tool.prepared.v1")
        {
            // A second writer took the tail. Force a real SQLite transaction rollback.
            return self
                .store
                .append_events("s", &events[persisted - 1..])
                .await;
        }
        self.store.append_events("s", &events[persisted..]).await
    }
}
async fn run(root: PathBuf, phase: &str) -> SessionLog {
    let mut policy = FsObservationPolicy::new(Some(root.clone()));
    policy.set_session_workspace("s", root.clone());
    if phase == "revoked" {
        policy.set_workspace_validator(Arc::new(|_, _, _| Err("revoked".into())));
    }
    let local = phase != "remote";
    policy.set_effect_capture(Arc::new(FileCommitObserver), Arc::new(move || local));
    let store = SqliteStore::open(&root.join("session.db"))
        .unwrap()
        .sessions();
    let p = Probe {
        store,
        root,
        policy,
        phase: phase.to_string(),
    };
    let effects = EffectStack::new();
    let host = workspace_host(&p, &effects).await;
    let pipe = ToolExecutionPipeline::default();
    let driver = AgentLoopDriver {
        model: &p,
        tools: &host,
        pipeline: &pipe,
        spill: None,
        hooks: &p,
        clock: &p,
        supervisor: None,
        max_steps_per_turn: 1,
    };
    let mut session = if matches!(
        phase,
        "crash" | "conflict" | "lost_reply" | "race" | "spoof"
    ) {
        SessionLog::new("s")
    } else {
        SessionLog::from_events("s", p.store.load_events("s").await.unwrap(), 0).unwrap()
    };
    let turn = if session.next_seq() == 0 { 1 } else { 2 };
    agistack_core::enqueue_session_input(
        &mut session,
        agistack_core::InboxTarget::NextTurn,
        agistack_core::QueuedInput {
            message_id: phase.into(),
            content: vec![agistack_core::ContentBlock::Text {
                text: "write".into(),
            }],
            source: agistack_core::MessageSource::User,
        },
        1,
    )
    .unwrap();
    let header = EpochHeader {
        provider: "p".into(),
        model: "m".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: host.list_tools(),
    };
    let step = ToolStep::from_definitions(vec![ToolDefinition::name_only("write")], &[]);
    let r = driver
        .run_turn(&mut session, turn, &header, &step, CostBudget::default())
        .await;
    if phase == "conflict" {
        assert!(matches!(r, Err(CoreError::Storage(_))))
    } else {
        r.unwrap();
    }
    effects.dispose().await;
    session
}
#[tokio::test]
async fn crash_around_rename() {
    const KEY: &str = "AGISTACK_TEST_CRASH_ROOT";
    if let Some(root) = std::env::var_os(KEY) {
        run(root.into(), "crash").await;
        panic!("missing write")
    }
    let root = tempfile::tempdir().unwrap();
    run(root.path().into(), "conflict").await;
    assert!(!root.path().join("x").exists());
    for phase in ["verified", "changed", "replaced", "revoked", "remote"] {
        let root = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "file_commit_recovery::crash_around_rename"])
            .env(KEY, root.path())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(73));
        let x = root.path().join("x");
        assert_eq!(fs::read(&x).unwrap(), b"saved");
        if phase == "replaced" {
            let other = root.path().join("other");
            fs::write(&other, b"saved").unwrap();
            fs::rename(other, x).unwrap();
        }
        let session = run(root.path().into(), phase).await;
        let results = session
            .iter_events()
            .filter_map(|event| match &event.payload {
                Event::ToolResult { is_error, .. } => Some(*is_error),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(results, vec![phase != "verified", true], "{phase}");
    }
}

#[tokio::test]
async fn lost_provider_response_after_commit() {
    let root = tempfile::tempdir().unwrap();
    let session = run(root.path().into(), "lost_reply").await;
    assert_eq!(fs::read(root.path().join("x")).unwrap(), b"saved");
    assert!(session.iter_events().any(|e| matches!(
        e.payload,
        Event::ToolResult {
            is_error: false,
            ..
        }
    )));
}

#[tokio::test]
async fn concurrent_writer_during_receipt_is_not_overwritten() {
    let root = tempfile::tempdir().unwrap();
    let session = run(root.path().into(), "race").await;
    assert_eq!(fs::read(root.path().join("x")).unwrap(), b"external");
    assert!(session
        .iter_events()
        .any(|e| matches!(e.payload, Event::ToolResult { is_error: true, .. })));
}

#[tokio::test]
async fn untrusted_result_and_matching_bytes_do_not_clear_replay_guard() {
    let root = tempfile::tempdir().unwrap();
    run(root.path().into(), "spoof").await;
    let session = run(root.path().into(), "different-id").await;
    let errors = session
        .iter_events()
        .filter_map(|e| match &e.payload {
            Event::ToolResult { error: Some(e), .. } => Some(e),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(errors.len(), 2);
    assert!(errors[0].outcome_unknown());
    assert_eq!(errors[1].code, "TOOL_OUTCOME_UNKNOWN");
}
