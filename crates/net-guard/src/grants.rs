//! Synthetic DNS exceptions select a single outbound purpose. They never change
//! the global IP classification or provide a grant for an address literal.
use crate::{synthetic_dns_domain, GlobalNetworkPolicyConfig, NetGuardPolicy, NetworkPolicyMode};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use url::Url;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NetworkPurpose {
    #[default]
    General,
    Market,
    WebFetch,
    Mcp,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SyntheticDnsGrants {
    pub market: Vec<String>,
    pub web_fetch: Vec<String>,
    pub mcp: Vec<String>,
}

impl SyntheticDnsGrants {
    pub fn is_empty(&self) -> bool {
        self.market.is_empty() && self.web_fetch.is_empty() && self.mcp.is_empty()
    }

    pub(crate) fn normalize(&mut self) -> Result<(), String> {
        for (scope, hosts) in [
            ("market", &mut self.market),
            ("web_fetch", &mut self.web_fetch),
            ("mcp", &mut self.mcp),
        ] {
            if hosts.len() > 64 {
                return Err(format!("synthetic_dns_grants.{scope}: at most 64 domains"));
            }
            for host in hosts.iter_mut() {
                let name = host.trim().to_ascii_lowercase();
                if name.len() > 253
                    || !name.is_ascii()
                    || Url::parse(&format!("https://{name}/"))
                        .ok()
                        .is_none_or(|url| synthetic_dns_domain(&url) != Some(name.as_str()))
                {
                    return Err(format!(
                        "synthetic_dns_grants.{scope}: expected an exact DNS domain"
                    ));
                }
                *host = name;
            }
            hosts.sort_unstable();
            hosts.dedup();
        }
        Ok(())
    }
}

const OFFICIAL_MARKET: [&str; 3] = [
    "s1366560.github.io",
    "github.com",
    "release-assets.githubusercontent.com",
];
static DEV_MARKET: OnceLock<()> = OnceLock::new();

/// Only the Host bootstrap may opt in after validating a loopback Cloud bind.
/// This process-local overlay is deliberately absent from the persisted policy.
pub fn enable_dev_market_fake_dns() {
    DEV_MARKET.get_or_init(|| ());
}

pub fn dev_market_fake_dns_enabled() -> bool {
    DEV_MARKET.get().is_some()
}

impl NetGuardPolicy {
    pub fn global_for(purpose: NetworkPurpose) -> Self {
        crate::global_policy_config().for_purpose(purpose)
    }
}

impl GlobalNetworkPolicyConfig {
    pub fn for_purpose(&self, purpose: NetworkPurpose) -> NetGuardPolicy {
        self.scoped_policy(purpose, dev_market_fake_dns_enabled())
    }

    pub(crate) fn scoped_policy(
        &self,
        purpose: NetworkPurpose,
        development: bool,
    ) -> NetGuardPolicy {
        let mut policy = self.to_net_guard_policy();
        policy.purpose = purpose;
        if self.mode == NetworkPolicyMode::Custom {
            policy.synthetic_dns_hosts = match purpose {
                NetworkPurpose::Market => self.synthetic_dns_grants.market.clone(),
                NetworkPurpose::WebFetch => self.synthetic_dns_grants.web_fetch.clone(),
                NetworkPurpose::Mcp => self.synthetic_dns_grants.mcp.clone(),
                NetworkPurpose::General => Vec::new(),
            };
        }
        if development && purpose == NetworkPurpose::Market {
            policy
                .synthetic_dns_hosts
                .extend(OFFICIAL_MARKET.map(str::to_owned));
        }
        if !policy.synthetic_dns_hosts.is_empty() {
            // The approved CDN hop in the market client is manually revalidated.
            policy.follow_redirects = false;
            policy.allow_system_proxy = false;
        }
        policy
    }
}
