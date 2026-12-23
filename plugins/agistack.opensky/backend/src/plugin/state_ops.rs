//! Recording history, model/session lifecycle reactions, and emergency stop
//! operations for [`OpenskyState`].

use agistack_opensky_contracts::{OpenskyRecordingDto, OpenskyStreamEvent};
use agistack_plugin_sdk::native::PrincipalContext;
use agistack_runtime::{
    DesktopBrowserRequest, DesktopInputRequest, DesktopInspectRequest, DesktopSurfaceRequest,
};
use serde_json::{json, Value};
use tokio::task::AbortHandle;

use crate::agent_turn::cancel_active_desktop_session;
use crate::guard::ReviewMode;

use super::{now_ms, BrowserSessionRecord, OpenskyState, MAX_RECORDING_HISTORY};

/// Outcome of inspecting a tenant's recording before initiating a stop call.
pub enum RecordingStopClaim {
    /// Recording is active and now claimed exclusively for `RecordStop`.
    Claimed,
    /// Recording already finished cleanly and persisted its artifact.
    AlreadyCompleted(OpenskyRecordingDto),
    /// Another task (manual stop or auto-finalize) is already stopping this recording.
    AlreadyStopping,
    /// Recording does not exist for this tenant or is no longer active.
    NotFound,
}

impl OpenskyState {
    pub fn list_recordings(&self, tenant_id: &str) -> Vec<OpenskyRecordingDto> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recordings
            .get(tenant_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn active_recording_id(&self, tenant_id: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_recordings
            .get(tenant_id)
            .cloned()
    }

    pub fn push_recording(&self, tenant_id: &str, dto: OpenskyRecordingDto) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if dto.status == "recording" {
            if let Some((_, prev_timer)) = st.recording_timers.remove(tenant_id) {
                prev_timer.abort();
            }
            st.active_recordings
                .insert(tenant_id.to_string(), dto.id.clone());
        }
        let history = st.recordings.entry(tenant_id.to_string()).or_default();
        history.insert(0, dto);
        history.truncate(MAX_RECORDING_HISTORY);
        st.updated_at_ms = now_ms();
    }

