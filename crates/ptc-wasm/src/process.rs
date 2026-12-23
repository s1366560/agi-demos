//! The Wasmtime worker service implements the private plugin-host protocol.
//! Consumers of just the protocol can depend on its lightweight crate directly.
mod startup;
#[cfg(test)]
pub(crate) mod tests;
mod worker;

pub use agistack_plugin_host_protocol::*;
pub(crate) use worker::Callbacks;
pub use worker::{serve, serve_on_demand};
