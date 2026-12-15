//! Pinned TCP and WebSocket connection helpers enforcing SSRF validation without secondary DNS.

use std::time::Duration;

use tokio::net::TcpStream;

use crate::{NetGuardError, ValidatedTarget};

#[cfg(feature = "ws")]
use crate::{validate_and_resolve_ws, NetGuardPolicy};
#[cfg(feature = "ws")]
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
#[cfg(feature = "ws")]
use tokio_tungstenite::tungstenite::handshake::client::Response as WsResponse;
#[cfg(feature = "ws")]
use tokio_tungstenite::tungstenite::http::header::{HeaderName, HeaderValue};
#[cfg(feature = "ws")]
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
#[cfg(feature = "ws")]
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// Dial a TCP stream directly to the pre-validated `SocketAddr` slice in `target`
/// with zero secondary DNS resolution.
pub async fn connect_tcp_pinned(
    target: &ValidatedTarget,
    timeout: Duration,
) -> Result<TcpStream, NetGuardError> {
    tokio::time::timeout(timeout, TcpStream::connect(target.addrs()))
        .await
        .map_err(|_| NetGuardError::Transport(format!("TCP connect timed out after {timeout:?}")))?
        .map_err(|e| NetGuardError::Transport(format!("TCP connect failed: {e}")))
}

/// Validate `raw_url` (`ws://` or `wss://`), dial a DNS-pinned TCP connection, and
/// complete the TLS + RFC 6455 WebSocket handshake without following HTTP redirects.
#[cfg(feature = "ws")]
pub async fn connect_ws_pinned(
    raw_url: &str,
    headers: &[(String, String)],
    policy: &NetGuardPolicy,
) -> Result<(WebSocketStream<MaybeTlsStream<TcpStream>>, WsResponse), NetGuardError> {
    let target = validate_and_resolve_ws(raw_url, policy).await?;

    let mut req = target
        .url()
        .as_str()
        .into_client_request()
        .map_err(|e| NetGuardError::InvalidUrl(e.to_string()))?;

    for (name, value) in headers {
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|e| NetGuardError::ClientInit(format!("invalid WS header '{name}': {e}")))?;
        let header_val = HeaderValue::from_str(value)
            .map_err(|e| NetGuardError::ClientInit(format!("invalid WS header value: {e}")))?;
        req.headers_mut().insert(header_name, header_val);
    }

    let tcp = connect_tcp_pinned(&target, policy.connect_timeout).await?;

    let ws_cfg = WebSocketConfig {
        max_message_size: Some(policy.max_response_bytes),
        max_frame_size: Some(policy.max_response_bytes),
        ..Default::default()
    };

    ensure_rustls_crypto_provider();

    tokio::time::timeout(
        policy.timeout,
        tokio_tungstenite::client_async_tls_with_config(req, tcp, Some(ws_cfg), None),
    )
    .await
    .map_err(|_| {
        NetGuardError::Transport(format!(
            "WebSocket handshake timed out after {:?}",
            policy.timeout
        ))
    })?
    .map_err(|e| NetGuardError::Transport(format!("WebSocket handshake failed: {e}")))
}

#[cfg(feature = "ws")]
fn ensure_rustls_crypto_provider() {
    // `rustls` 0.23.48 deprecated `ring::default_provider` solely for lacking PQ KX;
    // `ring` is the non-AWS TLS provider used by reqwest and tokio-tungstenite.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[cfg(all(test, feature = "ws"))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use futures::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    use super::*;

    #[tokio::test]
    async fn ws_pinned_blocks_ssrf_targets_and_disallowed_schemes() {
        let strict = NetGuardPolicy::strict();
        for bad in [
            "ws://127.0.0.1:8080/mcp",
            "ws://localhost:8080/mcp",
            "ws://[::1]:8080/mcp",
            "ws://[::ffff:127.0.0.1]:8080/mcp",
            "ws://169.254.169.254/mcp",
            "ws://10.0.0.1/mcp",
            "ws://100.64.0.1/mcp",
            "http://1.1.1.1/mcp",
            "file:///etc/passwd",
        ] {
            let err = connect_ws_pinned(bad, &[], &strict).await.unwrap_err();
            assert!(
                err.to_string().starts_with("SSRF_DENIED: "),
                "expected SSRF_DENIED for {bad}, got {err}"
            );
        }
    }

    #[tokio::test]
    async fn ws_pinned_connects_over_pinned_tcp_and_rejects_redirects() {
        // 1. Live echo WS server over pinned loopback TCP (with allow_loopback: true).
        let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_srv = tokio::spawn(async move {
            if let Ok((stream, _)) = ws_listener.accept().await {
                if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                    if let Some(Ok(Message::Text(txt))) = ws.next().await {
                        let _ = ws.send(Message::Text(format!("echo:{txt}"))).await;
                    }
                }
            }
        });

        let policy = NetGuardPolicy::strict()
            .with_allow_loopback(true)
            .with_timeout(Duration::from_secs(5));
        let (mut client, _) = connect_ws_pinned(
            &format!("ws://{ws_addr}/mcp"),
            &[("X-Test-Header".into(), "ok".into())],
            &policy,
        )
        .await
        .unwrap();
        client.send(Message::Text("hi".into())).await.unwrap();
        let reply = client.next().await.unwrap().unwrap();
        assert_eq!(reply, Message::Text("echo:hi".into()));
        ws_srv.abort();

        // 2. Non-101 302 redirect on WS upgrade MUST fail without hitting Location target.
        let target_hits = Arc::new(AtomicUsize::new(0));
        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        let hits_bg = Arc::clone(&target_hits);
        let target_srv = tokio::spawn(async move {
            while let Ok((mut s, _)) = target_listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let _ = s.shutdown().await;
            }
        });

        let redir_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redir_addr = redir_listener.local_addr().unwrap();
        let redir_srv = tokio::spawn(async move {
            if let Ok((mut s, _)) = redir_listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: ws://{target_addr}/mcp\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let err = connect_ws_pinned(&format!("ws://{redir_addr}/mcp"), &[], &policy)
            .await
            .unwrap_err();
        assert!(matches!(err, NetGuardError::Transport(_)));
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);

        redir_srv.abort();
        target_srv.abort();
    }

    #[test]
    fn ws_rustls_crypto_provider_install_is_idempotent_and_builds_client_config() {
        ensure_rustls_crypto_provider();
        ensure_rustls_crypto_provider();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
        let _cfg = rustls::ClientConfig::builder()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
    }

    #[tokio::test]
    async fn ws_pinned_wss_tls_handshake_error_does_not_panic() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                let _ = s.shutdown().await;
            }
        });

        let policy = NetGuardPolicy::strict()
            .with_allow_loopback(true)
            .with_timeout(Duration::from_secs(5));
        let err = connect_ws_pinned(&format!("wss://{addr}/mcp"), &[], &policy)
            .await
            .unwrap_err();
        assert!(
            matches!(err, NetGuardError::Transport(_)),
            "expected Transport error from closed TLS peer, got {err:?}"
        );
        srv.abort();
    }
}
