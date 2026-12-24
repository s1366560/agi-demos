//! Thread-safe runtime state for an activated `agistack.opensky` instance.
//!
//! All interior locks are short synchronous `std::sync::Mutex` critical sections
//! dropped strictly before any `.await` or reentrant Host callback.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agistack_core::ports::CoreResult;
use agistack_opensky_contracts::{
    OpenskyBadgeDto, OpenskyLessonDto, OpenskyRecordingDto, OpenskyStatusDto, OpenskyStreamEvent,
};
use agistack_plugin_sdk::native::ScopedHostApi;
use serde_json::Value;
use tokio::sync::broadcast;
use tokio::task::AbortHandle;

use crate::guard::verify::{
    ControlRefEntry, ControlRefTable, RawControlNode, SanitizedControlView,
};
use crate::guard::ReviewMode;
use crate::learning::WorkflowLesson;
use crate::voice::{inspect_realtime_binding, LiveVoiceController};

#[path = "state_hotkeys.rs"]
mod hotkeys;
#[path = "state_ops.rs"]
mod ops;

pub use hotkeys::{ActiveEscapeGuard, OpenskySensitivity, HOTKEY_TOGGLE_BAR_ID};
pub use ops::RecordingStopClaim;

const BADGES_TTL: Duration = Duration::from_secs(20);
const MAX_RECORDING_HISTORY: usize = 32;
const SSE_BUFFER_CAPACITY: usize = 128;

/// Save-only host port for a screenshot captured in the bound desktop session.
pub type OpenskyImageStore = Arc<dyn Fn(&str, &str, &[u8]) -> CoreResult<String> + Send + Sync>;

/// Active isolated single-origin browser session bound to one tenant.
#[derive(Debug, Clone)]
pub struct BrowserSessionRecord {
    pub session_id: String,
    pub origin: String,
    pub url: String,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug, Clone)]
struct ActiveBadges {
    items: Vec<OpenskyBadgeDto>,
    issued_at: Instant,
}

#[derive(Debug, Clone)]
pub struct SessionTurnScope {
    pub(super) guard_id: u64,
    pub display_id: Option<String>,
    pub window_only: Option<bool>,
}

/// RAII guard clearing a delegated `/command` turn's bound display/window scope
/// when the turn completes, errors, or is cancelled.
pub struct SessionTurnScopeGuard {
    inner: Arc<StdMutex<OpenskyInner>>,
    key: String,
    guard_id: u64,
}

impl Drop for SessionTurnScopeGuard {
    fn drop(&mut self) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if st
            .session_turn_scopes
            .get(&self.key)
            .is_some_and(|scope| scope.guard_id == self.guard_id)
        {
            st.session_turn_scopes.remove(&self.key);
        }
    }
}

pub(super) struct OpenskyInner {
    mounted: bool,
    active: bool,
    mode: String,
    locale: String,
    pub(super) hotkey: String,
    sensitivity: OpenskySensitivity,
    window_only: bool,
    voice_enabled: bool,
    show_overlay_marks: bool,
    max_recording_seconds: u8,
    require_hand_for_risky: bool,
    review_mode: ReviewMode,
    share_controls: bool,
    model_bound: bool,
    realtime_bound: bool,
    active_model: Option<String>,
    active_realtime_model: Option<String>,
    window_locked: bool,
    locked_window_id: Option<String>,
    locked_window_title: Option<String>,
    selected_display_id: Option<String>,
    active_recordings: HashMap<String, String>,
    recordings: HashMap<String, Vec<OpenskyRecordingDto>>,
    recording_timers: HashMap<String, (String, AbortHandle)>,
    stopping_recordings: HashSet<String>,
    active_workflows: HashMap<String, String>,
    desktop_sessions: BTreeMap<String, String>,
    browser_sessions: HashMap<String, BrowserSessionRecord>,
    badges: Option<ActiveBadges>,
    control_refs: ControlRefTable,
    zoom_crops: HashMap<String, usize>,
    session_turn_scopes: HashMap<String, SessionTurnScope>,
    next_turn_scope_id: u64,
    pub(super) lessons: HashMap<String, WorkflowLesson>,
    pub(super) active_escape_scopes: usize,
    pub(super) last_synced_hotkey: Option<String>,
    pub(super) last_synced_escape: bool,
    cancel_epoch: u64,
    updated_at_ms: u64,
}

