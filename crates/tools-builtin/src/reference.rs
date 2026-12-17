//! Public, user-initiated library imports share the web_fetch network guard.
use agistack_core::ports::{CoreError, CoreResult};
use agistack_net_guard::{
    read_response_bytes_strict, reqwest, NetGuardPolicy, ValidatedHttpClient,
};
use reqwest::{header::CONTENT_TYPE, Url};
use std::time::Duration;

const CAP: usize = 128 * 1024;
const FAKE_DNS_HOSTS: &str = "AGISTACK_BOT_REFERENCE_FAKE_DNS_HOSTS";

fn denied() -> CoreError {
    // No URL, credential, query parameter, or upstream body leaves this boundary on error.
    CoreError::Tool(
        "A public HTTPS URL with a UTF-8 text response up to 128 KiB is required".into(),
    )
}

fn check_headers(status: u16, content_type: &str, length: Option<u64>) -> CoreResult<()> {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let textual = mime
        .strip_prefix("text/")
        .is_some_and(|part| !part.is_empty())
        || matches!(
            mime.as_str(),
            "application/json"
                | "application/ld+json"
                | "application/xml"
                | "application/xhtml+xml"
        );
    if status != 200 || !textual || length.is_some_and(|n| n > CAP as u64) {
        return Err(denied());
    }
    Ok(())
}

fn decode(body: Vec<u8>) -> CoreResult<String> {
    if body.len() > CAP
        || body
            .iter()
            .any(|b| b.is_ascii_control() && !matches!(*b, b'\n' | b'\t' | b'\r' | 12))
    {
        return Err(denied());
    }
    let text = String::from_utf8(body).map_err(|_| denied())?;
    if text.trim().is_empty() {
        return Err(denied());
    }
    Ok(text)
}

fn parse_source(source: &str) -> CoreResult<Url> {
    if source.len() > 4096 || source.chars().any(|c| c.is_control() || c == '\\') {
        return Err(denied());
    }
    let url = Url::parse(source).map_err(|_| denied())?;
    // The URL parser canonicalizes IDNs and recognizes alternate numeric IP
    // spellings. Only DNS names can be used for public library references.
    let host = url.domain().ok_or_else(denied)?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || host.len() > 253
        || !host.contains('.')
        || [".local", ".localdomain", ".home.arpa"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
        || host.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(denied());
    }
    Ok(url)
}

// Only a host administrator can opt a DNS name into the special resolution
// policy. Never derive this list from a URL, request body or Bot definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DnsPolicy {
    PublicOnly,
    AllowFakeDns,
}
fn dns_policy(url: &Url, configured: &str) -> DnsPolicy {
    if url.domain().is_some_and(|host| {
        configured
            .split(',')
            .any(|name| name.trim().eq_ignore_ascii_case(host))
    }) {
        DnsPolicy::AllowFakeDns
    } else {
        DnsPolicy::PublicOnly
    }
}

async fn fetch(source: &str) -> CoreResult<String> {
    let url = parse_source(source)?;
    let policy = dns_policy(&url, &std::env::var(FAKE_DNS_HOSTS).unwrap_or_default());
    let mut guard = NetGuardPolicy::global().with_max_response_bytes(CAP);
    if policy == DnsPolicy::AllowFakeDns && !guard.allow_synthetic_dns {
        guard = guard.with_synthetic_dns_host(url.domain().ok_or_else(denied)?);
    }
    let (client, pinned) = ValidatedHttpClient::new(guard)
        .prepare_url(url.as_str())
        .await
        .map_err(|_| denied())?;
    let response = client.get(pinned).send().await.map_err(|_| denied())?;
    let mime = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(denied)?;
    check_headers(response.status().as_u16(), mime, response.content_length())?;
    let body = read_response_bytes_strict(response, CAP)
        .await
        .map_err(|_| denied())?;
    decode(body)
}

/// Fetch an explicitly submitted link. The timeout also covers DNS resolution.
/// No cookies, arbitrary headers, credentials, redirects or proxy are accepted.
/// `AGISTACK_BOT_REFERENCE_FAKE_DNS_HOSTS` optionally lists comma-separated
/// exact DNS names for hosts using a 198.18.0.0/15 synthetic DNS resolver.
pub async fn fetch_public_reference(url: &str) -> CoreResult<String> {
    tokio::time::timeout(Duration::from_secs(20), fetch(url))
        .await
        .map_err(|_| denied())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_dns_is_opt_in_for_exact_names_only() {
        let url = parse_source("https://docs.example.org:443/path").unwrap();
        assert_eq!(
            dns_policy(&url, "other.example.org, DoCs.Example.Org "),
            DnsPolicy::AllowFakeDns
        );
        for value in [
            "",
            "*",
            "*.example.org",
            "example.org",
            "docs.example.org.evil",
            "https://docs.example.org",
            "docs.example.org:443",
            "198.18.0.1",
        ] {
            assert_eq!(dns_policy(&url, value), DnsPolicy::PublicOnly);
        }
        for invalid in [
            "http://docs.example.org",
            "https://docs.example.org:8443",
            "https://user:password@docs.example.org",
            "https://*.example.org/",
            "https://example..org/",
            "https://198.18.0.1",
            "https://8.8.8.8",
            "https://[2606:4700:4700::1111]",
        ] {
            assert!(parse_source(invalid).is_err());
        }
    }

    #[tokio::test]
    async fn public_import_blocks_private_destinations_and_credentials() {
        for url in [
            "http://example.com/",
            "file:///tmp/page",
            "https://localhost./test",
            "https://user:secret@example.org",
            "https://name@example.org",
            "https://10.0.0.1",
            "https://[::1]",
            "https://[::ffff:7f00:1]",
            "https://2130706433",
            "https://169.254.169.254/latest",
            "https://[64:ff9b::7f00:1]",
            "https://[2002:7f00:1::]",
            "https://0.0.0.1",
            "https://255.255.255.255",
            "https://not-a-public-name/",
            "https://console.local/",
            "https://local.internal./",
            "https://shard.localhost./",
        ] {
            assert!(
                fetch_public_reference(url).await.is_err(),
                "should reject {url}"
            );
        }
    }

    #[test]
    fn refuses_redirects_truncation_binary_and_invalid_utf8() {
        assert!(check_headers(200, "text/html; charset=utf-8", Some(CAP as u64)).is_ok());
        assert!(check_headers(200, "APPLICATION/JSON", None).is_ok());
        assert!(check_headers(200, "application/octet-stream", None).is_err());
        assert!(check_headers(200, "text/plain", Some(CAP as u64 + 1)).is_err());
        assert!(check_headers(302, "text/plain", None).is_err());
        assert!(check_headers(206, "text/plain", None).is_err());
        assert!(decode(vec![0, 1]).is_err());
        assert!(decode(vec![255, 255]).is_err());
        assert!(decode(vec![b'x'; CAP + 1]).is_err());
        assert_eq!(
            decode("表格\n123".as_bytes().to_vec()).unwrap(),
            "表格\n123"
        );
    }
}
