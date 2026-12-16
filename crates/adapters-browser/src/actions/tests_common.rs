use std::time::Duration;

use serde_json::{json, Value};

use crate::host::test_support::{ok, MockEndpoint};
use crate::host::BrowserToolHost;
use crate::protocol::{BridgeNotification, METHOD_ATTACH, METHOD_EXECUTE_CDP, NOTIFY_ON_CDP_EVENT};

// ------------------------------------------------------------- helpers

pub(super) fn frame_tree() -> Value {
    json!({"result": {"frameTree": {"frame": {"id": "F1"}}}})
}

pub(super) fn world(id: u64) -> Value {
    json!({"result": {"executionContextId": id}})
}

pub(super) fn snapshot_value(text: &str) -> Value {
    json!({"result": {"result": {"type": "string", "value": text}}})
}

pub(super) fn ref_hit() -> Value {
    json!({"result": {"result": {"type": "object", "objectId": "obj-1"}}})
}

pub(super) fn ref_null() -> Value {
    json!({"result": {"result": {"type": "object", "subtype": "null", "value": null}}})
}

/// Rect (10,20,100x40) → center (60,40).
pub(super) fn rect_value() -> Value {
    json!({"result": {"result": {"type": "object", "value": {"x": 10.0, "y": 20.0, "width": 100.0, "height": 40.0}}}})
}

pub(super) fn undefined_result() -> Value {
    json!({"result": {"result": {"type": "undefined"}}})
}

pub(super) fn cdp_ok() -> Value {
    json!({"result": {}})
}

pub(super) fn cdp_event(tab_id: u64, method: &str, params: Value) -> BridgeNotification {
    BridgeNotification {
        method: NOTIFY_ON_CDP_EVENT.into(),
        params: json!({"tabId": tab_id, "method": method, "params": params}),
    }
}

/// Params of every `executeCdp` call for one CDP method, in order.
pub(super) fn cdp_params_of(host: &BrowserToolHost<MockEndpoint>, cdp_method: &str) -> Vec<Value> {
    host.endpoint
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, p)| {
            m == METHOD_EXECUTE_CDP && p.get("method").and_then(Value::as_str) == Some(cdp_method)
        })
        .map(|(_, p)| p["params"].clone())
        .collect()
}

pub(super) fn cdp_count(host: &BrowserToolHost<MockEndpoint>, cdp_method: &str) -> usize {
    cdp_params_of(host, cdp_method).len()
}

pub(super) async fn wait_until(cond: impl Fn() -> bool) {
    for _ in 0..200 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition not met within 2s");
}

/// Script the CDP calls a snapshot needs: `attaches` × attach, then per
/// call getFrameTree + (createIsolatedWorld per entry in `worlds`) +
/// evaluate.
pub(super) fn script_snapshot(
    endpoint: MockEndpoint,
    attaches: usize,
    worlds: Vec<u64>,
    evaluates: usize,
) -> MockEndpoint {
    endpoint
        .script(
            METHOD_ATTACH,
            (0..attaches).map(|_| ok(json!({}))).collect(),
        )
        .script(
            "cdp:Page.getFrameTree",
            (0..evaluates).map(|_| ok(frame_tree())).collect(),
        )
        .script(
            "cdp:Page.createIsolatedWorld",
            worlds.into_iter().map(|id| ok(world(id))).collect(),
        )
        .script(
            "cdp:Runtime.evaluate",
            (0..evaluates).map(|_| ok(snapshot_value("SNAP"))).collect(),
        )
}