impl Default for OpenskyInner {
    fn default() -> Self {
        Self {
            mounted: true,
            active: false,
            mode: "idle".into(),
            locale: "auto".into(),
            hotkey: "CommandOrControl+Shift+Space".into(),
            sensitivity: OpenskySensitivity::Normal,
            window_only: false,
            voice_enabled: false,
            show_overlay_marks: true,
            max_recording_seconds: 15,
            require_hand_for_risky: true,
            review_mode: ReviewMode::Matters,
            share_controls: false,
            model_bound: false,
            realtime_bound: false,
            active_model: None,
            active_realtime_model: None,
            window_locked: false,
            locked_window_id: None,
            locked_window_title: None,
            selected_display_id: None,
            active_recordings: HashMap::new(),
            recordings: HashMap::new(),
            recording_timers: HashMap::new(),
            stopping_recordings: HashSet::new(),
            active_workflows: HashMap::new(),
            desktop_sessions: BTreeMap::new(),
            browser_sessions: HashMap::new(),
            badges: None,
            control_refs: ControlRefTable::default(),
            zoom_crops: HashMap::new(),
            session_turn_scopes: HashMap::new(),
            next_turn_scope_id: 1,
            lessons: HashMap::new(),
            active_escape_scopes: 0,
            last_synced_hotkey: None,
            last_synced_escape: false,
            cancel_epoch: 1,
            updated_at_ms: now_ms(),
        }
    }
}

/// Broadcast envelope tagging SSE events with an optional tenant scope so
/// `/stream` subscribers strictly receive only their own tenant's events.
#[derive(Debug, Clone)]
pub struct TenantSseEnvelope {
    pub tenant_id: Option<String>,
    pub event: OpenskyStreamEvent,
}

/// Shared state owned by one activated `agistack.opensky` plugin instance.
pub struct OpenskyState {
    host: ScopedHostApi,
    image_store: Option<OpenskyImageStore>,
    voice: Arc<LiveVoiceController>,
    sse_tx: broadcast::Sender<TenantSseEnvelope>,
    pub(super) cancel_epoch_tx: tokio::sync::watch::Sender<u64>,
    pub(super) inner: Arc<StdMutex<OpenskyInner>>,
    pub(super) hotkey_sync_lock: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for OpenskyState {
    fn drop(&mut self) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for (_, (_, handle)) in st.recording_timers.drain() {
            handle.abort();
        }
    }
}

impl OpenskyState {
    pub(crate) fn new(host: ScopedHostApi, image_store: Option<OpenskyImageStore>) -> Self {
        let (sse_tx, _) = broadcast::channel(SSE_BUFFER_CAPACITY);
        let (cancel_epoch_tx, _) = tokio::sync::watch::channel(1u64);
        let state = Self {
            host: host.clone(),
            image_store,
            voice: Arc::new(LiveVoiceController::new()),
            sse_tx,
            cancel_epoch_tx,
            inner: Arc::new(StdMutex::new(OpenskyInner::default())),
            hotkey_sync_lock: Arc::new(tokio::sync::Mutex::new(())),
        };
        let _ = state.apply_settings(&host.settings_get());
        if let Some(meta) = host.active_model_metadata() {
            state.sync_model_binding(true, Some(format!("{}/{}", meta.provider, meta.model)));
        }
        if let Ok(Some((provider, model, _))) = inspect_realtime_binding(&host) {
            state.sync_realtime_binding(true, Some(format!("{provider}/{model}")));
        }
        state
    }

    pub fn host(&self) -> &ScopedHostApi {
        &self.host
    }

    pub fn subscribe_cancel_epoch(&self) -> tokio::sync::watch::Receiver<u64> {
        self.cancel_epoch_tx.subscribe()
    }

    pub fn image_store(&self) -> Option<&OpenskyImageStore> {
        self.image_store.as_ref()
    }

    pub fn voice(&self) -> &Arc<LiveVoiceController> {
        &self.voice
    }

