//! PostgreSQL multi-replica Cloud adapters for readiness checks, client asset
//! tickets, UI panel/session leases, and cross-replica device tunnel relaying.

use std::collections::BTreeMap;
use std::time::Duration;

use agistack_api::client_tickets::{AssetTicketBackend, StoredAssetTicket};
use agistack_api::state::ReadinessCheck;
use agistack_guest_adapters::{DeviceTunnelFrame, DeviceTunnelRelayPort, RelayedTunnelFrame};
use agistack_plugins::UiLeaseBackend;
use agistack_runtime::{RuntimeError, RuntimeResult};
use agistack_storage_pg::{
    PgAssetTicketRow, PgAssetTicketStore, PgDeviceTunnelBroker, PgStore, PgUiLeaseRow,
    PgUiLeaseStore, TunnelBrokerEnvelope,
};
use agistack_vault_auth::AuthClaims;
use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::storage_adapters::block_on_cloud_io;

/// Bounded 2-second PostgreSQL `SELECT 1` readiness probe for `GET /ready`.
#[derive(Clone)]
pub struct PgReadinessCheck {
    pg: PgStore,
}

impl PgReadinessCheck {
    pub fn new(pg: PgStore) -> Self {
        Self { pg }
    }
}

#[async_trait]
impl ReadinessCheck for PgReadinessCheck {
    async fn check(&self) -> Result<(), String> {
        tokio::time::timeout(Duration::from_secs(2), self.pg.check_health())
            .await
            .map_err(|_| "database readiness probe timed out".to_string())?
            .map_err(|_| "database readiness probe failed".to_string())
    }
}

/// Bridges PostgreSQL [`PgAssetTicketStore`] into [`AssetTicketBackend`] for multi-replica Cloud.
#[derive(Clone)]
pub struct PgAssetTicketAdapter {
    store: PgAssetTicketStore,
}

impl PgAssetTicketAdapter {
    pub fn new(store: PgAssetTicketStore) -> Self {
        Self { store }
    }
}

