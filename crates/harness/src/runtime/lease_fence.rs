//! Optional distributed session lease fencing (`TurnLeaseGuard` + `LeaseFencedPersistence`)
//! for multi-instance Cloud deployments backed by [`SessionLeasePort`].
//!
//! When `HarnessRuntime::session_leases` is `None` (SQLite/Desktop/Headless/InMemory),
//! zero overhead or behavior change is introduced.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::session::{
    SessionEventEnvelope, SessionHeader, SessionMetaUpdate, SessionPersistencePort, SessionSeq,
};
use agistack_core::agent::session_lease::{SessionLeasePort, SessionLeaseToken};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use uuid::Uuid;

use crate::runtime::HarnessRuntime;
use crate::session_ops::{normalize_tenant_id, TenantScopedPersistence};

/// RAII lease guard holding an active distributed writer lease for a single turn or flush,
/// renewing it periodically at constant `lease_epoch` in the background and releasing it on exit.
pub struct TurnLeaseGuard {
    port: Arc<dyn SessionLeasePort>,
    token: Arc<RwLock<SessionLeaseToken>>,
    lost: LoopCancellation,
    expected_tenant: Option<String>,
    heartbeat: Option<tokio::task::JoinHandle<()>>,
    released: bool,
}

impl TurnLeaseGuard {
    pub async fn acquire(
        port: Arc<dyn SessionLeasePort>,
        session_id: &str,
        expected_tenant: Option<&str>,
        owner: String,
        ttl_ms: i64,
    ) -> CoreResult<Self> {
        let effective_ttl = ttl_ms.max(1_000);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let norm_tenant = expected_tenant.map(normalize_tenant_id);
        let Some(initial) = port
            .acquire_session_lease(
                session_id,
                norm_tenant.as_deref(),
                &owner,
                now_ms,
                effective_ttl,
            )
            .await?
        else {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' is currently leased by another writer"
            )));
        };
        if initial.session_id != session_id
            || initial.owner != owner
            || initial.expires_at_ms <= chrono::Utc::now().timestamp_millis()
        {
            return Err(CoreError::Storage(
                "invalid or expired session lease".into(),
            ));
        }
        let token = Arc::new(RwLock::new(initial));
        let lost = LoopCancellation::new();
        let hb_lost = lost.clone();
        let hb_port = Arc::clone(&port);
        let hb_token = Arc::clone(&token);
        let hb_tenant = norm_tenant.clone();
        let interval_ms = (effective_ttl / 3).clamp(100, 10_000) as u64;
        let heartbeat = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip immediate first tick since we just acquired the lease.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if hb_lost.is_cancelled() {
                    break;
                }
                let snapshot = match hb_token.read() {
                    Ok(g) => g.clone(),
                    Err(e) => e.into_inner().clone(),
                };
                let now = chrono::Utc::now().timestamp_millis();
                // A hung renewal must not leave the loop dispatching past expiry.
                let remaining = snapshot.expires_at_ms.saturating_sub(now);
                if remaining <= 0 {
                    hb_lost.cancel();
                    break;
                }
                let renew = hb_port.renew_session_lease(
                    &snapshot.session_id,
                    hb_tenant.as_deref(),
                    &snapshot.owner,
                    snapshot.epoch,
                    now,
                    effective_ttl,
                );
                match tokio::time::timeout(Duration::from_millis(remaining as u64), renew).await {
                    Ok(Ok(Some(renewed)))
                        if renewed.epoch == snapshot.epoch
                            && renewed.session_id == snapshot.session_id
                            && renewed.owner == snapshot.owner
                            && renewed.expires_at_ms > chrono::Utc::now().timestamp_millis() =>
                    {
                        if let Ok(mut g) = hb_token.write() {
                            *g = renewed;
                        }
                    }
                    _ => {
                        hb_lost.cancel();
                        break;
                    }
                }
            }
        });
        Ok(Self {
            port,
            token,
            lost,
            expected_tenant: norm_tenant,
            heartbeat: Some(heartbeat),
            released: false,
        })
    }
    pub(crate) fn cancel_on_loss(&self, cancel: &LoopCancellation) {
        self.lost.link_child(cancel);
    }
    pub fn token_snapshot(&self) -> SessionLeaseToken {
        match self.token.read() {
            Ok(g) => g.clone(),
            Err(e) => e.into_inner().clone(),
        }
    }
    pub fn fenced_persistence(
        &self,
        inner: Arc<dyn SessionPersistencePort>,
    ) -> Arc<dyn SessionPersistencePort> {
        Arc::new(LeaseFencedPersistence {
            inner,
            failure: Default::default(),
            leases: Arc::clone(&self.port),
            token: Arc::clone(&self.token),
            lost: self.lost.clone(),
            expected_tenant: self.expected_tenant.clone(),
        })
    }
    pub async fn release(mut self) {
        if let Some(hb) = self.heartbeat.take() {
            hb.abort();
        }
        if self.released {
            return;
        }
        self.released = true;
        let snapshot = self.token_snapshot();
        let _ = self
            .port
            .release_session_lease(
                &snapshot.session_id,
                self.expected_tenant.as_deref(),
                &snapshot.owner,
                snapshot.epoch,
            )
            .await;
    }
}

