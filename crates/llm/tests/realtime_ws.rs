#![cfg(not(target_arch = "wasm32"))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_llm::realtime::{
    GeminiLiveBroker, OpenAiRealtimeBroker, RealtimeClientFrame, RealtimeModelBroker,
    RealtimeServerEvent, RealtimeSession, RealtimeSessionConfig,
};
use agistack_net_guard::tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse, Request, Response,
};
use agistack_net_guard::tokio_tungstenite::tungstenite::http::StatusCode;
use agistack_net_guard::tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use agistack_net_guard::tokio_tungstenite::tungstenite::protocol::CloseFrame;
use agistack_net_guard::tokio_tungstenite::tungstenite::Message;
use agistack_net_guard::tokio_tungstenite::{accept_async, accept_hdr_async, WebSocketStream};
use agistack_net_guard::NetGuardPolicy;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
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

async fn accept_with_header(stream: TcpStream, header: &str) -> (ServerWs, String, Option<String>) {
    let mut uri = String::new();
    let mut hdr = None;
    let key = header.to_string();
    let ws = accept_hdr_async(stream, |req: &Request, resp: Response| {
        uri = req.uri().to_string();
        hdr = req
            .headers()
            .get(key.as_str())
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        Ok(resp)
    })
    .await
    .unwrap();
    (ws, uri, hdr)
}

async fn next_ok(session: &mut Box<dyn RealtimeSession>) -> RealtimeServerEvent {
    session.next_event().await.unwrap().unwrap()
}

async fn assert_both_reject_ssrf(url: &str, policy: Option<NetGuardPolicy>) {
    let cfg = RealtimeSessionConfig::default();
    let mut gemini = GeminiLiveBroker::new("test-key", "gemini-2.5-flash").with_base_url(url);
    let mut openai = OpenAiRealtimeBroker::new("test-key", "gpt-realtime-2.1").with_base_url(url);
    if let Some(p) = policy {
        gemini = gemini.with_network_policy(p.clone());
        openai = openai.with_network_policy(p);
    }
    for (name, res) in [
        ("gemini", gemini.open_session(cfg.clone()).await),
        ("openai", openai.open_session(cfg).await),
    ] {
        let err = res
            .err()
            .expect("broker must reject SSRF/disallowed target");
        assert!(
            err.to_string().contains("SSRF_DENIED"),
            "{name} expected SSRF_DENIED for {url}, got: {err}"
        );
    }
}

