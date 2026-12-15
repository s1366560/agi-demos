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

    fn challenge_url(&self, header: &str) -> Result<Url, String> {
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
            &NetGuardPolicy::strict(),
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
            .append_pair("scope", &format!("repository:{}:pull", self.repo));
        Ok(url)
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
    }
}
