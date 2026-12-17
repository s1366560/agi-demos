//! Host-owned global network security policy manager (Responsibility #5).
//!
//! Persists the active [`GlobalNetworkPolicyConfig`] via `HostKernel::storage_port`
//! under the isolated `"host.security"` namespace and publishes live updates to
//! `agistack_net_guard::set_global_policy` so all outbound clients observe changes
//! immediately without restart.

use agistack_net_guard::{
    evaluate_url_policy, global_policy_config, set_global_policy, GlobalNetworkPolicyConfig,
    NetworkPolicyMode,
};
use agistack_runtime::{HostKernel, PrincipalContext};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::contracts_host::{
    GlobalNetworkPolicyConfigDto, GlobalNetworkPolicyDto, TestGlobalNetworkPolicyRequest,
    TestGlobalNetworkPolicyResponse, UpdateGlobalNetworkPolicyRequest,
};

const STORAGE_TENANT: &str = "default";
const STORAGE_NAMESPACE: &str = "host.security";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredNetworkPolicy {
    revision: u32,
    policy: GlobalNetworkPolicyConfig,
}

/// Thread-safe Host manager for the global network security policy.
pub struct HostNetworkPolicyManager {
    state: Mutex<StoredNetworkPolicy>,
}

impl Default for HostNetworkPolicyManager {
    fn default() -> Self {
        Self::new()
    }
}

impl HostNetworkPolicyManager {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(StoredNetworkPolicy {
                revision: 0,
                policy: global_policy_config(),
            }),
        }
    }

    fn storage_key(profile: &str) -> String {
        format!("global_network_policy_v1.{profile}")
    }

    /// Load the persisted global policy for `profile` from `HostKernel::storage_port`
    /// and publish it to `agistack_net_guard`. Falls back to the unrestricted default
    /// if no policy has been saved yet.
    pub async fn load_from_storage(&self, kernel: &HostKernel, profile: &str) {
        let loaded = match kernel.storage_port() {
            Ok(port) => match port
                .get_value(
                    STORAGE_TENANT,
                    STORAGE_NAMESPACE,
                    &Self::storage_key(profile),
                )
                .await
            {
                Ok(Some(val)) => serde_json::from_value::<StoredNetworkPolicy>(val)
                    .ok()
                    .and_then(|mut stored| {
                        stored.policy.normalize_and_validate().ok()?;
                        Some(stored)
                    }),
                Ok(None) => None,
                Err(err) => {
                    tracing::warn!(error = %err, "failed to read persisted global network policy; using default unrestricted policy");
                    None
                }
            },
            Err(_) => None,
        };
        let next = loaded.unwrap_or_else(|| StoredNetworkPolicy {
            revision: 0,
            policy: GlobalNetworkPolicyConfig::unrestricted(),
        });
        set_global_policy(next.policy.clone());
        *self.state.lock().await = next;
    }

    /// Inspect the current global network security policy.
    pub async fn get(&self, profile: &str, can_manage: bool) -> GlobalNetworkPolicyDto {
        let guard = self.state.lock().await;
        GlobalNetworkPolicyDto {
            profile: profile.to_string(),
            can_manage,
            revision: guard.revision,
            policy: GlobalNetworkPolicyConfigDto::from(guard.policy.clone()),
        }
    }

    /// Update, persist, and publish a new global network security policy.
    pub async fn update(
        &self,
        kernel: &HostKernel,
        principal: &PrincipalContext,
        profile: &str,
        req: UpdateGlobalNetworkPolicyRequest,
    ) -> Result<GlobalNetworkPolicyDto, (StatusCode, Json<Value>)> {
        let mut candidate = GlobalNetworkPolicyConfig::try_from(req.policy)
            .map_err(|msg| (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))))?;
        candidate
            .normalize_and_validate()
            .map_err(|msg| (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))))?;

        let mut guard = self.state.lock().await;
        if guard.revision != req.revision {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "Global network policy revision conflict; reload and retry",
                    "current_revision": guard.revision
                })),
            ));
        }

        let next_revision = guard.revision.checked_add(1).ok_or_else(|| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "network policy revision overflow" })),
            )
        })?;
        let next = StoredNetworkPolicy {
            revision: next_revision,
            policy: candidate,
        };

        let storage = kernel.storage_port().map_err(|e| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": format!("storage unavailable: {e}") })),
            )
        })?;
        let data = serde_json::to_value(&next).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("serialize policy: {e}") })),
            )
        })?;
        storage
            .set_value(
                STORAGE_TENANT,
                STORAGE_NAMESPACE,
                &Self::storage_key(profile),
                data,
            )
            .await
            .map_err(|e| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": format!("failed to persist network policy: {e}") })),
                )
            })?;

        set_global_policy(next.policy.clone());
        *guard = next.clone();

        tracing::info!(
            actor = %principal.user_id,
            profile = %profile,
            revision = next.revision,
            mode = ?next.policy.mode,
            "global network security policy updated"
        );

        Ok(GlobalNetworkPolicyDto {
            profile: profile.to_string(),
            can_manage: true,
            revision: next.revision,
            policy: GlobalNetworkPolicyConfigDto::from(next.policy),
        })
    }

    /// Evaluate a URL against either a draft policy (if supplied) or the active global policy.
    pub async fn test_url(
        &self,
        req: TestGlobalNetworkPolicyRequest,
    ) -> Result<TestGlobalNetworkPolicyResponse, (StatusCode, Json<Value>)> {
        let raw_url = req.url.trim();
        if raw_url.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "url must not be empty" })),
            ));
        }
        let cfg = match req.policy {
            Some(draft) => {
                let mut parsed = GlobalNetworkPolicyConfig::try_from(draft)
                    .map_err(|msg| (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))))?;
                parsed
                    .normalize_and_validate()
                    .map_err(|msg| (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))))?;
                parsed
            }
            None => self.state.lock().await.policy.clone(),
        };
        let policy = cfg.to_net_guard_policy();
        let outcome = evaluate_url_policy(raw_url, &policy).await;
        Ok(TestGlobalNetworkPolicyResponse {
            allowed: outcome.allowed,
            reason: outcome.reason,
            resolved_addresses: outcome.resolved_addresses,
        })
    }
}