    pub fn set_recording_timer(&self, tenant_id: &str, rec_id: &str, handle: AbortHandle) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if st.active_recordings.get(tenant_id).map(String::as_str) == Some(rec_id) {
            if let Some((_, prev)) = st
                .recording_timers
                .insert(tenant_id.to_string(), (rec_id.to_string(), handle))
            {
                prev.abort();
            }
        } else {
            handle.abort();
        }
    }

    pub fn claim_recording_stop(
        &self,
        tenant_id: &str,
        rec_id: &str,
        from_auto_timer: bool,
    ) -> RecordingStopClaim {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let is_active = st.active_recordings.get(tenant_id).map(String::as_str) == Some(rec_id);
        if !is_active {
            if !from_auto_timer {
                if let Some(existing) = st
                    .recordings
                    .get(tenant_id)
                    .and_then(|list| list.iter().find(|r| r.id == rec_id))
                    .cloned()
                {
                    if existing.status == "completed" {
                        return RecordingStopClaim::AlreadyCompleted(existing);
                    }
                }
            }
            return RecordingStopClaim::NotFound;
        }
        if from_auto_timer {
            if st
                .recording_timers
                .get(tenant_id)
                .is_some_and(|(id, _)| id == rec_id)
            {
                st.recording_timers.remove(tenant_id);
            }
        } else if st
            .recording_timers
            .get(tenant_id)
            .is_some_and(|(id, _)| id == rec_id)
        {
            if let Some((_, handle)) = st.recording_timers.remove(tenant_id) {
                handle.abort();
            }
        }
        if !st.stopping_recordings.insert(rec_id.to_string()) {
            return RecordingStopClaim::AlreadyStopping;
        }
        RecordingStopClaim::Claimed
    }

    pub fn complete_recording(
        &self,
        tenant_id: &str,
        rec_id: &str,
        completed_at: u64,
        output_path: Option<String>,
        status_override: Option<&str>,
        abort_timer: bool,
    ) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.stopping_recordings.remove(rec_id);
        if st.active_recordings.get(tenant_id).map(String::as_str) == Some(rec_id) {
            st.active_recordings.remove(tenant_id);
        }
        if abort_timer
            && st
                .recording_timers
                .get(tenant_id)
                .is_some_and(|(id, _)| id == rec_id)
        {
            if let Some((_, handle)) = st.recording_timers.remove(tenant_id) {
                handle.abort();
            }
        }
        if let Some(list) = st.recordings.get_mut(tenant_id) {
            if let Some(rec) = list.iter_mut().find(|r| r.id == rec_id) {
                rec.status = status_override.unwrap_or("completed").into();
                rec.completed_at_ms = Some(completed_at);
                if output_path.is_some() {
                    rec.output_path = output_path;
                }
            }
        }
        st.updated_at_ms = now_ms();
    }

    /// Resets `reviewMode: never -> matters` and `shareControls -> false` whenever
    /// the host LLM or realtime model binding changes.
    pub fn handle_model_rebind(&self, is_realtime: bool, payload: &Value) {
        let provider = payload
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("");
        let model = payload.get("model").and_then(Value::as_str).unwrap_or("");
        let display_model = match (provider.is_empty(), model.is_empty()) {
            (false, false) => Some(format!("{provider}/{model}")),
            (true, false) => Some(model.to_string()),
            _ => None,
        };
        let bound_flag = payload.get("bound").and_then(Value::as_bool);

        // Drop the state lock BEFORE calling `settings_edit` to avoid reentrant locks.
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if is_realtime {
                let bound = bound_flag.unwrap_or(display_model.is_some());
                st.realtime_bound = bound;
                if !bound {
                    st.active_realtime_model = None;
                } else if display_model.is_some() {
                    st.active_realtime_model = display_model;
                }
            } else {
                let bound = bound_flag.unwrap_or(true);
                st.model_bound = bound;
                if !bound {
                    st.active_model = None;
                } else if display_model.is_some() {
                    st.active_model = display_model;
                }
            }
            if st.review_mode == ReviewMode::Never {
                st.review_mode = ReviewMode::Matters;
            }
            st.share_controls = false;
            st.updated_at_ms = now_ms();
        }

        let _ = self.host.settings_edit(|val| {
            if let Some(obj) = val.as_object_mut() {
                let current_rm = obj
                    .get("review_mode")
                    .or_else(|| obj.get("reviewMode"))
                    .and_then(Value::as_str)
                    .and_then(ReviewMode::parse);
                if current_rm == Some(ReviewMode::Never) {
                    obj.insert("review_mode".into(), json!("matters"));
                    if obj.contains_key("reviewMode") {
                        obj.insert("reviewMode".into(), json!("matters"));
                    }
                }
                obj.insert("share_controls".into(), json!(false));
                if obj.contains_key("shareControls") {
                    obj.insert("shareControls".into(), json!(false));
                }
            }
        });

        self.broadcast_global_status();
    }

    pub fn handle_session_deleted(&self, tenant_id: &str, session_id: &str) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let tenant_prefix = format!("{tenant_id}:");
        st.desktop_sessions
            .retain(|key, sid| !(key.starts_with(&tenant_prefix) && sid == session_id));
        let zoom_exact = Self::session_zoom_key(tenant_id, session_id);
        let zoom_prefix = format!("{zoom_exact}:");
        st.zoom_crops
            .retain(|k, _| k != &zoom_exact && !k.starts_with(&zoom_prefix));
        st.updated_at_ms = now_ms();
    }

    pub fn active_browser_session(&self, tenant_id: &str) -> Option<BrowserSessionRecord> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .browser_sessions
            .get(tenant_id)
            .cloned()
    }

    pub fn set_active_browser_session(
        &self,
        tenant_id: &str,
        record: Option<BrowserSessionRecord>,
    ) -> Option<BrowserSessionRecord> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let prev = if let Some(rec) = record {
            st.browser_sessions.insert(tenant_id.to_string(), rec)
        } else {
            st.browser_sessions.remove(tenant_id)
        };
        st.updated_at_ms = now_ms();
        prev
    }

    pub fn take_active_browser_session(&self, tenant_id: &str) -> Option<BrowserSessionRecord> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let removed = st.browser_sessions.remove(tenant_id);
        st.updated_at_ms = now_ms();
        removed
    }

    /// Immediately halts in-flight actions, live voice sessions, active recordings
    /// for this tenant, releases held inputs, clears overlays, clears tenant zoom
    /// budgets, closes active isolated browser sessions, and cancels any active
    /// Opensky desktop agent session.
    pub async fn emergency_stop(&self, principal: &PrincipalContext) {
        let (new_epoch, closed_browser, stopped_recording) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.cancel_epoch = st.cancel_epoch.saturating_add(1);
            let new_epoch = st.cancel_epoch;
            st.active = false;
            if let Some((_, timer)) = st.recording_timers.remove(&principal.tenant_id) {
                timer.abort();
            }
            let active_rec = st
                .active_recordings
                .remove(&principal.tenant_id)
                .filter(|id| st.stopping_recordings.insert(id.clone()));
            st.active_workflows.remove(&principal.tenant_id);
            st.lessons.remove(&principal.tenant_id);
            let browser = st.browser_sessions.remove(&principal.tenant_id);
            st.mode = "idle".into();
            st.badges = None;
            st.control_refs.clear();
            let sess_prefix = format!("session:{}:", principal.tenant_id);
            let local_prefix = format!("local:{}:", principal.tenant_id);
            let wf_prefix = format!("workflow:{}:", principal.tenant_id);
            st.zoom_crops.retain(|k, _| {
                !k.starts_with(&sess_prefix)
                    && !k.starts_with(&local_prefix)
                    && !k.starts_with(&wf_prefix)
            });
            st.updated_at_ms = now_ms();
            (new_epoch, browser, active_rec)
        };
        self.cancel_epoch_tx.send_if_modified(|v| {
            if new_epoch > *v {
                *v = new_epoch;
                true
            } else {
                false
            }
        });

        let _ = self.voice.stop_for_tenant(self, &principal.tenant_id).await;

        if let Some(rec_id) = stopped_recording {
            match self
                .host
                .desktop_inspect_call(
                    principal,
                    DesktopInspectRequest::RecordStop {
                        recording_id: rec_id.clone(),
                    },
                )
                .await
            {
                Ok(resp) if resp.ok => {
                    let output_path = resp
                        .data
                        .get("output_path")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    self.complete_recording(
                        &principal.tenant_id,
                        &rec_id,
                        now_ms(),
                        output_path,
                        Some("completed"),
                        true,
                    );
                }
                _ => {
                    self.complete_recording(
                        &principal.tenant_id,
                        &rec_id,
                        now_ms(),
                        None,
                        Some("stopped"),
                        true,
                    );
                }
            }
        }

        if let Some(browser) = closed_browser {
            let _ = self
                .host
                .desktop_browser_call(
                    principal,
                    DesktopBrowserRequest::Close {
                        session_id: browser.session_id,
                    },
                )
                .await;
        }
        let _ = self
            .host
            .desktop_input_call(principal, DesktopInputRequest::ReleaseAll)
            .await;
        let _ = self
            .host
            .desktop_surface_call(
                principal,
                DesktopSurfaceRequest::OverlayClear { mark_id: None },
            )
            .await;
        let _ = self
            .host
            .desktop_surface_call(
                principal,
                DesktopSurfaceRequest::SetTrayStatus {
                    status: "idle".into(),
                    tooltip: Some("Opensky Desktop Assistant (Idle)".into()),
                },
            )
            .await;
        cancel_active_desktop_session(self, principal).await;
        self.sync_hotkeys_now().await;

        self.emit_sse_for_tenant(
            &principal.tenant_id,
            OpenskyStreamEvent::BadgesUpdated { badges: Vec::new() },
        );
        self.broadcast_status_for_tenant(&principal.tenant_id);
    }

    /// Global emergency stop invoked by OS-level `escape_hotkey` or `tray_stop`
    /// epoch bumps: halts all active turns, voice, workflows, learning lessons,
    /// overlays, isolated browser sessions, and recordings across every tenant.
    pub async fn emergency_stop_all(&self, principal: &PrincipalContext) {
        let (new_epoch, closed_browsers, stopped_recordings) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.cancel_epoch = st.cancel_epoch.saturating_add(1);
            let new_epoch = st.cancel_epoch;
            st.active = false;
            for (_, (_, timer)) in st.recording_timers.drain() {
                timer.abort();
            }
            let drained_recs: Vec<(String, String)> = st.active_recordings.drain().collect();
            let mut active_recs = Vec::with_capacity(drained_recs.len());
            for (tid, rec_id) in drained_recs {
                if st.stopping_recordings.insert(rec_id.clone()) {
                    active_recs.push((tid, rec_id));
                }
            }
            st.active_workflows.clear();
            st.lessons.clear();
            let browsers: Vec<BrowserSessionRecord> =
                st.browser_sessions.drain().map(|(_, b)| b).collect();
            st.mode = "idle".into();
            st.badges = None;
            st.control_refs.clear();
            st.zoom_crops.clear();
            st.updated_at_ms = now_ms();
            (new_epoch, browsers, active_recs)
        };
        self.cancel_epoch_tx.send_if_modified(|v| {
            if new_epoch > *v {
                *v = new_epoch;
                true
            } else {
                false
            }
        });

        self.voice.stop_all(self).await;

        for (tid, rec_id) in stopped_recordings {
            match self
                .host
                .desktop_inspect_call(
                    principal,
                    DesktopInspectRequest::RecordStop {
                        recording_id: rec_id.clone(),
                    },
                )
                .await
            {
                Ok(resp) if resp.ok => {
                    let output_path = resp
                        .data
                        .get("output_path")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    self.complete_recording(
                        &tid,
                        &rec_id,
                        now_ms(),
                        output_path,
                        Some("completed"),
                        true,
                    );
                }
                _ => {
                    self.complete_recording(&tid, &rec_id, now_ms(), None, Some("stopped"), true);
                }
            }
        }

        for browser in closed_browsers {
            let _ = self
                .host
                .desktop_browser_call(
                    principal,
                    DesktopBrowserRequest::Close {
                        session_id: browser.session_id,
                    },
                )
                .await;
        }
        let _ = self
            .host
            .desktop_input_call(principal, DesktopInputRequest::ReleaseAll)
            .await;
        let _ = self
            .host
            .desktop_surface_call(
                principal,
                DesktopSurfaceRequest::OverlayClear { mark_id: None },
            )
            .await;
        let _ = self
            .host
            .desktop_surface_call(
                principal,
                DesktopSurfaceRequest::SetTrayStatus {
                    status: "idle".into(),
                    tooltip: Some("Opensky Desktop Assistant (Idle)".into()),
                },
            )
            .await;
        crate::agent_turn::cancel_all_desktop_sessions(self, principal).await;
        self.sync_hotkeys_now().await;

        self.emit_sse_global(OpenskyStreamEvent::BadgesUpdated { badges: Vec::new() });
        self.broadcast_global_status();
    }
}
