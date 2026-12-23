//! Direct-abort unit tests for [`super::run_voice_loop`] and [`super::InFlightVoiceTool`].

use super::*;
use agistack_desktop_control::{
    ConsentTokenRegistry, ControlBounds, DesktopControlNode, DesktopControlPort,
    DesktopHardwareArbiter, DesktopNativeDriver, FakeDesktopDriver, SurfaceBridgeNotification,
    SurfaceBridgeTransport,
};
use agistack_llm::realtime::LlmResult;
use agistack_runtime::{
    DesktopAudioFrame, DesktopLeaseScope, HostKernel, InMemoryScopedStorage, PluginManifestV2,
    RuntimeResult, ScopedDesktopPort, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use tokio::sync::{broadcast, Notify};

struct BlockingBridge {
    consent_entered: Arc<Notify>,
    cancel_seen: Arc<Notify>,
    notif_tx: broadcast::Sender<SurfaceBridgeNotification>,
}

#[async_trait]
impl SurfaceBridgeTransport for BlockingBridge {
    async fn request(
        &self,
        method: &str,
        _scope: Option<&DesktopLeaseScope>,
        _params: Value,
    ) -> Result<Value, String> {
        match method {
            "consent.request" => {
                self.consent_entered.notify_one();
                std::future::pending::<Result<Value, String>>().await
            }
            "consent.cancel" => {
                self.cancel_seen.notify_one();
                Ok(json!({ "cancelled": true }))
            }
            _ => Ok(json!({ "ok": true })),
        }
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<SurfaceBridgeNotification> {
        self.notif_tx.subscribe()
    }

    fn is_connected(&self) -> bool {
        true
    }
}

struct PendingAudioStream;

#[async_trait]
impl DesktopAudioStream for PendingAudioStream {
    async fn next_frame(&mut self) -> Option<DesktopAudioFrame> {
        std::future::pending().await
    }

    async fn close(&mut self) -> RuntimeResult<()> {
        Ok(())
    }
}

struct DummySession(mpsc::UnboundedReceiver<LlmResult<RealtimeServerEvent>>);

#[async_trait]
impl RealtimeSession for DummySession {
    async fn send(&mut self, _frame: RealtimeClientFrame) -> LlmResult<()> {
        Ok(())
    }

    async fn next_event(&mut self) -> Option<LlmResult<RealtimeServerEvent>> {
        self.0.recv().await
    }

    async fn close(&mut self) -> LlmResult<()> {
        Ok(())
    }
}

struct DummyBroker;

#[async_trait]
impl RealtimeModelBroker for DummyBroker {
    fn provider(&self) -> &str {
        "google"
    }

    fn model(&self) -> &str {
        "gemini-2.5-flash-live"
    }

    async fn open_session(
        &self,
        _req: RealtimeSessionConfig,
    ) -> LlmResult<Box<dyn RealtimeSession>> {
        Ok(Box::new(DummySession(mpsc::unbounded_channel().1)))
    }
}

struct CaptureHostPlugin(Arc<std::sync::Mutex<Option<ScopedHostApi>>>);

#[async_trait]
impl ZeroPrivilegePlugin for CaptureHostPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        crate::manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        *self.0.lock().unwrap() = Some(host.clone());
        Ok(())
    }
}

#[tokio::test]
async fn direct_abort_of_run_voice_loop_aborts_in_flight_tool_and_cancels_consent() {
    let consent_entered = Arc::new(Notify::new());
    let cancel_seen = Arc::new(Notify::new());
    let (notif_tx, _) = broadcast::channel(8);
    let bridge = Arc::new(BlockingBridge {
        consent_entered: Arc::clone(&consent_entered),
        cancel_seen: Arc::clone(&cancel_seen),
        notif_tx,
    });
    let driver = Arc::new(FakeDesktopDriver::new());
    driver.set_foreground_identity("win-1", "demo.app", "Demo", 4242);
    driver.set_controls(vec![DesktopControlNode {
        id: "btn-del".into(),
        role: "button".into(),
        name: "Delete Account".into(),
        value: None,
        bounds: ControlBounds {
            x: 500.0,
            y: 500.0,
            width: 120.0,
            height: 36.0,
        },
        enabled: true,
        focused: false,
        is_password: false,
        actions: vec!["press".into()],
    }]);

    let kernel = HostKernel::new("desktop");
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
    let port = Arc::new(DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        driver as Arc<dyn DesktopNativeDriver>,
        bridge as Arc<dyn SurfaceBridgeTransport>,
    ));
    kernel.attach_desktop_port(port as Arc<dyn ScopedDesktopPort>);

    let slot = Arc::new(std::sync::Mutex::new(None));
    let grants = crate::manifest().permissions.required;
    kernel
        .mount_plugin(
            Arc::new(CaptureHostPlugin(Arc::clone(&slot))),
            None,
            Some(grants),
        )
        .await
        .expect("mount capture host plugin");
    let host = slot.lock().unwrap().take().expect("captured ScopedHostApi");

    let state = Arc::new(OpenskyState::new(host, None));
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let (_cmd_tx, cmd_rx) = mpsc::channel(4);
    let (done_tx, _done_rx) = watch::channel(false);
    let (gate_tx, gate_rx) = oneshot::channel();
    let ctx = VoiceLoopContext {
        session_id: "voice-abort-1".into(),
        state: Arc::clone(&state),
        principal: PrincipalContext::local_desktop(),
        broker: Arc::new(DummyBroker),
        base_config: RealtimeSessionConfig {
            model: "gemini-2.5-flash-live".into(),
            system_instruction: None,
            tools: Vec::new(),
            resumption_handle: None,
            audio_sample_rate_hz: 16_000,
        },
        locale: "en".into(),
        display_id: None,
        window_only: None,
        start_cancel_epoch: state.cancel_epoch(),
        start_rebind_epoch: state.voice().rebind_epoch(),
        done_tx,
        escape_guard: state.enter_active_escape_scope().await,
    };

    let loop_handle = tokio::spawn(run_voice_loop(
        gate_rx,
        ctx,
        Box::new(DummySession(ev_rx)),
        Box::new(PendingAudioStream),
        cmd_rx,
    ));
    let _ = gate_tx.send(());

    ev_tx
        .send(Ok(RealtimeServerEvent::ToolCall {
            call_id: "call-abort-1".into(),
            name: TOOL_DESKTOP.into(),
            arguments: json!({
                "actions": [{
                    "action": "click",
                    "effect": "delete account",
                    "x": 291.7,
                    "y": 479.6
                }]
            }),
        }))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), consent_entered.notified())
        .await
        .expect("tool call did not reach consent.request");

    // Abort run_voice_loop directly -> InFlightVoiceTool::drop MUST abort child task & trigger consent.cancel!
    loop_handle.abort();
    let _ = loop_handle.await;

    tokio::time::timeout(Duration::from_secs(2), cancel_seen.notified())
        .await
        .expect(
            "direct abort of run_voice_loop MUST abort child tool task and dispatch consent.cancel",
        );
}
