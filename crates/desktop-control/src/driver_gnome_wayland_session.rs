//! GNOME Wayland portal session lifecycle, RAII in-flight operation leasing,
//! race-free 90-second idle auto-disconnect, tracked keysym press/release,
//! `Shift+Insert` paste sequence, and clipboard adapter.

use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;

use super::portal::{
    GnomePortalBackend, GnomePortalSessionInfo, MonotonicClock, RestoreTokenStore, XkbLayoutInfo,
    XKB_KEY_INSERT, XKB_KEY_SHIFT_L,
};
use crate::clipboard::{ClipboardBackend, ClipboardSnapshot};
use crate::driver::{AppLaunchAllowlist, CursorPoint};
use crate::linux_detect::correlate_clipboard_marker;

#[derive(Clone)]
pub(super) struct ActivePortalSession {
    pub(super) info: GnomePortalSessionInfo,
    pub(super) last_activity_ms: u64,
}

pub(super) struct GnomeState {
    pub(super) active_session: Option<ActivePortalSession>,
    pub(super) in_flight_ops: usize,
    pub(super) watchdog_running: bool,
    pub(super) locked_window_id: Option<String>,
    pub(super) held_modifiers: Vec<u32>,
    pub(super) held_buttons: Vec<i32>,
    pub(super) last_cursor: CursorPoint,
    pub(super) last_xkb: Option<XkbLayoutInfo>,
    pub(super) last_mutter_idle_ms: Option<u64>,
    pub(super) clipboard_ownership: Option<(String, String)>,
    pub(super) allowlist: AppLaunchAllowlist,
}

pub(super) struct GnomeInner {
    pub(super) token_store: RestoreTokenStore,
    pub(super) backend: Arc<dyn GnomePortalBackend>,
    pub(super) clock: Arc<dyn MonotonicClock>,
    pub(super) idle_timeout_ms: u64,
    pub(super) watchdog_poll: Duration,
    pub(super) session_op_lock: tokio::sync::Mutex<()>,
    pub(super) state: StdMutex<GnomeState>,
}

/// RAII lease holding an active portal session open across multi-step operations.
///
/// While at least one lease is live (`in_flight_ops > 0`), idle disconnect will
/// never tear down the active session or clear held modifiers. Dropping the lease
/// decrements `in_flight_ops` and refreshes `last_activity_ms`.
pub(super) struct ActiveSessionLease {
    inner: Arc<GnomeInner>,
    pub(super) session: GnomePortalSessionInfo,
}

impl Drop for ActiveSessionLease {
    fn drop(&mut self) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.in_flight_ops = st.in_flight_ops.saturating_sub(1);
        if let Some(sess) = st.active_session.as_mut() {
            if sess.info.session_handle == self.session.session_handle {
                sess.last_activity_ms = self.inner.clock.now_ms();
            }
        }
    }
}

impl GnomeInner {
    pub(super) fn record_clipboard_ownership(&self, text: &str, marker: Option<&str>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.clipboard_ownership = marker.map(|m| (text.to_string(), m.to_string()));
    }

