//! Integration tests for live CancellationToken racing across OpenAI Chat,
//! OpenAI Responses, and Anthropic streaming HTTP adapters plus AutoBroker
//! cancellation and `resolved_route` stamping.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, ResolvedModelRoute, SurfaceModelPort,
};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, StopReason, ToolCallSpec,
};
use agistack_core::ports::CoreResult;
use agistack_llm::{
    AnthropicClient, AutoBroker, LlmProviderConfig, ModelTarget, ModelTargetMeta,
    OpenAiCompatibleClient, OpenAiResponsesClient,
};
use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_stalling_server(
    send_headers_and_partial_sse: bool,
) -> (String, tokio::sync::oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        if send_headers_and_partial_sse {
            let headers = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Cache-Control: no-cache\r\n",
                "Transfer-Encoding: chunked\r\n\r\n"
            );
            let _ = sock.write_all(headers.as_bytes()).await;
            let _ = sock.flush().await;
        }
        // Hold socket open until test signals shutdown (simulating stalled LLM server).
        let _ = tokio::time::timeout(Duration::from_secs(10), &mut stop_rx).await;
    });
    (format!("http://127.0.0.1:{}", addr.port()), stop_tx)
}

fn sample_messages() -> Vec<DerivedModelMessage> {
    vec![DerivedModelMessage {
        seq: 0,
        role: DerivedRole::User,
        content: vec![ContentBlock::Text {
            text: "hello".into(),
        }],
        tool_calls: vec![],
        call_id: None,
        is_error: false,
    }]
}

async fn assert_adapter_aborts_promptly(
    adapter: &dyn SurfaceModelPort,
    provider: &str,
    model: &str,
) {
    let header = EpochHeader {
        provider: provider.into(),
        model: model.into(),
        reasoning_effort: None,
        max_tokens: Some(128),
        tool_names: vec![],
    };
    let msgs = sample_messages();
    let req = ModelStepRequest {
        header: &header,
        messages: &msgs,
        tools: &[],
        cache_hints: vec![],
        turn: 1,
        step: 1,
    };
    let cancel = LoopCancellation::new();
    let cancel_bg = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        cancel_bg.cancel();
    });

    let started = Instant::now();
    let err = adapter
        .stream_step(&req, &|_| {}, Some(&cancel))
        .await
        .unwrap_err();
    let elapsed = started.elapsed();
    assert!(
        err.is_cancelled(),
        "expected cancelled error for {provider}, got: {err}"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "cancellation took too long ({elapsed:?}) for {provider}"
    );
}

#[tokio::test]
async fn all_streaming_adapters_abort_on_stalled_headers_and_stalled_sse() {
    for send_headers in [false, true] {
        // 1. OpenAI Chat Completions
        let (base_url, _stop1) = spawn_stalling_server(send_headers).await;
        let mut cfg = LlmProviderConfig::openai("test-key", "gpt-4o");
        cfg.base_url = format!("{base_url}/v1");
        cfg.allow_loopback = true;
        cfg.stream_idle_timeout_secs = 30;
        let client = OpenAiCompatibleClient::new(cfg).unwrap();
        assert_adapter_aborts_promptly(&client, "openai", "gpt-4o").await;

        // 2. OpenAI Responses API
        let (base_url, _stop2) = spawn_stalling_server(send_headers).await;
        let mut cfg = LlmProviderConfig::openai_responses("test-key", "gpt-4o");
        cfg.base_url = format!("{base_url}/v1");
        cfg.allow_loopback = true;
        cfg.stream_idle_timeout_secs = 30;
        let client = OpenAiResponsesClient::new(cfg).unwrap();
        assert_adapter_aborts_promptly(&client, "openai_responses", "gpt-4o").await;

        // 3. Anthropic Messages API
        let (base_url, _stop3) = spawn_stalling_server(send_headers).await;
        let mut cfg = LlmProviderConfig::anthropic("test-key", "claude-sonnet-4");
        cfg.base_url = base_url;
        cfg.allow_loopback = true;
        cfg.stream_idle_timeout_secs = 30;
        let client = AnthropicClient::new(cfg).unwrap();
        assert_adapter_aborts_promptly(&client, "anthropic", "claude-sonnet-4").await;
    }
}

