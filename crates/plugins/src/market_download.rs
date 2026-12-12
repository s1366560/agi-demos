//! SSRF-safe remote plugin archive resolution, bounded download (16 MiB cap),
//! redirect rejection, and strict SHA-256 verification.

use std::collections::BTreeMap;
use std::time::Duration;

use agistack_net_guard::{read_response_bytes_strict, NetGuardPolicy, ValidatedHttpClient};
use sha2::{Digest, Sha256};

use crate::manifest::CompatibilityStore;
use crate::market::{MarketSearchQuery, PluginMarketService};

pub const MAX_REMOTE_ARCHIVE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRemotePackage {
    pub url: String,
    pub expected_sha256: Option<String>,
    pub source_label: String,
}

impl PluginMarketService {
    /// Resolve a remote install spec (`https://...`, `http://...`, `plugin_id`,
    /// or `plugin_id@version`) into a downloadable archive URL + optional SHA-256.
    pub async fn resolve_remote_download(
        &self,
        spec: &str,
    ) -> Result<Option<ResolvedRemotePackage>, String> {
        let trimmed = spec.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return Ok(Some(ResolvedRemotePackage {
                url: trimmed.to_string(),
                expected_sha256: None,
                source_label: format!("url:{trimmed}"),
            }));
        }

        let (plugin_id, wanted_version) = split_plugin_spec_version(trimmed);
        let resp = self
            .search(
                &MarketSearchQuery {
                    query: Some(plugin_id.to_string()),
                    page: 1,
                    page_size: 50,
                    ..Default::default()
                },
                &BTreeMap::new(),
                &CompatibilityStore::default(),
            )
            .await;

        let Some(found) = resp
            .items
            .into_iter()
            .find(|item| item.id == plugin_id || item.name == plugin_id)
        else {
            return Ok(None);
        };

        let selected = if let Some(ver) = wanted_version {
            found
                .versions
                .iter()
                .find(|v| v.version == ver)
                .ok_or_else(|| {
                    format!("version '{ver}' of plugin '{plugin_id}' not found in market index")
                })?
        } else {
            let Some(latest) = found.versions.first() else {
                return Ok(None);
            };
            latest
        };

        let Some(url) = selected
            .download_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        else {
            return Ok(None);
        };

        Ok(Some(ResolvedRemotePackage {
            url: url.to_string(),
            expected_sha256: selected.sha256.clone(),
            source_label: format!("market:{}", found.index_id),
        }))
    }
}

/// Download a remote plugin archive using strict SSRF IP-pinning, zero redirects,
/// hard 16 MiB streaming cap, and strict SHA-256 verification when provided.
pub async fn download_remote_archive(
    url: &str,
    expected_sha256: Option<&str>,
) -> Result<Vec<u8>, String> {
    download_remote_archive_with_policy(url, expected_sha256, remote_download_net_guard_policy())
        .await
}

pub(crate) async fn download_remote_archive_with_policy(
    url: &str,
    expected_sha256: Option<&str>,
    policy: NetGuardPolicy,
) -> Result<Vec<u8>, String> {
    let normalized_expected = match expected_sha256 {
        Some(raw) => Some(normalize_expected_sha256(raw)?),
        None => None,
    };

    let (client, parsed_url) = ValidatedHttpClient::new(policy)
        .prepare_url(url)
        .await
        .map_err(|e| format!("download '{url}': {e}"))?;

    let resp = client
        .get(parsed_url)
        .send()
        .await
        .map_err(|e| format!("download '{url}': {e}"))?;

    if resp.status().is_redirection() {
        return Err(format!(
            "download '{url}' rejected HTTP redirect ({})",
            resp.status().as_u16()
        ));
    }
    if !resp.status().is_success() {
        return Err(format!(
            "download '{url}' failed with HTTP {}",
            resp.status().as_u16()
        ));
    }

    let bytes = read_response_bytes_strict(resp, MAX_REMOTE_ARCHIVE_BYTES)
        .await
        .map_err(|e| format!("read archive '{url}': {e}"))?;

    if let Some(expected) = normalized_expected {
        let actual = sha256_hex(&bytes);
        if actual != expected {
            return Err(format!(
                "SHA-256 verification failed for '{url}': expected {expected}, got {actual}"
            ));
        }
    }

    Ok(bytes)
}

