use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, SessionEventPayload, StopReason,
};
use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use base64::Engine;
use serde_json::json;

use super::*;
use crate::attachments::AttachmentMeta;
use crate::preset::{AgentPreset, PresetCatalog};
use crate::runtime::{HarnessConfig, HarnessRuntime};

struct MultiToolHost;

#[async_trait]
impl ToolHost for MultiToolHost {
    fn list_tools(&self) -> Vec<String> {
        vec![
            "desktop".into(),
            "bash".into(),
            "write".into(),
            "edit".into(),
            "read".into(),
            "grep".into(),
            "run_code".into(),
            "spawn_subagent".into(),
        ]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        self.list_tools()
            .iter()
            .any(|t| t == name)
            .then(|| ToolDefinition::new(name, format!("tool {name}"), json!({})))
    }

    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        match name {
            "read" | "grep" => ToolRiskMetadata::read_only(),
            "write" | "edit" => ToolRiskMetadata::workspace_write(),
            _ => ToolRiskMetadata::elevated(),
        }
    }

    async fn call(&self, tool: &str, _input_json: &str) -> CoreResult<String> {
        Ok(format!("ok:{tool}"))
    }
}

struct RecordingModel {
    seen_headers: Mutex<Vec<EpochHeader>>,
    seen_messages: Mutex<Vec<Vec<DerivedModelMessage>>>,
}