impl Drop for TurnLeaseGuard {
    fn drop(&mut self) {
        if let Some(hb) = self.heartbeat.take() {
            hb.abort();
        }
        if self.released {
            return;
        }
        self.released = true;
        let port = Arc::clone(&self.port);
        let snapshot = self.token_snapshot();
        let tenant = self.expected_tenant.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = port
                    .release_session_lease(
                        &snapshot.session_id,
                        tenant.as_deref(),
                        &snapshot.owner,
                        snapshot.epoch,
                    )
                    .await;
            });
        }
    }
}

/// [`SessionPersistencePort`] decorator enforcing [`SessionLeasePort::append_events_with_lease`]
/// for every mid-turn journal flush, compaction flush, and end-of-turn append.
pub struct LeaseFencedPersistence {
    failure: std::sync::OnceLock<String>,
    inner: Arc<dyn SessionPersistencePort>,
    leases: Arc<dyn SessionLeasePort>,
    token: Arc<RwLock<SessionLeaseToken>>,
    lost: LoopCancellation,
    expected_tenant: Option<String>,
}

impl LeaseFencedPersistence {
    async fn append_fenced(
        &self,
        session_id: &str,
        tenant: Option<&str>,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        let token = self.token.read().unwrap_or_else(|e| e.into_inner()).clone();
        let now = chrono::Utc::now().timestamp_millis();
        if let Some(first) = self.failure.get() {
            return Err(CoreError::Storage(first.clone()));
        }
        if self.lost.is_cancelled() || token.expires_at_ms < now {
            self.lost.cancel();
            return Err(CoreError::Storage("session writer lease lost".into()));
        }
        let result = self
            .leases
            .append_events_with_lease(session_id, tenant, &token, now, events)
            .await;
        if let Err(error) = &result {
            if let CoreError::Storage(message) = error {
                let _ = self.failure.set(message.clone());
            }
            self.lost.cancel();
        }
        result
    }
}

#[async_trait]
impl SessionPersistencePort for LeaseFencedPersistence {
    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        self.append_fenced(session_id, self.expected_tenant.as_deref(), events)
            .await
    }

    async fn append_events_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        let norm = normalize_tenant_id(expected_tenant);
        if let Some(ref bound) = self.expected_tenant {
            if bound != &norm {
                return Err(CoreError::Storage(format!(
                    "session '{session_id}' tenant ownership changed"
                )));
            }
        }
        self.append_fenced(session_id, Some(&norm), events).await
    }

    async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        self.inner.load_events(session_id).await
    }

    async fn load_events_range(
        &self,
        session_id: &str,
        start_seq: SessionSeq,
        end_seq_exclusive: Option<SessionSeq>,
    ) -> CoreResult<Vec<SessionEventEnvelope>> {
        self.inner
            .load_events_range(session_id, start_seq, end_seq_exclusive)
            .await
    }

    async fn read_header(&self, session_id: &str) -> CoreResult<Option<SessionHeader>> {
        self.inner.read_header(session_id).await
    }

    async fn write_header(&self, header: &SessionHeader) -> CoreResult<()> {
        self.inner.write_header(header).await
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        self.inner.list_session_ids().await
    }

    async fn rename_session(&self, session_id: &str, title: &str, now_ms: u64) -> CoreResult<bool> {
        self.inner.rename_session(session_id, title, now_ms).await
    }

    async fn update_session_meta(
        &self,
        session_id: &str,
        update: &SessionMetaUpdate,
        now_ms: u64,
    ) -> CoreResult<bool> {
        self.inner
            .update_session_meta(session_id, update, now_ms)
            .await
    }

    async fn delete_session(&self, session_id: &str) -> CoreResult<bool> {
        self.inner.delete_session(session_id).await
    }
}

