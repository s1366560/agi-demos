//! Integration tests mounting independent provider packages into a real kernel.
use agistack_bot::bot_ports::*;
use agistack_bot_contracts::ports::*;
use agistack_runtime::{
    EventEnvelope, PluginManifestV2, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
};
use serde_json::Value;
mod integration;
