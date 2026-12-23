//! Generic Host EventBus forwarding for Surface Bridge notifications and
//! canonical display topology normalization for [`DesktopControlPort`].
//!
//! Contains strictly platform-generic desktop primitives with zero plugin-specific
//! routing or business rules.

use std::sync::Arc;

use agistack_runtime::{EventEnvelope, HostKernel, PrincipalContext};
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

use crate::driver::DisplayInfo;
use crate::port::DesktopControlPort;

/// Generic Host EventBus topic emitted when Electron fires `surface.hotkey_triggered`.
pub const TOPIC_DESKTOP_SURFACE_HOTKEY: &str = "desktop.surface.hotkey";
/// Generic Host EventBus topic emitted when Electron fires `surface.tray_ask`.
pub const TOPIC_DESKTOP_SURFACE_TRAY_ASK: &str = "desktop.surface.tray_ask";
/// Generic Host EventBus topic emitted when Electron fires `epoch.bump`.
pub const TOPIC_DESKTOP_EPOCH_BUMPED: &str = "desktop.epoch.bumped";

impl DesktopControlPort {
    /// Attaches a generic background forwarder translating inbound Surface Bridge
    /// notifications (`surface.hotkey_triggered`, `surface.tray_ask`, `epoch.bump`)
    /// onto canonical Host EventBus system topics.
    ///
    /// Replaces and aborts any previously attached bridge task. Automatically
    /// aborted when this [`DesktopControlPort`] is dropped.
    pub fn attach_host_event_bridge(self: &Arc<Self>, kernel: HostKernel) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::debug!("skipping desktop host event bridge: no active tokio runtime");
            return;
        };
        let mut rx = self.bridge.subscribe_notifications();
        let arbiter = Arc::clone(&self.arbiter);
        let task = handle.spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(notif) => {
                        let mapped = match notif.method.as_str() {
                            "surface.hotkey_triggered" => Some((
                                TOPIC_DESKTOP_SURFACE_HOTKEY,
                                json!({
                                    "plugin_id": notif.params.get("plugin_id").cloned().unwrap_or(Value::Null),
                                    "generation": notif.params.get("generation").cloned().unwrap_or(Value::Null),
                                    "id": notif.params.get("id").cloned().unwrap_or(Value::Null),
                                    "accelerator": notif.params.get("accelerator").cloned().unwrap_or(Value::Null),
                                }),
                            )),
                            "surface.tray_ask" => Some((
                                TOPIC_DESKTOP_SURFACE_TRAY_ASK,
                                json!({
                                    "plugin_id": notif.params.get("plugin_id").cloned().unwrap_or(Value::Null),
                                    "generation": notif.params.get("generation").cloned().unwrap_or(Value::Null),
                                    "timestamp_ms": notif.params.get("timestamp_ms").cloned().unwrap_or(Value::Null),
                                }),
                            )),
                            "epoch.bump" => {
                                let epoch = arbiter.current_epoch();
                                Some((
                                    TOPIC_DESKTOP_EPOCH_BUMPED,
                                    json!({
                                        "reason": notif.params.get("reason").cloned().unwrap_or(Value::Null),
                                        "epoch": epoch,
                                        "bridge_epoch": notif.params.get("epoch").cloned().unwrap_or(Value::Null),
                                        "plugin_id": notif.params.get("plugin_id").cloned().unwrap_or(Value::Null),
                                    }),
                                ))
                            }
                            _ => None,
                        };
                        if let Some((topic, payload)) = mapped {
                            let env = EventEnvelope::new(
                                topic,
                                "host",
                                &PrincipalContext::local_desktop(),
                                payload,
                            );
                            let _ = kernel.events().publish(env).await;
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::debug!(skipped, "desktop host event bridge lagged");
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        });
        let mut slot = self
            .event_bridge_abort
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = slot.replace(task.abort_handle()) {
            prev.abort();
        }
    }
}

fn parse_i32_field(val: Option<&Value>) -> Option<i32> {
    val.and_then(|v| {
        v.as_i64().and_then(|n| i32::try_from(n).ok()).or_else(|| {
            v.as_f64()
                .filter(|f| f.is_finite())
                .map(|f| f.round() as i32)
        })
    })
}

fn parse_u32_field(val: Option<&Value>) -> Option<u32> {
    val.and_then(|v| {
        v.as_u64().and_then(|n| u32::try_from(n).ok()).or_else(|| {
            v.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(|f| f.round() as u32)
        })
    })
}

/// Normalizes an Electron `capture.displays` response into canonical [`DisplayInfo`]
/// entries (accepting either top-level `x`/`y`/`width`/`height` or nested `bounds.*`,
/// and synthesizing a deterministic fallback `name` when absent).
pub fn normalize_bridge_displays(raw: Value) -> Result<Vec<DisplayInfo>, String> {
    let entries = match raw {
        Value::Array(arr) => arr,
        Value::Object(mut obj) => match obj.remove("displays") {
            Some(Value::Array(arr)) => arr,
            _ => {
                return Err(
                    "invalid bridge capture.displays payload: missing 'displays' array".into(),
                )
            }
        },
        _ => {
            return Err("invalid bridge capture.displays payload: expected object or array".into())
        }
    };

    let mut displays = Vec::with_capacity(entries.len());
    for (idx, item) in entries.into_iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(format!(
                "invalid bridge capture.displays entry at index {idx}: expected object"
            ));
        };
        let bounds = obj.get("bounds").and_then(Value::as_object);
        let id = obj
            .get("id")
            .and_then(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
            })
            .unwrap_or_else(|| format!("display-{}", idx + 1));
        let primary = obj
            .get("primary")
            .or_else(|| obj.get("is_primary"))
            .and_then(Value::as_bool)
            .unwrap_or(idx == 0);
        let name = obj
            .get("name")
            .or_else(|| obj.get("label"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if primary {
                    "Primary Display".to_string()
                } else {
                    format!("Display {}", idx + 1)
                }
            });
        let x =
            parse_i32_field(obj.get("x").or_else(|| bounds.and_then(|b| b.get("x")))).unwrap_or(0);
        let y =
            parse_i32_field(obj.get("y").or_else(|| bounds.and_then(|b| b.get("y")))).unwrap_or(0);
        let width = parse_u32_field(
            obj.get("width")
                .or_else(|| bounds.and_then(|b| b.get("width"))),
        )
        .filter(|&w| w > 0)
        .ok_or_else(|| format!("invalid bridge capture.displays entry '{id}': missing width"))?;
        let height = parse_u32_field(
            obj.get("height")
                .or_else(|| bounds.and_then(|b| b.get("height"))),
        )
        .filter(|&h| h > 0)
        .ok_or_else(|| format!("invalid bridge capture.displays entry '{id}': missing height"))?;
        let scale_factor = obj
            .get("scale_factor")
            .or_else(|| obj.get("scaleFactor"))
            .and_then(Value::as_f64)
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0);

        displays.push(DisplayInfo {
            id,
            name,
            x,
            y,
            width,
            height,
            scale_factor,
            primary,
        });
    }
    Ok(displays)
}
