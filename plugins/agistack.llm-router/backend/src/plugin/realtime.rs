//! Independent optional Realtime multimodal model slot (`Gemini Live` / `OpenAI Realtime`)
//! for `agistack.llm-router`.
//!
//! Persists `{ provider, model, base_url }` in KV storage independently of the primary chat
//! model, resolves saved provider credentials strictly from `ApplicationCredentialVault` via
//! `ScopedHostApi::secret_get`, validates custom `wss://` endpoints against `NetGuardPolicy`,
//! binds `BoundRealtimeBrokerHandle` via `ScopedHostApi::realtime_model_bind`, and emits
//! `llm.realtime.rebound` whenever the slot changes or clears.

#[path = "realtime_routes.rs"]
mod routes;

pub use routes::register_realtime_routes;

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use agistack_core::ports::CoreError;
use agistack_llm::realtime::{
    default_realtime_network_policy, validate_realtime_ws_url, GeminiLiveBroker, LlmResult,
    OpenAiRealtimeBroker, RealtimeModelBroker, RealtimeSession, RealtimeSessionConfig,
    GEMINI_LIVE_DEFAULT_WS_URL, OPENAI_REALTIME_DEFAULT_WS_URL,
};
use agistack_llm_router_contracts::{BoundRealtimeBrokerHandle, TOPIC_LLM_REALTIME_REBOUND};
use agistack_net_guard::NetGuardPolicy;
use agistack_plugin_sdk::native::{EffectState, PrincipalContext, RuntimeResult, ScopedHostApi};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::plugin::llm_catalog_dto::LlmRouteDeps;
use crate::plugin::llm_secrets::LLM_SECRET_TENANT;

pub const REALTIME_BINDING_STORAGE_KEY: &str = "realtime_binding";

pub const DEFAULT_GEMINI_LIVE_MODEL: &str = "gemini-2.5-flash-native-audio-preview";
pub const DEFAULT_OPENAI_REALTIME_MODEL: &str = "gpt-realtime";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealtimeProvider {
    Gemini,
    OpenAi,
}

impl RealtimeProvider {
    pub const ALL: [Self; 2] = [Self::Gemini, Self::OpenAi];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "google" | "gemini" | "gemini-live" | "gemini_live" => Some(Self::Gemini),
            "openai" | "openai-realtime" | "openai_realtime" => Some(Self::OpenAi),
            _ => None,
        }
    }

    pub fn canonical_id(self) -> &'static str {
        match self {
            Self::Gemini => "google",
            Self::OpenAi => "openai",
        }
    }

    pub fn broker_provider_id(self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
            Self::OpenAi => "openai",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Gemini => "Gemini Live",
            Self::OpenAi => "OpenAI Realtime",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::Gemini => DEFAULT_GEMINI_LIVE_MODEL,
            Self::OpenAi => DEFAULT_OPENAI_REALTIME_MODEL,
        }
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::Gemini => GEMINI_LIVE_DEFAULT_WS_URL,
            Self::OpenAi => OPENAI_REALTIME_DEFAULT_WS_URL,
        }
    }

    pub fn vault_slots(self) -> &'static [&'static str] {
        match self {
            Self::Gemini => &["provider.google.api_key", "provider.gemini.api_key"],
            Self::OpenAi => &["provider.openai.api_key"],
        }
    }
}

/// Durable KV representation of the optional Realtime model selection (never stores API keys).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedRealtimeBinding {
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

/// In-memory view of the independent Realtime model slot owned by `agistack.llm-router`.
#[derive(Debug, Clone, Default)]
pub struct RealtimeSlotState {
    pub persisted: Option<PersistedRealtimeBinding>,
    pub bound: bool,
}

/// Outcome returned after syncing the Realtime slot with a Vault key mutation.
#[derive(Debug, Clone)]
pub enum RealtimeRebindEvent {
    Bound(PersistedRealtimeBinding),
    Unbound,
}

