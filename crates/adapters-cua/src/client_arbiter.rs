//! Optional shared [`DesktopHardwareArbiter`] coordination for [`CuaClient`].
//!
//! When configured via [`CuaClientBuilder::hardware_arbiter`], every physical
//! input CUA method serializes on the same `tokio::sync::Mutex` and observes
//! the same `DesktopEpoch` as `agistack.opensky` and other desktop plugins.
//! Emergency cleanup (`releaseHeldInputs`) and non-input target resolution
//! (`getApp`) are explicitly excluded so cleanup never aborts on epoch bumps.

use super::*;
use agistack_desktop_control::DesktopHardwareArbiter;
use std::future::Future;

pub(super) fn is_physical_input_method(method: &str) -> bool {
    if matches!(method, "releaseHeldInputs" | "getApp") {
        return false;
    }
    if crate::DSH_CUA_METHODS.contains(&method) {
        return crate::method_is_mutating(method);
    }
    matches!(
        method,
        "perform_action" | "activate_app" | "launch_app" | "clipboard_write"
    )
}

impl CuaClientBuilder {
    /// Attaches a shared [`DesktopHardwareArbiter`] so physical CUA actions
    /// serialize with other desktop actors and abort immediately on epoch bumps.
    #[must_use]
    pub fn hardware_arbiter(mut self, arbiter: Arc<DesktopHardwareArbiter>) -> Self {
        self.hardware_arbiter = Some(arbiter);
        self
    }
}

impl CuaClient {
    /// Returns the attached shared [`DesktopHardwareArbiter`], if configured.
    pub fn hardware_arbiter(&self) -> Option<&Arc<DesktopHardwareArbiter>> {
        self.hardware_arbiter.as_ref()
    }

    /// Returns the current shared `DesktopEpoch`, if an arbiter is attached.
    pub fn current_desktop_epoch(&self) -> Option<u64> {
        self.hardware_arbiter.as_ref().map(|a| a.current_epoch())
    }

    /// Subscribes to shared `DesktopEpoch` bumps, if an arbiter is attached.
    pub fn subscribe_desktop_epoch(&self) -> Option<watch::Receiver<u64>> {
        self.hardware_arbiter.as_ref().map(|a| a.subscribe_epoch())
    }

    /// Acquires the shared physical input lock, if an arbiter is attached.
    pub async fn lock_physical_input(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        match &self.hardware_arbiter {
            Some(arbiter) => Some(arbiter.lock_physical_input().await),
            None => None,
        }
    }

