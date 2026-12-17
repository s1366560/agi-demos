//! Pinned HTTP client builder, fail-closed DNS resolver, and bounded streaming body readers.

use std::sync::Arc;

use reqwest::dns::{Name, Resolve, Resolving};
use serde::de::DeserializeOwned;
use url::Url;

use crate::{validate_and_resolve, NetGuardError, NetGuardPolicy, ValidatedTarget};

/// DNS resolver that unconditionally fails closed for any unpinned domain lookup.
///
/// Paired with `reqwest::ClientBuilder::resolve_to_addrs(domain, addrs)`, `reqwest`
/// resolves the single validated domain strictly from its pinned override list while
/// rejecting any accidental resolution of any other hostname.
struct FailClosedDnsResolver;

impl Resolve for FailClosedDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let err = std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("SSRF_DENIED: unpinned DNS lookup blocked for '{host}'"),
            );
            Err(Box::new(err) as Box<dyn std::error::Error + Send + Sync>)
        })
    }
}

/// Result of a bounded streaming response read that truncates at `max_bytes`.
#[derive(Debug, Clone)]
pub struct BoundedBody {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

/// Reusable policy holder that produces per-request DNS-pinned `reqwest::Client` instances.
#[derive(Debug, Clone)]
pub struct ValidatedHttpClient {
    policy: NetGuardPolicy,
}

impl ValidatedHttpClient {
    pub fn new(policy: NetGuardPolicy) -> Self {
        Self { policy }
    }

    pub fn policy(&self) -> &NetGuardPolicy {
        &self.policy
    }

    /// Validate, resolve, and pin `raw_url` and build a `reqwest::Client` configured with
    /// both `connect_timeout` and total request `timeout`.
    ///
    /// When the policy is unrestricted or allows system proxy, skips DNS pinning and
    /// honors system proxy / redirect settings while still validating URL syntax, scheme,
    /// and any configured host allowlist/blocklist.
    pub async fn prepare_url(
        &self,
        raw_url: &str,
    ) -> Result<(reqwest::Client, Url), NetGuardError> {
        self.prepare_inner(raw_url, true).await
    }

    /// Validate, resolve, and pin `raw_url` for long-lived streaming responses (e.g. LLM SSE)
    /// WITHOUT a total-body `timeout`.
    pub async fn prepare_streaming_url(
        &self,
        raw_url: &str,
    ) -> Result<(reqwest::Client, Url), NetGuardError> {
        self.prepare_inner(raw_url, false).await
    }

    async fn prepare_inner(
        &self,
        raw_url: &str,
        apply_total_timeout: bool,
    ) -> Result<(reqwest::Client, Url), NetGuardError> {
        if self.policy.is_unrestricted() || self.policy.allow_system_proxy {
            let url = crate::validate_url_static(raw_url, &self.policy)?;
            let client = self.build_standard_client(apply_total_timeout)?;
            return Ok((client, url));
        }
        let target = validate_and_resolve(raw_url, &self.policy).await?;
        let client = self.build_pinned_client(&target, apply_total_timeout)?;
        Ok((client, target.into_url()))
    }

    fn build_standard_client(
        &self,
        apply_total_timeout: bool,
    ) -> Result<reqwest::Client, NetGuardError> {
        let redirect_policy = if self.policy.follow_redirects {
            reqwest::redirect::Policy::limited(10)
        } else {
            reqwest::redirect::Policy::none()
        };
        let mut builder = reqwest::Client::builder()
            .connect_timeout(self.policy.connect_timeout)
            .redirect(redirect_policy)
            .retry(reqwest::retry::never());
        if !self.policy.allow_system_proxy {
            builder = builder.no_proxy();
        }
        if apply_total_timeout {
            builder = builder.timeout(self.policy.timeout);
        }
        if let Some(ua) = &self.policy.user_agent {
            builder = builder.user_agent(ua.as_str());
        }
        builder
            .build()
            .map_err(|e| NetGuardError::ClientInit(e.to_string()))
    }

    fn build_pinned_client(
        &self,
        target: &ValidatedTarget,
        apply_total_timeout: bool,
    ) -> Result<reqwest::Client, NetGuardError> {
        let redirect_policy = if self.policy.follow_redirects {
            let policy = self.policy.clone();
            reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() >= 10 {
                    return attempt.error("too many redirects");
                }
                if let Err(err) = crate::validate_url_static(attempt.url().as_str(), &policy) {
                    return attempt.error(err);
                }
                attempt.follow()
            })
        } else {
            reqwest::redirect::Policy::none()
        };
        let mut builder = reqwest::Client::builder()
            .connect_timeout(self.policy.connect_timeout)
            .redirect(redirect_policy)
            // The caller owns authorization, idempotency and billing. Even a
            // transport retry must obtain a new grant and repeat validation.
            .retry(reqwest::retry::never())
            .no_proxy();

        if !self.policy.follow_redirects {
            builder = builder.dns_resolver(Arc::new(FailClosedDnsResolver));
            if let Some(domain) = target.pin_host() {
                builder = builder.resolve_to_addrs(domain, target.addrs());
            }
        }

