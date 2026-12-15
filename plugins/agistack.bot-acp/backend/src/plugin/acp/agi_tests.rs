//! Exercise the real ACP server and its inline approval broker in a duplex sandbox.
use super::*;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, StopReason, ToolCallSpec,
};
use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_harness::{guards::PermissionPreset, HarnessConfig, HarnessRuntime};
use agistack_runtime::{
    sandbox_duplex::SandboxSession, HostKernel, SandboxExecRequest, SandboxExecResult,
    ScopedSandboxPort,
};
use agistack_runtime::{sandbox_duplex::SnapshotFile, EventEnvelope};
use async_trait::async_trait;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};

#[derive(Default)]
struct Peer {
    fixture: Option<&'static str>,
    decisions: Arc<AtomicUsize>,
    calls: AtomicUsize,
}

impl agistack_runtime::ScopedIdentityPort for Peer {
    fn principal_for(&self, _: &str, _: &str) -> Option<PrincipalContext> {
        Some(PrincipalContext::local_desktop())
    }
}

#[async_trait]
impl ToolHost for Peer {
    fn list_tools(&self) -> Vec<String> {
        vec!["publish".into()]
    }
    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == "publish").then(|| ToolDefinition::new(name, "Publish", json!({})))
    }
    fn tool_risk(&self, _: &str) -> ToolRiskMetadata {
        ToolRiskMetadata::elevated()
    }
    async fn call(&self, _: &str, _: &str) -> CoreResult<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok("done".into())
    }
}

#[async_trait]
impl SurfaceModelPort for Peer {
    async fn generate_step(
        &self,
        _: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let done = messages
            .iter()
            .any(|m| m.call_id.as_deref() == Some("call") && !m.is_error);
        Ok(ModelStepOutput {
            content: if done {
                vec![ContentBlock::Text {
                    text: "Published".into(),
                }]
            } else {
                vec![]
            },
            tool_calls: if done {
                vec![]
            } else {
                vec![ToolCallSpec {
                    call_id: "call".into(),
                    name: "publish".into(),
                    raw_arguments: "{}".into(),
                }]
            },
            stream: vec![],
            usage: None,
            resolved_route: None,
            stop_reason: Some(if done {
                StopReason::EndTurn
            } else {
                StopReason::ToolUse
            }),
        })
    }
}

struct Session(DuplexStream, tokio::task::AbortHandle, Arc<AtomicUsize>);

#[async_trait]
impl SandboxSession for Session {
    fn cwd(&self) -> &str {
        "/tmp"
    }
    fn interrupt(&self) -> Arc<dyn Fn() + Send + Sync> {
        let server = self.1.clone();
        Arc::new(move || server.abort())
    }
    async fn send(&mut self, bytes: &[u8]) -> RuntimeResult<()> {
        if serde_json::from_slice::<Value>(bytes).unwrap()["method"] == "session/resolve_approval" {
            self.2.fetch_add(1, Ordering::SeqCst);
        }
        self.0.write_all(bytes).await.unwrap();
        Ok(())
    }
    async fn receive(&mut self) -> RuntimeResult<Option<Vec<u8>>> {
        let mut buf = vec![0; 8192];
        let n = self.0.read(&mut buf).await.unwrap();
        buf.truncate(n);
        Ok((n > 0).then_some(buf))
    }
    async fn close(&mut self, _: bool) -> RuntimeResult<Vec<SnapshotFile>> {
        self.1.abort();
        Ok(vec![])
    }
}

struct Sandbox(Arc<Peer>);
#[async_trait]
impl ScopedSandboxPort for Sandbox {
    async fn endpoints(
        &self,
        _: &ScopedHostApi,
        _: &PrincipalContext,
    ) -> RuntimeResult<Vec<SandboxEndpoint>> {
        Ok(vec![SandboxEndpoint {
            name: "agi".into(),
            transport: "local_stdio".into(),
            workspace: WorkspaceAccess::None,
            allow_network: false,
            binding: "agi".into(),
            available: true,
            timeout_ms: 15000,
        }])
    }
    async fn open(
        &self,
        _: &ScopedHostApi,
        _: &PrincipalContext,
        _: SandboxOpen,
    ) -> RuntimeResult<Box<dyn SandboxSession>> {
        let (client, server) = tokio::io::duplex(65536);
        if let Some(kind) = self.0.fixture {
            let server = tokio::spawn(suspended(server, kind));
            return Ok(Box::new(Session(
                client,
                server.abort_handle(),
                self.0.decisions.clone(),
            )));
        }
        let (r, w) = tokio::io::split(server);
        let sqlite = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
        let harness = HarnessRuntime::new(
            HarnessConfig {
                default_permission_preset: PermissionPreset::WorkspaceWrite,
                ..Default::default()
            },
            Arc::new(sqlite.sessions()),
            self.0.clone(),
        )
        .with_tool_provider(self.0.clone())
        .into_arc();
        let server = tokio::spawn(async move {
            agistack_harness::acp::run_acp_io(&harness, BufReader::new(r), w)
                .await
                .unwrap();
        });
        Ok(Box::new(Session(
            client,
            server.abort_handle(),
            self.0.decisions.clone(),
        )))
    }
    async fn exec(
        &self,
        _: &PrincipalContext,
        _: &str,
        _: SandboxExecRequest,
    ) -> RuntimeResult<SandboxExecResult> {
        unreachable!()
    }
}

