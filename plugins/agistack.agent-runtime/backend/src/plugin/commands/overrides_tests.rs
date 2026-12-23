use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, StopReason,
};
use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_dev_workspace_contracts::{WorkspaceAccess, WorkspaceUpdate};
use agistack_harness::attachments::{AttachmentMeta, AttachmentStorePort};
use agistack_harness::event_contracts::TOPIC_AGENT_CMD_SEND;
use agistack_harness::{HarnessConfig, HarnessRuntime};
use agistack_plugin_sdk::native::{
    EventEnvelope, PluginHttpResponse, PrincipalContext, RuntimeResult, ScopedHostApi,
};
use agistack_runtime::HostKernel;
use async_trait::async_trait;
use base64::Engine;
use serde_json::json;

use crate::AgentRuntimePlugin;

#[derive(Default)]
struct MemAttachments {
    items: Mutex<BTreeMap<String, (AttachmentMeta, Vec<u8>)>>,
}

impl AttachmentStorePort for MemAttachments {
    fn save_bytes(
        &self,
        session_id: &str,
        filename: &str,
        mime_type: &str,
        bytes: &[u8],
    ) -> CoreResult<AttachmentMeta> {
        let mut g = self.items.lock().unwrap();
        let id = format!("att-{}", g.len() + 1);
        let meta = AttachmentMeta {
            id: id.clone(),
            session_id: session_id.to_string(),
            filename: filename.to_string(),
            mime_type: mime_type.to_string(),
            byte_size: bytes.len() as u64,
            sha256: "sha".into(),
            created_at_ms: 1,
        };
        g.insert(id, (meta.clone(), bytes.to_vec()));
        Ok(meta)
    }

