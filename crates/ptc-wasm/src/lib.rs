//! Zero-ambient-authority QuickJS-NG and compiled guest runtimes backed by Wasmtime.

mod host_bridge;
pub mod process;
pub mod ptc;
pub mod wasm_module;

pub use ptc::WasmtimePtcRuntime;
pub use wasm_module::{WasmModuleHost, WasmModuleLimits};