        if apply_total_timeout {
            builder = builder.timeout(self.policy.timeout);
        }
        if let Some(ua) = &self.policy.user_agent {
            builder = builder.user_agent(ua.as_str());
        }

        builder
            .build()
            .map_err(|e| NetGuardError::ClientInit(e.to_string()))
    }
}

/// Stream an HTTP response body up to `max_bytes`, truncating cleanly without buffering
/// unbounded payloads.
pub async fn read_response_bytes_truncated(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<BoundedBody, NetGuardError> {
    let mut buf = Vec::with_capacity(max_bytes.min(64 * 1024));
    let mut truncated = false;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| NetGuardError::Transport(e.to_string()))?
    {
        let remaining = max_bytes.saturating_sub(buf.len());
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(BoundedBody {
        bytes: buf,
        truncated,
    })
}

/// Stream an HTTP response body strictly within `max_bytes`, failing immediately on either
/// an oversize `Content-Length` header or streaming overflow.
pub async fn read_response_bytes_strict(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, NetGuardError> {
    if resp
        .content_length()
        .is_some_and(|declared| declared > max_bytes as u64)
    {
        return Err(NetGuardError::ResponseTooLarge { limit: max_bytes });
    }
    let mut buf = Vec::with_capacity(max_bytes.min(64 * 1024));
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| NetGuardError::Transport(e.to_string()))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(NetGuardError::ResponseTooLarge { limit: max_bytes });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Stream an HTTP response body strictly within `max_bytes` and decode as UTF-8.
pub async fn read_response_text_strict(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, NetGuardError> {
    let bytes = read_response_bytes_strict(resp, max_bytes).await?;
    String::from_utf8(bytes).map_err(|e| NetGuardError::InvalidUtf8(e.to_string()))
}

/// Stream an HTTP response body strictly within `max_bytes` and deserialize as JSON.
pub async fn read_response_json_strict<T: DeserializeOwned>(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<T, NetGuardError> {
    let bytes = read_response_bytes_strict(resp, max_bytes).await?;
    serde_json::from_slice(&bytes).map_err(|e| NetGuardError::InvalidJson(e.to_string()))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn redirects_are_never_followed_and_target_server_receives_zero_hits() {
        let target_hits = Arc::new(AtomicUsize::new(0));
        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        let hits_bg = Arc::clone(&target_hits);
        let target_task = tokio::spawn(async move {
            while let Ok((mut sock, _)) = target_listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecret",
                    )
                    .await;
            }
        });

        let redir_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redir_addr = redir_listener.local_addr().unwrap();
        let redir_task = tokio::spawn(async move {
            if let Ok((mut sock, _)) = redir_listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let policy = NetGuardPolicy::strict()
            .with_allow_loopback(true)
            .with_timeout(Duration::from_secs(5));
        let guard = ValidatedHttpClient::new(policy);
        let (client, url) = guard
            .prepare_url(&format!("http://{redir_addr}/start"))
            .await
            .unwrap();
        let resp = client.get(url).send().await.unwrap();
        assert_eq!(resp.status().as_u16(), 302);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);

        redir_task.abort();
        target_task.abort();
    }

    #[tokio::test]
    async fn follow_redirects_true_allows_valid_redirect_targets() {
        let policy = NetGuardPolicy::strict()
            .with_allow_loopback(true)
            .with_follow_redirects(true);
        let guard = ValidatedHttpClient::new(policy);
        let (_client, url) = guard.prepare_url("http://127.0.0.1:1/").await.unwrap();
        assert_eq!(url.as_str(), "http://127.0.0.1:1/");
    }

    #[tokio::test]
    async fn bounded_readers_enforce_truncation_content_length_and_chunked_overflow() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /chunked ") {
                    let resp = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n10\r\n0123456789abcdef\r\n10\r\n0123456789abcdef\r\n0\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let body = "a".repeat(64);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });

        let guard = ValidatedHttpClient::new(
            NetGuardPolicy::strict()
                .with_allow_loopback(true)
                .with_timeout(Duration::from_secs(5)),
        );

        // 1. Truncated reader caps cleanly.
        let (client, url) = guard
            .prepare_url(&format!("http://{addr}/fixed"))
            .await
            .unwrap();
        let resp = client.get(url).send().await.unwrap();
        let bounded = read_response_bytes_truncated(resp, 16).await.unwrap();
        assert!(bounded.truncated);
        assert_eq!(bounded.bytes.len(), 16);

        // 2. Strict reader rejects via Content-Length pre-check.
        let (client, url) = guard
            .prepare_url(&format!("http://{addr}/fixed"))
            .await
            .unwrap();
        let resp = client.get(url).send().await.unwrap();
        let err = read_response_bytes_strict(resp, 16).await.unwrap_err();
        assert!(matches!(err, NetGuardError::ResponseTooLarge { limit: 16 }));

        // 3. Strict reader rejects chunked body without Content-Length once limit exceeded.
        let (client, url) = guard
            .prepare_url(&format!("http://{addr}/chunked"))
            .await
            .unwrap();
        let resp = client.get(url).send().await.unwrap();
        let err = read_response_bytes_strict(resp, 20).await.unwrap_err();
        assert!(matches!(err, NetGuardError::ResponseTooLarge { limit: 20 }));

        server.abort();
    }
}