impl RecordingModel {
    fn new() -> Self {
        Self {
            seen_headers: Mutex::new(Vec::new()),
            seen_messages: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl SurfaceModelPort for RecordingModel {
    async fn generate_step(
        &self,
        header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        self.seen_headers.lock().unwrap().push(header.clone());
        self.seen_messages.lock().unwrap().push(messages.to_vec());
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "done".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

struct InMemoryAttachmentStore {
    items: Mutex<BTreeMap<String, (AttachmentMeta, Vec<u8>)>>,
}

impl InMemoryAttachmentStore {
    fn new() -> Self {
        Self {
            items: Mutex::new(BTreeMap::new()),
        }
    }

    fn count(&self) -> usize {
        self.items.lock().unwrap().len()
    }
}

impl AttachmentStorePort for InMemoryAttachmentStore {
    fn save_bytes(
        &self,
        session_id: &str,
        filename: &str,
        mime_type: &str,
        bytes: &[u8],
    ) -> CoreResult<AttachmentMeta> {
        let mut guard = self.items.lock().unwrap();
        let id = format!("att-{}", guard.len() + 1);
        let meta = AttachmentMeta {
            id: id.clone(),
            session_id: session_id.to_string(),
            filename: filename.to_string(),
            mime_type: mime_type.to_string(),
            byte_size: bytes.len() as u64,
            sha256: "test-sha".into(),
            created_at_ms: 1,
        };
        guard.insert(id, (meta.clone(), bytes.to_vec()));
        Ok(meta)
    }

    fn get_meta(&self, id: &str) -> CoreResult<Option<AttachmentMeta>> {
        Ok(self
            .items
            .lock()
            .unwrap()
            .get(id)
            .map(|(meta, _)| meta.clone()))
    }

    fn read_bytes(&self, id: &str) -> CoreResult<Option<(AttachmentMeta, Vec<u8>)>> {
        Ok(self.items.lock().unwrap().get(id).cloned())
    }

    fn list_for_session(&self, session_id: &str) -> CoreResult<Vec<AttachmentMeta>> {
        Ok(self
            .items
            .lock()
            .unwrap()
            .values()
            .filter(|(m, _)| m.session_id == session_id)
            .map(|(m, _)| m.clone())
            .collect())
    }

    fn exists_for_session(&self, session_id: &str, media_id: &str) -> CoreResult<bool> {
        Ok(self
            .items
            .lock()
            .unwrap()
            .get(media_id)
            .is_some_and(|(m, _)| m.session_id == session_id))
    }
}

#[tokio::test]
async fn allowed_tools_override_narrows_only_and_disables_spawn() {
    // 1. Direct unit checks for `narrow_allowed_tools`.
    let all_access = vec!["*".to_string()];
    let desktop_only = vec!["desktop".to_string()];
    let (narrowed, allow_spawn) = narrow_allowed_tools(&all_access, Some(&desktop_only));
    assert_eq!(narrowed, vec!["desktop".to_string()]);
    assert!(!allow_spawn, "override MUST disable spawn");

    let restricted = vec!["read".to_string(), "grep".to_string()];
    let bash_only = vec!["bash".to_string()];
    let (empty, allow_spawn_restricted) = narrow_allowed_tools(&restricted, Some(&bash_only));
    assert!(
        empty.is_empty(),
        "restricted preset intersected with bash MUST yield empty, got {empty:?}"
    );
    assert!(!allow_spawn_restricted);

    let (untouched, preserve_spawn) = narrow_allowed_tools(&all_access, None);
    assert_eq!(untouched, all_access);
    assert!(preserve_spawn);

    // 2. End-to-end HarnessRuntime verification under builtin:all-access (`["*"]`, `can_spawn = true`).
    let mut presets = PresetCatalog::builtin_default();
    presets.insert(AgentPreset {
        id: "restricted-read".into(),
        name: "restricted-read".into(),
        display_name: "Restricted Read".into(),
        allowed_tools: vec!["read".into(), "grep".into()],
        can_spawn: false,
        ..AgentPreset::fallback_default()
    });

    let bus = agistack_runtime::HostEventBus::new();
    let effects = agistack_runtime::EffectStack::new();
    let observed_can_spawn: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_spawn = Arc::clone(&observed_can_spawn);
    bus.intercept(
        crate::event_contracts::TOPIC_TOOLS_CATALOG,
        10,
        Arc::new(move |env, next| {
            let seen_spawn = Arc::clone(&seen_spawn);
            Box::pin(async move {
                if let Some(flag) = env.payload.get("can_spawn").and_then(|v| v.as_bool()) {
                    seen_spawn.lock().unwrap().push(flag);
                }
                next(env).await
            })
        }),
        &effects,
    );

    let model = Arc::new(RecordingModel::new());
    let persistence = Arc::new(InMemorySessionPersistence::new());
    let harness = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        persistence,
        Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
    )
    .with_presets(Arc::new(presets))
    .with_event_bus(bus)
    .with_tool_provider(Arc::new(MultiToolHost))
    .into_arc();

    harness
        .create_session_header_for_tenant("sess-all", "default", None, None, None)
        .await
        .unwrap();
    harness
        .send_operation_for_tenant_with_overrides(
            "sess-all",
            "default",
            "inspect desktop",
            SendOperationOptions {
                preset_id: Some("builtin:all-access"),
                overrides: TurnExecutionOverrides {
                    allowed_tools_override: Some(vec!["desktop".into()]),
                    system_prompt_override: None,
                    max_steps_override: None,
                },
                ..SendOperationOptions::default()
            },
        )
        .await
        .unwrap();

    let first_tools = model.seen_headers.lock().unwrap()[0].tool_names.clone();
    assert_eq!(first_tools, vec!["desktop".to_string()]);
    for forbidden in ["bash", "write", "edit", "run_code", "spawn_subagent"] {
        assert!(
            !first_tools.iter().any(|t| t == forbidden),
            "forbidden tool '{forbidden}' leaked into narrowed turn: {first_tools:?}"
        );
    }
    let spawn_flags = observed_can_spawn.lock().unwrap().clone();
    assert!(
        !spawn_flags.is_empty() && spawn_flags.iter().all(|flag| !*flag),
        "allowed_tools_override MUST force can_spawn == false during discovery, got {spawn_flags:?}"
    );

    // Verify CompositeToolHost rejects forbidden tools and permits desktop.
    let narrowed_host = crate::composite_tools::CompositeToolHost::new(
        "sess-all",
        agistack_core::agent::session::SessionLog::new("sess-all"),
        Arc::new(agistack_core::agent::tool_pipeline::ToolExecutionPipeline::default()),
    )
    .with_provider(Arc::new(MultiToolHost))
    .with_allowed_patterns(narrowed);
    assert_eq!(
        narrowed_host.call("desktop", "{}").await.unwrap(),
        "ok:desktop"
    );
    for forbidden in ["bash", "write", "edit", "run_code", "spawn_subagent"] {
        assert!(
            narrowed_host.call(forbidden, "{}").await.is_err(),
            "forbidden tool '{forbidden}' MUST be rejected by CompositeToolHost"
        );
    }

    // 3. End-to-end verification under restricted preset `["read", "grep"]` with `Some(["bash"])`:
    // MUST NOT widen (exposes 0 tools!).
    harness
        .create_session_header_for_tenant("sess-restricted", "default", None, None, None)
        .await
        .unwrap();
    harness
        .send_operation_for_tenant_with_overrides(
            "sess-restricted",
            "default",
            "try bash",
            SendOperationOptions {
                preset_id: Some("restricted-read"),
                overrides: TurnExecutionOverrides {
                    allowed_tools_override: Some(vec!["bash".into()]),
                    system_prompt_override: None,
                    max_steps_override: None,
                },
                ..SendOperationOptions::default()
            },
        )
        .await
        .unwrap();

    let second_tools = model.seen_headers.lock().unwrap()[1].tool_names.clone();
    assert!(
        second_tools.is_empty(),
        "restricted preset intersected with bash MUST expose 0 tools, got {second_tools:?}"
    );
    effects.dispose().await;
}

#[test]
fn inline_attachments_rejects_disallowed_mime_and_oversized_payload() {
    let store = InMemoryAttachmentStore::new();
    let png_bytes = b"\x89PNG\r\n\x1a\nfakepng";
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);

    // Valid image/png persists cleanly via AttachmentStorePort.
    let ids = persist_inline_attachments(
        &store,
        "sess-att",
        &[InlineAttachmentInput {
            media_type: "image/png".into(),
            data_base64: png_b64.clone(),
            filename: Some("screen.png".into()),
        }],
    )
    .expect("valid image/png should persist");
    assert_eq!(ids.len(), 1);
    let (meta, saved) = store.read_bytes(&ids[0]).unwrap().unwrap();
    assert_eq!(meta.session_id, "sess-att");
    assert_eq!(meta.mime_type, "image/png");
    assert_eq!(meta.filename, "screen.png");
    assert_eq!(saved, png_bytes);

    let before_rejects = store.count();

    // Reject text/html.
    assert!(persist_inline_attachments(
        &store,
        "sess-att",
        &[InlineAttachmentInput {
            media_type: "text/html".into(),
            data_base64: png_b64.clone(),
            filename: None,
        }],
    )
    .is_err());

    // Reject image/svg+xml.
    assert!(persist_inline_attachments(
        &store,
        "sess-att",
        &[InlineAttachmentInput {
            media_type: "image/svg+xml".into(),
            data_base64: png_b64.clone(),
            filename: None,
        }],
    )
    .is_err());

    // Reject invalid base64.
    assert!(persist_inline_attachments(
        &store,
        "sess-att",
        &[InlineAttachmentInput {
            media_type: "image/png".into(),
            data_base64: "not valid base64 !!!".into(),
            filename: None,
        }],
    )
    .is_err());

    // Reject > 4 MiB decoded payload.
    let oversized = vec![0xABu8; MAX_INLINE_ATTACHMENT_BYTES + 1];
    let oversized_b64 = base64::engine::general_purpose::STANDARD.encode(&oversized);
    assert!(persist_inline_attachments(
        &store,
        "sess-att",
        &[InlineAttachmentInput {
            media_type: "image/png".into(),
            data_base64: oversized_b64,
            filename: None,
        }],
    )
    .is_err());

    // Reject > 4 attachments.
    let five: Vec<InlineAttachmentInput> = (0..5)
        .map(|i| InlineAttachmentInput {
            media_type: "image/png".into(),
            data_base64: png_b64.clone(),
            filename: Some(format!("img-{i}.png")),
        })
        .collect();
    assert!(persist_inline_attachments(&store, "sess-att", &five).is_err());

    assert_eq!(
        store.count(),
        before_rejects,
        "rejected batches must not persist partial attachments"
    );
}

#[tokio::test]
async fn turn_1_system_prompt_override_is_ephemeral_and_reverts_on_turn_2() {
    let model = Arc::new(RecordingModel::new());
    let persistence = Arc::new(InMemorySessionPersistence::new());
    let harness = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        persistence,
        Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
    )
    .into_arc();

    harness
        .create_session_header_for_tenant("sess-ephemeral", "default", None, None, None)
        .await
        .unwrap();

    // Turn 1: ephemeral system_prompt_override applies to model input only, leaving nodes[0] canonical.
    harness
        .send_operation_for_tenant_with_overrides(
            "sess-ephemeral",
            "default",
            "turn 1",
            SendOperationOptions {
                overrides: TurnExecutionOverrides {
                    allowed_tools_override: None,
                    system_prompt_override: Some("Ephemeral Turn 1 prompt.".into()),
                    max_steps_override: None,
                },
                ..SendOperationOptions::default()
            },
        )
        .await
        .unwrap();

    // Persisted SessionLog nodes[0] MUST contain the canonical preset prompt, not the override.
    let log = harness.load_session("sess-ephemeral").await.unwrap();
    let canonical = AgentPreset::fallback_default().system_prompt;
    let first_seq = *log.surface().nodes().first().expect("nodes[0]");
    let persisted_sys = match &log.event(first_seq).unwrap().payload {
        SessionEventPayload::SystemMessage { content, .. } => content
            .iter()
            .find_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .unwrap(),
        other => panic!("expected SystemMessage at nodes[0], got {other:?}"),
    };
    assert_eq!(
        persisted_sys, canonical,
        "Turn 1 system_prompt_override MUST NOT mutate persisted nodes[0]"
    );

    // Turn 2: no system_prompt_override -> MUST revert to canonical preset system prompt.
    harness
        .send_operation_for_tenant_with_overrides(
            "sess-ephemeral",
            "default",
            "turn 2",
            SendOperationOptions::default(),
        )
        .await
        .unwrap();

    let captured = model.seen_messages.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    let sys_text = |msgs: &[DerivedModelMessage]| -> String {
        msgs.iter()
            .find(|m| m.role == DerivedRole::System)
            .and_then(|m| {
                m.content.iter().find_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.clone()),
                    _ => None,
                })
            })
            .expect("expected system message")
    };
    assert_eq!(sys_text(&captured[0]), "Ephemeral Turn 1 prompt.");
    assert_eq!(
        sys_text(&captured[1]),
        canonical,
        "Turn 2 without override MUST revert to canonical preset system prompt"
    );
}