impl AssetTicketBackend for PgAssetTicketAdapter {
    fn insert(&self, ticket: StoredAssetTicket, now_secs: u64) -> Result<(), String> {
        let session_json = serde_json::to_value(&ticket.session)
            .map_err(|e| format!("serialize asset ticket session: {e}"))?;
        let revisions_json = serde_json::to_value(&ticket.revisions)
            .map_err(|e| format!("serialize asset ticket revisions: {e}"))?;
        let row = PgAssetTicketRow {
            ticket_hash: ticket.ticket_hash,
            session_json,
            user_id: ticket.session.user_id,
            session_id: ticket.session.session_id,
            lease_id: ticket.lease_id,
            revisions_json,
            valid_until_secs: ticket.valid_until_secs.min(i64::MAX as u64) as i64,
        };
        let store = self.store.clone();
        let now_i64 = now_secs.min(i64::MAX as u64) as i64;
        block_on_cloud_io(async move {
            store
                .insert_and_prune(&row, now_i64)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn lookup(
        &self,
        ticket_hash: &str,
        now_secs: u64,
    ) -> Result<Option<StoredAssetTicket>, String> {
        let store = self.store.clone();
        let hash = ticket_hash.to_string();
        let now_i64 = now_secs.min(i64::MAX as u64) as i64;
        let row_opt = block_on_cloud_io(async move {
            store
                .lookup(&hash, now_i64)
                .await
                .map_err(|e| e.to_string())
        })?;
        let Some(row) = row_opt else {
            return Ok(None);
        };
        let session: AuthClaims = serde_json::from_value(row.session_json)
            .map_err(|e| format!("decode asset ticket session: {e}"))?;
        let revisions: BTreeMap<String, String> = serde_json::from_value(row.revisions_json)
            .map_err(|e| format!("decode asset ticket revisions: {e}"))?;
        Ok(Some(StoredAssetTicket {
            ticket_hash: row.ticket_hash,
            session,
            lease_id: row.lease_id,
            valid_until_secs: row.valid_until_secs.max(0) as u64,
            revisions,
        }))
    }

    fn revoke_for_session(
        &self,
        user_id: &str,
        session_id: &str,
        tenant_id: &str,
        lease_id: Option<&str>,
        now_secs: u64,
    ) -> Result<Vec<Option<String>>, String> {
        let store = self.store.clone();
        let uid = user_id.to_string();
        let sid = session_id.to_string();
        let tid = tenant_id.to_string();
        let lid = lease_id.map(str::to_string);
        let now_i64 = now_secs.min(i64::MAX as u64) as i64;
        block_on_cloud_io(async move {
            store
                .revoke_for_session(&uid, &sid, Some(&tid), lid.as_deref(), now_i64)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

/// Bridges PostgreSQL [`PgUiLeaseStore`] into [`UiLeaseBackend`] for multi-replica Cloud.
#[derive(Clone)]
pub struct PgUiLeaseAdapter {
    store: PgUiLeaseStore,
}

impl PgUiLeaseAdapter {
    pub fn new(store: PgUiLeaseStore) -> Self {
        Self { store }
    }
}

fn encode_pg_ui_lease_rows(rows: &BTreeMap<String, Value>) -> Vec<PgUiLeaseRow> {
    let mut pg_rows = Vec::with_capacity(rows.len());
    for (lease_id, payload) in rows {
        let plugin_id = payload
            .get("plugin_id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("unknown")
            .to_string();
        let owner = payload.get("owner");
        let owner_tenant = owner
            .and_then(|o| o.get("tenant_hash"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let owner_user = owner
            .and_then(|o| o.get("account"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let expires_at_ms = payload
            .get("expires_at_ms")
            .and_then(Value::as_u64)
            .map(|v| v.min(i64::MAX as u64) as i64)
            .unwrap_or(0);
        pg_rows.push(PgUiLeaseRow {
            lease_id: lease_id.clone(),
            owner_tenant,
            owner_user,
            plugin_id,
            payload_json: payload.clone(),
            expires_at_ms,
        });
    }
    pg_rows
}

fn current_epoch_ms_i64() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

impl UiLeaseBackend for PgUiLeaseAdapter {
    fn load_all(&self) -> Result<BTreeMap<String, Value>, String> {
        let store = self.store.clone();
        let rows =
            block_on_cloud_io(async move { store.load_all().await.map_err(|e| e.to_string()) })?;
        let mut out = BTreeMap::new();
        for row in rows {
            out.insert(row.lease_id, row.payload_json);
        }
        Ok(out)
    }

    fn get(&self, lease_id: &str) -> Result<Option<Value>, String> {
        let store = self.store.clone();
        let clean_id = lease_id.to_string();
        let now_ms = current_epoch_ms_i64();
        block_on_cloud_io(async move {
            store
                .get(&clean_id, now_ms)
                .await
                .map(|opt| opt.map(|row| row.payload_json))
                .map_err(|e| e.to_string())
        })
    }

    fn replace_all(&self, rows: &BTreeMap<String, Value>) -> Result<(), String> {
        let pg_rows = encode_pg_ui_lease_rows(rows);
        let store = self.store.clone();
        block_on_cloud_io(
            async move { store.replace_all(&pg_rows).await.map_err(|e| e.to_string()) },
        )
    }

    fn transact(&self, mutate: agistack_plugins::UiLeaseTxnFn<'_>) -> Result<(), String> {
        let store = self.store.clone();
        block_on_cloud_io(async move {
            store
                .transact(|current| {
                    let mut map = BTreeMap::new();
                    for row in current {
                        map.insert(row.lease_id, row.payload_json);
                    }
                    match mutate(map) {
                        Ok(Some(updated)) => Ok((Some(encode_pg_ui_lease_rows(&updated)), ())),
                        Ok(None) => Ok((None, ())),
                        Err(err) => Err(agistack_core::ports::CoreError::Storage(err)),
                    }
                })
                .await
                .map_err(|e| e.to_string())
        })
    }
}

/// Bridges PostgreSQL `LISTEN`/`NOTIFY` [`PgDeviceTunnelBroker`] into [`DeviceTunnelRelayPort`].
#[derive(Clone)]
pub struct PgDeviceTunnelRelayAdapter {
    broker: PgDeviceTunnelBroker,
}

impl PgDeviceTunnelRelayAdapter {
    pub fn new(broker: PgDeviceTunnelBroker) -> Self {
        Self { broker }
    }
}

#[async_trait]
impl DeviceTunnelRelayPort for PgDeviceTunnelRelayAdapter {
    fn replica_id(&self) -> &str {
        self.broker.replica_id()
    }

    async fn publish(
        &self,
        tenant_id: &str,
        user_id: &str,
        target_device_id: &str,
        frame: DeviceTunnelFrame,
    ) -> RuntimeResult<()> {
        let frame_val = serde_json::to_value(&frame)
            .map_err(|e| RuntimeError::Other(format!("serialize device tunnel frame: {e}")))?;
        self.broker
            .notify_device(tenant_id, user_id, target_device_id, frame_val)
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))
    }

    async fn subscribe(&self) -> RuntimeResult<mpsc::Receiver<RelayedTunnelFrame>> {
        let mut listener = self
            .broker
            .subscribe()
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        let broker = self.broker.clone();
        let (tx, rx) = mpsc::channel(256);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = tx.closed() => break,
                    notification = listener.recv() => {
                        match notification {
                            Ok(notif) => {
                                let Ok(env) = TunnelBrokerEnvelope::decode(notif.payload()) else {
                                    tracing::warn!("ignoring malformed device tunnel NOTIFY envelope");
                                    continue;
                                };
                                if !broker.is_from_peer(&env) {
                                    continue;
                                }
                                let Ok(frame) = serde_json::from_value::<DeviceTunnelFrame>(env.frame) else {
                                    tracing::warn!(
                                        origin_replica = %env.origin_replica_id,
                                        "ignoring undecodable device tunnel frame"
                                    );
                                    continue;
                                };
                                let relayed = RelayedTunnelFrame {
                                    origin_replica_id: env.origin_replica_id,
                                    tenant_id: env.tenant_id,
                                    user_id: env.user_id,
                                    target_device_id: env.target_device_id,
                                    frame,
                                };
                                if tx.send(relayed).await.is_err() {
                                    break;
                                }
                            }
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    "device tunnel PG LISTEN error; reconnecting"
                                );
                                tokio::select! {
                                    biased;
                                    _ = tx.closed() => break,
                                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                                }
                                match broker.subscribe().await {
                                    Ok(next_listener) => listener = next_listener,
                                    Err(reconn_err) => {
                                        tracing::warn!(
                                            error = %reconn_err,
                                            "failed to reconnect device tunnel PG LISTEN"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        Ok(rx)
    }
}