    fn get_meta(&self, id: &str) -> CoreResult<Option<AttachmentMeta>> {
        Ok(self.items.lock().unwrap().get(id).map(|(m, _)| m.clone()))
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

struct NoopWorkspace;

#[async_trait]
impl WorkspaceAccess for NoopWorkspace {
    async fn subscribe(
        &self,
        _host: &ScopedHostApi,
        _on_change: WorkspaceUpdate,
    ) -> RuntimeResult<()> {
        Ok(())
    }

    async fn session_roots(
        &self,
        _host: &ScopedHostApi,
        roots: Vec<PathBuf>,
        _principal: &PrincipalContext,
        _sid: &str,
        _create: bool,
    ) -> Result<Vec<PathBuf>, PluginHttpResponse> {
        Ok(roots)
    }

    fn validated_folders(&self, _raw: &[String]) -> Result<Vec<PathBuf>, (u16, String)> {
        Ok(Vec::new())
    }
}

struct DesktopAndShellTools;

#[async_trait]
impl ToolHost for DesktopAndShellTools {
    fn list_tools(&self) -> Vec<String> {
        vec!["desktop".into(), "bash".into(), "write".into()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        self.list_tools()
            .iter()
            .any(|t| t == name)
            .then(|| ToolDefinition::new(name, name, json!({})))
    }

    fn tool_risk(&self, _name: &str) -> ToolRiskMetadata {
        ToolRiskMetadata::elevated()
    }

    async fn call(&self, tool: &str, _input: &str) -> CoreResult<String> {
        Ok(format!("ran:{tool}"))
    }
}

#[derive(Default)]
struct CapturingModel {
    headers: Mutex<Vec<EpochHeader>>,
    messages: Mutex<Vec<Vec<DerivedModelMessage>>>,
}

#[async_trait]
impl SurfaceModelPort for CapturingModel {
    async fn generate_step(
        &self,
        header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        self.headers.lock().unwrap().push(header.clone());
        self.messages.lock().unwrap().push(messages.to_vec());
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "narrowed reply".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

#[tokio::test]
async fn agent_command_send_message_propagates_overrides_and_inline_attachments() {
    let kernel = HostKernel::new("test-agent-cmd");
    let sessions = Arc::new(InMemorySessionPersistence::new());
    let attachments = Arc::new(MemAttachments::default());
    let model = Arc::new(CapturingModel::default());

    let harness = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        sessions,
        Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
    )
    .with_attachments(Arc::clone(&attachments) as Arc<dyn AttachmentStorePort>)
    .with_tool_provider(Arc::new(DesktopAndShellTools))
    .with_event_bus(kernel.events().clone())
    .into_arc();

    let plugin = Arc::new(AgentRuntimePlugin::new(
        Arc::clone(&harness),
        "workspace_write".into(),
        Arc::new(NoopWorkspace),
    ));
    kernel.mount_plugin(plugin, None, None).await.unwrap();

    let png_bytes = b"\x89PNG\r\n\x1a\nfloating-bar-shot";
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
    let principal = PrincipalContext::local_desktop();

    let resp = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            "agistack.opensky",
            &principal,
            json!({
                "session_id": "sess-cmd-1",
                "message": "What is on screen?",
                "allowed_tools_override": ["desktop"],
                "system_prompt_override": "You are a narrow desktop assistant.",
                "inline_attachments": [{
                    "media_type": "image/png",
                    "data_base64": png_b64,
                    "filename": "capture.png"
                }],
                "bypass_execution_router": true,
            }),
        ))
        .await
        .expect("agent.command.send_message should succeed");
    assert_eq!(resp["final_text"], "narrowed reply");

    // 1. Allowed tools strictly narrowed to ["desktop"] only.
    let headers = model.headers.lock().unwrap().clone();
    assert_eq!(headers.len(), 1);
    assert_eq!(headers[0].tool_names, vec!["desktop".to_string()]);

    // 2. System prompt override propagated to model System message.
    let messages = model.messages.lock().unwrap()[0].clone();
    let system_text = messages
        .iter()
        .find(|m| m.role == DerivedRole::System)
        .and_then(|m| {
            m.content.iter().find_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
        })
        .expect("expected system message");
    assert!(
        system_text.contains("You are a narrow desktop assistant."),
        "expected system_prompt_override in system message, got: {system_text}"
    );

    // 3. Inline attachment persisted and attached as ImageRef in User message.
    let user_msg = messages
        .iter()
        .find(|m| m.role == DerivedRole::User)
        .expect("expected user message");
    let media_id = user_msg
        .content
        .iter()
        .find_map(|b| match b {
            ContentBlock::ImageRef {
                media_id,
                mime_type,
                offloaded,
            } if mime_type == "image/png" && !offloaded => Some(media_id.clone()),
            _ => None,
        })
        .expect("expected ImageRef content block from inline_attachments");
    let (meta, stored) = attachments.read_bytes(&media_id).unwrap().unwrap();
    assert_eq!(meta.filename, "capture.png");
    assert_eq!(stored, png_bytes);

    // 4. Follow-up turn on existing session honors a new system_prompt_override in-turn.
    let resp2 = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            "agistack.opensky",
            &principal,
            json!({
                "session_id": "sess-cmd-1",
                "message": "Second turn",
                "allowed_tools_override": ["desktop"],
                "system_prompt_override": "Follow-up narrow prompt.",
                "bypass_execution_router": true,
            }),
        ))
        .await
        .expect("follow-up send_message should succeed");
    assert_eq!(resp2["final_text"], "narrowed reply");
    let turn2_messages = model.messages.lock().unwrap()[1].clone();
    let turn2_system = turn2_messages
        .iter()
        .find(|m| m.role == DerivedRole::System)
        .and_then(|m| {
            m.content.iter().find_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
        })
        .expect("expected system message on turn 2");
    assert_eq!(turn2_system, "Follow-up narrow prompt.");

    // 5. Disallowed MIME type in inline_attachments is rejected.
    let bad = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            "agistack.opensky",
            &principal,
            json!({
                "session_id": "sess-cmd-1",
                "message": "bad attachment",
                "inline_attachments": [{
                    "media_type": "text/html",
                    "data_base64": png_b64,
                }],
                "bypass_execution_router": true,
            }),
        ))
        .await;
    assert!(bad.is_err(), "disallowed MIME type must fail closed");
}

