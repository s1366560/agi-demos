use super::{
    can_manage,
    endpoints::{fingerprint, Targets},
    stale, Response,
};
use agistack_contracts::llm::{
    LlmNetworkEndpointDto as Endpoint, LlmNetworkPolicyDto, LlmNetworkUpdate,
};
use agistack_llm::{models_dev::current_time_ms, NetworkPolicy};
use agistack_net_guard::{synthetic_dns_domain, url::Url};
use agistack_runtime::{PrincipalContext, ScopedHostApi};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, Semaphore, SemaphorePermit};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    provider: String,
    host: String,
    actor: String,
    updated_at_ms: i64,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    revision: u32,
    grants: BTreeMap<String, Grant>,
}

impl Book {
    fn valid(&self) -> bool {
        self.grants.len() <= 128
            && self.grants.iter().all(|(id, g)| {
                id == &fingerprint(&g.provider, "https", &g.host, 443)
                    && !g.provider.is_empty()
                    && g.provider.len() <= 128
                    && Url::parse(&format!("https://{}", g.host))
                        .ok()
                        .is_some_and(|u| synthetic_dns_domain(&u) == Some(g.host.as_str()))
            })
    }

    fn publish(&self, policy: &NetworkPolicy) {
        policy.replace(
            self.grants
                .values()
                .map(|g| (g.provider.clone(), g.host.clone())),
        );
    }
}

pub(in crate::plugins) struct NetworkSettings {
    pub(in crate::plugins) policy: NetworkPolicy,
    book: AsyncMutex<Book>,
    deployment: Option<String>,
    live: AtomicBool,
    slots: Semaphore,
    recent: Mutex<VecDeque<Instant>>,
}

fn key(host: &ScopedHostApi) -> String {
    format!("network_policy_v1.{}", host.runtime_profile())
}

impl NetworkSettings {
    pub(in crate::plugins) async fn load(host: &ScopedHostApi) -> Arc<Self> {
        let interactive = matches!(host.runtime_profile(), "desktop" | "cloud");
        let book = if interactive {
            match host.storage_get("default", &key(host)).await {
                Ok(None) => Some(Book::default()),
                Ok(Some(value)) => serde_json::from_value::<Book>(value)
                    .ok()
                    .filter(Book::valid),
                Err(_) => None,
            }
        } else {
            None
        };
        let deployment = std::env::var_os("AGISTACK_LLM_FAKE_DNS_HOST")
            .map(|s| s.to_string_lossy().trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let instance = Arc::new(Self {
            policy: NetworkPolicy::default(),
            deployment,
            live: AtomicBool::new(book.is_some()),
            book: AsyncMutex::new(book.unwrap_or_default()),
            slots: Semaphore::new(3),
            recent: Mutex::default(),
        });
        if !instance.managed() {
            instance.book.lock().await.publish(&instance.policy);
        }
        let retired = instance.clone();
        host.on_dispose_async(move || async move {
            retired.live.store(false, Ordering::Release);
            retired.policy.revoke();
            // Drain a commit already handed to storage before a new instance loads.
            drop(retired.book.lock().await);
        });
        instance
    }

    pub(super) fn available(&self, host: &ScopedHostApi) -> bool {
        self.live.load(Ordering::Acquire)
            && host.effects().state() == agistack_runtime::EffectState::Active
            && host
                .require_capability("default", "storage:kv:self")
                .is_ok()
    }

    pub(super) fn managed(&self) -> bool {
        self.deployment.is_some()
    }

    pub(super) fn begin_check(&self) -> Result<SemaphorePermit<'_>, Response> {
        let busy = || Response::error(429, "Too many network checks");
        let permit = self.slots.try_acquire().map_err(|_| busy())?;
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        recent.retain(|t| t.elapsed() < Duration::from_secs(60));
        if recent.len() >= 30 {
            return Err(busy());
        }
        recent.push_back(Instant::now());
        Ok(permit)
    }

    pub(super) async fn revision(&self) -> u32 {
        self.book.lock().await.revision
    }
    fn deployed(&self, e: &Endpoint) -> bool {
        e.scheme == "https" && e.port == 443 && self.deployment.as_deref() == Some(e.host.as_str())
    }
    fn source(&self, book: &Book, e: &Endpoint) -> &'static str {
        if book.grants.contains_key(&e.id) {
            "settings"
        } else if self.deployed(e) {
            "environment"
        } else {
            "default"
        }
    }
    pub(super) async fn effective(&self, e: &Endpoint) -> (u32, bool) {
        let book = self.book.lock().await;
        (
            book.revision,
            self.deployed(e) || (!self.managed() && book.grants.contains_key(&e.id)),
        )
    }

    pub(super) async fn view(&self, profile: &str, targets: Targets) -> LlmNetworkPolicyDto {
        let book = self.book.lock().await;
        let mut endpoints: Vec<_> = targets
            .0
            .into_iter()
            .map(|t| {
                let mut e = t.endpoint;
                e.source = self.source(&book, &e).into();
                e.enabled = e.source != "default";
                e
            })
            .collect();
        for (id, g) in &book.grants {
            if endpoints.iter().all(|e| e.id != *id) {
                endpoints.push(Endpoint {
                    id: id.clone(),
                    provider: g.provider.clone(),
                    name: g.provider.clone(),
                    host: g.host.clone(),
                    scheme: "https".into(),
                    port: 443,
                    active: false,
                    available: false,
                    enabled: true,
                    source: "settings".into(),
                });
            }
        }
        LlmNetworkPolicyDto {
            profile: profile.into(),
            can_manage: true,
            revision: book.revision,
            managed: self.managed(),
            endpoints,
        }
    }

    pub(super) async fn commit(
        &self,
        host: &ScopedHostApi,
        p: &PrincipalContext,
        update: &LlmNetworkUpdate,
        grant: Option<Endpoint>,
    ) -> Result<(), Response> {
        let mut book = self.book.lock().await;
        let unavailable = || Response::error(503, "Network settings storage unavailable");
        if !self.available(host) {
            return Err(unavailable());
        }
        if !can_manage(host, p) {
            return Err(Response::error(403, "Network administrator required"));
        }
        if book.revision != update.revision {
            return Err(stale());
        }
        let id = &update.endpoint_id;
        let mut next = book.clone();
        if let Some(e) = grant {
            if self.managed()
                || !update.enabled
                || !update.confirmed
                || e.id != *id
                || next.grants.contains_key(id)
            {
                return Err(stale());
            }
            next.grants.insert(
                id.clone(),
                Grant {
                    provider: e.provider,
                    host: e.host,
                    actor: p.user_id.clone(),
                    updated_at_ms: current_time_ms(),
                },
            );
        } else if update.enabled || next.grants.remove(id).is_none() {
            return Err(stale());
        }
        next.revision = book.revision.checked_add(1).ok_or_else(unavailable)?;
        if !next.valid() {
            return Err(Response::error(
                422,
                "Invalid network grant or rule limit reached",
            ));
        }
        let data = serde_json::to_value(&next).map_err(|_| unavailable())?;
        host.storage_set("default", &key(host), data)
            .await
            .map_err(|_| unavailable())?;
        if !self.managed() {
            next.publish(&self.policy);
        }
        *book = next;
        tracing::info!(
            actor=%p.user_id,endpoint=%id,revision=book.revision,
            enabled=update.enabled,"model network policy changed"
        );
        Ok(())
    }
}
