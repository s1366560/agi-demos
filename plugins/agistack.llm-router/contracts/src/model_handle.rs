//! Zero-copy handles wrapping active chat (`SurfaceModelPort`) and optional
//! realtime multimodal (`RealtimeModelBroker`) ports stored inside `HostKernel`
//! behind Fail-Closed `llm:bind`, `llm:use`, and `llm:realtime` capabilities.

use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;

#[cfg(not(target_arch = "wasm32"))]
use agistack_llm::realtime::RealtimeModelBroker;

#[derive(Clone)]
pub struct BoundModelHandle(pub Arc<dyn SurfaceModelPort>);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub struct BoundRealtimeBrokerHandle(pub Arc<dyn RealtimeModelBroker>);

#[cfg(not(target_arch = "wasm32"))]
impl std::fmt::Debug for BoundRealtimeBrokerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundRealtimeBrokerHandle")
            .field("provider", &self.0.provider())
            .field("model", &self.0.model())
            .finish()
    }
}
