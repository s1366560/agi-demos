//! DNS-pinned remote plugin archive resolution and bounded SHA-256 verification.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::market_index::{
    oci::Reference,
    transport::{self, Client, Fetch},
    MAX_PACKAGE,
};
use agistack_net_guard::NetGuardPolicy;
use sha2::{Digest, Sha256};

use crate::manifest::CompatibilityStore;
use crate::market::{MarketSearchQuery, PluginMarketService};

pub const MAX_REMOTE_ARCHIVE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRemotePackage {
    pub expected_plugin_id: Option<String>,
    pub expected_version: Option<String>,
    pub expected_signer_key_id: Option<String>,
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
        self.resolve_remote_download_preferring_index(spec, None)
            .await
    }

    /// Resolve a remote install spec, preferring a specific market index if provided
    /// (for example when updating a plugin installed from `market:<index_id>`).
    pub async fn resolve_remote_download_preferring_index(
        &self,
        spec: &str,
        preferred_index_id: Option<&str>,
    ) -> Result<Option<ResolvedRemotePackage>, String> {
        let trimmed = spec.trim();
        if trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("oci://")
        {
            let tag = if trimmed.starts_with("oci://") {
                Some(Reference::parse(trimmed)?.tag)
            } else {
                let parsed = transport::web_url(trimmed, &NetGuardPolicy::global())?;
                if parsed.query().is_some() {
                    return Err("direct market URL must not contain query credentials".into());
                }
                None
            };
            return Ok(Some(ResolvedRemotePackage {
                expected_plugin_id: None,
                expected_version: tag,
                expected_signer_key_id: None,
                url: trimmed.to_string(),
                expected_sha256: None,
                source_label: format!("url:{trimmed}"),
            }));
        }

        let (plugin_id, wanted_version) = split_plugin_spec_version(trimmed);
        let search_index = |index_filter: Option<String>| async move {
            self.search(
                &MarketSearchQuery {
                    query: Some(plugin_id.to_string()),
                    index_id: index_filter,
                    page: 1,
                    page_size: 50,
                    ..Default::default()
                },
                &BTreeMap::new(),
                &CompatibilityStore::default(),
            )
            .await
        };

        let found = if let Some(pref) = preferred_index_id.filter(|s| !s.trim().is_empty()) {
            let pref_resp = search_index(Some(pref.to_string())).await;
            let pref_hit = pref_resp
                .items
                .into_iter()
                .find(|item| item.id == plugin_id || item.name == plugin_id);
            if pref_hit.is_some() {
                pref_hit
            } else {
                let all_resp = search_index(None).await;
                all_resp
                    .items
                    .into_iter()
                    .find(|item| item.id == plugin_id || item.name == plugin_id)
            }
        } else {
            let resp = search_index(None).await;
            resp.items
                .into_iter()
                .find(|item| item.id == plugin_id || item.name == plugin_id)
        };

        let Some(found) = found else {
            return Ok(None);
        };

        if found.install_spec.is_empty() {
            return Err("DSH metadata is preview-only".into());
        }
        let selected = if let Some(ver) = wanted_version {
            found
                .versions
                .iter()
                .find(|v| v.version == ver)
                .ok_or_else(|| {
                    format!("version '{ver}' of plugin '{plugin_id}' not found in market index")
                })?
        } else {
            let Some(latest) = found
                .versions
                .iter()
                .find(|entry| entry.version == found.version)
                .or_else(|| found.versions.first())
            else {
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
            expected_plugin_id: Some(found.id.clone()),
            expected_version: Some(selected.version.clone()),
            expected_signer_key_id: selected.signer_key_id.clone(),
            url: url.to_string(),
            expected_sha256: selected.sha256.clone(),
            source_label: format!("market:{}", found.index_id),
        }))
    }
}

/// Download bounded legacy archives (16 MiB) or AGI Stack packages (64 MiB).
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
    let sri = expected_sha256.filter(|s| s.starts_with("sha512-") || s.starts_with("sha256-"));
    let normalized_expected = match expected_sha256.filter(|_| sri.is_none()) {
        Some(raw) => Some(normalize_expected_sha256(raw)?),
        None => None,
    };

    let client = Client(policy);
    let bytes = if url.starts_with("oci://") {
        Reference::parse(url)?.download(&client).await?
    } else {
        let limit = if transport::web_url(url, &client.0)?
            .path()
            .ends_with(".agipkg")
        {
            MAX_PACKAGE
        } else {
            MAX_REMOTE_ARCHIVE_BYTES
        };
        client
            .get(url, "application/octet-stream", None, limit)
            .await?
            .body()?
    };

    if let Some(checksum) = sri {
        crate::market_index::npm::integrity(checksum, &bytes)?;
    }
    if let Some(expected) = normalized_expected {
        let actual = sha256_hex(&bytes);
        if actual != expected {
            return Err(format!(
                "SHA-256 verification failed: expected {expected}, got {actual}"
            ));
        }
    }

    Ok(bytes)
}

pub(crate) fn remote_download_net_guard_policy() -> NetGuardPolicy {
    NetGuardPolicy::global()
        .with_timeout(Duration::from_secs(30))
        .with_connect_timeout(Duration::from_secs(10))
        .with_max_response_bytes(MAX_PACKAGE)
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
        agistack_net_guard::with_global_policy_async(
            agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
            || async {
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
            },
        )
        .await;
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