    pub(super) fn resolve_clipboard_ownership(&self, live_text: Option<&str>) -> Option<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let matched = correlate_clipboard_marker(live_text, st.clipboard_ownership.as_ref());
        if matched.is_none() {
            st.clipboard_ownership = None;
        }
        matched
    }

    /// Tears down an idle portal session ONLY when `in_flight_ops == 0` AND
    /// `driver_idle_ms >= idle_timeout_ms` (re-checked under lock after awaiting
    /// `Mutter.IdleMonitor.GetIdletime`). Must be called while holding `session_op_lock`.
    pub(super) async fn check_and_disconnect_locked(&self) -> Result<bool, String> {
        let candidate_handle = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.in_flight_ops > 0 {
                return Ok(false);
            }
            let Some(sess) = st.active_session.as_ref() else {
                return Ok(false);
            };
            let driver_idle_ms = self.clock.now_ms().saturating_sub(sess.last_activity_ms);
            if driver_idle_ms < self.idle_timeout_ms {
                return Ok(false);
            }
            sess.info.session_handle.clone()
        };

        // Query Mutter.IdleMonitor outside the sync mutex, then re-verify under lock
        // before disconnecting so in-flight ops or recent activity are never clobbered.
        let mutter_idle_ms = self.backend.mutter_idle_time_ms().await.unwrap_or(0);

        let handle_to_close = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.last_mutter_idle_ms = Some(mutter_idle_ms);
            if st.in_flight_ops > 0 {
                return Ok(false);
            }
            let Some(sess) = st.active_session.as_ref() else {
                return Ok(false);
            };
            if sess.info.session_handle != candidate_handle {
                return Ok(false);
            }
            let driver_idle_ms = self.clock.now_ms().saturating_sub(sess.last_activity_ms);
            if driver_idle_ms < self.idle_timeout_ms {
                return Ok(false);
            }
            st.active_session = None;
            st.held_modifiers.clear();
            st.held_buttons.clear();
            candidate_handle
        };

        self.backend.close_session(&handle_to_close).await?;
        Ok(true)
    }

    /// Acquires an RAII lease on an existing active session without opening a new one.
    pub(super) async fn try_acquire_existing_lease(self: &Arc<Self>) -> Option<ActiveSessionLease> {
        let _guard = self.session_op_lock.lock().await;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let session = {
            let sess = st.active_session.as_mut()?;
            sess.last_activity_ms = self.clock.now_ms();
            sess.info.clone()
        };
        st.in_flight_ops += 1;
        Some(ActiveSessionLease {
            inner: Arc::clone(self),
            session,
        })
    }

    /// Ensures an active portal session exists and returns an RAII [`ActiveSessionLease`].
    ///
    /// If an existing session has been idle for `>= 90s` with no in-flight ops,
    /// tears it down (ignoring stale `close_session` errors) before opening a fresh
    /// session with the persisted `0o600` `restore_token`.
    pub(super) async fn ensure_session_lease(
        self: &Arc<Self>,
    ) -> Result<ActiveSessionLease, String> {
        let _guard = self.session_op_lock.lock().await;
        if let Err(err) = self.check_and_disconnect_locked().await {
            tracing::debug!(error = %err, "ignoring stale GNOME portal close error before reopen");
        }

        let existing = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let info = st.active_session.as_mut().map(|sess| {
                sess.last_activity_ms = self.clock.now_ms();
                sess.info.clone()
            });
            if info.is_some() {
                st.in_flight_ops += 1;
            }
            info
        };
        if let Some(session) = existing {
            return Ok(ActiveSessionLease {
                inner: Arc::clone(self),
                session,
            });
        }

        let persisted = self.token_store.load()?;
        let info = self.backend.open_session(persisted.as_deref()).await?;
        if let Some(new_token) = info.restore_token.as_deref() {
            if let Err(err) = self.token_store.save(new_token) {
                let _ = self.backend.close_session(&info.session_handle).await;
                return Err(err);
            }
        }
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.active_session = Some(ActivePortalSession {
                info: info.clone(),
                last_activity_ms: self.clock.now_ms(),
            });
            st.in_flight_ops += 1;
        }
        self.maybe_spawn_watchdog();
        Ok(ActiveSessionLease {
            inner: Arc::clone(self),
            session: info,
        })
    }

    pub(super) fn maybe_spawn_watchdog(self: &Arc<Self>) {
        let should_spawn = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.watchdog_running || st.active_session.is_none() {
                false
            } else {
                st.watchdog_running = true;
                true
            }
        };
        if !should_spawn {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.watchdog_running = false;
            return;
        };
        let weak = Arc::downgrade(self);
        handle.spawn(async move {
            loop {
                let poll = {
                    let Some(inner) = weak.upgrade() else {
                        break;
                    };
                    let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.active_session.is_none() {
                        st.watchdog_running = false;
                        break;
                    }
                    inner.watchdog_poll
                };
                tokio::time::sleep(poll).await;
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                let _guard = inner.session_op_lock.lock().await;
                let _ = inner.check_and_disconnect_locked().await;
                let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.active_session.is_none() {
                    st.watchdog_running = false;
                    break;
                }
            }
        });
    }

    pub(super) async fn press_keysyms_tracked(
        &self,
        session_handle: &str,
        syms: &[u32],
    ) -> Result<Vec<u32>, String> {
        let mut pressed = Vec::with_capacity(syms.len());
        for &sym in syms {
            if let Err(err) = self
                .backend
                .notify_keyboard_keysym(session_handle, sym, true)
                .await
            {
                self.release_keysyms_tracked(session_handle, &pressed).await;
                return Err(err);
            }
            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if !st.held_modifiers.contains(&sym) {
                    st.held_modifiers.push(sym);
                }
            }
            pressed.push(sym);
        }
        Ok(pressed)
    }

    pub(super) async fn release_keysyms_tracked(&self, session_handle: &str, syms: &[u32]) {
        for &sym in syms.iter().rev() {
            let _ = self
                .backend
                .notify_keyboard_keysym(session_handle, sym, false)
                .await;
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.held_modifiers.retain(|&k| k != sym);
        }
    }

    pub(super) async fn press_pointer_button_tracked(
        &self,
        session_handle: &str,
        code: i32,
    ) -> Result<(), String> {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.held_buttons.contains(&code) {
                st.held_buttons.push(code);
            }
        }
        if let Err(err) = self
            .backend
            .notify_pointer_button(session_handle, code, true)
            .await
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.held_buttons.retain(|&b| b != code);
            return Err(err);
        }
        Ok(())
    }

    pub(super) async fn release_pointer_button_tracked(
        &self,
        session_handle: &str,
        code: i32,
    ) -> Result<(), String> {
        let res = self
            .backend
            .notify_pointer_button(session_handle, code, false)
            .await;
        if res.is_ok() {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.held_buttons.retain(|&b| b != code);
        }
        res
    }

    pub(super) async fn send_shift_insert(&self, session_handle: &str) -> Result<(), String> {
        let pressed = self
            .press_keysyms_tracked(session_handle, &[XKB_KEY_SHIFT_L])
            .await?;
        let insert_res = async {
            self.backend
                .notify_keyboard_keysym(session_handle, XKB_KEY_INSERT, true)
                .await?;
            self.backend
                .notify_keyboard_keysym(session_handle, XKB_KEY_INSERT, false)
                .await
        }
        .await;
        self.release_keysyms_tracked(session_handle, &pressed).await;
        insert_res
    }
}

pub(super) struct GnomeInnerClipboard(pub(super) Arc<GnomeInner>);

#[async_trait]
impl ClipboardBackend for GnomeInnerClipboard {
    async fn read_snapshot(&self) -> Result<ClipboardSnapshot, String> {
        let text = self.0.backend.clipboard_read().await?;
        let ownership_marker = self.0.resolve_clipboard_ownership(text.as_deref());
        Ok(ClipboardSnapshot {
            text,
            ownership_marker,
        })
    }

    async fn write_with_marker(&self, text: &str, marker: Option<&str>) -> Result<(), String> {
        self.0.backend.clipboard_write(text).await?;
        self.0.record_clipboard_ownership(text, marker);
        Ok(())
    }

    async fn clear_clipboard(&self) -> Result<(), String> {
        self.0.record_clipboard_ownership("", None);
        self.0.backend.clipboard_clear().await
    }
}