    pub(super) async fn run_with_arbiter<F, Fut>(
        &self,
        method: &str,
        op: F,
    ) -> Result<Value, CuaError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value, CuaError>>,
    {
        let Some(arbiter) = self
            .hardware_arbiter
            .as_ref()
            .filter(|_| is_physical_input_method(method))
        else {
            return op().await;
        };

        // Snapshot epoch BEFORE queueing on the physical input mutex so queued
        // waiters abort immediately on Emergency Stop / Escape without executing.
        let (_guard, mut epoch_rx, start_epoch) = arbiter
            .lock_physical_input_with_epoch()
            .await
            .map_err(|_| CuaError::Request {
                kind: "user_stopped_session".into(),
                message: "desktop epoch bumped while awaiting physical input lock".into(),
            })?;

        let fut = op();
        tokio::pin!(fut);
        loop {
            tokio::select! {
                biased;
                changed = epoch_rx.changed() => {
                    if changed.is_err() || *epoch_rx.borrow_and_update() != start_epoch {
                        return Err(CuaError::Request {
                            kind: "user_stopped_session".into(),
                            message: "desktop epoch bumped during physical input".into(),
                        });
                    }
                }
                result = &mut fut => return result,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
    use std::sync::Mutex as StdMutex;
    use tokio::sync::Notify;

    #[test]
    fn physical_input_method_classification_excludes_release_held_inputs_and_get_app() {
        assert!(!is_physical_input_method("releaseHeldInputs"));
        assert!(!is_physical_input_method("getApp"));
        assert!(!is_physical_input_method("screenshot"));
        assert!(!is_physical_input_method("getState"));

        for input_method in [
            "click",
            "typeText",
            "pressKey",
            "drag",
            "scroll",
            "mouseMove",
            "sendKeyEvent",
            "paste",
            "perform_action",
        ] {
            assert!(
                is_physical_input_method(input_method),
                "{input_method} must serialize on the shared physical input arbiter"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cua_client_shares_physical_input_arbiter_and_observes_epoch() {
        // Default builder preserves backward-compatible None arbiter.
        let standalone = CuaClient::builder().build();
        assert!(standalone.hardware_arbiter().is_none());
        assert!(standalone.current_desktop_epoch().is_none());

        // Builder with shared arbiter exposes epoch and serializes with OpenSky.
        let arbiter = Arc::new(DesktopHardwareArbiter::new());
        let client = Arc::new(
            CuaClient::builder()
                .hardware_arbiter(Arc::clone(&arbiter))
                .build(),
        );
        assert_eq!(client.current_desktop_epoch(), Some(1));
        let mut rx = client.subscribe_desktop_epoch().unwrap();

        let trace = Arc::new(StdMutex::new(Vec::<&'static str>::new()));
        let entered = Arc::new(Notify::new());

        let c_task = {
            let client = Arc::clone(&client);
            let trace = Arc::clone(&trace);
            let entered = Arc::clone(&entered);
            tokio::spawn(async move {
                let _guard = client.lock_physical_input().await.unwrap();
                entered.notify_one();
                trace.lock().unwrap().push("cua-start");
                tokio::time::sleep(Duration::from_millis(15)).await;
                trace.lock().unwrap().push("cua-end");
            })
        };

        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();

        let o_task = {
            let arbiter = Arc::clone(&arbiter);
            let trace = Arc::clone(&trace);
            tokio::spawn(async move {
                let _guard = arbiter.lock_physical_input().await;
                trace.lock().unwrap().push("opensky-start");
                trace.lock().unwrap().push("opensky-end");
            })
        };

        c_task.await.unwrap();
        o_task.await.unwrap();
        assert_eq!(
            *trace.lock().unwrap(),
            vec!["cua-start", "cua-end", "opensky-start", "opensky-end"]
        );

        // Epoch bump propagates through CuaClient's observer and halts run_with_arbiter.
        let bump_arbiter = Arc::clone(&arbiter);
        let halted = client
            .run_with_arbiter("perform_action", || async move {
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    bump_arbiter.bump_epoch();
                });
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(json!({ "ok": true }))
            })
            .await;
        assert!(matches!(
            halted,
            Err(CuaError::Request { ref kind, .. }) if kind == "user_stopped_session"
        ));
        rx.changed().await.unwrap();
        assert_eq!(*rx.borrow(), 2);
        assert_eq!(client.current_desktop_epoch(), Some(2));

        // Queued CUA physical input waiter aborts on epoch bump without executing.
        let held_guard = arbiter.lock_physical_input().await;
        let queued_ran = Arc::new(AtomicBool::new(false));
        let queued_ran_flag = Arc::clone(&queued_ran);
        let queued_client = Arc::clone(&client);
        let queued = tokio::spawn(async move {
            queued_client
                .run_with_arbiter("click", move || async move {
                    queued_ran_flag.store(true, AtomicOrdering::SeqCst);
                    Ok(json!({ "ok": true }))
                })
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        arbiter.bump_epoch();
        let queued_res = tokio::time::timeout(Duration::from_secs(2), queued)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            queued_res,
            Err(CuaError::Request { ref kind, .. }) if kind == "user_stopped_session"
        ));
        assert!(!queued_ran.load(AtomicOrdering::SeqCst));

        // Emergency releaseHeldInputs is NEVER blocked or aborted by physical input lock / epoch bump.
        let released = client
            .run_with_arbiter("releaseHeldInputs", || async {
                Ok(json!({ "released": true }))
            })
            .await
            .unwrap();
        assert_eq!(released["released"], true);
        drop(held_guard);
    }
}
