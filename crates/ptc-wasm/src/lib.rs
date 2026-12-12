//! Zero-ambient-authority QuickJS-NG WASM PTC runtime backed by Wasmtime.

mod host_bridge;
pub mod ptc;

pub use ptc::WasmtimePtcRuntime;
