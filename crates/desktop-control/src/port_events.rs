//! Generic Host EventBus forwarding for Surface Bridge notifications and
//! canonical display topology normalization for [`DesktopControlPort`].
//!
//! Contains strictly platform-generic desktop primitives with zero plugin-specific
//! routing or business rules.

use std::sync::Arc;

use agistack_runtime::{DesktopLeaseScope, EventEnvelope, HostKernel, PrincipalContext};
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

fn unique_display_id<'a>(mut iter: impl Iterator<Item = &'a DisplayInfo>) -> Option<String> {
    let first = iter.next()?;
    iter.next().is_none().then(|| first.id.clone())
}

fn scaled_close(actual: f64, target: f64) -> bool {
    (actual - target).abs() <= 2.0
}

fn effective_scale(scale_factor: f64) -> f64 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    }
}

/// Reconciles a requested display ID (which may be a native OS output name such
/// as X11 `HDMI-1` or Hyprland `DP-1`) against Electron `capture.displays` IDs.
///
/// Fails closed if `requested_id` cannot be uniquely mapped to a bridge display
/// so captures never widen to an unintended monitor.
pub fn match_native_display_to_bridge(
    requested_id: &str,
    native_displays: &[DisplayInfo],
    bridge_displays: &[DisplayInfo],
) -> Result<String, String> {
    let req = requested_id.trim();
    if req.is_empty() {
        return Err("invalid empty display_id".into());
    }
    if bridge_displays.iter().any(|bd| bd.id == req) || req.starts_with("screen:") {
        return Ok(req.to_owned());
    }
    let Some(native) = native_displays.iter().find(|nd| nd.id == req) else {
        return Err(format!(
            "display_id_not_found: display '{req}' does not match any Electron capture display"
        ));
    };

    // 1. Unique case-insensitive connector/label match.
    if let Some(id) = unique_display_id(bridge_displays.iter().filter(|bd| {
        bd.name.eq_ignore_ascii_case(&native.name) || bd.name.eq_ignore_ascii_case(&native.id)
    })) {
        return Ok(id);
    }

    // 2. Unique exact logical geometry match.
    if let Some(id) = unique_display_id(bridge_displays.iter().filter(|bd| {
        bd.x == native.x
            && bd.y == native.y
            && bd.width == native.width
            && bd.height == native.height
    })) {
        return Ok(id);
    }

    // 3. Unique scaled physical geometry match (HiDPI where native reports physical pixels
    //    and Electron reports DIP bounds with `scale_factor`).
    if let Some(id) = unique_display_id(bridge_displays.iter().filter(|bd| {
        let s = effective_scale(bd.scale_factor);
        let size_matches = scaled_close(f64::from(bd.width) * s, f64::from(native.width))
            && scaled_close(f64::from(bd.height) * s, f64::from(native.height));
        let pos_matches = (scaled_close(f64::from(bd.x) * s, f64::from(native.x))
            && scaled_close(f64::from(bd.y) * s, f64::from(native.y)))
            || (bd.x == native.x && bd.y == native.y);
        size_matches && pos_matches
    })) {
        return Ok(id);
    }

    // 4. Unique physical/logical dimensions + primary role match (mixed-DPI multi-monitor
    //    layouts where DIP origins differ from physical X11/RandR offsets).
    if let Some(id) = unique_display_id(bridge_displays.iter().filter(|bd| {
        let s = effective_scale(bd.scale_factor);
        let size_matches = (bd.width == native.width && bd.height == native.height)
            || (scaled_close(f64::from(bd.width) * s, f64::from(native.width))
                && scaled_close(f64::from(bd.height) * s, f64::from(native.height)));
        size_matches && bd.primary == native.primary
    })) {
        return Ok(id);
    }

    // 5. Unique primary/secondary role when native and bridge display counts match.
    if native_displays.len() == bridge_displays.len()
        && native_displays
            .iter()
            .filter(|nd| nd.primary == native.primary)
            .count()
            == 1
    {
        if let Some(id) = unique_display_id(
            bridge_displays
                .iter()
                .filter(|bd| bd.primary == native.primary),
        ) {
            return Ok(id);
        }
    }

    Err(format!(
        "display_id_mismatch: native display '{}' could not be uniquely matched to an Electron capture display",
        native.id
    ))
}

impl DesktopControlPort {
    /// Translates a requested `display_id` (which may come from native driver
    /// enumeration such as X11 `xrandr` output names) into the matching Electron
    /// `capture.displays` identifier before invoking Electron capture RPCs.
    pub(crate) async fn resolve_bridge_display_id(
        &self,
        scope: &DesktopLeaseScope,
        requested_display_id: &str,
    ) -> Result<String, String> {
        let req = requested_display_id.trim();
        if req.is_empty() {
            return Err("invalid empty display_id".into());
        }
        let Ok(raw) = self
            .bridge
            .request("capture.displays", Some(scope), json!({}))
            .await
        else {
            return Ok(req.to_owned());
        };
        let Ok(bridge_displays) = normalize_bridge_displays(raw) else {
            return Ok(req.to_owned());
        };
        if bridge_displays.is_empty() {
            return Ok(req.to_owned());
        }
        if bridge_displays.iter().any(|bd| bd.id == req) || req.starts_with("screen:") {
            return Ok(req.to_owned());
        }
        let native_displays = self.driver.list_displays().await.unwrap_or_default();
        match_native_display_to_bridge(req, &native_displays, &bridge_displays)
    }
}