fn remote_download_net_guard_policy() -> NetGuardPolicy {
    NetGuardPolicy::strict()
        .with_timeout(Duration::from_secs(30))
        .with_connect_timeout(Duration::from_secs(10))
        .with_max_response_bytes(MAX_REMOTE_ARCHIVE_BYTES)
        .with_user_agent(format!("agistack-plugins/{}", env!("CARGO_PKG_VERSION")))
}

fn normalize_expected_sha256(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();
    if stripped.len() != 64 || !stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "invalid expected SHA-256 digest '{raw}' (expected 64 lowercase hex characters)"
        ));
    }
    Ok(stripped)
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn split_plugin_spec_version(spec: &str) -> (&str, Option<&str>) {
    // Handle scoped npm-style names like `@scope/pkg@1.2.0` cleanly.
    if let Some(at_pos) = spec.rfind('@') {
        if at_pos > 0 {
            let ver = &spec[at_pos + 1..];
            if !ver.is_empty() && !ver.contains('/') {
                return (&spec[..at_pos], Some(ver));
            }
        }
    }
    (spec, None)
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    async fn spawn_one_shot_http(status_line: &'static str, body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                let header = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&body).await;
                let _ = sock.shutdown().await;
            }
        });
        format!("http://127.0.0.1:{}/pkg.tar.gz", addr.port())
    }

    #[tokio::test]
    async fn production_download_blocks_loopback_and_private_ssrf() {
        for bad in [
            "http://127.0.0.1:9/pkg.tar.gz",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/pkg.tar.gz",
        ] {
            let err = download_remote_archive(bad, None).await.unwrap_err();
            assert!(
                err.contains("SSRF_DENIED"),
                "expected SSRF_DENIED for {bad}, got {err}"
            );
        }
    }

    #[tokio::test]
    async fn download_verifies_sha256_rejects_mismatch_malformed_and_redirects() {
        let payload = b"archive-bytes-ok".to_vec();
        let good_sha = sha256_hex(&payload);
        let test_policy = NetGuardPolicy::strict()
            .with_allow_loopback(true)
            .with_max_response_bytes(MAX_REMOTE_ARCHIVE_BYTES);

        // Matching digest succeeds.
        let url_ok = spawn_one_shot_http("200 OK", payload.clone()).await;
        let downloaded = download_remote_archive_with_policy(
            &url_ok,
            Some(&format!("sha256:{good_sha}")),
            test_policy.clone(),
        )
        .await
        .unwrap();
        assert_eq!(downloaded, payload);

        // Mismatched digest fails closed.
        let url_bad = spawn_one_shot_http("200 OK", payload.clone()).await;
        let bad_sha = "0".repeat(64);
        let err =
            download_remote_archive_with_policy(&url_bad, Some(&bad_sha), test_policy.clone())
                .await
                .unwrap_err();
        assert!(err.contains("SHA-256 verification failed"));

        // Malformed digest fails closed before even making a request.
        let err_malformed = download_remote_archive_with_policy(
            &url_bad,
            Some("not-a-sha256"),
            test_policy.clone(),
        )
        .await
        .unwrap_err();
        assert!(err_malformed.contains("invalid expected SHA-256"));

        // HTTP 302 redirect is rejected.
        let url_redir = spawn_one_shot_http("302 Found", Vec::new()).await;
        let err_redir = download_remote_archive_with_policy(&url_redir, None, test_policy)
            .await
            .unwrap_err();
        assert!(err_redir.contains("redirect"));
    }
}