#[tokio::test]
async fn auto_broker_stamps_resolved_route_and_honors_router_cancellation() {
    struct TargetModel {
        calls: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl SurfaceModelPort for TargetModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "routed ok".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    struct RouterModel {
        delay_ms: u64,
        calls: Vec<ToolCallSpec>,
    }
    #[async_trait]
    impl SurfaceModelPort for RouterModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            unreachable!()
        }
        async fn stream_step(
            &self,
            _req: &ModelStepRequest<'_>,
            _on_frame: &(dyn Fn(agistack_core::CompactStreamFrame) + Send + Sync),
            cancel: Option<&LoopCancellation>,
        ) -> CoreResult<ModelStepOutput> {
            let token = tokio_util::sync::CancellationToken::new();
            let _guard = cancel.map(|c| {
                let t = token.clone();
                c.on_cancel_guard(move || t.cancel())
            });
            tokio::select! {
                _ = token.cancelled() => {
                    return Err(agistack_core::CoreError::Cancelled("ABORTED: router cancelled".into()));
                }
                _ = tokio::time::sleep(Duration::from_millis(self.delay_ms)) => {}
            }
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: self.calls.clone(),
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            })
        }
    }

    let route_call = |raw: &str| ToolCallSpec {
        call_id: "route-1".into(),
        name: "route_request".into(),
        raw_arguments: raw.into(),
    };
    let valid = route_call(r#"{"target_id":"deep","rationale":"best fit"}"#);
    let target_a_calls = Arc::new(AtomicUsize::new(0));
    let target_b_calls = Arc::new(AtomicUsize::new(0));
    let router_header = EpochHeader {
        provider: "openai".into(),
        model: "gpt-4o-mini".into(),
        reasoning_effort: None,
        max_tokens: Some(128),
        tool_names: vec![],
    };

    let broker = AutoBroker::new(
        vec![
            ModelTarget {
                meta: ModelTargetMeta {
                    id: "fast".into(),
                    provider: "openai".into(),
                    model: "gpt-4o-mini".into(),
                    description: "fast".into(),
                    supports_vision: true,
                    supports_tools: true,
                    max_context_tokens: 128_000,
                },
                port: Arc::new(TargetModel {
                    calls: Arc::clone(&target_a_calls),
                }),
            },
            ModelTarget {
                meta: ModelTargetMeta {
                    id: "deep".into(),
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    description: "deep".into(),
                    supports_vision: true,
                    supports_tools: true,
                    max_context_tokens: 200_000,
                },
                port: Arc::new(TargetModel {
                    calls: Arc::clone(&target_b_calls),
                }),
            },
        ],
        "fast",
    )
    .unwrap()
    .with_router_agent(
        Arc::new(RouterModel {
            delay_ms: 10,
            calls: vec![valid.clone()],
        }),
        router_header.clone(),
    );

    let header = EpochHeader {
        provider: "auto".into(),
        model: "auto".into(),
        reasoning_effort: None,
        max_tokens: Some(256),
        tool_names: vec![],
    };
    let msgs = sample_messages();
    let req = ModelStepRequest {
        header: &header,
        messages: &msgs,
        tools: &[],
        cache_hints: vec![],
        turn: 1,
        step: 1,
    };

    // 1. Happy path stamps real resolved_route from selected target.
    let out = broker.stream_step(&req, &|_| {}, None).await.unwrap();
    assert_eq!(
        out.resolved_route,
        Some(ResolvedModelRoute {
            provider: "anthropic".into(),
            model: "claude-sonnet-4".into(),
            context_window: Some(200_000),
        })
    );
    assert_eq!(target_b_calls.load(Ordering::SeqCst), 1);

    // 2. Pre-cancelled token aborts before invoking router or target.
    let pre_cancel = LoopCancellation::new();
    pre_cancel.cancel();
    let err = broker
        .stream_step(&req, &|_| {}, Some(&pre_cancel))
        .await
        .unwrap_err();
    assert!(err.is_cancelled());
    assert_eq!(target_b_calls.load(Ordering::SeqCst), 1);

    // 3. Mid-flight cancel during slow router-agent call aborts immediately without calling target.
    let slow_broker = AutoBroker::new(
        vec![
            ModelTarget {
                meta: ModelTargetMeta {
                    id: "fast".into(),
                    provider: "openai".into(),
                    model: "gpt-4o-mini".into(),
                    description: "fast".into(),
                    supports_vision: true,
                    supports_tools: true,
                    max_context_tokens: 128_000,
                },
                port: Arc::new(TargetModel {
                    calls: Arc::clone(&target_a_calls),
                }),
            },
            ModelTarget {
                meta: ModelTargetMeta {
                    id: "deep".into(),
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    description: "deep".into(),
                    supports_vision: true,
                    supports_tools: true,
                    max_context_tokens: 200_000,
                },
                port: Arc::new(TargetModel {
                    calls: Arc::clone(&target_b_calls),
                }),
            },
        ],
        "fast",
    )
    .unwrap()
    .with_router_agent(
        Arc::new(RouterModel {
            delay_ms: 5_000,
            calls: vec![valid.clone()],
        }),
        router_header.clone(),
    );
    let mid_cancel = LoopCancellation::new();
    let mid_cancel_bg = mid_cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        mid_cancel_bg.cancel();
    });
    let started = Instant::now();
    let err = slow_broker
        .stream_step(&req, &|_| {}, Some(&mid_cancel))
        .await
        .unwrap_err();
    assert!(err.is_cancelled());
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(target_b_calls.load(Ordering::SeqCst), 1);

    // A target retry on one logical step must not purchase a second router decision.
    let audited = Arc::new(AtomicUsize::new(0));
    let audit = Arc::clone(&audited);
    let broker = broker.with_audit_hook(Arc::new(move |record| {
        assert_eq!(record.rationale, "best fit");
        audit.fetch_add(1, Ordering::SeqCst);
    }));
    let route = agistack_core::agent::loop_driver::StepRoute::default();
    for _ in 0..2 {
        broker
            .stream_attempt(&req, &|_| {}, None, &route)
            .await
            .unwrap();
    }
    assert_eq!(audited.load(Ordering::SeqCst), 1);
    assert_eq!(target_b_calls.load(Ordering::SeqCst), 3);
    broker.stream_step(&req, &|_| {}, None).await.unwrap();
    assert_eq!(audited.load(Ordering::SeqCst), 2);

    // A review consumes only the previously authorized target. It must
    // not send transcript data to the router or fallback on lookup failure.
    let review = |provider: &str| agistack_core::agent::loop_driver::StepRoute {
        supervisor_target: Some(agistack_core::agent::session::RequestContext {
            provider: provider.into(),
            model: "claude-sonnet-4".into(),
            context_window: Some(200_000),
        }),
        ..Default::default()
    };
    for _ in 0..2 {
        broker
            .stream_attempt(&req, &|_| {}, None, &review("anthropic"))
            .await
            .unwrap();
    }
    assert!(broker
        .stream_attempt(&req, &|_| {}, None, &review("retired"))
        .await
        .is_err());
    assert_eq!(audited.load(Ordering::SeqCst), 2);
    assert_eq!(target_a_calls.load(Ordering::SeqCst), 0);
    assert_eq!(target_b_calls.load(Ordering::SeqCst), 6);

    // Untrusted model output must supply one unambiguous, bounded decision.
    let mut broker = broker;
    for calls in [
        vec![valid.clone(), valid.clone()],
        vec![ToolCallSpec {
            call_id: String::new(),
            ..valid.clone()
        }],
        vec![route_call(
            r#"{"target_id":"private-data","rationale":"ok"}"#,
        )],
        vec![route_call(
            r#"{"target_id":"deep","rationale":"ok","extra":1}"#,
        )],
        vec![route_call(
            r#"{"target_id":"fast","target_id":"deep","rationale":"ok"}"#,
        )],
        vec![route_call(r#"{"target_id":"deep","rationale":"  "}"#)],
        vec![route_call(
            &serde_json::json!({"target_id":"deep","rationale":"a".repeat(1025)}).to_string(),
        )],
    ] {
        broker = broker.with_router_agent(
            Arc::new(RouterModel { delay_ms: 0, calls }),
            router_header.clone(),
        );
        let error = broker.stream_step(&req, &|_| {}, None).await.unwrap_err();
        assert!(!error.to_string().contains("private-data"));
    }
    assert_eq!(audited.load(Ordering::SeqCst), 2);
    assert_eq!(target_a_calls.load(Ordering::SeqCst), 0);
    assert_eq!(target_b_calls.load(Ordering::SeqCst), 6);
}

#[test]
fn supervisor_binding_changes_with_protocol_or_endpoint_but_never_credentials() {
    let direct = |path: &str, key: &str| {
        let mut config = LlmProviderConfig::openai(key, "test");
        config.base_url = format!("https://api.example.org/{path}");
        OpenAiCompatibleClient::new(config)
            .unwrap()
            .supervision_binding()
            .unwrap()
    };
    let first = direct("v1", "dummy1");
    assert_eq!(first.len(), 64);
    assert_eq!(first, direct("v1", "dummy2"));
    assert_ne!(first, direct("v2", "dummy1"));
    let mut config = LlmProviderConfig::openai_responses("dummy1", "test");
    config.base_url = "https://api.example.org/v1".into();
    assert_ne!(
        first,
        OpenAiResponsesClient::new(config)
            .unwrap()
            .supervision_binding()
            .unwrap()
    );
}

#[tokio::test]
async fn auto_broker_falls_back_on_router_timeout_and_error_without_marking_partial_decision() {
    struct TargetModel(Arc<AtomicUsize>);
    #[async_trait]
    impl SurfaceModelPort for TargetModel {
        async fn generate_step(
            &self,
            _: &EpochHeader,
            _: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "fallback ok".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    struct FailingRouter {
        sleep_ms: u64,
    }
    #[async_trait]
    impl SurfaceModelPort for FailingRouter {
        async fn generate_step(
            &self,
            _: &EpochHeader,
            _: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            unreachable!()
        }
        async fn stream_step(
            &self,
            _: &ModelStepRequest<'_>,
            on_frame: &(dyn Fn(agistack_core::CompactStreamFrame) + Send + Sync),
            _: Option<&LoopCancellation>,
        ) -> CoreResult<ModelStepOutput> {
            on_frame(agistack_core::CompactStreamFrame::TextDelta {
                text: "router-thought".into(),
            });
            if self.sleep_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.sleep_ms)).await;
            }
            Err(agistack_core::CoreError::Llm(
                "PROVIDER_FAILURE: HTTP 503".into(),
            ))
        }
    }

    let make_targets = |a: Arc<AtomicUsize>, b: Arc<AtomicUsize>| {
        vec![
            ModelTarget {
                meta: ModelTargetMeta {
                    id: "fast".into(),
                    provider: "openai".into(),
                    model: "gpt-4o-mini".into(),
                    description: "fast".into(),
                    supports_vision: true,
                    supports_tools: true,
                    max_context_tokens: 128_000,
                },
                port: Arc::new(TargetModel(a)),
            },
            ModelTarget {
                meta: ModelTargetMeta {
                    id: "deep".into(),
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    description: "deep".into(),
                    supports_vision: true,
                    supports_tools: true,
                    max_context_tokens: 200_000,
                },
                port: Arc::new(TargetModel(b)),
            },
        ]
    };

    let router_header = EpochHeader {
        provider: "openai".into(),
        model: "gpt-4o-mini".into(),
        reasoning_effort: None,
        max_tokens: Some(128),
        tool_names: vec![],
    };
    let header = EpochHeader {
        provider: "auto".into(),
        model: "auto".into(),
        reasoning_effort: None,
        max_tokens: Some(256),
        tool_names: vec![],
    };
    let msgs = sample_messages();
    let req = ModelStepRequest {
        header: &header,
        messages: &msgs,
        tools: &[],
        cache_hints: vec![],
        turn: 1,
        step: 1,
    };

    for sleep_ms in [0u64, 500u64] {
        let fast_calls = Arc::new(AtomicUsize::new(0));
        let deep_calls = Arc::new(AtomicUsize::new(0));
        let broker = AutoBroker::new(
            make_targets(Arc::clone(&fast_calls), Arc::clone(&deep_calls)),
            "fast",
        )
        .unwrap()
        .with_router_agent(Arc::new(FailingRouter { sleep_ms }), router_header.clone())
        .with_router_timeout(Duration::from_millis(80));
        let route = agistack_core::agent::loop_driver::StepRoute::default();
        let out = broker
            .stream_attempt(&req, &|_| {}, None, &route)
            .await
            .unwrap();
        assert_eq!(fast_calls.load(Ordering::SeqCst), 1);
        assert_eq!(deep_calls.load(Ordering::SeqCst), 0);
        assert!(
            !route.partial_decision.load(Ordering::Acquire),
            "router stream must not poison target partial_decision"
        );
        assert_eq!(out.resolved_route.unwrap().model, "gpt-4o-mini");
    }
}
