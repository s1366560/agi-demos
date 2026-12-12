//! Subprocess regression tests ensuring `agistack-browser-mcp` fails cleanly
//! (exit code 1, never a rustls `CryptoProvider` panic exit 101) when pointed
//! at a `wss://` bridge endpoint under unified workspace features.

use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::Command;

async fn spawn_non_tls_listener() -> (String, tokio::task::JoinHandle<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let mut saw_tls_client_hello = false;
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 64];
            if let Ok(Ok(n)) =
                tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await
            {
                saw_tls_client_hello = n > 0 && buf[0] == 0x16;
            }
            let _ = stream.write_all(b"NOT_TLS_PLAINTEXT_GARBAGE\r\n\r\n").await;
            let _ = stream.shutdown().await;
        }
        saw_tls_client_hello
    });
    (format!("wss://{addr}/api/v1/browser-bridge/ws"), handle)
}

fn assert_clean_wss_failure(label: &str, out: &std::process::Output, elapsed: Duration) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{label}: expected exit code 1 (not panic 101), got {:?}; stderr:\n{stderr}",
        out.status.code()
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "{label}: expected fast failure (< 10s), took {elapsed:?}"
    );
    assert!(
        !stderr.contains("panicked"),
        "{label}: stderr must not contain rust panic; stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("CryptoProvider"),
        "{label}: stderr must not report CryptoProvider panic; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("browser bridge connect failed"),
        "{label}: expected browser bridge connect error in stderr; stderr:\n{stderr}"
    );
}

#[tokio::test]
async fn wss_bridge_url_flag_and_env_fail_cleanly_without_rustls_panic() {
    // 1. CLI flag: --bridge-url wss://127.0.0.1:<port>/api/v1/browser-bridge/ws
    let (flag_url, flag_srv) = spawn_non_tls_listener().await;
    let started = Instant::now();
    let flag_out = Command::new(env!("CARGO_BIN_EXE_agistack-browser-mcp"))
        .env_remove("AGISTACK_BROWSER_BRIDGE_URL")
        .env_remove("AGISTACK_BROWSER_BRIDGE_TOKEN")
        .args(["--bridge-url", &flag_url])
        .output()
        .await
        .expect("spawn agistack-browser-mcp with --bridge-url");
    let flag_elapsed = started.elapsed();
    assert_clean_wss_failure("--bridge-url wss://", &flag_out, flag_elapsed);
    assert!(
        flag_srv.await.unwrap(),
        "--bridge-url wss://: expected real TLS ClientHello on wire"
    );

    // 2. Environment variable: AGISTACK_BROWSER_BRIDGE_URL=wss://127.0.0.1:<port>/api/v1/browser-bridge/ws
    let (env_url, env_srv) = spawn_non_tls_listener().await;
    let started = Instant::now();
    let env_out = Command::new(env!("CARGO_BIN_EXE_agistack-browser-mcp"))
        .env_remove("AGISTACK_BROWSER_BRIDGE_TOKEN")
        .env("AGISTACK_BROWSER_BRIDGE_URL", &env_url)
        .output()
        .await
        .expect("spawn agistack-browser-mcp with AGISTACK_BROWSER_BRIDGE_URL");
    let env_elapsed = started.elapsed();
    assert_clean_wss_failure("AGISTACK_BROWSER_BRIDGE_URL=wss://", &env_out, env_elapsed);
    assert!(
        env_srv.await.unwrap(),
        "AGISTACK_BROWSER_BRIDGE_URL=wss://: expected real TLS ClientHello on wire"
    );
}
