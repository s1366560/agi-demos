//! Run with the wasm32 target installed. The service adapter injects only a
//! loopback endpoint and a one-second timeout into the normal provider stack.
use super::*;
use agistack_core::agent::{
    loop_driver::ModelStepRequest,
    session::{CompactStreamFrame, EpochHeader},
};
use agistack_llm::{build_surface_model, LlmProviderConfig};
use agistack_llm_router::llm_secrets::ProviderKeys;
use agistack_ptc_wasm::WasmModuleHost;
use agistack_runtime::{
    PluginFactory, PluginManifestV2, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use std::{process::Command, time::Duration};
use tokio::{net::TcpStream, sync::Notify, time::timeout};

fn compile_guest() -> WasmModuleHost {
    let target = tempfile::tempdir().unwrap();
    let status = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "build",
            "-j2",
            "--locked",
            "--offline",
            "--no-default-features",
            "-p",
            "agistack-llm-router",
            "--target",
            "wasm32-unknown-unknown",
            "--target-dir",
        ])
        .arg(target.path())
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .status()
        .unwrap();
    assert!(status.success());
    let bytes = std::fs::read(
        target
            .path()
            .join("wasm32-unknown-unknown/debug/agistack_llm_router.wasm"),
    )
    .unwrap();
    WasmModuleHost::compile(&bytes, agistack_llm_router::manifest()).unwrap()
}

#[derive(Clone)]
struct ShortDeadline(String);

impl PluginFactory for ShortDeadline {
    fn manifest(&self) -> PluginManifestV2 {
        agistack_llm_router::manifest()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(self.clone())
    }
}

#[async_trait::async_trait]
impl ZeroPrivilegePlugin for ShortDeadline {
    fn manifest(&self) -> PluginManifestV2 {
        agistack_llm_router::manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        assert!(host.has_stream_policy());
        let mut config = LlmProviderConfig::openai("", "chat").with_allow_loopback(true);
        config.base_url = self.0.clone();
        config.stream_idle_timeout_secs = 1;
        let model = build_surface_model(host.bind_policy(config)).unwrap();
        host.model_bind(
            "openai",
            "chat",
            true,
            None,
            Arc::new(BoundModelHandle(model)),
        )
    }
}

async fn send(listener: &TcpListener, payload: &str) -> TcpStream {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut buffer = [0; 4096];
    let mut received = Vec::new();
    while !received.windows(4).any(|s| s == b"\r\n\r\n") {
        let n = stream.read(&mut buffer).await.unwrap();
        assert!(n > 0 && received.len() < 16384);
        received.extend_from_slice(&buffer[..n]);
    }
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{payload}"
    );
    stream.write_all(response.as_bytes()).await.unwrap();
    stream
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "builds the llm-router Wasm guest for a loopback SSE test"]
async fn guest_idle_timeout_does_not_stall_a_second_call_or_fall_back() {
    let guest = compile_guest();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let kernel = HostKernel::new("desktop");
    kernel
        .register_guest_adapter(agistack_llm_router::manifest(), move || {
            Arc::new(ShortDeadline(url))
        })
        .unwrap();
    kernel
        .mount_plugin(Arc::new(guest), None, None)
        .await
        .unwrap();
    let (_, handle) = kernel.active_model_handle::<BoundModelHandle>().unwrap();
    let header = EpochHeader {
        model: "chat".into(),
        provider: "openai".into(),
        max_tokens: None,
        reasoning_effort: None,
        tool_names: vec![],
    };
    let request = ModelStepRequest {
        header: &header,
        messages: &[],
        tools: &[],
        cache_hints: vec![],
        turn: 1,
        step: 1,
    };
    let seen = Notify::new();
    let progress = |frame| {
        if let CompactStreamFrame::TextDelta { text } = frame {
            assert_eq!(text, "partial");
            seen.notify_one();
        }
    };
    let server = tokio::spawn(async move {
        let _stalled = send(
            &listener,
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        )
        .await;
        drop(send(&listener, "data: {\"choices\":[{\"delta\":{\"content\":\"complete\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n").await);
        std::future::pending::<()>().await;
    });
    let mut first = Box::pin(handle.0.stream_step(&request, &progress, None));
    let second = async {
        seen.notified().await;
        let next = handle.0.generate_step(&header, &[]).await.unwrap();
        assert!(
            matches!(&next.stream[..], [CompactStreamFrame::TextDelta{text}] if text == "complete")
        );
    };
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            early = first.as_mut() => panic!("other request stalled until {early:?}"),
            () = second => {}
        }
        let error = first.await.unwrap_err();
        assert!(error.to_string().contains("STREAM_IDLE_TIMEOUT"), "{error}");
        kernel.unload_plugin(LLM_PLUGIN_ID, false).await.unwrap();
        let revoked = handle.0.generate_step(&header, &[]).await.unwrap_err();
        assert!(
            revoked.to_string().contains("MODEL_POLICY_UNAVAILABLE"),
            "{revoked}"
        );
    })
    .await
    .expect("model calls did not terminate");
    server.abort();
}
