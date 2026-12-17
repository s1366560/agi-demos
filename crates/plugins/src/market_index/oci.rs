//! OCI distribution v2. Only one plugin layer is acceptable. A registry's
//! challenge cannot redirect credentials to another host or ask for write scope.
use super::{
    read_file, sha256_hex,
    transport::{public_url, web_url, Fetch},
    MAX_PACKAGE,
};
use agistack_net_guard::{url::Url, NetGuardPolicy};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

const MANIFEST: &str =
    "application/vnd.oci.image.manifest.v1+json, application/vnd.oci.artifact.manifest.v1+json";
const TYPE: &str = "application/vnd.agistack.plugin.v2+tar+gzip";

pub(crate) struct Reference {
    origin: String,
    repo: String,
    pub tag: String,
}

impl Reference {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let (registry, rest) = raw
            .strip_prefix("oci://")
            .and_then(|s| s.split_once('/'))
            .ok_or("invalid OCI reference")?;
        let (repo, tag) = rest.rsplit_once(':').ok_or("missing OCI version tag")?;
        if registry.is_empty()
            || !registry
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".:-".contains(&b))
            || repo.split('/').any(|part| {
                part.is_empty()
                    || !part.as_bytes()[0].is_ascii_alphanumeric()
                    || !part.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)
                    })
            })
            || semver::Version::parse(tag).is_err()
            || tag.contains('+')
            || tag.len() > 128
        {
            return Err("invalid OCI registry/repository/version".into());
        }
        let url = public_url(&format!("https://{registry}"))?;
        Ok(Self {
            origin: url.origin().ascii_serialization(),
            repo: repo.into(),
            tag: tag.into(),
        })
    }

    pub fn parse_or_tag(raw: &str, default_tag: &str) -> Result<Self, String> {
        let stripped = raw.strip_prefix("oci://").ok_or("invalid OCI reference")?;
        let has_tag = stripped
            .split_once('/')
            .is_some_and(|(_, rest)| rest.contains(':'));
        if has_tag {
            Self::parse(raw)
        } else {
            Self::parse(&format!("{}:{default_tag}", raw.trim_end_matches('/')))
        }
    }

    fn challenge_url_with_scope(&self, header: &str, actions: &str) -> Result<Url, String> {
        let (scheme, params) = header.split_once(' ').ok_or("invalid OCI challenge")?;
        if !scheme.eq_ignore_ascii_case("bearer") {
            return Err("registry requires configured credentials".into());
        }
        let params = params
            .split(',')
            .filter_map(|pair| pair.trim().split_once('='))
            .map(|(k, v)| (k, v.trim_matches('"')))
            .collect::<BTreeMap<_, _>>();
        let mut url = web_url(
            params.get("realm").ok_or("missing OCI realm")?,
            &NetGuardPolicy::global(),
        )?;
        if url.origin().ascii_serialization() != self.origin
            || url.query().is_some()
            || !matches!(url.path(), "/token" | "/service/token" | "/v2/token")
        {
            return Err("untrusted OCI token endpoint".into());
        }
        if let Some(service) = params.get("service") {
            url.query_pairs_mut().append_pair("service", service);
        }
        url.query_pairs_mut()
            .append_pair("scope", &format!("repository:{}:{actions}", self.repo));
        Ok(url)
    }

    fn challenge_url(&self, header: &str) -> Result<Url, String> {
        self.challenge_url_with_scope(header, "pull")
    }

    pub async fn download(&self, client: &impl Fetch) -> Result<Vec<u8>, String> {
        let mut auth = credentials(&self.origin)?;
        let base = format!("{}/v2/{}", self.origin, self.repo);
        let url = format!("{base}/manifests/{}", self.tag);
        let mut reply = client
            .get(&url, MANIFEST, auth.as_deref(), 1024 * 1024)
            .await?;
        if let Some(challenge) = reply.challenge {
            let endpoint = self.challenge_url(&challenge)?;
            let response = client
                .get(
                    endpoint.as_str(),
                    "application/json",
                    auth.as_deref(),
                    64 * 1024,
                )
                .await?
                .body()?;
            let data: Value =
                serde_json::from_slice(&response).map_err(|_| "invalid registry token response")?;
            let token = data["token"]
                .as_str()
                .or_else(|| data["access_token"].as_str())
                .filter(|s| !s.is_empty())
                .ok_or("missing registry pull token")?;
            auth = Some(format!("Bearer {token}"));
            reply = client
                .get(&url, MANIFEST, auth.as_deref(), 1024 * 1024)
                .await?;
        }
        let manifest: Value =
            serde_json::from_slice(&reply.body()?).map_err(|_| "invalid OCI manifest")?;
        let layers = manifest
            .get("layers")
            .or_else(|| manifest.get("blobs"))
            .and_then(Value::as_array)
            .ok_or("missing OCI layers")?;
        if manifest["schemaVersion"] != 2 || layers.len() != 1 || layers[0]["mediaType"] != TYPE {
            return Err("unsupported OCI schema or plugin media type".into());
        }
        let digest = layers[0]["digest"]
            .as_str()
            .and_then(|v| v.strip_prefix("sha256:"))
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("invalid OCI layer digest")?;
        let size = layers[0]["size"]
            .as_u64()
            .filter(|n| (1..=MAX_PACKAGE as u64).contains(n))
            .ok_or("invalid OCI layer size")? as usize;
        let bytes = client
            .get(
                &format!("{base}/blobs/sha256:{digest}"),
                TYPE,
                auth.as_deref(),
                size,
            )
            .await?
            .body()?;
        if bytes.len() != size {
            return Err("OCI layer size mismatch".into());
        }
        if sha256_hex(&bytes) != digest {
            return Err("OCI layer digest mismatch".into());
        }
        Ok(bytes)
    }

    /// Push a verified, signed `.agipkg` archive to an OCI Distribution v2 registry.
    pub async fn push(&self, package_bytes: &[u8]) -> Result<String, String> {
        let policy = crate::market_download::remote_download_net_guard_policy();
        self.push_with_policy(package_bytes, policy, credentials(&self.origin)?)
            .await
    }

    pub(crate) async fn push_with_policy(
        &self,
        package_bytes: &[u8],
        policy: NetGuardPolicy,
        initial_auth: Option<String>,
    ) -> Result<String, String> {
        let verified = crate::agipkg::verify(package_bytes, None)?;
        if verified.signer_key_id.is_none() {
            return Err("refusing to push unsigned .agipkg to OCI registry".into());
        }
        if verified.manifest.version != self.tag {
            return Err(format!(
                "OCI tag '{}' does not match package version '{}'",
                self.tag, verified.manifest.version
            ));
        }

        let guard = agistack_net_guard::ValidatedHttpClient::new(policy.clone());
        let base = format!("{}/v2/{}", self.origin, self.repo);
        let mut auth = initial_auth;

        let empty_config = b"{}";
        let config_digest = sha256_hex(empty_config);
        let layer_digest = sha256_hex(package_bytes);

        auth = upload_blob_if_missing(
            self,
            &guard,
            &policy,
            &base,
            &config_digest,
            empty_config,
            auth,
        )
        .await?;
        auth = upload_blob_if_missing(
            self,
            &guard,
            &policy,
            &base,
            &layer_digest,
            package_bytes,
            auth,
        )
        .await?;

        let manifest_doc = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "artifactType": "application/vnd.agistack.plugin.v2",
            "config": {
                "mediaType": "application/vnd.oci.empty.v1+json",
                "digest": format!("sha256:{config_digest}"),
                "size": empty_config.len(),
            },
            "layers": [
                {
                    "mediaType": TYPE,
                    "digest": format!("sha256:{layer_digest}"),
                    "size": package_bytes.len(),
                }
            ],
            "annotations": {
                "org.opencontainers.image.title": verified.manifest.id,
                "org.opencontainers.image.version": verified.manifest.version,
            }
        });
        let manifest_bytes =
            serde_json::to_vec(&manifest_doc).map_err(|e| format!("encode OCI manifest: {e}"))?;
        let manifest_url = format!("{base}/manifests/{}", self.tag);
        let resp = send_authed(
            &guard,
            agistack_net_guard::reqwest::Method::PUT,
            &manifest_url,
            auth.as_deref(),
            Some("application/vnd.oci.image.manifest.v1+json"),
            Some(manifest_bytes),
        )
        .await?;
        if !resp.status().is_success() {
            return Err(format!(
                "OCI manifest push failed with HTTP {}",
                resp.status().as_u16()
            ));
        }

        let host_part = self
            .origin
            .strip_prefix("https://")
            .or_else(|| self.origin.strip_prefix("http://"))
            .unwrap_or(&self.origin);
        Ok(format!("oci://{host_part}/{}:{}", self.repo, self.tag))
    }
}

