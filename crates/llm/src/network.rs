//! Per-host model policy. The router holds the writer. Existing clients carry
//! a non-serializable reader, so requests and retries see new grants immediately.

use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock, Weak},
    time::Duration,
};

use agistack_core::{
    agent::session::ModelNetworkError,
    ports::{CoreError, CoreResult},
};
use agistack_net_guard::{
    is_synthetic_ip, synthetic_dns_domain, url::Url, validate_and_resolve, validate_url_static,
    NetGuardError, NetGuardPolicy,
};

use crate::config::LlmProviderConfig;

#[derive(Default)]
struct Rules {
    revoked: bool,
    // Only this map owns strong references. In-flight lookups check a weak
    // token for the original grant, even after a subsequent re-authorization.
    grants: BTreeMap<(String, String), Arc<()>>,
}

/// One handle per router instance. A revoked handle cannot be reactivated.
#[derive(Clone, Default)]
pub struct NetworkPolicy(Arc<RwLock<Rules>>);

impl std::fmt::Debug for NetworkPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkPolicy").finish_non_exhaustive()
    }
}

impl NetworkPolicy {
    /// Publish a committed set of exact provider and domain pairs.
    pub fn replace(&self, entries: impl IntoIterator<Item = (String, String)>) {
        let mut rules = self.0.write().unwrap_or_else(|e| e.into_inner());
        if rules.revoked {
            return;
        }
        rules.grants = entries
            .into_iter()
            .map(|(provider, host)| {
                let key = (provider, host.to_ascii_lowercase());
                let token = rules.grants.get(&key).cloned().unwrap_or_default();
                (key, token)
            })
            .collect();
    }

    /// Invalidate every client and pending grant on plugin unload.
    pub fn revoke(&self) {
        let mut rules = self.0.write().unwrap_or_else(|e| e.into_inner());
        rules.revoked = true;
        rules.grants.clear();
    }
}

#[derive(Clone, Debug)]
pub(crate) struct NetworkBinding {
    provider: String,
    policy: NetworkPolicy,
}

impl LlmProviderConfig {
    pub fn with_network_policy(mut self, provider: &str, policy: &NetworkPolicy) -> Self {
        self.network = Some(NetworkBinding {
            provider: provider.to_string(),
            policy: policy.clone(),
        });
        self
    }

    pub(crate) fn network_error(&self, code: &'static str) -> CoreError {
        let provider = self
            .network
            .as_ref()
            .map(|n| n.provider.as_str())
            .filter(|provider| {
                (1..=64).contains(&provider.len())
                    && provider.bytes().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_')
                    })
            })
            .unwrap_or("unknown");
        CoreError::ModelNetwork(ModelNetworkError {
            provider: provider.into(),
            code: code.into(),
            diagnostic_id: format!("NET-{:016X}", uuid::Uuid::new_v4().as_u128() >> 64),
        })
    }

    pub(crate) fn guard_error(&self, err: NetGuardError) -> CoreError {
        match guard_code(&err) {
            Some(code) => self.network_error(code),
            None => CoreError::Llm("model HTTP client unavailable".into()),
        }
    }
}

impl NetworkBinding {
    fn grant(&self, url: &Url) -> Option<Weak<()>> {
        let domain = synthetic_dns_domain(url)?;
        let rules = self.policy.0.read().ok()?;
        rules
            .grants
            .get(&(self.provider.clone(), domain.to_owned()))
            .map(Arc::downgrade)
    }

    fn active(&self) -> bool {
        self.policy.0.read().is_ok_and(|s| !s.revoked)
    }
}

fn guard_code(err: &NetGuardError) -> Option<&'static str> {
    Some(match err {
        NetGuardError::SyntheticDns => "synthetic",
        NetGuardError::MixedDns => "mixed",
        NetGuardError::DnsLookupFailed { .. } | NetGuardError::NoResolvedAddresses { .. } => {
            "dns_error"
        }
        NetGuardError::BlockedHost { .. }
        | NetGuardError::BlockedIp { .. }
        | NetGuardError::RedirectsDisallowed => "denied",
        NetGuardError::MissingHost
        | NetGuardError::InvalidUrl(_)
        | NetGuardError::DisallowedScheme(_) => "invalid",
        _ => return None,
    })
}

pub(crate) struct RequestPermit<'a> {
    config: &'a LlmProviderConfig,
    token: Option<Weak<()>>,
}

impl<'a> RequestPermit<'a> {
    pub(crate) fn acquire(
        config: &'a LlmProviderConfig,
        url: &str,
        policy: &mut NetGuardPolicy,
    ) -> CoreResult<Self> {
        let parsed = validate_url_static(url, policy).map_err(|e| config.guard_error(e))?;
        let mut permit = Self {
            config,
            token: None,
        };
        if let Some(binding) = &config.network {
            if policy.synthetic_dns_host.is_none() {
                permit.token = binding.grant(&parsed);
                if permit.token.is_some() {
                    policy.synthetic_dns_host = parsed.domain().map(str::to_owned);
                }
            }
        }
        permit.check()?;
        Ok(permit)
    }

    pub(crate) fn check(&self) -> CoreResult<()> {
        if self.config.network.as_ref().is_some_and(|v| !v.active())
            || self.token.as_ref().is_some_and(|v| v.strong_count() == 0)
        {
            return Err(self.config.network_error("revoked"));
        }
        Ok(())
    }
}

/// Non-sensitive DNS classification. Never authorizes a subsequent connection.
#[derive(Clone, Debug)]
pub struct NetworkDiagnosis {
    pub kind: &'static str,
    pub addresses: Vec<String>,
}

/// Inspect a saved model endpoint without issuing HTTP requests or using
/// provider credentials. Every real request independently resolves and pins.
pub async fn diagnose_network(base_url: &str, allow_loopback: bool) -> NetworkDiagnosis {
    let mut policy = NetGuardPolicy::strict()
        .with_allow_loopback(allow_loopback)
        .with_connect_timeout(Duration::from_secs(8));
    if let Ok(url) = validate_url_static(base_url, &policy) {
        policy.synthetic_dns_host = synthetic_dns_domain(&url).map(str::to_owned);
    }
    match validate_and_resolve(base_url, &policy).await {
        Ok(target) => {
            let addrs = target.addrs();
            let kind = if addrs.iter().all(|a| is_synthetic_ip(a.ip())) {
                "synthetic"
            } else if addrs
                .iter()
                .any(|a| a.ip().is_loopback() || a.ip().to_canonical().is_loopback())
            {
                "local"
            } else {
                "public"
            };
            let addresses = if kind == "local" {
                vec![]
            } else {
                addrs.iter().take(8).map(|a| a.ip().to_string()).collect()
            };
            NetworkDiagnosis { kind, addresses }
        }
        Err(e) => NetworkDiagnosis {
            kind: guard_code(&e).unwrap_or("invalid"),
            addresses: vec![],
        },
    }
}

#[cfg(test)]
#[path = "network_tests.rs"]
mod tests;
