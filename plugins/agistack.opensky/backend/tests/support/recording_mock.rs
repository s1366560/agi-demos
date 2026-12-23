#![cfg(feature = "in-host")]

use std::sync::Arc;

use agistack_desktop_control::FakeSurfaceBridge;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::json;

pub fn install_mock_recording_bridge(bridge: &FakeSurfaceBridge, duration_ms: u64) -> Vec<u8> {
    let webm = vec![0x1a_u8, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x86, 0x81, 0x01];
    let b64 = BASE64_STANDARD.encode(&webm);
    bridge.set_handler(Arc::new(move |method, _scope, p| {
        if method == "capture.record_start" {
            Ok(json!({
                "recording_id": p["recording_id"],
                "status": "recording",
                "max_duration_ms": p["max_duration_ms"],
            }))
        } else if method == "capture.record_stop" {
            Ok(json!({
                "recording_id": p["recording_id"],
                "mime_type": "video/webm",
                "duration_ms": duration_ms,
                "data_base64": b64,
            }))
        } else {
            Ok(json!({ "ok": true }))
        }
    }));
    webm
}