async fn send_authed(
    guard: &agistack_net_guard::ValidatedHttpClient,
    method: agistack_net_guard::reqwest::Method,
    raw_url: &str,
    auth: Option<&str>,
    content_type: Option<&str>,
    body: Option<Vec<u8>>,
) -> Result<agistack_net_guard::reqwest::Response, String> {
    use agistack_net_guard::reqwest::header;
    let (client, target) = guard
        .prepare_url(raw_url)
        .await
        .map_err(|e| format!("OCI request {raw_url}: {e}"))?;
    let mut req = client.request(method, target);
    if let Some(value) = auth {
        let mut hv =
            header::HeaderValue::from_str(value).map_err(|_| "invalid OCI authorization header")?;
        hv.set_sensitive(true);
        req = req.header(header::AUTHORIZATION, hv);
    }
    if let Some(ct) = content_type {
        req = req.header(header::CONTENT_TYPE, ct);
    }
    if let Some(bytes) = body {
        req = req.body(bytes);
    }
    req.send().await.map_err(|e| e.without_url().to_string())
}

async fn exchange_push_token(
    reference: &Reference,
    guard: &agistack_net_guard::ValidatedHttpClient,
    challenge: &str,
    auth: Option<&str>,
) -> Result<String, String> {
    let endpoint = reference.challenge_url_with_scope(challenge, "pull,push")?;
    let resp = send_authed(
        guard,
        agistack_net_guard::reqwest::Method::GET,
        endpoint.as_str(),
        auth,
        None,
        None,
    )
    .await?;
    if !resp.status().is_success() {
        return Err(format!(
            "OCI push token exchange failed with HTTP {}",
            resp.status().as_u16()
        ));
    }
    let data: Value = agistack_net_guard::read_response_json_strict(resp, 64 * 1024)
        .await
        .map_err(|_| "invalid OCI token response")?;
    let token = data["token"]
        .as_str()
        .or_else(|| data["access_token"].as_str())
        .filter(|s| !s.is_empty())
        .ok_or("missing OCI push token")?;
    Ok(format!("Bearer {token}"))
}