/// Fail-closed `RealtimeModelBroker` wrapper that resolves provider credentials strictly from
/// `ApplicationCredentialVault` via `ScopedHostApi::secret_get` at session open time.
///
/// Enforces generation match (`realtime_gen == binding_gen`) and live `"llm:bind"` authority
/// so cleared, superseded, or disposed handles fail closed immediately, and never caches raw
/// API keys in memory or exposes them in `Debug`, logs, or error strings.
#[derive(Clone)]
struct VaultBackedRealtimeBroker {
    host: ScopedHostApi,
    provider: RealtimeProvider,
    model: String,
    base_url: Option<String>,
    policy: NetGuardPolicy,
    realtime_gen: Arc<AtomicU64>,
    binding_gen: u64,
}

impl fmt::Debug for VaultBackedRealtimeBroker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultBackedRealtimeBroker")
            .field("provider", &self.provider.broker_provider_id())
            .field("model", &self.model)
            .field("has_custom_base_url", &self.base_url.is_some())
            .finish()
    }
}

#[async_trait]
impl RealtimeModelBroker for VaultBackedRealtimeBroker {
    fn provider(&self) -> &str {
        self.provider.broker_provider_id()
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn open_session(
        &self,
        req: RealtimeSessionConfig,
    ) -> LlmResult<Box<dyn RealtimeSession>> {
        if self.realtime_gen.load(Ordering::Acquire) != self.binding_gen {
            return Err(CoreError::Llm(
                "AUTH_ERROR: realtime model binding has been superseded or cleared".into(),
            ));
        }
        self.host
            .require_execution_capability("llm:bind")
            .map_err(|_| {
                CoreError::Llm("AUTH_ERROR: realtime model provider is no longer authorized".into())
            })?;
        let api_key = resolve_realtime_vault_key(&self.host, self.provider)
            .await
            .map_err(|_| {
                CoreError::Llm("AUTH_ERROR: realtime provider credential vault unavailable".into())
            })?
            .ok_or_else(|| {
                CoreError::Llm(
                    "AUTH_ERROR: realtime provider API key not configured in vault".into(),
                )
            })?;
        if self.realtime_gen.load(Ordering::Acquire) != self.binding_gen {
            return Err(CoreError::Llm(
                "AUTH_ERROR: realtime model binding has been superseded or cleared".into(),
            ));
        }
        match self.provider {
            RealtimeProvider::Gemini => {
                let mut broker = GeminiLiveBroker::new(api_key, &self.model)
                    .with_network_policy(self.policy.clone());
                if let Some(url) = self.base_url.as_deref() {
                    broker = broker.with_base_url(url);
                }
                broker.open_session(req).await
            }
            RealtimeProvider::OpenAi => {
                let mut broker = OpenAiRealtimeBroker::new(api_key, &self.model)
                    .with_network_policy(self.policy.clone());
                if let Some(url) = self.base_url.as_deref() {
                    broker = broker.with_base_url(url);
                }
                broker.open_session(req).await
            }
        }
    }
}

pub fn realtime_network_policy(allow_loopback: bool) -> NetGuardPolicy {
    default_realtime_network_policy().with_allow_loopback(allow_loopback)
}

/// Validate an optional custom realtime WebSocket URL against `NetGuardPolicy`.
///
/// Errors are always sanitized `SSRF_DENIED: ...` messages that never echo raw URLs or secrets.
pub fn validate_custom_realtime_base_url(
    raw: Option<&str>,
    allow_loopback: bool,
) -> Result<Option<String>, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let policy = realtime_network_policy(allow_loopback);
    let parsed = validate_realtime_ws_url(trimmed, &policy).map_err(|e| e.to_string())?;
    Ok(Some(parsed.to_string()))
}