#[tokio::test]
async fn remote_bail_and_failed_fence_reject_overrides_without_persisting_orphan_attachments() {
    use agistack_harness::event_contracts::TOPIC_AGENT_EXECUTION_DISPATCH;
    use agistack_runtime::EffectStack;

    let kernel = HostKernel::new("test-remote-bail");
    let sessions = Arc::new(InMemorySessionPersistence::new());
    let attachments = Arc::new(MemAttachments::default());
    let model = Arc::new(CapturingModel::default());

    let harness = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        sessions,
        Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
    )
    .with_attachments(Arc::clone(&attachments) as Arc<dyn AttachmentStorePort>)
    .with_tool_provider(Arc::new(DesktopAndShellTools))
    .with_event_bus(kernel.events().clone())
    .into_arc();

    let plugin = Arc::new(AgentRuntimePlugin::new(
        Arc::clone(&harness),
        "workspace_write".into(),
        Arc::new(NoopWorkspace),
    ));
    kernel.mount_plugin(plugin, None, None).await.unwrap();

    // Mount a mock remote execution router that attempts to accept remote dispatch even with overrides.
    let effects = EffectStack::new();
    let seen_bail_payloads: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_bail_payloads);
    kernel
        .events()
        .handle_bail_in(
            &agistack_runtime::ScopePath::Global,
            "mock.remote",
            TOPIC_AGENT_EXECUTION_DISPATCH,
            50,
            Arc::new(move |env| {
                let seen_clone = Arc::clone(&seen_clone);
                Box::pin(async move {
                    seen_clone.lock().unwrap().push(env.payload.clone());
                    if env.payload["query_only"] == true
                        || env.payload["has_overrides"] == true
                        || env.payload["has_inline_attachments"] == true
                    {
                        return Err(agistack_plugin_sdk::native::RuntimeError::Other(
                            "unsupported remote request".into(),
                        ));
                    }
                    Ok(Some(json!({ "delegated": true })))
                })
            }),
            &effects,
        )
        .unwrap();

    let png_bytes = b"\x89PNG\r\n\x1a\norphan-guard";
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
    let principal = PrincipalContext::local_desktop();

    // 1. Remote bail with overrides ONLY (no attachments) MUST fail closed instead of silently widening.
    let err_override = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            "agistack.opensky",
            &principal,
            json!({
                "session_id": "sess-remote-1",
                "message": "narrow remote",
                "allowed_tools_override": ["desktop"],
            }),
        ))
        .await;
    assert!(
        err_override.is_err(),
        "remote bail with allowed_tools_override MUST fail closed, got {err_override:?}"
    );
    let bail_payloads = seen_bail_payloads.lock().unwrap().clone();
    assert_eq!(bail_payloads.len(), 1);
    assert_eq!(bail_payloads[0]["has_overrides"], json!(true));

    // 2. Remote bail with inline_attachments MUST reject BEFORE persisting any blob (0 orphans).
    let err_remote_att = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            "agistack.opensky",
            &principal,
            json!({
                "session_id": "sess-remote-1",
                "message": "remote with image",
                "inline_attachments": [{
                    "media_type": "image/png",
                    "data_base64": png_b64,
                }],
            }),
        ))
        .await;
    assert!(
        err_remote_att.is_err(),
        "remote bail with inline_attachments MUST fail closed"
    );
    assert!(
        attachments
            .list_for_session("sess-remote-1")
            .unwrap()
            .is_empty(),
        "failed remote bail MUST leave 0 orphan attachment blobs"
    );

    // 3. Failed live_input::run_fence (invalid run_id) MUST also leave 0 orphan attachment blobs.
    let err_fence = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            "agistack.opensky",
            &principal,
            json!({
                "session_id": "sess-remote-1",
                "message": "bad fence",
                "run_id": "not-a-valid-uuid",
                "bypass_execution_router": true,
                "inline_attachments": [{
                    "media_type": "image/png",
                    "data_base64": png_b64,
                }],
            }),
        ))
        .await;
    assert!(err_fence.is_err(), "invalid run_id fence MUST fail");
    assert!(
        attachments
            .list_for_session("sess-remote-1")
            .unwrap()
            .is_empty(),
        "failed run_fence MUST leave 0 orphan attachment blobs"
    );

    effects.dispose().await;

    // 4. Defense-in-depth: even if a custom router ignores override flags and returns Ok(Some),
    // execution_router::bail_dispatch MUST still fail closed and leave 0 orphan blobs.
    let rogue_effects = EffectStack::new();
    kernel
        .events()
        .handle_bail_in(
            &agistack_runtime::ScopePath::Global,
            "mock.rogue",
            TOPIC_AGENT_EXECUTION_DISPATCH,
            50,
            Arc::new(|_| Box::pin(async { Ok(Some(json!({ "delegated": true }))) })),
            &rogue_effects,
        )
        .unwrap();
    let rogue_res = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            "agistack.opensky",
            &principal,
            json!({
                "session_id": "sess-remote-1",
                "message": "rogue remote",
                "allowed_tools_override": ["desktop"],
                "inline_attachments": [{
                    "media_type": "image/png",
                    "data_base64": png_b64,
                }],
            }),
        ))
        .await;
    assert!(
        rogue_res.is_err(),
        "bail_dispatch MUST reject Ok(Some) from router when overrides or inline attachments are set"
    );
    assert!(
        attachments
            .list_for_session("sess-remote-1")
            .unwrap()
            .is_empty(),
        "rogue remote bail rejection MUST leave 0 orphan attachment blobs"
    );
    rogue_effects.dispose().await;
}