async fn upload_blob_if_missing(
    reference: &Reference,
    guard: &agistack_net_guard::ValidatedHttpClient,
    policy: &NetGuardPolicy,
    base: &str,
    digest: &str,
    bytes: &[u8],
    mut auth: Option<String>,
) -> Result<Option<String>, String> {
    use agistack_net_guard::reqwest::{header, Method};

    let head_url = format!("{base}/blobs/sha256:{digest}");
    let mut head = send_authed(guard, Method::HEAD, &head_url, auth.as_deref(), None, None).await?;
    if head.status().as_u16() == 401 {
        let challenge = head
            .headers()
            .get(header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
            .ok_or("missing OCI push challenge")?
            .to_owned();
        auth = Some(exchange_push_token(reference, guard, &challenge, auth.as_deref()).await?);
        head = send_authed(guard, Method::HEAD, &head_url, auth.as_deref(), None, None).await?;
    }
    if head.status().is_success() {
        return Ok(auth);
    }

    let start_url = format!("{base}/blobs/uploads/");
    let start = send_authed(guard, Method::POST, &start_url, auth.as_deref(), None, None).await?;
    if !matches!(start.status().as_u16(), 201 | 202) {
        return Err(format!(
            "OCI blob upload init failed with HTTP {}",
            start.status().as_u16()
        ));
    }
    let location = start
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or("missing OCI upload Location header")?;
    let origin_url = Url::parse(&reference.origin).map_err(|e| e.to_string())?;
    let mut upload_url = origin_url
        .join(location)
        .map_err(|_| "invalid OCI upload Location")?;
    web_url(upload_url.as_str(), policy)?;
    if upload_url.origin().ascii_serialization() != reference.origin {
        return Err("refusing cross-origin OCI blob upload redirect".into());
    }
    upload_url
        .query_pairs_mut()
        .append_pair("digest", &format!("sha256:{digest}"));

    let put = send_authed(
        guard,
        Method::PUT,
        upload_url.as_str(),
        auth.as_deref(),
        Some("application/octet-stream"),
        Some(bytes.to_vec()),
    )
    .await?;
    if !matches!(put.status().as_u16(), 200..=202) {
        return Err(format!(
            "OCI blob upload PUT failed with HTTP {}",
            put.status().as_u16()
        ));
    }
    Ok(auth)
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Credential {
    Bearer { bearer: String },
    Basic { username: String, password: String },
}

fn credentials(origin: &str) -> Result<Option<String>, String> {
    let Some(path) = std::env::var_os("AGISTACK_OCI_AUTH_FILE") else {
        return Ok(None);
    };
    let mut data: BTreeMap<String, Credential> =
        serde_json::from_slice(&read_file(Path::new(&path), 1024 * 1024)?)
            .map_err(|_| "invalid OCI credentials file")?;
    Ok(data.remove(origin).map(|auth| match auth {
        Credential::Bearer { bearer } => format!("Bearer {bearer}"),
        Credential::Basic { username, password } => format!(
            "Basic {}",
            STANDARD.encode(format!("{username}:{password}"))
        ),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_cannot_steal_auth_or_grant_push_access() {
        let origin = Reference::parse("oci://registry.example/acme/sample:1.0.0").unwrap();
        for realm in [
            "https://attacker.example/token",
            "http://registry.example/token",
            "https://registry.example/debug",
            "https://registry.example/token?scope=push",
            "https://user@registry.example/token",
        ] {
            assert!(origin
                .challenge_url(&format!(r#"Bearer realm="{realm}""#))
                .is_err());
        }
        let url=origin.challenge_url(r#"Bearer realm="https://registry.example/service/token",service="harbor-registry",scope="repository:admin:*""#).unwrap();
        let pairs = url.query_pairs().collect::<BTreeMap<_, _>>();
        assert_eq!(pairs["scope"], "repository:acme/sample:pull");
        assert_eq!(pairs["service"], "harbor-registry");

        let push_url = origin
            .challenge_url_with_scope(
                r#"Bearer realm="https://registry.example/service/token",service="harbor-registry""#,
                "pull,push",
            )
            .unwrap();
        let push_pairs = push_url.query_pairs().collect::<BTreeMap<_, _>>();
        assert_eq!(push_pairs["scope"], "repository:acme/sample:pull,push");
    }

    #[test]
    fn parse_or_tag_appends_default_version_when_tag_omitted() {
        let r = Reference::parse_or_tag("oci://ghcr.io/acme/demo", "1.2.3").unwrap();
        assert_eq!(r.tag, "1.2.3");
        assert_eq!(r.repo, "acme/demo");
        let r2 = Reference::parse_or_tag("oci://ghcr.io/acme/demo:2.0.0", "1.2.3").unwrap();
        assert_eq!(r2.tag, "2.0.0");
    }

    #[tokio::test]
    async fn push_uploads_blobs_and_manifest_to_oci_v2_registry() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        std::fs::create_dir_all(&stage).unwrap();
        let manifest = agistack_runtime::PluginManifestV2::new(
            "acme.push",
            "Push Demo",
            "1.0.0",
            agistack_runtime::PluginRuntimeKind::Declarative,
        );
        std::fs::write(
            stage.join("agistack-plugin.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let pkg = dir.path().join("acme.push-1.0.0.agipkg");
        let key = dir.path().join("pub.key");
        crate::agipkg::pack(&stage, &pkg).unwrap();
        crate::agipkg::keygen(&key).unwrap();
        crate::agipkg::sign(&pkg, &key).unwrap();
        let bytes = std::fs::read(&pkg).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let mut seen_methods = Vec::new();
            // Expect: HEAD config (404), POST upload, PUT config, HEAD layer (404), POST upload, PUT layer, PUT manifest
            for _ in 0..7 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 64 * 1024];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or_default().to_owned();
                let method = first_line.split_whitespace().next().unwrap_or_default();
                let path = first_line.split_whitespace().nth(1).unwrap_or_default();
                seen_methods.push(format!("{method} {path}"));
                let resp = if method == "HEAD" {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                } else if method == "POST" {
                    "HTTP/1.1 202 Accepted\r\nLocation: /v2/acme/push/blobs/uploads/u1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                } else {
                    "HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
                let _ = sock.shutdown().await;
            }
            seen_methods
        });

        let reference = Reference {
            origin: format!("http://127.0.0.1:{}", addr.port()),
            repo: "acme/push".into(),
            tag: "1.0.0".into(),
        };
        let policy = NetGuardPolicy::strict()
            .with_allow_loopback(true)
            .with_max_response_bytes(MAX_PACKAGE);
        let pushed = reference
            .push_with_policy(&bytes, policy, Some("Bearer test-token".into()))
            .await
            .unwrap();
        assert_eq!(
            pushed,
            format!("oci://127.0.0.1:{}/acme/push:1.0.0", addr.port())
        );
        let methods = server.await.unwrap();
        assert!(methods
            .iter()
            .any(|m| m.starts_with("PUT /v2/acme/push/manifests/1.0.0")));
    }
}