    pub fn sync_model_binding(&self, bound: bool, active_model: Option<String>) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.model_bound = bound;
        st.active_model = if bound { active_model } else { None };
        st.updated_at_ms = now_ms();
    }

    pub fn sync_realtime_binding(&self, bound: bool, active_realtime_model: Option<String>) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.realtime_bound = bound;
        st.active_realtime_model = if bound { active_realtime_model } else { None };
        st.updated_at_ms = now_ms();
    }

    pub fn emit_sse_for_tenant(&self, tenant_id: &str, event: OpenskyStreamEvent) {
        let _ = self.sse_tx.send(TenantSseEnvelope {
            tenant_id: Some(tenant_id.to_string()),
            event,
        });
    }

    pub fn emit_sse_global(&self, event: OpenskyStreamEvent) {
        let _ = self.sse_tx.send(TenantSseEnvelope {
            tenant_id: None,
            event,
        });
    }

    pub fn subscribe_sse(&self) -> broadcast::Receiver<TenantSseEnvelope> {
        self.sse_tx.subscribe()
    }

    pub fn broadcast_status_for_tenant(&self, tenant_id: &str) {
        self.emit_sse_for_tenant(
            tenant_id,
            OpenskyStreamEvent::Status {
                status: self.status_snapshot_for_tenant(tenant_id),
            },
        );
    }

    pub fn broadcast_global_status(&self) {
        self.emit_sse_global(OpenskyStreamEvent::Status {
            status: self.status_snapshot_global(),
        });
    }

    /// Applies persisted plugin settings and returns `true` if `hotkey` changed.
    pub fn apply_settings(&self, settings: &Value) -> bool {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let prev_hotkey = st.hotkey.clone();
        if let Some(locale) = settings.get("locale").and_then(Value::as_str) {
            if !locale.trim().is_empty() {
                st.locale = locale.trim().to_string();
            }
        }
        if let Some(hotkey) = settings.get("hotkey").and_then(Value::as_str) {
            if !hotkey.trim().is_empty() {
                st.hotkey = hotkey.trim().to_string();
            }
        }
        if let Some(raw_sens) = settings.get("sensitivity").and_then(Value::as_str) {
            if let Some(sens) = OpenskySensitivity::parse(raw_sens) {
                st.sensitivity = sens;
            }
        }
        if let Some(v) = settings.get("window_only").and_then(Value::as_bool) {
            st.window_only = v;
        }
        if let Some(v) = settings.get("voice_enabled").and_then(Value::as_bool) {
            st.voice_enabled = v;
        }
        if let Some(v) = settings.get("show_overlay_marks").and_then(Value::as_bool) {
            st.show_overlay_marks = v;
        }
        if let Some(v) = settings
            .get("max_recording_seconds")
            .and_then(Value::as_u64)
        {
            st.max_recording_seconds = (v.clamp(1, 15)) as u8;
        }
        if let Some(v) = settings
            .get("require_hand_for_risky")
            .and_then(Value::as_bool)
        {
            st.require_hand_for_risky = v;
        }
        if let Some(raw_rm) = settings
            .get("review_mode")
            .or_else(|| settings.get("reviewMode"))
            .and_then(Value::as_str)
        {
            if let Some(rm) = ReviewMode::parse(raw_rm) {
                st.review_mode = rm;
            }
        }
        if let Some(v) = settings
            .get("share_controls")
            .or_else(|| settings.get("shareControls"))
            .and_then(Value::as_bool)
        {
            st.share_controls = v;
        }
        if let Some(did) = settings.get("selected_display_id") {
            st.selected_display_id = did.as_str().map(str::to_owned);
        }
        st.updated_at_ms = now_ms();
        st.hotkey != prev_hotkey
    }

    fn build_status_dto(
        st: &OpenskyInner,
        active_workflow_id: Option<String>,
        learning_workflow_name: Option<String>,
        recording_active: bool,
        voice_active: bool,
    ) -> OpenskyStatusDto {
        let mode = if active_workflow_id.is_some() {
            "acting".to_string()
        } else if learning_workflow_name.is_some() {
            "learning".to_string()
        } else if voice_active && st.mode == "idle" {
            "listening".to_string()
        } else {
            st.mode.clone()
        };
        let active = st.active || active_workflow_id.is_some() || voice_active;
        OpenskyStatusDto {
            mounted: st.mounted,
            active,
            mode,
            locale: st.locale.clone(),
            model_bound: st.model_bound,
            realtime_bound: st.realtime_bound,
            active_model: st.active_model.clone(),
            active_realtime_model: st.active_realtime_model.clone(),
            window_locked: st.window_locked,
            locked_window_title: st.locked_window_title.clone(),
            selected_display_id: st.selected_display_id.clone(),
            voice_active,
            recording_active,
            active_workflow_id,
            learning_workflow_name,
            updated_at_ms: st.updated_at_ms,
        }
    }

    pub fn status_snapshot_global(&self) -> OpenskyStatusDto {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::build_status_dto(&st, None, None, false, false)
    }

    pub fn status_snapshot_for_tenant(&self, tenant_id: &str) -> OpenskyStatusDto {
        let voice_active = self.voice.is_active_for_tenant(tenant_id);
        let live_model = self.host.active_model_metadata();
        let live_rt = inspect_realtime_binding(&self.host);
        let (dto, lesson_expired) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(meta) = live_model {
                st.model_bound = true;
                st.active_model = Some(format!("{}/{}", meta.provider, meta.model));
            }
            if let Ok(Some((provider, model, _))) = live_rt {
                st.realtime_bound = true;
                st.active_realtime_model = Some(format!("{provider}/{model}"));
            }
            let mut expired = false;
            if st
                .lessons
                .get(tenant_id)
                .is_some_and(WorkflowLesson::is_expired)
            {
                st.lessons.remove(tenant_id);
                expired = true;
            }
            let active_workflow_id = st.active_workflows.get(tenant_id).cloned();
            let learning_workflow_name = st.lessons.get(tenant_id).map(|l| l.name.clone());
            let recording_active = st.active_recordings.contains_key(tenant_id);
            (
                Self::build_status_dto(
                    &st,
                    active_workflow_id,
                    learning_workflow_name,
                    recording_active,
                    voice_active,
                ),
                expired,
            )
        };
        if lesson_expired {
            self.spawn_sync_hotkeys();
        }
        dto
    }

    pub fn locale(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .locale
            .clone()
    }

    pub fn guard_policy_snapshot(&self) -> (ReviewMode, bool, bool) {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (
            st.review_mode,
            st.require_hand_for_risky,
            st.show_overlay_marks,
        )
    }

    pub fn share_controls(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .share_controls
    }

    pub fn sensitivity(&self) -> OpenskySensitivity {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sensitivity
    }

    pub fn takeover_threshold_px(&self) -> f64 {
        self.sensitivity().takeover_threshold_px()
    }

    pub fn window_only_enabled(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .window_only
    }

    pub fn hotkey(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .hotkey
            .clone()
    }

    pub fn selected_display_id(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .selected_display_id
            .clone()
    }

    pub fn set_selected_display_id(&self, display_id: Option<String>) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.selected_display_id = display_id;
        st.updated_at_ms = now_ms();
    }

    pub fn locked_window_id(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .locked_window_id
            .clone()
    }

    pub fn set_window_lock(&self, window_id: Option<String>, title: Option<String>) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.window_locked = window_id.is_some();
        st.locked_window_id = window_id;
        st.locked_window_title = title;
        st.updated_at_ms = now_ms();
    }

    pub fn max_recording_seconds(&self) -> u8 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .max_recording_seconds
    }

    pub fn cancel_epoch(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel_epoch
    }

    pub fn set_activity(&self, active: bool, mode: &str) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.active = active;
        st.mode = mode.to_string();
        st.updated_at_ms = now_ms();
    }

    pub fn set_active_workflow(&self, tenant_id: &str, wf_id: Option<String>) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = wf_id {
            st.active_workflows.insert(tenant_id.to_string(), id);
        } else {
            st.active_workflows.remove(tenant_id);
        }
        st.updated_at_ms = now_ms();
    }

    pub fn issue_control_refs(
        &self,
        controls: Vec<RawControlNode>,
        window_id: Option<String>,
    ) -> Vec<SanitizedControlView> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.control_refs.issue_frame(controls, window_id)
    }

    pub fn take_control_ref_once(&self, control_ref: &str) -> Result<ControlRefEntry, String> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.control_refs.take_once(control_ref)
    }

    pub fn session_zoom_key(tenant_id: &str, session_id: &str) -> String {
        format!("session:{tenant_id}:{session_id}")
    }

    pub fn consume_zoom_crop(&self, turn_key: &str, max_crops: usize) -> Result<usize, String> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let count = st.zoom_crops.entry(turn_key.to_string()).or_insert(0);
        if *count >= max_crops {
            return Err(format!(
                "zoom_budget_exceeded: maximum {max_crops} zoom crops allowed per turn"
            ));
        }
        *count += 1;
        Ok(*count)
    }

    pub fn clear_zoom_budget(&self, turn_key: &str) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.zoom_crops.remove(turn_key);
    }

    pub fn clear_session_zoom_budget(&self, tenant_id: &str, session_id: &str) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let exact = Self::session_zoom_key(tenant_id, session_id);
        let prefix = format!("{exact}:");
        st.zoom_crops
            .retain(|k, _| k != &exact && !k.starts_with(&prefix));
        st.session_turn_scopes.remove(&exact);
    }

    pub fn enter_session_turn_scope(
        &self,
        tenant_id: &str,
        session_id: &str,
        display_id: Option<String>,
        window_only: Option<bool>,
    ) -> SessionTurnScopeGuard {
        let key = Self::session_zoom_key(tenant_id, session_id);
        let guard_id = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let id = st.next_turn_scope_id;
            st.next_turn_scope_id = st.next_turn_scope_id.saturating_add(1);
            st.session_turn_scopes.insert(
                key.clone(),
                SessionTurnScope {
                    guard_id: id,
                    display_id,
                    window_only,
                },
            );
            id
        };
        SessionTurnScopeGuard {
            inner: Arc::clone(&self.inner),
            key,
            guard_id,
        }
    }

    pub fn session_turn_scope(
        &self,
        tenant_id: &str,
        session_id: &str,
    ) -> Option<SessionTurnScope> {
        let key = Self::session_zoom_key(tenant_id, session_id);
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session_turn_scopes
            .get(&key)
            .cloned()
    }

    pub fn zoom_budget_entries(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .zoom_crops
            .len()
    }

    pub fn set_badges(&self, items: Vec<OpenskyBadgeDto>) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.badges = Some(ActiveBadges {
            items,
            issued_at: Instant::now(),
        });
    }

    pub fn lookup_badge(&self, number: u32) -> Option<OpenskyBadgeDto> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if st
            .badges
            .as_ref()
            .is_some_and(|b| b.issued_at.elapsed() > BADGES_TTL)
        {
            st.badges = None;
            return None;
        }
        st.badges
            .as_ref()
            .and_then(|b| b.items.iter().find(|item| item.number == number).cloned())
    }

    pub fn clear_badges(&self) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.badges = None;
    }

    pub fn start_lesson_inner(&self, tenant_id: &str, slug: String) -> OpenskyLessonDto {
        let dto = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let lesson = WorkflowLesson::new(slug);
            let dto = lesson.to_dto();
            st.lessons.insert(tenant_id.to_string(), lesson);
            st.updated_at_ms = now_ms();
            dto
        };
        self.spawn_sync_hotkeys();
        dto
    }

    pub fn active_lesson_snapshot(&self, tenant_id: &str) -> Option<WorkflowLesson> {
        let (snap, expired) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st
                .lessons
                .get(tenant_id)
                .is_some_and(WorkflowLesson::is_expired)
            {
                st.lessons.remove(tenant_id);
                (None, true)
            } else {
                (st.lessons.get(tenant_id).cloned(), false)
            }
        };
        if expired {
            self.spawn_sync_hotkeys();
        }
        snap
    }

    pub fn record_lesson_step<F>(&self, tenant_id: &str, f: F)
    where
        F: FnOnce(&mut WorkflowLesson),
    {
        let expired = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st
                .lessons
                .get(tenant_id)
                .is_some_and(WorkflowLesson::is_expired)
            {
                st.lessons.remove(tenant_id);
                true
            } else {
                if let Some(lesson) = st.lessons.get_mut(tenant_id) {
                    f(lesson);
                    st.updated_at_ms = now_ms();
                }
                false
            }
        };
        if expired {
            self.spawn_sync_hotkeys();
        }
    }

    pub fn clear_lesson_inner(&self, tenant_id: &str) {
        let removed = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let removed = st.lessons.remove(tenant_id).is_some();
            st.updated_at_ms = now_ms();
            removed
        };
        if removed {
            self.spawn_sync_hotkeys();
        }
    }

    pub fn desktop_session_id(&self, user_key: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .desktop_sessions
            .get(user_key)
            .cloned()
    }

    pub fn set_desktop_session_id(&self, user_key: &str, session_id: String) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.desktop_sessions.insert(user_key.to_string(), session_id);
    }

    pub fn all_desktop_session_ids(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .desktop_sessions
            .values()
            .cloned()
            .collect()
    }
}