pub(crate) fn mode_to_str(mode: NetworkPolicyMode) -> &'static str {
    match mode {
        NetworkPolicyMode::Unrestricted => "unrestricted",
        NetworkPolicyMode::Strict => "strict",
        NetworkPolicyMode::Custom => "custom",
    }
}

pub(crate) fn parse_mode(raw: &str) -> Result<NetworkPolicyMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "unrestricted" => Ok(NetworkPolicyMode::Unrestricted),
        "strict" => Ok(NetworkPolicyMode::Strict),
        "custom" => Ok(NetworkPolicyMode::Custom),
        other => Err(format!(
            "invalid network policy mode '{other}' (expected 'unrestricted', 'strict', or 'custom')"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_net_guard::ScopedGlobalPolicyGuard;
    use agistack_runtime::HostKernel;

    #[tokio::test]
    async fn manager_persists_reloads_and_detects_revision_conflicts() {
        let _guard = ScopedGlobalPolicyGuard::install(GlobalNetworkPolicyConfig::unrestricted());
        let kernel = HostKernel::new("desktop");
        let mgr = HostNetworkPolicyManager::new();
        mgr.load_from_storage(&kernel, "desktop").await;

        let initial = mgr.get("desktop", true).await;
        assert_eq!(initial.revision, 0);
        assert_eq!(initial.policy.mode, "unrestricted");

        // Update to custom policy with blocklist
        let principal = PrincipalContext::local_desktop();
        let custom = GlobalNetworkPolicyConfigDto {
            mode: "custom".into(),
            allow_loopback: true,
            allow_private_ips: false,
            allow_synthetic_dns: true,
            allow_special_ips: false,
            allow_redirects: true,
            allow_system_proxy: false,
            allowed_hosts: vec![],
            blocked_hosts: vec!["blocked.example.com".into()],
        };
        let updated = mgr
            .update(
                &kernel,
                &principal,
                "desktop",
                UpdateGlobalNetworkPolicyRequest {
                    revision: 0,
                    policy: custom.clone(),
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.revision, 1);
        assert_eq!(updated.policy.mode, "custom");

        // Stale revision must return 409 CONFLICT
        let err = mgr
            .update(
                &kernel,
                &principal,
                "desktop",
                UpdateGlobalNetworkPolicyRequest {
                    revision: 0,
                    policy: custom,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.0, StatusCode::CONFLICT);

        // Fresh manager reloads persisted state from HostKernel storage
        let reloaded = HostNetworkPolicyManager::new();
        reloaded.load_from_storage(&kernel, "desktop").await;
        let view = reloaded.get("desktop", true).await;
        assert_eq!(view.revision, 1);
        assert_eq!(view.policy.blocked_hosts, vec!["blocked.example.com"]);

        // Test URL against active policy
        let blocked = reloaded
            .test_url(TestGlobalNetworkPolicyRequest {
                url: "https://blocked.example.com/v1".into(),
                policy: None,
            })
            .await
            .unwrap();
        assert!(!blocked.allowed);

        let allowed = reloaded
            .test_url(TestGlobalNetworkPolicyRequest {
                url: "http://127.0.0.1:11434/v1".into(),
                policy: None,
            })
            .await
            .unwrap();
        assert!(allowed.allowed);
    }
}