#[tokio::test]
async fn gemini_live_broker_streams_audio_image_tool_call_and_handles_go_away_resumption() {
    let api_key = "test-gemini-live-key-alpha";
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (mut ws, uri, header) = accept_with_header(stream, "x-goog-api-key").await;
        assert_eq!(header.as_deref(), Some(api_key));
        assert!(!uri.contains(api_key), "key must never be in URI: {uri}");

        let setup = recv_json(&mut ws).await;
        assert_eq!(
            setup["setup"]["model"],
            "models/gemini-2.5-flash-native-audio-preview"
        );
        assert_eq!(
            setup["setup"]["generationConfig"]["responseModalities"],
            json!(["AUDIO"])
        );
        assert_eq!(
            setup["setup"]["systemInstruction"]["parts"][0]["text"],
            "You are a desktop copilot."
        );
        let decl = &setup["setup"]["tools"][0]["functionDeclarations"][0];
        assert_eq!(decl["name"], "desktop");
        assert_eq!(decl["behavior"], "NON_BLOCKING");
        assert!(setup["setup"]["sessionResumption"].is_object());
        assert!(setup["setup"]["sessionResumption"].get("handle").is_none());

        // Gemini Live sends UTF-8 JSON inside Binary WebSocket frames in production.
        let ready_bin = serde_json::to_vec(&json!({"setupComplete": {}})).unwrap();
        ws.send(Message::Binary(ready_bin)).await.unwrap();
        send_json(
            &mut ws,
            json!({"sessionResumptionUpdate": {"newHandle": "resume-handle-001", "resumable": true}}),
        )
        .await;

        let audio = recv_json(&mut ws).await;
        assert_eq!(
            audio["realtimeInput"]["audio"]["mimeType"],
            "audio/pcm;rate=16000"
        );
        assert_eq!(
            B64.decode(audio["realtimeInput"]["audio"]["data"].as_str().unwrap())
                .unwrap(),
            vec![1, 2, 3, 4]
        );

        let img = recv_json(&mut ws).await;
        assert_eq!(img["realtimeInput"]["video"]["mimeType"], "image/jpeg");
        assert_eq!(
            B64.decode(img["realtimeInput"]["video"]["data"].as_str().unwrap())
                .unwrap(),
            vec![0xFF, 0xD8, 0xFF, 0xE0]
        );

        let txt = recv_json(&mut ws).await;
        assert_eq!(
            txt["clientContent"]["turns"][0]["parts"][0]["text"],
            "Click Save"
        );
        assert_eq!(txt["clientContent"]["turnComplete"], true);

        send_json(
            &mut ws,
            json!({"toolCall": {"functionCalls": [{"id": "call-42", "name": "desktop", "args": {"steps": [{"action": "click", "x": 100, "y": 200}]}}]}}),
        )
        .await;

        let tool_resp = recv_json(&mut ws).await;
        let fr = &tool_resp["toolResponse"]["functionResponses"][0];
        assert_eq!(fr["id"], "call-42");
        assert_eq!(fr["name"], "desktop");
        assert_eq!(fr["response"]["ok"], true);

        let out_pcm = B64.encode([9u8, 8, 7, 6]);
        send_json(
            &mut ws,
            json!({
                "serverContent": {
                    "outputTranscription": {"text": "Clicked Save", "finished": true},
                    "modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": out_pcm}}]},
                    "turnComplete": true
                }
            }),
        )
        .await;

        let interrupt = recv_json(&mut ws).await;
        assert_eq!(interrupt["clientContent"]["turnComplete"], false);
        send_json(&mut ws, json!({"serverContent": {"interrupted": true}})).await;
        send_json(
            &mut ws,
            json!({"toolCallCancellation": {"ids": ["call-cancel-1", "call-cancel-2"]}}),
        )
        .await;
        send_json(&mut ws, json!({"goAway": {"timeLeft": "15s"}})).await;

        let (stream2, _) = listener.accept().await.unwrap();
        let mut ws2 = accept_async(stream2).await.unwrap();
        let setup2 = recv_json(&mut ws2).await;
        assert_eq!(
            setup2["setup"]["sessionResumption"]["handle"],
            "resume-handle-001"
        );
        send_json(&mut ws2, json!({"setupComplete": {}})).await;
        let _ = ws2.next().await;
    });

    let broker = GeminiLiveBroker::new(api_key, "gemini-2.5-flash-native-audio-preview")
        .with_base_url(format!("ws://{addr}/bidi"))
        .with_network_policy(loopback_policy());
    assert_eq!(broker.provider(), "gemini");
    assert_eq!(broker.model(), "gemini-2.5-flash-native-audio-preview");

    let cfg = RealtimeSessionConfig {
        model: "gemini-2.5-flash-native-audio-preview".into(),
        system_instruction: Some("You are a desktop copilot.".into()),
        tools: vec![json!({
            "type": "function",
            "name": "desktop",
            "description": "Control the desktop",
            "parameters": {"type": "object", "properties": {}}
        })],
        resumption_handle: None,
        audio_sample_rate_hz: 16_000,
    };

    let mut session = broker.open_session(cfg.clone()).await.unwrap();
    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::Ready {
            resumption_handle: None
        }
    );
    let RealtimeServerEvent::Ready {
        resumption_handle: Some(handle),
    } = next_ok(&mut session).await
    else {
        panic!("expected Ready with resumption handle");
    };
    assert_eq!(handle, "resume-handle-001");

    session
        .send(RealtimeClientFrame::AudioPcm16 {
            sample_rate_hz: 16_000,
            pcm_le: vec![1, 2, 3, 4],
        })
        .await
        .unwrap();
    session
        .send(RealtimeClientFrame::ImageFrame {
            mime_type: "image/jpeg".into(),
            bytes: vec![0xFF, 0xD8, 0xFF, 0xE0],
        })
        .await
        .unwrap();
    session
        .send(RealtimeClientFrame::Text {
            text: "Click Save".into(),
        })
        .await
        .unwrap();

    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::ToolCall {
            call_id: "call-42".into(),
            name: "desktop".into(),
            arguments: json!({"steps": [{"action": "click", "x": 100, "y": 200}]}),
        }
    );
    session
        .send(RealtimeClientFrame::ToolResponse {
            call_id: "call-42".into(),
            name: "desktop".into(),
            output: json!({"ok": true}),
        })
        .await
        .unwrap();

    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::TranscriptDelta {
            text: "Clicked Save".into(),
            is_final: true
        }
    );
    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::AudioOut {
            sample_rate_hz: 24_000,
            pcm_le: vec![9, 8, 7, 6]
        }
    );
    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::TurnComplete
    );

    session.send(RealtimeClientFrame::Interrupt).await.unwrap();
    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::Interrupted
    );
    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::ToolCallCancellation {
            call_ids: vec!["call-cancel-1".into(), "call-cancel-2".into()]
        }
    );
    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::GoAway {
            reason: Some("timeLeft=15s".into())
        }
    );
    session.close().await.unwrap();

    let mut resumed = broker
        .open_session(RealtimeSessionConfig {
            resumption_handle: Some(handle.clone()),
            ..cfg
        })
        .await
        .unwrap();
    assert_eq!(
        next_ok(&mut resumed).await,
        RealtimeServerEvent::Ready {
            resumption_handle: Some(handle)
        }
    );
    resumed.close().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn openai_realtime_broker_streams_audio_server_vad_barge_in_and_tool_response() {
    let api_key = "sk-test-openai-realtime-key-beta";
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (mut ws, uri, auth) = accept_with_header(stream, "authorization").await;
        assert_eq!(
            auth.as_deref(),
            Some("Bearer sk-test-openai-realtime-key-beta")
        );
        assert!(uri.contains("model=gpt-realtime-2.1"), "uri={uri}");
        assert!(!uri.contains(api_key));

        let update = recv_json(&mut ws).await;
        assert_eq!(update["type"], "session.update");
        assert_eq!(update["session"]["type"], "realtime");
        assert_eq!(update["session"]["instructions"], "Act fast.");
        assert_eq!(
            update["session"]["audio"]["input"]["format"]["rate"],
            24_000
        );
        assert_eq!(
            update["session"]["audio"]["input"]["turn_detection"]["type"],
            "server_vad"
        );
        assert_eq!(update["session"]["tools"][0]["type"], "function");
        assert_eq!(update["session"]["tools"][0]["name"], "desktop");

        send_json(
            &mut ws,
            json!({"type": "session.created", "session": {"id": "sess_1"}}),
        )
        .await;
        send_json(
            &mut ws,
            json!({"type": "session.updated", "session": {"id": "sess_1"}}),
        )
        .await;

        let audio = recv_json(&mut ws).await;
        assert_eq!(audio["type"], "input_audio_buffer.append");
        assert_eq!(
            B64.decode(audio["audio"].as_str().unwrap()).unwrap(),
            vec![10, 20, 30, 40]
        );

        let img = recv_json(&mut ws).await;
        assert_eq!(img["type"], "conversation.item.create");
        assert_eq!(img["item"]["content"][0]["type"], "input_image");
        assert_eq!(
            img["item"]["content"][0]["image_url"],
            "data:image/jpeg;base64,/9g="
        );

        send_json(
            &mut ws,
            json!({"type": "input_audio_buffer.speech_started"}),
        )
        .await;
        assert_eq!(recv_json(&mut ws).await["type"], "response.cancel");
        send_json(
            &mut ws,
            json!({"type": "error", "error": {"code": "response_cancel_not_active", "message": "none"}}),
        )
        .await;

        let call_item = json!({
            "type": "function_call",
            "call_id": "fc_1",
            "name": "desktop",
            "status": "completed",
            "arguments": "{\"action\":\"scroll\"}"
        });
        send_json(
            &mut ws,
            json!({"type": "response.output_audio_transcript.delta", "delta": "Opening"}),
        )
        .await;
        send_json(
            &mut ws,
            json!({"type": "response.output_audio.delta", "delta": B64.encode([5u8, 6])}),
        )
        .await;
        send_json(
            &mut ws,
            json!({"type": "response.output_item.done", "item": call_item}),
        )
        .await;
        send_json(
            &mut ws,
            json!({"type": "response.done", "response": {"status": "completed", "output": [call_item]}}),
        )
        .await;

        let tool_out = recv_json(&mut ws).await;
        assert_eq!(tool_out["type"], "conversation.item.create");
        assert_eq!(tool_out["item"]["type"], "function_call_output");
        assert_eq!(tool_out["item"]["call_id"], "fc_1");
        assert_eq!(tool_out["item"]["output"], "Scrolled");
        assert_eq!(recv_json(&mut ws).await["type"], "response.create");
        let _ = ws.next().await;
    });

    let broker = OpenAiRealtimeBroker::new(api_key, "gpt-realtime-2.1")
        .with_base_url(format!("ws://{addr}/v1/realtime"))
        .with_network_policy(loopback_policy());
    assert_eq!(broker.provider(), "openai");
    assert_eq!(broker.model(), "gpt-realtime-2.1");

    let mut session = broker
        .open_session(RealtimeSessionConfig {
            model: "gpt-realtime-2.1".into(),
            system_instruction: Some("Act fast.".into()),
            tools: vec![json!({
                "type": "function",
                "function": {"name": "desktop", "description": "Control desktop", "parameters": {"type": "object"}}
            })],
            resumption_handle: None,
            audio_sample_rate_hz: 24_000,
        })
        .await
        .unwrap();

    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::Ready {
            resumption_handle: None
        }
    );
    session
        .send(RealtimeClientFrame::AudioPcm16 {
            sample_rate_hz: 24_000,
            pcm_le: vec![10, 20, 30, 40],
        })
        .await
        .unwrap();
    session
        .send(RealtimeClientFrame::ImageFrame {
            mime_type: "image/jpeg".into(),
            bytes: vec![0xFF, 0xD8],
        })
        .await
        .unwrap();

    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::Interrupted
    );
    session.send(RealtimeClientFrame::Interrupt).await.unwrap();

    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::TranscriptDelta {
            text: "Opening".into(),
            is_final: false
        }
    );
    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::AudioOut {
            sample_rate_hz: 24_000,
            pcm_le: vec![5, 6]
        }
    );
    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::ToolCall {
            call_id: "fc_1".into(),
            name: "desktop".into(),
            arguments: json!({"action": "scroll"})
        }
    );
    assert_eq!(
        next_ok(&mut session).await,
        RealtimeServerEvent::TurnComplete
    );

    session
        .send(RealtimeClientFrame::ToolResponse {
            call_id: "fc_1".into(),
            name: "desktop".into(),
            output: json!("Scrolled"),
        })
        .await
        .unwrap();
    session.close().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn realtime_brokers_reject_ssrf_private_ips_when_loopback_disallowed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    let srv = tokio::spawn(async move {
        while let Ok((_s, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
        }
    });

    for url in [
        format!("ws://{addr}/realtime"),
        format!("wss://{addr}/realtime"),
        format!("wss://localhost:{}/realtime", addr.port()),
        format!("wss://[::1]:{}/realtime", addr.port()),
        format!("wss://[::ffff:127.0.0.1]:{}/realtime", addr.port()),
        "wss://10.0.0.1/realtime".into(),
        "wss://172.16.0.1/realtime".into(),
        "wss://192.168.1.1/realtime".into(),
        "wss://169.254.169.254/latest/meta-data".into(),
        "wss://100.64.0.1/realtime".into(),
        "wss://[fc00::1]/realtime".into(),
        "wss://[fd00:ec2::254]/realtime".into(),
        "wss://metadata.google.internal/realtime".into(),
        "https://api.openai.com/v1/realtime".into(),
        "http://127.0.0.1:8080/realtime".into(),
        "file:///etc/passwd".into(),
        "ws://1.1.1.1/realtime".into(),
        "ws://api.openai.com/v1/realtime".into(),
    ] {
        assert_both_reject_ssrf(&url, None).await;
    }

    let loopback_only = loopback_policy();
    for url in [
        "ws://1.1.1.1/realtime",
        "ws://api.openai.com/v1/realtime",
        "wss://10.0.0.1/realtime",
        "wss://169.254.169.254/realtime",
    ] {
        assert_both_reject_ssrf(url, Some(loopback_only.clone())).await;
    }

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    srv.abort();
}

