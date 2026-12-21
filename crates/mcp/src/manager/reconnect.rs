//! Lazy auto-reconnect with exponential backoff and circuit breaking for user-managed MCP servers.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;

const BASE_BACKOFF_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 30_000;
const CIRCUIT_OPEN_FAILURES: u32 = 5;
const CIRCUIT_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Default)]
pub(super) struct ReconnectState {
    consecutive_failures: u32,
    next_attempt_at: Option<Instant>,
}

impl ReconnectState {
    fn can_attempt(&self, now: Instant) -> bool {
        self.next_attempt_at.is_none_or(|until| now >= until)
    }

    fn record_failure(&mut self, now: Instant) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let delay = if self.consecutive_failures >= CIRCUIT_OPEN_FAILURES {
            CIRCUIT_COOLDOWN
        } else {
            let shift = self.consecutive_failures.saturating_sub(1).min(5);
            Duration::from_millis((BASE_BACKOFF_MS << shift).min(MAX_BACKOFF_MS))
        };
        self.next_attempt_at = Some(now + delay);
    }

    fn reset(&mut self) {
        self.consecutive_failures = 0;
        self.next_attempt_at = None;
    }
}

impl McpManager {
    pub(super) fn reset_reconnect_backoff(&self, server: &str) {
        if let Ok(mut map) = self.reconnect_backoff.write() {
            map.remove(server);
        }
    }

    /// Attempt to lazily reconnect a disconnected user-managed MCP server, respecting
    /// exponential backoff and circuit-breaker cooldowns.
    pub(super) async fn try_lazy_reconnect(
        &self,
        server: &str,
        failed_registration: u64,
    ) -> Result<Arc<ConnectedTransport>, McpError> {
        let now = Instant::now();
        {
            let map = self
                .reconnect_backoff
                .read()
                .map_err(|_| McpError::Disconnected("reconnect state lock poisoned".into()))?;
            if let Some(state) = map.get(server) {
                if !state.can_attempt(now) {
                    return Err(McpError::Disconnected(format!(
                        "MCP server '{server}' reconnect circuit open; backing off"
                    )));
                }
            }
        }

        let _registration = self.registration_lock.lock().await;
        // Double-check after acquiring lock: another concurrent call may have already reconnected.
        let (config, expected_endpoint) = {
            let guard = self.servers.read().await;
            let entry = guard
                .get(server)
                .ok_or_else(|| McpError::Disconnected(format!("unknown MCP server: {server}")))?;
            if entry.registration != failed_registration && entry.ready() {
                return Ok(Arc::clone(&entry.client));
            }
            if !entry.sidecar_owners.is_empty() {
                return Err(McpError::Disconnected(format!(
                    "MCP sidecar '{server}' disconnected"
                )));
            }
            let hydrated = if let Some(cfg) = &entry.ephemeral_config {
                cfg.clone()
            } else {
                let store = self.current_secret_store();
                hydrate_persisted_config(&entry.persisted, store.as_deref()).await?
            };
            (hydrated, entry.endpoint)
        };

        let reconnected = match self.connect_transport(&config).await {
            Ok(transport) => match transport.list_tools().await {
                Ok(tools) => Ok((transport, tools)),
                Err(err) => Err(err),
            },
            Err(err) => Err(err),
        };

        match reconnected {
            Ok((transport, tools)) => {
                let new_endpoint = endpoint_digest(&config)?;
                if new_endpoint != expected_endpoint {
                    return Err(McpError::Disconnected(format!(
                        "MCP server '{server}' endpoint digest changed during reconnect"
                    )));
                }
                let gen = transport.tools_changed_generation();
                let client = Arc::new(transport);
                {
                    let mut guard = self.servers.write().await;
                    if let Some(entry) = guard.get_mut(server) {
                        entry.registration = NEXT_REGISTRATION.fetch_add(1, Ordering::Relaxed);
                        entry.client = Arc::clone(&client);
                        entry.last_synced_gen = gen;
                        entry.tools = tools;
                    } else {
                        return Err(McpError::Disconnected(format!(
                            "MCP server '{server}' removed during reconnect"
                        )));
                    }
                }
                self.rebuild_cached_defs().await;
                if let Ok(mut map) = self.reconnect_backoff.write() {
                    if let Some(state) = map.get_mut(server) {
                        state.reset();
                    }
                }
                tracing::info!(server = %server, "lazily reconnected MCP server");
                Ok(client)
            }
            Err(err) => {
                if let Ok(mut map) = self.reconnect_backoff.write() {
                    map.entry(server.to_string())
                        .or_default()
                        .record_failure(Instant::now());
                }
                tracing::warn!(server = %server, error = %err, "lazy MCP reconnect failed");
                Err(err)
            }
        }
    }
}