async fn resolve_realtime_vault_key(
    host: &ScopedHostApi,
    provider: RealtimeProvider,
) -> RuntimeResult<Option<String>> {
    for slot in provider.vault_slots() {
        if let Some(key) = host.secret_get(LLM_SECRET_TENANT, slot).await? {
            if !key.trim().is_empty() {
                return Ok(Some(key));
            }
        }
    }
    Ok(None)
}

pub(super) async fn has_realtime_vault_key(
    host: &ScopedHostApi,
    provider: RealtimeProvider,
) -> RuntimeResult<bool> {
    Ok(resolve_realtime_vault_key(host, provider).await?.is_some())
}

pub(super) fn build_bound_handle(
    host: &ScopedHostApi,
    provider: RealtimeProvider,
    binding: &PersistedRealtimeBinding,
    allow_loopback: bool,
    realtime_gen: Arc<AtomicU64>,
    binding_gen: u64,
) -> Arc<BoundRealtimeBrokerHandle> {
    let broker: Arc<dyn RealtimeModelBroker> = Arc::new(VaultBackedRealtimeBroker {
        host: host.clone(),
        provider,
        model: binding.model.clone(),
        base_url: binding.base_url.clone(),
        policy: realtime_network_policy(allow_loopback),
        realtime_gen,
        binding_gen,
    });
    Arc::new(BoundRealtimeBrokerHandle(broker))
}

/// Hydrate any persisted optional Realtime model selection during plugin activation.
///
/// Never fails primary chat activation if the optional Realtime vault key is missing or
/// a persisted custom URL violates the active profile's network policy; instead fails closed
/// by leaving the Host realtime slot unbound and reporting `bound: false`.
pub async fn hydrate_realtime_on_activate(
    host: &ScopedHostApi,
    allow_loopback: bool,
    realtime_gen: &Arc<AtomicU64>,
) -> RuntimeResult<(RealtimeSlotState, Option<PersistedRealtimeBinding>)> {
    let Some(raw) = host
        .storage_get(LLM_SECRET_TENANT, REALTIME_BINDING_STORAGE_KEY)
        .await?
    else {
        return Ok((RealtimeSlotState::default(), None));
    };

    let Ok(parsed) = serde_json::from_value::<PersistedRealtimeBinding>(raw) else {
        tracing::warn!("ignoring malformed persisted realtime_binding in llm-router KV");
        return Ok((RealtimeSlotState::default(), None));
    };
    let Some(provider) = RealtimeProvider::parse(&parsed.provider) else {
        tracing::warn!("ignoring unsupported persisted realtime provider in llm-router KV");
        return Ok((RealtimeSlotState::default(), None));
    };
    let model = if parsed.model.trim().is_empty() {
        provider.default_model().to_string()
    } else {
        parsed.model.trim().to_string()
    };
    let base_url = match validate_custom_realtime_base_url(
        parsed.base_url.as_deref(),
        allow_loopback,
    ) {
        Ok(url) => url,
        Err(_) => {
            tracing::warn!(
                provider = %provider.canonical_id(),
                "persisted realtime custom base_url rejected by current network policy; leaving unbound"
            );
            return Ok((RealtimeSlotState::default(), None));
        }
    };

    let normalized = PersistedRealtimeBinding {
        provider: provider.canonical_id().to_string(),
        model,
        base_url,
    };
    let key_present = has_realtime_vault_key(host, provider)
        .await
        .unwrap_or(false);
    if !key_present {
        return Ok((
            RealtimeSlotState {
                persisted: Some(normalized),
                bound: false,
            },
            None,
        ));
    }

    let binding_gen = realtime_gen.fetch_add(1, Ordering::AcqRel) + 1;
    let handle = build_bound_handle(
        host,
        provider,
        &normalized,
        allow_loopback,
        Arc::clone(realtime_gen),
        binding_gen,
    );
    host.realtime_model_bind(
        normalized.provider.clone(),
        normalized.model.clone(),
        normalized.base_url.clone(),
        handle,
    )?;
    Ok((
        RealtimeSlotState {
            persisted: Some(normalized.clone()),
            bound: true,
        },
        Some(normalized),
    ))
}