#[tokio::test]
async fn realtime_brokers_never_include_api_key_in_error_or_debug_output() {
    let g_key = "AIza-SUPER-SECRET-GEMINI-KEY-918273";
    let o_key = "sk-proj-SUPER-SECRET-OPENAI-KEY-465738";

    let g_dbg = GeminiLiveBroker::new(g_key, "gemini-2.5-flash")
        .with_base_url(format!("wss://10.0.0.1/bidi?key={g_key}"));
    let o_dbg = OpenAiRealtimeBroker::new(o_key, "gpt-realtime-2.1")
        .with_base_url(format!("wss://10.0.0.1/realtime?token={o_key}"));

    for out in [
        format!("{g_dbg:?}"),
        format!("{g_dbg:#?}"),
        format!("{o_dbg:?}"),
        format!("{o_dbg:#?}"),
    ] {
        assert!(
            !out.contains(g_key) && !out.contains(o_key),
            "leaked: {out}"
        );
        assert!(out.contains("[REDACTED]"), "missing [REDACTED]: {out}");
    }

    for url in [
        format!("wss://10.0.0.1/bidi?key={g_key}"),
        format!("not a url ?key={g_key}"),
    ] {
        let err = GeminiLiveBroker::new(g_key, "gemini-2.5-flash")
            .with_base_url(url)
            .open_session(RealtimeSessionConfig::default())
            .await
            .err()
            .unwrap();
        assert!(!format!("{err} | {err:?}").contains(g_key));
    }

    // HTTP 401 upgrade rejection echoing secrets must never leak them.
    let rej_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rej_addr = rej_listener.local_addr().unwrap();
    let rej_srv = tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, _) = rej_listener.accept().await.unwrap();
            let body = format!("invalid key {o_key} and {g_key}");
            let _ = accept_hdr_async(stream, move |_req: &Request, _resp: Response| {
                let mut resp = ErrorResponse::new(Some(body.clone()));
                *resp.status_mut() = StatusCode::UNAUTHORIZED;
                Err(resp)
            })
            .await;
        }
    });

    let g_401 = GeminiLiveBroker::new(g_key, "gemini-2.5-flash")
        .with_base_url(format!("ws://{rej_addr}/bidi?key={g_key}"))
        .with_network_policy(loopback_policy())
        .open_session(RealtimeSessionConfig::default())
        .await
        .err()
        .unwrap();
    assert!(!format!("{g_401} | {g_401:?}").contains(g_key));

    let o_401 = OpenAiRealtimeBroker::new(o_key, "gpt-realtime-2.1")
        .with_base_url(format!("ws://{rej_addr}/realtime"))
        .with_network_policy(loopback_policy())
        .open_session(RealtimeSessionConfig::default())
        .await
        .err()
        .unwrap();
    assert!(!format!("{o_401} | {o_401:?}").contains(o_key));
    rej_srv.await.unwrap();

    // In-band JSON error frames and WS close reasons echoing secrets must never leak them.
    let err_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let err_addr = err_listener.local_addr().unwrap();
    let err_srv = tokio::spawn(async move {
        let (s1, _) = err_listener.accept().await.unwrap();
        let mut ws1 = accept_async(s1).await.unwrap();
        let _ = recv_json(&mut ws1).await;
        send_json(
            &mut ws1,
            json!({"error": {"code": 401, "status": "UNAUTHENTICATED", "message": format!("bad {g_key}")}}),
        )
        .await;

        let (s2, _) = err_listener.accept().await.unwrap();
        let mut ws2 = accept_async(s2).await.unwrap();
        let _ = recv_json(&mut ws2).await;
        ws2.send(Message::Close(Some(CloseFrame {
            code: CloseCode::Policy,
            reason: format!("bad token {o_key}").into(),
        })))
        .await
        .unwrap();
    });

    let mut g_sess = GeminiLiveBroker::new(g_key, "gemini-2.5-flash")
        .with_base_url(format!("ws://{err_addr}/bidi"))
        .with_network_policy(loopback_policy())
        .open_session(RealtimeSessionConfig::default())
        .await
        .unwrap();
    let g_err = g_sess.next_event().await.unwrap().unwrap_err();
    assert!(!format!("{g_err} | {g_err:?}").contains(g_key));

    let mut o_sess = OpenAiRealtimeBroker::new(o_key, "gpt-realtime-2.1")
        .with_base_url(format!("ws://{err_addr}/realtime"))
        .with_network_policy(loopback_policy())
        .open_session(RealtimeSessionConfig::default())
        .await
        .unwrap();
    let o_err = o_sess.next_event().await.unwrap().unwrap_err();
    assert!(!format!("{o_err} | {o_err:?}").contains(o_key));

    err_srv.await.unwrap();
}
