#![cfg(not(target_arch = "wasm32"))]

use std::time::Duration;

use agistack_llm::realtime::{
    GeminiLiveBroker, OpenAiRealtimeBroker, RealtimeClientFrame, RealtimeModelBroker,
    RealtimeServerEvent, RealtimeSessionConfig,
};
use agistack_net_guard::tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use agistack_net_guard::tokio_tungstenite::tungstenite::Message;
use agistack_net_guard::tokio_tungstenite::{accept_async, accept_hdr_async, WebSocketStream};
use agistack_net_guard::NetGuardPolicy;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};

type ServerWs = WebSocketStream<TcpStream>;

fn loopback_policy() -> NetGuardPolicy {
    NetGuardPolicy::strict()
        .with_allow_loopback(true)
        .with_connect_timeout(Duration::from_secs(5))
        .with_timeout(Duration::from_secs(5))
}

async fn send_json(ws: &mut ServerWs, payload: Value) {
    ws.send(Message::Text(payload.to_string())).await.unwrap();
}

async fn recv_json(ws: &mut ServerWs) -> Value {
    while let Some(frame) = ws.next().await {
        match frame.expect("ws frame") {
            Message::Text(txt) => return serde_json::from_str(&txt).expect("valid JSON text"),
            Message::Binary(bin) => return serde_json::from_slice(&bin).expect("valid JSON bin"),
            Message::Ping(p) => {
                let _ = ws.send(Message::Pong(p)).await;
            }
            Message::Pong(_) => {}
            other => panic!("unexpected ws frame: {other:?}"),
        }
    }
    panic!("websocket closed before expected JSON frame");
}

#[tokio::test]
async fn brokers_reject_wildcard_localhost_fragments_empty_models_and_opaque_scheme_leaks() {
    let policy = loopback_policy();
    let cfg = RealtimeSessionConfig::default();

    for bad_url in [
        "ws://attacker.localhost:8080/ws",
        "wss://gateway.example.com/v1/realtime#frag",
    ] {
        for (name, res) in [
            (
                "gemini",
                GeminiLiveBroker::new("test-key", "gemini-2.5-flash")
                    .with_base_url(bad_url)
                    .with_network_policy(policy.clone())
                    .open_session(cfg.clone())
                    .await,
            ),
            (
                "openai",
                OpenAiRealtimeBroker::new("test-key", "gpt-realtime-2.1")
                    .with_base_url(bad_url)
                    .with_network_policy(policy.clone())
                    .open_session(cfg.clone())
                    .await,
            ),
        ] {
            let err = res.err().expect("must reject bad URL");
            assert!(
                err.to_string().contains("SSRF_DENIED"),
                "{name} expected SSRF_DENIED for {bad_url}, got {err}"
            );
        }
    }

    // Opaque / custom-scheme secret URLs must never leak into Debug or CoreError.
    for (secret, url) in [
        ("sk-proj-secret-123", "sk-proj-secret-123:443/ws"),
        ("sk-secret", "data:text/plain,sk-secret"),
    ] {
        let g = GeminiLiveBroker::new(secret, "gemini-2.5-flash").with_base_url(url);
        let o = OpenAiRealtimeBroker::new(secret, "gpt-realtime-2.1").with_base_url(url);
        for dbg in [format!("{g:?}"), format!("{o:?}")] {
            assert!(!dbg.contains(secret), "leaked secret in Debug: {dbg}");
            assert!(
                dbg.contains("[REDACTED_URL]"),
                "expected redacted url: {dbg}"
            );
        }
        let g_err = g.open_session(cfg.clone()).await.err().unwrap();
        let o_err = o.open_session(cfg.clone()).await.err().unwrap();
        for rendered in [
            format!("{g_err} | {g_err:?}"),
            format!("{o_err} | {o_err:?}"),
        ] {
            assert!(rendered.contains("SSRF_DENIED"), "got: {rendered}");
            assert!(
                !rendered.contains(secret),
                "leaked secret in error: {rendered}"
            );
        }
    }

    // Empty model must be rejected before dialing.
    let g_empty = GeminiLiveBroker::new("key", "   ")
        .open_session(cfg.clone())
        .await
        .err()
        .unwrap();
    assert!(g_empty.to_string().contains("PROVIDER_FAILURE"));
    let o_empty = OpenAiRealtimeBroker::new("key", "   ")
        .open_session(cfg)
        .await
        .err()
        .unwrap();
    assert!(o_empty.to_string().contains("PROVIDER_FAILURE"));
}