impl HarnessRuntime {
    pub(crate) async fn acquire_turn_lease_and_persistence(
        &self,
        session_id: &str,
        verified_tenant: Option<&str>,
    ) -> CoreResult<(Option<TurnLeaseGuard>, Arc<dyn SessionPersistencePort>)> {
        let base: Arc<dyn SessionPersistencePort> = match verified_tenant {
            Some(tenant) => Arc::new(TenantScopedPersistence::new(
                Arc::clone(&self.persistence),
                tenant,
            )),
            None => Arc::clone(&self.persistence),
        };
        let Some(ref lease_port) = self.session_leases else {
            return Ok((None, base));
        };
        let owner = format!("{}:{}", self.lease_owner_id, Uuid::new_v4().simple());
        let guard = TurnLeaseGuard::acquire(
            Arc::clone(lease_port),
            session_id,
            verified_tenant,
            owner,
            self.config.session_lease_ttl_ms,
        )
        .await?;
        let fenced = guard.fenced_persistence(base);
        Ok((Some(guard), fenced))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
    use agistack_core::agent::session::{
        ContentBlock, DerivedModelMessage, EpochHeader, StopReason,
    };
    use agistack_core::ports::CoreResult;

    use agistack_adapters_mem::InMemorySessionPersistence;

    use super::*;
    use crate::runtime_types::HarnessConfig;

    #[derive(Clone)]
    struct LeaseRecord {
        owner: Option<String>,
        epoch: i64,
        expires_at_ms: Option<i64>,
    }

    struct InMemoryLeaseStore {
        sessions: Arc<InMemorySessionPersistence>,
        leases: Mutex<HashMap<String, LeaseRecord>>,
        renew_calls: Mutex<usize>,
        release_calls: Mutex<usize>,
        release_delay_ms: u64,
        fail_append_all: Mutex<bool>,
        conflict_count: Mutex<usize>,
    }

    impl InMemoryLeaseStore {
        fn new(sessions: Arc<InMemorySessionPersistence>) -> Self {
            Self {
                sessions,
                leases: Mutex::new(HashMap::new()),
                renew_calls: Mutex::new(0),
                release_calls: Mutex::new(0),
                release_delay_ms: 0,
                fail_append_all: Mutex::new(false),
                conflict_count: Mutex::new(0),
            }
        }

        fn with_release_delay_ms(mut self, delay_ms: u64) -> Self {
            self.release_delay_ms = delay_ms;
            self
        }

        fn set_fail_append_all(&self, fail: bool) {
            *self.fail_append_all.lock().unwrap() = fail;
        }

        fn force_steal(&self, session_id: &str, new_owner: &str, expires_at_ms: i64) {
            let mut g = self.leases.lock().unwrap();
            let entry = g.entry(session_id.to_string()).or_insert(LeaseRecord {
                owner: None,
                epoch: 0,
                expires_at_ms: None,
            });
            entry.owner = Some(new_owner.to_string());
            entry.epoch += 1;
            entry.expires_at_ms = Some(expires_at_ms);
        }
    }

    #[async_trait]
    impl SessionLeasePort for InMemoryLeaseStore {
        async fn acquire_session_lease(
            &self,
            session_id: &str,
            _expected_tenant: Option<&str>,
            owner: &str,
            now_ms: i64,
            ttl_ms: i64,
        ) -> CoreResult<Option<SessionLeaseToken>> {
            let mut g = self.leases.lock().unwrap();
            let entry = g.entry(session_id.to_string()).or_insert(LeaseRecord {
                owner: None,
                epoch: 0,
                expires_at_ms: None,
            });
            let blocked = entry.owner.as_deref().is_some_and(|o| o != owner)
                && entry.expires_at_ms.is_some_and(|exp| exp >= now_ms);
            if blocked {
                *self.conflict_count.lock().unwrap() += 1;
                return Ok(None);
            }
            entry.owner = Some(owner.to_string());
            entry.epoch += 1;
            let expires = now_ms + ttl_ms.max(1000);
            entry.expires_at_ms = Some(expires);
            Ok(Some(SessionLeaseToken {
                session_id: session_id.to_string(),
                owner: owner.to_string(),
                epoch: entry.epoch,
                expires_at_ms: expires,
            }))
        }

        async fn renew_session_lease(
            &self,
            session_id: &str,
            _expected_tenant: Option<&str>,
            owner: &str,
            epoch: i64,
            now_ms: i64,
            ttl_ms: i64,
        ) -> CoreResult<Option<SessionLeaseToken>> {
            *self.renew_calls.lock().unwrap() += 1;
            let mut g = self.leases.lock().unwrap();
            let Some(entry) = g.get_mut(session_id) else {
                return Ok(None);
            };
            if entry.owner.as_deref() != Some(owner)
                || entry.epoch != epoch
                || entry.expires_at_ms.is_some_and(|exp| exp < now_ms)
            {
                return Ok(None);
            }
            let expires = now_ms + ttl_ms.max(1000);
            entry.expires_at_ms = Some(expires);
            Ok(Some(SessionLeaseToken {
                session_id: session_id.to_string(),
                owner: owner.to_string(),
                epoch: entry.epoch,
                expires_at_ms: expires,
            }))
        }

        async fn release_session_lease(
            &self,
            session_id: &str,
            _expected_tenant: Option<&str>,
            owner: &str,
            epoch: i64,
        ) -> CoreResult<bool> {
            if self.release_delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.release_delay_ms)).await;
            }
            *self.release_calls.lock().unwrap() += 1;
            let mut g = self.leases.lock().unwrap();
            if let Some(entry) = g.get_mut(session_id) {
                if entry.owner.as_deref() == Some(owner) && entry.epoch == epoch {
                    entry.owner = None;
                    entry.expires_at_ms = None;
                    return Ok(true);
                }
            }
            Ok(false)
        }

        async fn append_events_with_lease(
            &self,
            session_id: &str,
            expected_tenant: Option<&str>,
            lease: &SessionLeaseToken,
            now_ms: i64,
            events: &[SessionEventEnvelope],
        ) -> CoreResult<()> {
            if *self.fail_append_all.lock().unwrap() {
                return Err(CoreError::Storage(
                    "simulated transient flush failure".into(),
                ));
            }
            {
                let g = self.leases.lock().unwrap();
                let Some(entry) = g.get(session_id) else {
                    return Err(CoreError::Storage("lease fence rejected: missing".into()));
                };
                if entry.owner.as_deref() != Some(lease.owner.as_str())
                    || entry.epoch != lease.epoch
                {
                    return Err(CoreError::Storage(format!(
                        "lease fence rejected for session '{session_id}'"
                    )));
                }
                if entry.expires_at_ms.is_none_or(|exp| exp < now_ms) {
                    return Err(CoreError::Storage(format!(
                        "lease expired for session '{session_id}'"
                    )));
                }
            }
            if let Some(t) = expected_tenant {
                self.sessions
                    .append_events_for_tenant(session_id, t, events)
                    .await
            } else {
                self.sessions.append_events(session_id, events).await
            }
        }
    }

    struct SlowOkModel {
        delay_ms: u64,
        fail: bool,
    }

    #[async_trait]
    impl SurfaceModelPort for SlowOkModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            if self.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            }
            if self.fail {
                return Err(CoreError::Llm("simulated model failure".into()));
            }
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "done".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    #[tokio::test]
    async fn turn_lease_guard_renews_at_constant_epoch_fences_conflicts_and_releases() {
        let sessions = Arc::new(InMemorySessionPersistence::new());
        let lease_store = Arc::new(InMemoryLeaseStore::new(Arc::clone(&sessions)));

        let rt = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                session_lease_ttl_ms: 1_000,
                ..HarnessConfig::default()
            },
            Arc::clone(&sessions) as Arc<dyn SessionPersistencePort>,
            Arc::new(SlowOkModel {
                delay_ms: 450,
                fail: false,
            }),
        )
        .with_session_leases(Arc::clone(&lease_store) as Arc<dyn SessionLeasePort>)
        .with_lease_owner_id("node-a")
        .into_arc();

        rt.create_session_header_for_tenant("s-lease", "t1", None, None, None)
            .await
            .unwrap();

        // Turn runs long enough for heartbeat renewal (>= 333ms) and releases cleanly at completion.
        let res = rt
            .send_message_with_attachments_for_tenant("s-lease", "t1", "hello", None, &[])
            .await
            .unwrap();
        assert_eq!(res.final_text.as_deref(), Some("done"));
        assert!(*lease_store.renew_calls.lock().unwrap() >= 1);
        assert!(*lease_store.release_calls.lock().unwrap() >= 1);
        assert!(lease_store.leases.lock().unwrap()["s-lease"]
            .owner
            .is_none());

        // Pre-held lease by another writer rejects a competing turn with conflict error.
        let future = chrono::Utc::now().timestamp_millis() + 60_000;
        lease_store.force_steal("s-lease", "other-host", future);
        let conflict = rt
            .send_message_with_attachments_for_tenant("s-lease", "t1", "blocked", None, &[])
            .await
            .unwrap_err();
        assert!(conflict
            .to_string()
            .contains("currently leased by another writer"));
    }

    #[tokio::test]
    async fn stale_epoch_mid_turn_steal_rejects_fenced_append_and_errors_release_lease() {
        let sessions = Arc::new(InMemorySessionPersistence::new());
        let lease_store = Arc::new(InMemoryLeaseStore::new(Arc::clone(&sessions)));

        // Direct guard + fenced persistence test: mid-turn takeover invalidates old epoch.
        let guard = TurnLeaseGuard::acquire(
            Arc::clone(&lease_store) as Arc<dyn SessionLeasePort>,
            "s-steal",
            None,
            "node-a".into(),
            5_000,
        )
        .await
        .unwrap();
        let initial_epoch = guard.token_snapshot().epoch;
        let fenced =
            guard.fenced_persistence(Arc::clone(&sessions) as Arc<dyn SessionPersistencePort>);

        // Another writer steals the lease (epoch advances).
        lease_store.force_steal(
            "s-steal",
            "node-b",
            chrono::Utc::now().timestamp_millis() + 30_000,
        );
        assert_eq!(guard.token_snapshot().epoch, initial_epoch);

        let err = fenced.append_events("s-steal", &[]).await.unwrap_err();
        assert!(err.to_string().contains("lease fence rejected"));
        guard.release().await;
        // Release by stale epoch must NOT clobber node-b's active lease!
        assert_eq!(
            lease_store.leases.lock().unwrap()["s-steal"]
                .owner
                .as_deref(),
            Some("node-b")
        );

        // Model error during turn still releases lease cleanly.
        let rt_err = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                session_lease_ttl_ms: 2_000,
                ..HarnessConfig::default()
            },
            Arc::clone(&sessions) as Arc<dyn SessionPersistencePort>,
            Arc::new(SlowOkModel {
                delay_ms: 0,
                fail: true,
            }),
        )
        .with_session_leases(Arc::clone(&lease_store) as Arc<dyn SessionLeasePort>)
        .into_arc();

        rt_err
            .create_session_header_for_tenant("s-err", "t1", None, None, None)
            .await
            .unwrap();
        assert!(rt_err
            .send_message_with_attachments_for_tenant("s-err", "t1", "boom", None, &[])
            .await
            .is_err());
        assert!(lease_store.leases.lock().unwrap()["s-err"].owner.is_none());
    }

    struct FailOnceScopeSpill {
        fail_once: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl agistack_core::agent::spill::SpillStorePort for FailOnceScopeSpill {
        async fn save(&self, _session_id: &str, _spill_id: &str, _content: &str) -> CoreResult<()> {
            Ok(())
        }
        async fn load(&self, _session_id: &str, _spill_id: &str) -> CoreResult<Option<Arc<str>>> {
            Ok(None)
        }
        fn scoped_for_tenant(
            &self,
            _tenant_id: &str,
        ) -> CoreResult<Option<Arc<dyn agistack_core::agent::spill::SpillStorePort>>> {
            if self
                .fail_once
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(CoreError::Storage(
                    "simulated early spill scope failure".into(),
                ));
            }
            Ok(None)
        }
    }

    #[tokio::test]
    async fn early_run_locked_turn_error_synchronously_releases_lease_without_self_contention() {
        let sessions = Arc::new(InMemorySessionPersistence::new());
        // Artificial 60ms release latency guarantees a detached Drop-spawned release would
        // STILL hold the lease when send_message* returns and trigger immediate 409 self-conflict.
        let lease_store =
            Arc::new(InMemoryLeaseStore::new(Arc::clone(&sessions)).with_release_delay_ms(60));
        let fail_spill = Arc::new(FailOnceScopeSpill {
            fail_once: std::sync::atomic::AtomicBool::new(true),
        });

        let rt = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                session_lease_ttl_ms: 5_000,
                ..HarnessConfig::default()
            },
            Arc::clone(&sessions) as Arc<dyn SessionPersistencePort>,
            Arc::new(SlowOkModel {
                delay_ms: 25,
                fail: false,
            }),
        )
        .with_spill(fail_spill)
        .with_session_leases(Arc::clone(&lease_store) as Arc<dyn SessionLeasePort>)
        .with_lease_owner_id("node-early")
        .into_arc();

        rt.create_session_header_for_tenant("s-early", "t1", None, None, None)
            .await
            .unwrap();

        let setup_err = rt
            .send_message_with_attachments_for_tenant("s-early", "t1", "early fail", None, &[])
            .await
            .unwrap_err();
        assert!(setup_err
            .to_string()
            .contains("simulated early spill scope failure"));
        assert!(
            lease_store.leases.lock().unwrap()["s-early"]
                .owner
                .is_none(),
            "lease MUST be synchronously released before send_message* returns on setup error"
        );

        // A cleanup flush must preserve the first storage error.
        lease_store.set_fail_append_all(true);
        let rt_steer = Arc::clone(&rt);
        let steer_task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let _ = rt_steer
                .steer_message_for_tenant("s-early", "t1", "queued during failing turn")
                .await;
        });
        let flush_err = rt
            .send_message_with_attachments_for_tenant("s-early", "t1", "transient", None, &[])
            .await
            .unwrap_err();
        assert!(flush_err
            .to_string()
            .contains("simulated transient flush failure"));
        assert!(
            lease_store.leases.lock().unwrap()["s-early"]
                .owner
                .is_none(),
            "lease MUST be synchronously released before send_message* returns on flush error"
        );
        let _ = steer_task.await;

        // 3. Clear transient fault: immediate follow-up turn acquires cleanly with ZERO 409 self-contention.
        lease_store.set_fail_append_all(false);
        let retry = rt
            .send_message_with_attachments_for_tenant("s-early", "t1", "retry ok", None, &[])
            .await
            .expect("immediate retry must not hit self-contention");
        assert_eq!(retry.final_text.as_deref(), Some("done"));
        assert_eq!(
            *lease_store.conflict_count.lock().unwrap(),
            0,
            "zero self-contention conflicts expected across early errors, queued steers, and retries"
        );
    }

    mod loss;
}