/// Publish `llm.realtime.rebound` with sanitized metadata only (zero secrets).
pub async fn publish_realtime_rebound(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    event: &RealtimeRebindEvent,
) {
    let payload = match event {
        RealtimeRebindEvent::Bound(binding) => json!({
            "bound": true,
            "provider": binding.provider,
            "model": binding.model,
            "base_url": binding.base_url,
        }),
        RealtimeRebindEvent::Unbound => json!({
            "bound": false,
            "provider": Value::Null,
            "model": Value::Null,
            "base_url": Value::Null,
        }),
    };
    let _ = host
        .events_publish(principal, TOPIC_LLM_REALTIME_REBOUND, payload)
        .await;
}

/// Re-evaluate the bound Realtime model after a Vault API key for `canonical_provider` is saved
/// or deleted. Must be called while holding `deps.write_gate`; returns any event to publish
/// after releasing `deps.write_gate`.
pub async fn sync_realtime_after_key_change(
    deps: &LlmRouteDeps,
    host: &ScopedHostApi,
    canonical_provider: &str,
) -> Option<RealtimeRebindEvent> {
    sync_realtime_after_key_change_parts(
        &deps.realtime_state,
        &deps.realtime_gen,
        &deps.rebind_commit_lock,
        deps.allow_loopback,
        host,
        canonical_provider,
    )
    .await
}

/// Shared key-change re-evaluation used by both HTTP routes and `on_settings_update`.
pub async fn sync_realtime_after_key_change_parts(
    realtime_state: &Arc<RwLock<RealtimeSlotState>>,
    realtime_gen: &Arc<AtomicU64>,
    commit_lock: &Arc<Mutex<()>>,
    allow_loopback: bool,
    host: &ScopedHostApi,
    canonical_provider: &str,
) -> Option<RealtimeRebindEvent> {
    let target_provider = RealtimeProvider::parse(canonical_provider)?;
    let snapshot = realtime_state
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let persisted = snapshot.persisted?;
    if persisted.provider != target_provider.canonical_id() {
        return None;
    }

    let key_present = has_realtime_vault_key(host, target_provider)
        .await
        .unwrap_or(false);

    if snapshot.bound && !key_present {
        let _guard = commit_lock.lock().unwrap_or_else(|e| e.into_inner());
        if host.effects().state() == EffectState::Active && host.realtime_model_unbind().is_ok() {
            realtime_gen.fetch_add(1, Ordering::AcqRel);
            let mut st = realtime_state.write().unwrap_or_else(|e| e.into_inner());
            st.bound = false;
            return Some(RealtimeRebindEvent::Unbound);
        }
    } else if !snapshot.bound && key_present {
        let _guard = commit_lock.lock().unwrap_or_else(|e| e.into_inner());
        if host.effects().state() == EffectState::Active {
            let prev_gen = realtime_gen.fetch_add(1, Ordering::AcqRel);
            let next_gen = prev_gen + 1;
            let handle = build_bound_handle(
                host,
                target_provider,
                &persisted,
                allow_loopback,
                Arc::clone(realtime_gen),
                next_gen,
            );
            if host
                .realtime_model_bind(
                    persisted.provider.clone(),
                    persisted.model.clone(),
                    persisted.base_url.clone(),
                    handle,
                )
                .is_ok()
            {
                let mut st = realtime_state.write().unwrap_or_else(|e| e.into_inner());
                st.bound = true;
                return Some(RealtimeRebindEvent::Bound(persisted));
            }
            realtime_gen.store(prev_gen, Ordering::Release);
        }
    }
    None
}

#[cfg(test)]
#[path = "realtime_tests.rs"]
mod realtime_tests;

#[cfg(test)]
#[path = "realtime_security_tests.rs"]
mod realtime_security_tests;
