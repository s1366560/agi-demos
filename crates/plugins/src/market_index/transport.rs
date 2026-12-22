//! The same DNS-pinned, bounded GET transport is used by the generator and installer.
use crate::market::errors;
use agistack_net_guard::{
    read_response_bytes_strict,
    reqwest::{self, header},
    url::Url,
    validate_url_static, NetGuardPolicy, ValidatedHttpClient,
};

pub(crate) struct Reply {
    pub bytes: Vec<u8>,
    pub challenge: Option<String>,
}

impl Reply {
    pub fn body(self) -> Result<Vec<u8>, String> {
        if self.challenge.is_some() {
            return Err("market request requires credentials".into());
        }
        Ok(self.bytes)
    }
}

#[async_trait::async_trait]
pub(crate) trait Fetch: Sync {
    async fn get(
        &self,
        url: &str,
        accept: &str,
        auth: Option<&str>,
        limit: usize,
    ) -> Result<Reply, String>;
}

pub(crate) struct Client(pub NetGuardPolicy);

pub(crate) fn web_url(raw: &str, policy: &NetGuardPolicy) -> Result<Url, String> {
    let url = validate_url_static(raw, policy).map_err(|e| errors::guard(raw, e))?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err("market URL must not contain credentials or fragment".into());
    }
    Ok(url)
}

pub(super) fn public_url(raw: &str) -> Result<Url, String> {
    let url = web_url(raw, &NetGuardPolicy::global())?;
    if url.scheme() != "https" || url.query().is_some() {
        return Err("public artifact requires a stable HTTPS URL without query".into());
    }
    Ok(url)
}

// A signed CDN location is acceptable for a release asset or an OCI blob
// only. Registry tokens, manifest requests and release API calls never follow.
pub(super) fn approved_cdn(origin: &Url, target: &Url) -> bool {
    if [origin, target]
        .iter()
        .any(|u| u.scheme() != "https" || u.port().is_some())
    {
        return false;
    }
    let (Some(host), Some(cdn)) = (origin.host_str(), target.host_str()) else {
        return false;
    };
    if host == "github.com" {
        return origin.path().contains("/releases/download/")
            && origin.path().ends_with(".agipkg")
            && cdn == "release-assets.githubusercontent.com";
    }
    if !origin.path().starts_with("/v2/") || !origin.path().contains("/blobs/sha256:") {
        return false;
    }
    if host == "ghcr.io" {
        return cdn == "pkg-containers.githubusercontent.com";
    }
    let Some((account, region)) = host
        .strip_suffix(".amazonaws.com")
        .and_then(|s| s.split_once(".dkr.ecr."))
    else {
        return false;
    };
    if account.len() != 12
        || !account.bytes().all(|b| b.is_ascii_digit())
        || region.contains('.')
        || region.is_empty()
    {
        return false;
    }
    ["s3.", "s3-"].iter().any(|service| {
        let expected = format!("{service}{region}.amazonaws.com");
        cdn == expected || cdn.ends_with(&format!(".{expected}"))
    })
}

fn artifact_redirect(origin: &Url, raw: &str, policy: &NetGuardPolicy) -> Result<Url, String> {
    let target = Url::parse(raw).map_err(|_| "unsafe artifact redirect")?;
    if !approved_cdn(origin, &target)
        || !target.username().is_empty()
        || target.password().is_some()
        || target.fragment().is_some()
    {
        return Err("market request rejected HTTP redirect".into());
    }
    // The provider and CDN are trusted for this hop. Keep the policy denial
    // actionable without ever displaying the signed URL.
    web_url(raw, policy)
}

// Only retry idempotent archive GETs. Reuse the validated client and pinned
// destination. Redirect, body, signature and digest checks stay outside the loop.
async fn send_get(
    request: reqwest::RequestBuilder,
    archive: bool,
) -> Result<reqwest::Response, reqwest::Error> {
    if archive {
        for delay in [250, 750] {
            let Some(attempt) = request.try_clone() else {
                break;
            };
            match attempt.send().await {
                Err(e) if e.is_connect() || e.is_timeout() || e.is_request() => {}
                Ok(r) if matches!(r.status().as_u16(), 502..=504) => {}
                result => return result,
            }
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
    }
    request.send().await
}

#[async_trait::async_trait]
impl Fetch for Client {
    async fn get(
        &self,
        raw: &str,
        accept: &str,
        auth: Option<&str>,
        limit: usize,
    ) -> Result<Reply, String> {
        let url = web_url(raw, &self.0)?;
        let guard = ValidatedHttpClient::new(self.0.clone());
        let (http, target) = guard
            .prepare_url(url.as_str())
            .await
            .map_err(|e| errors::guard(raw, e))?;
        let mut request = http.get(target).header(header::ACCEPT, accept);
        if let Some(value) = auth {
            if url.scheme() != "https" {
                return Err("refusing non-HTTPS credentials".into());
            }
            let mut value = header::HeaderValue::from_str(value)
                .map_err(|_| "invalid registry authorization")?;
            value.set_sensitive(true);
            request = request.header(header::AUTHORIZATION, value);
        }
        let archive = auth.is_none() && accept == "application/octet-stream";
        let mut reply = send_get(request, archive)
            .await
            .map_err(|_| errors::unavailable(raw))?;
        // Pin the CDN separately and omit the source credentials.
        if reply.status().is_redirection() {
            let redirect = reply
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or("missing artifact redirect")?;
            let cdn = artifact_redirect(&url, redirect, &self.0)?;
            let (http, target) = guard
                .prepare_url(cdn.as_str())
                .await
                .map_err(|e| errors::guard(cdn.as_str(), e))?;
            reply = send_get(http.get(target), archive)
                .await
                .map_err(|_| errors::unavailable(cdn.as_str()))?;
        }
        if reply.status().is_redirection() {
            return Err("market request rejected HTTP redirect".into());
        }
        if reply.status().as_u16() == 401 {
            let challenge = reply
                .headers()
                .get(header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok())
                .ok_or("missing registry challenge")?;
            return Ok(Reply {
                bytes: vec![],
                challenge: Some(challenge.into()),
            });
        }
        if !reply.status().is_success() {
            return Err(format!(
                "{} HTTP {}",
                errors::unavailable(reply.url().as_str()),
                reply.status().as_u16()
            ));
        }
        let bytes = read_response_bytes_strict(reply, limit)
            .await
            .map_err(|_| "market response exceeds budget or unreadable")?;
        Ok(Reply {
            bytes,
            challenge: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_cdn_denial_names_only_the_blocked_host() {
        let origin =
            Url::parse("https://github.com/org/repo/releases/download/v1/a.agipkg").unwrap();
        let mut policy = NetGuardPolicy::strict();
        policy.allowed_hosts = vec!["github.com".into()];
        let err = artifact_redirect(
            &origin,
            "https://release-assets.githubusercontent.com/asset?signature=private",
            &policy,
        )
        .unwrap_err();
        assert!(err.starts_with("MARKET_NETWORK_DENIED: release-assets.githubusercontent.com "));
        assert!(!err.contains("private"));
        for raw in [
            "https://other.example/asset?signature=private",
            "https://user:private@release-assets.githubusercontent.com/asset",
            "https://release-assets.githubusercontent.com/asset#private",
        ] {
            assert_eq!(
                artifact_redirect(&origin, raw, &policy).unwrap_err(),
                "market request rejected HTTP redirect"
            );
        }
    }
}