#[tokio::test]
async fn close_clears_queued_pending_events_and_returns_none_immediately() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        let _ = recv_json(&mut ws).await;
        // Single multi-event frame queues TranscriptDelta + TurnComplete together.
        send_json(
            &mut ws,
            json!({
                "serverContent": {
                    "outputTranscription": {"text": "First", "finished": true},
                    "turnComplete": true
                }
            }),
        )
        .await;
        let _ = ws.next().await;
    });

    let broker = GeminiLiveBroker::new("test-key", "gemini-2.5-flash")
        .with_base_url(format!("ws://{addr}/bidi"))
        .with_network_policy(loopback_policy());
    let mut session = broker
        .open_session(RealtimeSessionConfig::default())
        .await
        .unwrap();

    assert_eq!(
        session.next_event().await.unwrap().unwrap(),
        RealtimeServerEvent::TranscriptDelta {
            text: "First".into(),
            is_final: true
        }
    );
    // TurnComplete is still buffered inside pending_events; close() must discard it.
    session.close().await.unwrap();
    assert!(session.next_event().await.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn gemini_malformed_base64_in_multi_event_frame_rolls_back_atomically() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        let _ = recv_json(&mut ws).await;
        // Frame emits a valid outputTranscription BEFORE hitting malformed base64 inlineData.
        send_json(
            &mut ws,
            json!({
                "sessionResumptionUpdate": {"newHandle": "should-roll-back", "resumable": true},
                "serverContent": {
                    "outputTranscription": {"text": "Partial text", "finished": false},
                    "modelTurn": {
                        "parts": [{
                            "inlineData": {
                                "mimeType": "audio/pcm;rate=24000",
                                "data": "%%%not-valid-base64%%%"
                            }
                        }]
                    },
                    "turnComplete": true
                }
            }),
        )
        .await;
        let _ = ws.next().await;
    });

    let broker = GeminiLiveBroker::new("test-key", "gemini-2.5-flash")
        .with_base_url(format!("ws://{addr}/bidi"))
        .with_network_policy(loopback_policy());
    let mut session = broker
        .open_session(RealtimeSessionConfig::default())
        .await
        .unwrap();

    let err = session.next_event().await.unwrap().unwrap_err();
    assert!(
        err.to_string().contains("INVALID_STREAM"),
        "expected INVALID_STREAM, got: {err}"
    );
    // Partial events must have been rolled back and session marked closed.
    assert!(session.next_event().await.is_none());
    drop(session);
    server.await.unwrap();
}

