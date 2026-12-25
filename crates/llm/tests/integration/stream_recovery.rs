//! Fault injection uses a loopback-only endpoint. No provider credentials.
use std::sync::Mutex;
use std::time::Duration;

use agistack_core::agent::loop_driver::{ModelStepOutput, ModelStepRequest, SurfaceModelPort};
use agistack_core::agent::session::{CompactStreamFrame, EpochHeader};
use agistack_core::ports::CoreResult;
use agistack_llm::{
    AnthropicClient, LlmProviderConfig, OpenAiCompatibleClient, OpenAiResponsesClient,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn run(
    provider: &str,
    body: &'static str,
    hold: bool,
) -> (CoreResult<ModelStepOutput>, String) {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", server.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let (mut socket, _) = server.accept().await.unwrap();
        let mut buf = [0; 4096];
        assert!(socket.read(&mut buf).await.unwrap() > 0);
        let bytes = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"
        );
        socket.write_all(bytes.as_bytes()).await.unwrap();
        if hold {
            for _ in 0..16 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if socket.write_all(b": ping\n\n").await.is_err() {
                    break;
                }
            }
        }
    });
    let mut cfg = match provider {
        "anthropic" => LlmProviderConfig::anthropic("test", "claude"),
        "responses" => LlmProviderConfig::openai_responses("test", "gpt"),
        _ => LlmProviderConfig::openai("test", "deepseek"),
    };
    cfg.base_url = endpoint;
    cfg.allow_loopback = true;
    cfg.stream_idle_timeout_secs = 1;
    let model: Box<dyn SurfaceModelPort> = match provider {
        "anthropic" => Box::new(AnthropicClient::new(cfg).unwrap()),
        "responses" => Box::new(OpenAiResponsesClient::new(cfg).unwrap()),
        _ => Box::new(OpenAiCompatibleClient::new(cfg).unwrap()),
    };
    let header = EpochHeader {
        provider: provider.into(),
        model: "m".into(),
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
    let text = Mutex::new(String::new());
    let out = model
        .stream_step(
            &request,
            &|frame| {
                if let CompactStreamFrame::TextDelta { text: part } = frame {
                    text.lock().unwrap().push_str(&part);
                }
            },
            None,
        )
        .await;
    handle.abort();
    (out, text.into_inner().unwrap())
}

const PARTIAL: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";

#[tokio::test]
async fn premature_eof_cannot_finish_a_partial_answer() {
    for (provider, body) in [
        ("chat", PARTIAL),
        ("chat", "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":\"stop\"}]}\n\n"),
        ("anthropic", "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n"),
        ("responses", "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\ndata: [DONE]\n\n"),
        ("chat", "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\ndata: [DONE]\n\n"),
    ] {
        let (res, text) = run(provider, body, false).await;
        assert_eq!(text, "partial");
        let err = res.unwrap_err();
        assert!(err.to_string().contains("STREAM_INTERRUPTED"), "{provider}: {err}");
    }
}

#[tokio::test]
async fn heartbeats_do_not_mask_missing_first_or_later_tokens() {
    for (data, code) in [
        (": connected\n\n", "FIRST_TOKEN_TIMEOUT"),
        (PARTIAL, "STREAM_IDLE_TIMEOUT"),
    ] {
        let (res, _) = run("chat", data, true).await;
        let err = res.unwrap_err();
        assert!(err.to_string().contains(code), "{err}");
    }
}

#[tokio::test]
async fn no_incomplete_calls_reach_dispatch_on_any_protocol() {
    for (provider, body) in [
        ("chat", "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"write\",\"arguments\":\"{\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n"),
        ("chat", "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"write\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n"),
        ("anthropic", "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"a\",\"name\":\"write\"}}\n\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n"),
        ("responses", "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"name\":\"write\",\"call_id\":\"a\",\"arguments\":\"{}\"}}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"output\":[]}}\n\n"),
        ("responses", "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"function_call\",\"status\":\"incomplete\",\"name\":\"write\",\"call_id\":\"a\",\"arguments\":\"{}\"}]}}\n\n"),
        ("responses", "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"function_call\",\"name\":\"write\",\"call_id\":\"a\",\"arguments\":\"[]\"}]}}\n\n"),
    ] {
        let (res, _) = run(provider, body, false).await;
        assert!(res.is_err(), "{provider}: {res:?}");
    }
}

#[tokio::test]
async fn classified_failure_never_echoes_provider_text() {
    for (body, code) in [
        ("data: {\"error\":{\"code\":\"insufficient_quota\",\"message\":\"private_detail\"}}\n\n", "INSUFFICIENT_QUOTA"),
        ("data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\ndata: broken_private_detail\n\n", "INVALID_STREAM"),
    ] {
        let (res, _) = run("chat", body, false).await;
        let err = res.unwrap_err().to_string();
        assert!(err.contains(code) && !err.contains("private_detail"), "{err}");
    }
}