// Earlier peers returned awaiting_human before the decision. Include an
// identical update on both sides of the decision to exercise deduplication.
async fn suspended(server: DuplexStream, kind: &str) {
    let (r, mut w) = tokio::io::split(server);
    let mut lines = BufReader::new(r).lines();
    for (id, result) in [
        (
            1,
            json!({"protocolVersion":1,"agentInfo":{"name":"agistack-host"}}),
        ),
        (2, json!({"sessionId":"test"})),
    ] {
        lines.next_line().await.unwrap().unwrap();
        w.write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":id,"result":result})).as_bytes())
            .await
            .unwrap();
    }
    lines.next_line().await.unwrap().unwrap();
    let mut note = json!({"sessionUpdate":"approval_required","callId":"q"});
    if !kind.is_empty() {
        note["kind"] = json!(kind);
        note["toolName"] = json!("ask_user");
        note["reason"] = json!("Which team?");
    }
    let update = json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"test","update":note}});
    let paused = json!({"jsonrpc":"2.0","id":3,"result":{"stopReason":"awaiting_human"}});
    w.write_all(format!("{update}\n{paused}\n{update}\n").as_bytes())
        .await
        .unwrap();
    let Some(reply) = lines.next_line().await.unwrap() else {
        return;
    };
    let frame: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(frame["params"]["decision"], "answer");
    assert_eq!(frame["params"]["text"], "blue");
    let final_frame = json!({"jsonrpc":"2.0","id":frame["id"],"result":{"turn":1,"stopReason":"completed","text":"Answered"}});
    w.write_all(format!("{update}\n{final_frame}\n").as_bytes())
        .await
        .unwrap();
}

async fn exercise(fixture: Option<&'static str>) {
    let k = HostKernel::new("desktop");
    let peer = Arc::new(Peer {
        fixture,
        ..Default::default()
    });
    k.attach_identity_port(peer.clone());
    k.attach_journal_port(Arc::new(
        agistack_storage_sqlite::SqliteStore::open_in_memory()
            .unwrap()
            .journal(),
    ));
    k.attach_sandbox_port(Arc::new(Sandbox(peer.clone())));
    k.mount_plugin(Arc::new(AcpBridge), None, None)
        .await
        .unwrap();
    let request = |action: &str| {
        EventEnvelope::new(
            TOPIC,
            "agistack.bot",
            &PrincipalContext::local_desktop(),
            json!({"action":action,"target":"acp:agi","task_id":"one","message":"publish"}),
        )
    };
    k.events().request(request("start")).await.unwrap();
    let poll = || async {
        for _ in 0..300 {
            let r = k.events().request(request("poll")).await.unwrap();
            if r["status"] != "running" {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("prompt stalled")
    };
    let card = poll().await;
    if matches!(fixture, Some("" | "future")) {
        assert_eq!(card["status"], "unknown", "{card}");
        assert_eq!(peer.decisions.load(Ordering::SeqCst), 0);
        k.dispose().await;
        return;
    }
    let live = fixture.is_none();
    assert_eq!(
        card["approval_kind"],
        if live { "peer" } else { "question" },
        "{card}"
    );
    assert_eq!(peer.calls.load(Ordering::SeqCst), 0);
    let mut reply = request("approve");
    reply.payload["approval_id"] = card["approval_id"].clone();
    reply.payload["approved"] = json!(true);
    if !live {
        reply.payload["answer"] = json!("blue");
    }
    k.events().request(reply).await.unwrap();
    let result = poll().await;
    assert_eq!(
        result["text"],
        if live { "Published" } else { "Answered" },
        "{result}"
    );
    assert_eq!(peer.decisions.load(Ordering::SeqCst), 1);
    assert_eq!(peer.calls.load(Ordering::SeqCst), usize::from(live));
    k.dispose().await;
}

#[tokio::test]
async fn live_approval_resumes_the_original_prompt_exactly_once() {
    exercise(None).await;
}

#[tokio::test]
async fn suspended_question_resumes_once_and_unknown_types_are_not_actionable() {
    for kind in ["ask_user", "", "future"] {
        exercise(Some(kind)).await;
    }
}
