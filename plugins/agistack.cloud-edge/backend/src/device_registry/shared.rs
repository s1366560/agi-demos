//! A live PG registration is fenced by the server-generated connection ID.
//! Persisted device history alone never grants delivery authority.
use super::*;
use agistack_plugin_sdk::native::journal::{
    JournalBatch, JournalEntry, JournalQuery, ScopedJournal,
};

const TUNNEL: &str = "edge.tunnel.v1";

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Lease {
    pub connection: String,
    pub expires_at: i64,
    device: UserDeviceDto,
}

fn offline() -> RuntimeError {
    RuntimeError::Other("target device offline".into())
}

fn decode(p: &PrincipalContext, row: &JournalEntry) -> RuntimeResult<Lease> {
    let lease: Lease = serde_json::from_str(&row.body).map_err(|_| unavailable())?;
    if lease.device.tenant_id != p.tenant_id
        || lease.device.user_id != p.user_id
        || lease.device.device_id != row.channel
        || lease.connection != row.item
        || lease.device.kind == DeviceKind::Web
        || !valid_id(&row.channel)
    {
        return Err(unavailable());
    }
    Ok(lease)
}

async fn latest(
    p: &PrincipalContext,
    j: &ScopedJournal,
    device: &str,
) -> RuntimeResult<Option<Lease>> {
    if !valid_id(device) {
        return Err(offline());
    }
    let q = JournalQuery {
        category: TUNNEL.into(),
        channel: device.into(),
        through: i64::MAX,
        limit: 1,
        reverse: true,
        ..Default::default()
    };
    let rows = j.page(&p.tenant_id, &p.user_id, q).await?;
    rows.first().map(|row| decode(p, row)).transpose()
}

pub(crate) async fn active(
    p: &PrincipalContext,
    j: &ScopedJournal,
    device: &str,
) -> RuntimeResult<Lease> {
    let lease = latest(p, j, device).await?.ok_or_else(offline)?;
    if lease.device.device_id != device || lease.expires_at <= now_ms() as i64 {
        return Err(offline());
    }
    Ok(lease)
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PresenceChange {
    Connect,
    Renew,
    Disconnect,
}

impl DeviceRegistry {
    pub async fn forget_with_journal(
        &self,
        p: &PrincipalContext,
        j: &ScopedJournal,
        device: &str,
    ) -> RuntimeResult<bool> {
        if !j.shared_scheduling() || device.starts_with("web-") {
            return self.forget_device(p, device).await;
        }
        // Fence the socket before removing history. A renewal that read
        // the previous lease must lose its CAS and recheck ownership.
        for _ in 0..16 {
            let Some((rev, body)) = j.load(&p.tenant_id, &p.user_id).await? else {
                return self.forget_device(p, device).await;
            };
            if latest(p, j, device).await?.is_none() {
                return self.forget_device(p, device).await;
            }
            let batch = JournalBatch {
                expected_revision: rev,
                body,
                trim: vec![(TUNNEL.into(), device.into(), rev)],
                ..Default::default()
            };
            if j.compare_and_append(&p.tenant_id, &p.user_id, batch)
                .await?
            {
                self.forget_device(p, device).await?;
                return Ok(true);
            }
        }
        Err(unavailable())
    }

    pub async fn sync_tunnel(
        &self,
        p: &PrincipalContext,
        j: &ScopedJournal,
        device: &str,
        connection: &str,
        change: PresenceChange,
    ) -> RuntimeResult<()> {
        let key = DeviceKey::new(&p.tenant_id, &p.user_id, device);
        let ttl = self.heartbeat_ttl_secs();
        for _ in 0..16 {
            let (rev, body) = j
                .load(&p.tenant_id, &p.user_id)
                .await?
                .unwrap_or((0, "{}".into()));
            let mut batch = JournalBatch {
                expected_revision: rev,
                body,
                trim: vec![(TUNNEL.into(), device.into(), rev)],
                ..Default::default()
            };
            if change != PresenceChange::Connect {
                let current = active(p, j, device).await?;
                if current.connection != connection {
                    return Err(offline());
                }
                batch.expires_at = Some(current.expires_at);
            }
            if change != PresenceChange::Disconnect {
                let dto = self
                    .devices
                    .read()
                    .map_err(|_| unavailable())?
                    .get(&key)
                    .filter(|d| {
                        d.tunnel
                            .as_ref()
                            .is_some_and(|t| t.connection_id == connection && !t.tx.is_closed())
                    })
                    .map(|d| d.dto.clone())
                    .ok_or_else(offline)?;
                let expires_at = dto.last_seen_at_ms.saturating_add(ttl * 1000) as i64;
                batch.expires_at.get_or_insert(expires_at);
                let lease = Lease {
                    connection: connection.into(),
                    expires_at,
                    device: dto,
                };
                batch.append.push(JournalEntry {
                    category: TUNNEL.into(),
                    channel: device.into(),
                    item: connection.into(),
                    seq: rev.checked_add(1).ok_or_else(unavailable)?,
                    body: serde_json::to_string(&lease).map_err(|_| unavailable())?,
                });
            }
            if j.compare_and_append(&p.tenant_id, &p.user_id, batch)
                .await?
            {
                return Ok(());
            }
        }
        Err(unavailable())
    }

    pub async fn visible_devices(
        &self,
        p: &PrincipalContext,
        journal: Option<&ScopedJournal>,
    ) -> RuntimeResult<Vec<UserDeviceDto>> {
        let local = self.list_for_principal(p).await?;
        let Some(j) = journal.filter(|j| j.shared_scheduling()) else {
            return Ok(local);
        };
        let mut all = BTreeMap::new();
        for mut d in local {
            if d.kind != DeviceKind::Web {
                d.status = DeviceStatus::Offline;
                d.active_tasks = 0;
            }
            all.insert(d.device_id.clone(), d);
        }
        let mut after = 0;
        loop {
            let rows = j
                .page(
                    &p.tenant_id,
                    &p.user_id,
                    JournalQuery {
                        category: TUNNEL.into(),
                        after,
                        through: i64::MAX,
                        limit: 64,
                        ..Default::default()
                    },
                )
                .await?;
            for row in &rows {
                let lease = decode(p, row)?;
                if lease.expires_at > now_ms() as i64 {
                    all.insert(row.channel.clone(), lease.device);
                }
                after = row.seq;
            }
            if rows.len() < 64 {
                return Ok(all.into_values().collect());
            }
        }
    }
}