#[tokio::test]
async fn openai_incomplete_status_tool_arguments_and_id_fallback_dedup() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut seen_uri = String::new();
        let mut ws = accept_hdr_async(stream, |req: &Request, resp: Response| {
            seen_uri = req.uri().to_string();
            Ok(resp)
        })
        .await
        .unwrap();
        // Trailing slash normalized before appending ?model=...
        assert_eq!(seen_uri, "/v1/realtime?model=gpt-realtime-2.1");

        let _ = recv_json(&mut ws).await;
        // 1. Empty audio frame from client must be skipped; next client frame is Text.
        let text_item = recv_json(&mut ws).await;
        assert_eq!(text_item["type"], "conversation.item.create");
        let resp_create = recv_json(&mut ws).await;
        assert_eq!(resp_create["type"], "response.create");

        // 2. 0-byte audio delta is skipped; id-fallback function call with empty "" args -> {}.
        send_json(
            &mut ws,
            json!({"type": "response.output_audio.delta", "delta": ""}),
        )
        .await;
        let call_with_id_only = json!({
            "type": "function_call",
            "id": "item_fallback_1",
            "name": "ping",
            "status": "completed",
            "arguments": "   "
        });
        let call_without_any_id = json!({
            "type": "function_call",
            "name": "nameless_id",
            "status": "completed",
            "arguments": "{}"
        });
        send_json(
            &mut ws,
            json!({"type": "response.output_item.done", "item": call_with_id_only}),
        )
        .await;
        send_json(
            &mut ws,
            json!({
                "type": "response.done",
                "response": {
                    "status": "completed",
                    "output": [call_with_id_only, call_without_any_id]
                }
            }),
        )
        .await;

        // 3. incomplete with turn_detected -> Interrupted (never decodes partial tool calls).
        send_json(
            &mut ws,
            json!({
                "type": "response.done",
                "response": {
                    "status": "incomplete",
                    "status_details": {"reason": "turn_detected"},
                    "output": [{
                        "type": "function_call",
                        "call_id": "partial_ignored",
                        "name": "desktop",
                        "arguments": "{}"
                    }]
                }
            }),
        )
        .await;

        // 4. incomplete with max_output_tokens -> OUTPUT_LIMIT.
        send_json(
            &mut ws,
            json!({
                "type": "response.done",
                "response": {
                    "status": "incomplete",
                    "status_details": {"reason": "max_output_tokens"}
                }
            }),
        )
        .await;

        // 5. incomplete with other reason -> PROVIDER_FAILURE.
        send_json(
            &mut ws,
            json!({
                "type": "response.done",
                "response": {
                    "status": "incomplete",
                    "status_details": {"reason": "content_filter"}
                }
            }),
        )
        .await;

        // 6. Malformed non-empty JSON tool arguments -> INCOMPLETE_TOOL_CALL.
        send_json(
            &mut ws,
            json!({
                "type": "response.function_call_arguments.done",
                "call_id": "fc_bad",
                "name": "desktop",
                "arguments": "{\"unterminated"
            }),
        )
        .await;

        let _ = ws.next().await;
    });

    let broker = OpenAiRealtimeBroker::new("  sk-trimmed  ", "  gpt-realtime-2.1  ")
        .with_base_url(format!("ws://{addr}/v1/realtime/"))
        .with_extra_headers(vec![
            ("Host".into(), "attacker.example.com".into()),
            ("Sec-WebSocket-Key".into(), "forged".into()),
        ])
        .with_network_policy(loopback_policy());
    let mut session = broker
        .open_session(RealtimeSessionConfig::default())
        .await
        .unwrap();

    // Empty PCM16 slice must be a no-op (nothing transmitted).
    session
        .send(RealtimeClientFrame::AudioPcm16 {
            sample_rate_hz: 24_000,
            pcm_le: Vec::new(),
        })
        .await
        .unwrap();
    session
        .send(RealtimeClientFrame::Text { text: "go".into() })
        .await
        .unwrap();

    // Expect id-fallback ToolCall with empty {} arguments, deduplicated across response.done,
    // and skipping the call missing both call_id and id.
    assert_eq!(
        session.next_event().await.unwrap().unwrap(),
        RealtimeServerEvent::ToolCall {
            call_id: "item_fallback_1".into(),
            name: "ping".into(),
            arguments: json!({}),
        }
    );
    assert_eq!(
        session.next_event().await.unwrap().unwrap(),
        RealtimeServerEvent::TurnComplete
    );

    // incomplete (turn_detected) -> Interrupted.
    assert_eq!(
        session.next_event().await.unwrap().unwrap(),
        RealtimeServerEvent::Interrupted
    );

    // incomplete (max_output_tokens) -> OUTPUT_LIMIT.
    let limit_err = session.next_event().await.unwrap().unwrap_err();
    assert!(
        limit_err.to_string().contains("OUTPUT_LIMIT"),
        "expected OUTPUT_LIMIT, got: {limit_err}"
    );

    // incomplete (other reason) -> PROVIDER_FAILURE.
    let other_inc_err = session.next_event().await.unwrap().unwrap_err();
    assert!(
        other_inc_err.to_string().contains("PROVIDER_FAILURE"),
        "expected PROVIDER_FAILURE, got: {other_inc_err}"
    );

    // Malformed non-empty JSON tool arguments -> INCOMPLETE_TOOL_CALL.
    let bad_args_err = session.next_event().await.unwrap().unwrap_err();
    assert!(
        bad_args_err.to_string().contains("INCOMPLETE_TOOL_CALL"),
        "expected INCOMPLETE_TOOL_CALL, got: {bad_args_err}"
    );

    session.close().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn localhost_plaintext_ws_resolves_and_pins_loopback_ip() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let expected_host = format!("localhost:{port}");

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut seen_host = None;
        let mut seen_uri = String::new();
        let mut ws = accept_hdr_async(stream, |req: &Request, resp: Response| {
            seen_uri = req.uri().to_string();
            seen_host = req
                .headers()
                .get("host")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            Ok(resp)
        })
        .await
        .unwrap();
        assert_eq!(seen_host.as_deref(), Some(expected_host.as_str()));
        assert_eq!(seen_uri, "/bidi?mode=pinned");
        let _ = recv_json(&mut ws).await;
        send_json(&mut ws, json!({"setupComplete": {}})).await;
        let _ = ws.next().await;
    });

    let policy = loopback_policy().with_allowed_hosts(vec!["localhost".into()]);
    let broker = GeminiLiveBroker::new("test-key", "gemini-2.5-flash")
        .with_base_url(format!("ws://localhost:{port}/bidi?mode=pinned"))
        .with_network_policy(policy);
    let mut session = broker
        .open_session(RealtimeSessionConfig::default())
        .await
        .unwrap();
    assert_eq!(
        session.next_event().await.unwrap().unwrap(),
        RealtimeServerEvent::Ready {
            resumption_handle: None
        }
    );
    session.close().await.unwrap();
    // Sending empty PCM after close must report closed session rather than Ok(()).
    let closed_err = session
        .send(RealtimeClientFrame::AudioPcm16 {
            sample_rate_hz: 16_000,
            pcm_le: Vec::new(),
        })
        .await
        .unwrap_err();
    assert!(closed_err.to_string().contains("STREAM_INTERRUPTED"));
    server.await.unwrap();
}
