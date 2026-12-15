//! Zero-copy handle wrapping `Arc<dyn SurfaceModelPort>` stored inside
//! `HostKernel` behind Fail-Closed `llm:bind` and `llm:use` capabilities.

use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;

#[derive(Clone)]
pub struct BoundModelHandle(pub Arc<dyn SurfaceModelPort>);