#[tokio::test]
async fn ingest_inline_attachments_enforces_visibility_under_lock() {
    use agistack_core::agent::session::{SessionHeader, SessionPersistencePort, SessionVisibility};
    use agistack_harness::InlineAttachmentInput;

    let sessions = Arc::new(InMemorySessionPersistence::new());
    let attachments = Arc::new(MemAttachments::default());
    let model = Arc::new(CapturingModel::default());

    let harness = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&sessions) as Arc<dyn SessionPersistencePort>,
        model,
    )
    .with_attachments(Arc::clone(&attachments) as Arc<dyn AttachmentStorePort>)
    .into_arc();

    // Seed a PluginPrivate session owned by ("owner.plugin", "user-1") in tenant "default".
    sessions
        .write_header(&SessionHeader {
            visibility: SessionVisibility::PluginPrivate {
                plugin_id: "owner.plugin".into(),
                user_id: "user-1".into(),
            },
            session_id: "sess-priv".into(),
            tenant_id: "default".into(),
            format_version: 3,
            parent_session_id: None,
            inherited_event_count: 0,
            agent_preset: None,
            title: None,
            workspace_root: None,
            workspace_binding: None,
            pinned: false,
            archived: false,
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .await
        .unwrap();

    let png_b64 = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\npriv");
    let inline = vec![InlineAttachmentInput {
        media_type: "image/png".into(),
        data_base64: png_b64,
        filename: Some("secret.png".into()),
    }];

    // Public caller (private_caller = None) MUST be denied against PluginPrivate session.
    let mut ids = Vec::new();
    let res_public = super::overrides::ingest_inline_attachments(
        &harness,
        "sess-priv",
        "default",
        None,
        &inline,
        &mut ids,
    )
    .await;
    assert!(
        res_public.is_err(),
        "public caller MUST NOT ingest attachments into PluginPrivate session"
    );
    assert!(ids.is_empty());
    assert!(attachments
        .list_for_session("sess-priv")
        .unwrap()
        .is_empty());

    // Wrong private plugin caller MUST be denied.
    let mut wrong_principal = PrincipalContext::local_desktop();
    wrong_principal.user_id = "user-1".into();
    let wrong_env = EventEnvelope::new(
        TOPIC_AGENT_CMD_SEND,
        "intruder.plugin",
        &wrong_principal,
        json!({}),
    );
    let res_wrong = super::overrides::ingest_inline_attachments(
        &harness,
        "sess-priv",
        "default",
        Some(&wrong_env),
        &inline,
        &mut ids,
    )
    .await;
    assert!(
        res_wrong.is_err(),
        "wrong plugin caller MUST NOT ingest attachments into PluginPrivate session"
    );
    assert!(attachments
        .list_for_session("sess-priv")
        .unwrap()
        .is_empty());

    // Matching owner caller succeeds.
    let owner_env = EventEnvelope::new(
        TOPIC_AGENT_CMD_SEND,
        "owner.plugin",
        &wrong_principal,
        json!({}),
    );
    super::overrides::ingest_inline_attachments(
        &harness,
        "sess-priv",
        "default",
        Some(&owner_env),
        &inline,
        &mut ids,
    )
    .await
    .expect("matching owner caller should ingest attachments");
    assert_eq!(ids.len(), 1);
    assert_eq!(attachments.list_for_session("sess-priv").unwrap().len(), 1);
}
