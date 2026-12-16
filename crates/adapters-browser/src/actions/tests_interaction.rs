use super::tests_common::*;
use super::*;
use crate::host::test_support::{ok, MockEndpoint};
use crate::host::TOOL_SNAPSHOT;
use crate::protocol::{METHOD_ATTACH, METHOD_EXECUTE_CDP, METHOD_MOVE_MOUSE, NOTIFY_ON_CDP_DETACH};
use agistack_core::ports::{CoreError, ToolHost};

// --------------------------------------------------------- world cache

#[tokio::test]
async fn world_cache_is_reused_across_calls() {
    let endpoint = script_snapshot(MockEndpoint::new(), 1, vec![11], 2);
    let host = BrowserToolHost::new(endpoint);
    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();
    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();

    assert_eq!(cdp_count(&host, "Page.createIsolatedWorld"), 1);
    let evaluates = cdp_params_of(&host, "Runtime.evaluate");
    assert_eq!(evaluates.len(), 2);
    assert!(evaluates.iter().all(|p| p["contextId"] == 11));
}

#[tokio::test]
async fn world_cache_invalidated_on_execution_contexts_cleared() {
    let endpoint = script_snapshot(MockEndpoint::new(), 1, vec![11, 11], 2);
    let host = BrowserToolHost::new(endpoint);
    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();

    host.endpoint
        .notifications
        .send(cdp_event(7, "Runtime.executionContextsCleared", json!({})))
        .unwrap();
    wait_until(|| host.state.worlds.lock().unwrap().is_empty()).await;

    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();
    assert_eq!(cdp_count(&host, "Page.createIsolatedWorld"), 2);
}

#[tokio::test]
async fn world_cache_invalidated_on_execution_context_destroyed() {
    let endpoint = script_snapshot(MockEndpoint::new(), 1, vec![11, 12], 2);
    let host = BrowserToolHost::new(endpoint);
    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();

    host.endpoint
        .notifications
        .send(cdp_event(
            7,
            "Runtime.executionContextDestroyed",
            json!({"executionContextId": 11}),
        ))
        .unwrap();
    wait_until(|| host.state.worlds.lock().unwrap().is_empty()).await;

    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();
    assert_eq!(cdp_count(&host, "Page.createIsolatedWorld"), 2);
    let evaluates = cdp_params_of(&host, "Runtime.evaluate");
    assert_eq!(evaluates[1]["contextId"], 12);
}

#[tokio::test]
async fn world_cache_invalidated_on_main_frame_navigation() {
    let endpoint = script_snapshot(MockEndpoint::new(), 1, vec![11, 11], 2);
    let host = BrowserToolHost::new(endpoint);
    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();

    host.endpoint
        .notifications
        .send(cdp_event(
            7,
            "Page.frameNavigated",
            json!({"frame": {"id": "F1", "url": "https://example.com/new"}}),
        ))
        .unwrap();
    wait_until(|| host.state.worlds.lock().unwrap().is_empty()).await;

    // The same event is the cheapest URL tracking signal (no getTabs
    // scripted — a lookup would panic the mock).
    assert_eq!(
        host.current_url(7).await.unwrap(),
        "https://example.com/new"
    );

    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();
    assert_eq!(cdp_count(&host, "Page.createIsolatedWorld"), 2);
}

#[tokio::test]
async fn world_cache_survives_subframe_navigation() {
    let endpoint = script_snapshot(MockEndpoint::new(), 1, vec![11], 2);
    let host = BrowserToolHost::new(endpoint);
    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();

    host.endpoint
        .notifications
        .send(cdp_event(
            7,
            "Page.frameNavigated",
            json!({"frame": {"id": "F2", "parentId": "F1", "url": "https://example.com/frame"}}),
        ))
        .unwrap();
    // Give the feeder a beat; the cache must survive.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!host.state.worlds.lock().unwrap().is_empty());

    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();
    assert_eq!(cdp_count(&host, "Page.createIsolatedWorld"), 1);
}

#[tokio::test]
async fn detach_clears_world_cache() {
    let endpoint = script_snapshot(MockEndpoint::new(), 2, vec![11, 11], 2); // 2nd attach after detach
    let host = BrowserToolHost::new(endpoint);
    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();

    host.endpoint
        .notifications
        .send(BridgeNotification {
            method: NOTIFY_ON_CDP_DETACH.into(),
            params: json!({"tabId": 7, "reason": "target_closed"}),
        })
        .unwrap();
    wait_until(|| host.state.worlds.lock().unwrap().is_empty()).await;

    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();
    assert_eq!(cdp_count(&host, "Page.createIsolatedWorld"), 2);
}

// ----------------------------------------------------- ref resolution

#[tokio::test]
async fn click_happy_path_moves_cursor_then_clicks() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script("cdp:Page.getFrameTree", vec![ok(frame_tree())])
        .script("cdp:Page.createIsolatedWorld", vec![ok(world(11))])
        .script("cdp:Runtime.evaluate", vec![ok(ref_hit())])
        .script("cdp:Runtime.callFunctionOn", vec![ok(rect_value())])
        .script(METHOD_MOVE_MOUSE, vec![ok(json!({}))])
        .script(
            "cdp:Input.dispatchMouseEvent",
            vec![ok(cdp_ok()), ok(cdp_ok()), ok(cdp_ok())],
        );
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(TOOL_CLICK, r#"{"tabId": 7, "ref": "e12"}"#)
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out, json!({"clicked": true, "x": 60.0, "y": 40.0}));

    // Ref lookup ran in the cached world with returnByValue off.
    let lookups = cdp_params_of(&host, "Runtime.evaluate");
    assert_eq!(lookups.len(), 1);
    assert_eq!(lookups[0]["contextId"], 11);
    assert_eq!(lookups[0]["returnByValue"], false);
    let expression = lookups[0]["expression"].as_str().unwrap();
    assert!(expression.contains("__agistackSnapshotRefs"));
    assert!(expression.contains("\"e12\""));

    // Cursor moved to the element center with arrival wait...
    let cursor = host.endpoint.params_of(METHOD_MOVE_MOUSE);
    assert_eq!(
        cursor,
        vec![json!({"tabId": 7, "x": 60.0, "y": 40.0, "waitForArrival": true})]
    );
    // ...strictly before the real click sequence.
    let requests = host.endpoint.requests.lock().unwrap();
    let cursor_pos = requests
        .iter()
        .position(|(m, _)| m == METHOD_MOVE_MOUSE)
        .unwrap();
    let input_pos = requests
        .iter()
        .position(|(m, p)| m == METHOD_EXECUTE_CDP && p["method"] == "Input.dispatchMouseEvent")
        .unwrap();
    assert!(cursor_pos < input_pos);
    drop(requests);

    let clicks = cdp_params_of(&host, "Input.dispatchMouseEvent");
    let types: Vec<&str> = clicks.iter().map(|p| p["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["mouseMoved", "mousePressed", "mouseReleased"]);
    assert_eq!(clicks[1]["button"], "left");
    assert_eq!(clicks[1]["clickCount"], 1);
    assert_eq!(clicks[2]["button"], "left");
    assert!(clicks.iter().all(|p| p["x"] == 60.0 && p["y"] == 40.0));
}

#[tokio::test]
async fn click_stale_ref_returns_structured_result() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script("cdp:Page.getFrameTree", vec![ok(frame_tree())])
        .script("cdp:Page.createIsolatedWorld", vec![ok(world(11))])
        .script("cdp:Runtime.evaluate", vec![ok(ref_null())]);
    let host = BrowserToolHost::new(endpoint);
    // A stale ref is a tool *result*, not an exception.
    let out = host
        .call(TOOL_CLICK, r#"{"tabId": 7, "ref": "e9"}"#)
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["error"], "stale_ref");
    assert_eq!(out["ref"], "e9");
    assert_eq!(
        out["hint"],
        "call browser_snapshot again to refresh element refs"
    );
    assert_eq!(cdp_count(&host, "Input.dispatchMouseEvent"), 0);
    assert_eq!(host.endpoint.count(METHOD_MOVE_MOUSE), 0);
}

#[tokio::test]
async fn type_weakref_deref_null_returns_stale_ref() {
    // The page-side WeakRef deref'd to null (element GC'd / DOM changed);
    // the host sees the same null lookup as a missing stash.
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script("cdp:Page.getFrameTree", vec![ok(frame_tree())])
        .script("cdp:Page.createIsolatedWorld", vec![ok(world(11))])
        .script("cdp:Runtime.evaluate", vec![ok(ref_null())]);
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(TOOL_TYPE, r#"{"tabId": 7, "ref": "e3", "text": "hi"}"#)
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["error"], "stale_ref");
    assert_eq!(cdp_count(&host, "Input.insertText"), 0);
}

#[tokio::test]
async fn move_mouse_failure_still_clicks() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script("cdp:Page.getFrameTree", vec![ok(frame_tree())])
        .script("cdp:Page.createIsolatedWorld", vec![ok(world(11))])
        .script("cdp:Runtime.evaluate", vec![ok(ref_hit())])
        .script("cdp:Runtime.callFunctionOn", vec![ok(rect_value())])
        .script(
            METHOD_MOVE_MOUSE,
            vec![Err(CoreError::Tool("cursor exploded".into()))],
        )
        .script(
            "cdp:Input.dispatchMouseEvent",
            vec![ok(cdp_ok()), ok(cdp_ok()), ok(cdp_ok())],
        );
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(TOOL_CLICK, r#"{"tabId": 7, "ref": "e12"}"#)
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["clicked"], true);
    assert_eq!(cdp_count(&host, "Input.dispatchMouseEvent"), 3);
}

// ------------------------------------------------------------ type/scroll

#[tokio::test]
async fn type_focuses_clears_inserts_and_presses_enter() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script("cdp:Page.getFrameTree", vec![ok(frame_tree())])
        .script("cdp:Page.createIsolatedWorld", vec![ok(world(11))])
        .script("cdp:Runtime.evaluate", vec![ok(ref_hit())])
        .script(
            "cdp:Runtime.callFunctionOn",
            vec![ok(undefined_result()), ok(undefined_result())],
        )
        .script("cdp:Input.insertText", vec![ok(cdp_ok())])
        .script(
            "cdp:Input.dispatchKeyEvent",
            vec![ok(cdp_ok()), ok(cdp_ok())],
        );
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(
            TOOL_TYPE,
            r#"{"tabId": 7, "ref": "e3", "text": "héllo", "clear": true, "pressEnter": true}"#,
        )
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out, json!({"typed": 5}));

    let calls = cdp_params_of(&host, "Runtime.callFunctionOn");
    assert_eq!(calls.len(), 2);
    assert!(calls[0]["functionDeclaration"]
        .as_str()
        .unwrap()
        .contains("this.focus()"));
    assert!(calls[1]["functionDeclaration"]
        .as_str()
        .unwrap()
        .contains("this.value = ''"));
    assert_eq!(cdp_params_of(&host, "Input.insertText")[0]["text"], "héllo");

    let keys = cdp_params_of(&host, "Input.dispatchKeyEvent");
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0]["type"], "rawKeyDown");
    assert_eq!(keys[1]["type"], "keyUp");
    for key in &keys {
        assert_eq!(key["windowsVirtualKeyCode"], 13);
        assert_eq!(key["key"], "Enter");
        assert_eq!(key["code"], "Enter");
    }
}

// --------------------------------------------------- type: keys mode

/// Script the shared type-tool prefix: attach, world, ref hit, focus.
fn script_type_prefix(endpoint: MockEndpoint) -> MockEndpoint {
    endpoint
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script("cdp:Page.getFrameTree", vec![ok(frame_tree())])
        .script("cdp:Page.createIsolatedWorld", vec![ok(world(11))])
        .script("cdp:Runtime.evaluate", vec![ok(ref_hit())])
        .script("cdp:Runtime.callFunctionOn", vec![ok(undefined_result())])
}

#[tokio::test]
async fn type_keys_mode_dispatches_ordered_key_events() {
    let endpoint = script_type_prefix(MockEndpoint::new()).script(
        "cdp:Input.dispatchKeyEvent",
        (0..6).map(|_| ok(cdp_ok())).collect(),
    );
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(
            TOOL_TYPE,
            r#"{"tabId": 7, "ref": "e3", "text": "aB!", "mode": "keys"}"#,
        )
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out, json!({"typed": 3}));
    assert_eq!(cdp_count(&host, "Input.insertText"), 0);

    let keys = cdp_params_of(&host, "Input.dispatchKeyEvent");
    assert_eq!(keys.len(), 6);
    // 'a': rawKeyDown carries text; keyUp does not.
    assert_eq!(
        keys[0],
        json!({"type": "rawKeyDown", "key": "a", "code": "KeyA",
               "windowsVirtualKeyCode": 65, "text": "a"})
    );
    assert_eq!(
        keys[1],
        json!({"type": "keyUp", "key": "a", "code": "KeyA",
               "windowsVirtualKeyCode": 65})
    );
    // Shifted letter keeps the letter code but reports the shifted key.
    assert_eq!(keys[2]["type"], "rawKeyDown");
    assert_eq!(keys[2]["key"], "B");
    assert_eq!(keys[2]["code"], "KeyB");
    assert_eq!(keys[2]["windowsVirtualKeyCode"], 66);
    assert_eq!(keys[2]["text"], "B");
    assert_eq!(keys[3]["type"], "keyUp");
    // Shifted digit symbol maps onto the digit key.
    assert_eq!(keys[4]["key"], "!");
    assert_eq!(keys[4]["code"], "Digit1");
    assert_eq!(keys[4]["windowsVirtualKeyCode"], 49);
    assert_eq!(keys[4]["text"], "!");
    assert_eq!(keys[5]["type"], "keyUp");
    assert_eq!(keys[5]["key"], "!");
}

#[test]
fn keys_mode_maps_shifted_symbols_and_control_chars() {
    let events = key_events_for_text("?+\t\n ").unwrap();
    assert_eq!(events.len(), 10);
    let down = |i: usize| events[i * 2].clone();
    assert_eq!(
        down(0),
        json!({"type": "rawKeyDown", "key": "?", "code": "Slash",
               "windowsVirtualKeyCode": 191, "text": "?"})
    );
    assert_eq!(
        down(1),
        json!({"type": "rawKeyDown", "key": "+", "code": "Equal",
               "windowsVirtualKeyCode": 187, "text": "+"})
    );
    // Control chars report the named key and carry no text.
    assert_eq!(
        down(2),
        json!({"type": "rawKeyDown", "key": "Tab", "code": "Tab",
               "windowsVirtualKeyCode": 9})
    );
    assert_eq!(
        down(3),
        json!({"type": "rawKeyDown", "key": "Enter", "code": "Enter",
               "windowsVirtualKeyCode": 13})
    );
    assert_eq!(
        down(4),
        json!({"type": "rawKeyDown", "key": " ", "code": "Space",
               "windowsVirtualKeyCode": 32, "text": " "})
    );
}

#[tokio::test]
async fn type_keys_mode_rejects_unmapped_char_before_dispatching() {
    let endpoint = script_type_prefix(MockEndpoint::new());
    let host = BrowserToolHost::new(endpoint);
    let err = host
        .call(
            TOOL_TYPE,
            r#"{"tabId": 7, "ref": "e3", "text": "héllo", "mode": "keys"}"#,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("keys mode"), "{err}");
    assert!(err.to_string().contains('é'), "{err}");
    // Nothing typed: the whole string is validated before dispatch.
    assert_eq!(cdp_count(&host, "Input.dispatchKeyEvent"), 0);
    assert_eq!(cdp_count(&host, "Input.insertText"), 0);
}

#[tokio::test]
async fn type_keys_mode_press_enter_appends_enter() {
    let endpoint = script_type_prefix(MockEndpoint::new()).script(
        "cdp:Input.dispatchKeyEvent",
        (0..6).map(|_| ok(cdp_ok())).collect(), // h, i, Enter
    );
    let host = BrowserToolHost::new(endpoint);
    host.call(
        TOOL_TYPE,
        r#"{"tabId": 7, "ref": "e3", "text": "hi", "mode": "keys", "pressEnter": true}"#,
    )
    .await
    .unwrap();
    let keys = cdp_params_of(&host, "Input.dispatchKeyEvent");
    assert_eq!(keys.len(), 6);
    assert_eq!(keys[4]["type"], "rawKeyDown");
    assert_eq!(keys[4]["key"], "Enter");
    assert_eq!(keys[4]["code"], "Enter");
    assert_eq!(keys[4]["windowsVirtualKeyCode"], 13);
    assert_eq!(keys[5]["type"], "keyUp");
    assert_eq!(keys[5]["key"], "Enter");
}

#[tokio::test]
async fn type_explicit_insert_mode_matches_default_behavior() {
    let endpoint =
        script_type_prefix(MockEndpoint::new()).script("cdp:Input.insertText", vec![ok(cdp_ok())]);
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(
            TOOL_TYPE,
            r#"{"tabId": 7, "ref": "e3", "text": "héllo", "mode": "insert"}"#,
        )
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out, json!({"typed": 5}));
    assert_eq!(cdp_params_of(&host, "Input.insertText")[0]["text"], "héllo");
    assert_eq!(cdp_count(&host, "Input.dispatchKeyEvent"), 0);
}

#[tokio::test]
async fn type_rejects_unknown_mode() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    let err = host
        .call(
            TOOL_TYPE,
            r#"{"tabId": 7, "ref": "e3", "text": "hi", "mode": "peck"}"#,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("mode"), "{err}");
    assert!(host.endpoint.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn scroll_without_ref_uses_viewport_center() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script(
            "cdp:Page.getLayoutMetrics",
            vec![ok(
                json!({"result": {"cssLayoutViewport": {"clientWidth": 800, "clientHeight": 600}}}),
            )],
        )
        .script("cdp:Input.dispatchMouseEvent", vec![ok(cdp_ok())]);
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(TOOL_SCROLL, r#"{"tabId": 7, "deltaY": 240}"#)
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out, json!({"scrolled": 240.0}));
    let wheels = cdp_params_of(&host, "Input.dispatchMouseEvent");
    assert_eq!(
        wheels,
        vec![json!({"type": "mouseWheel", "x": 400.0, "y": 300.0, "deltaX": 0, "deltaY": 240.0})]
    );
}

#[tokio::test]
async fn scroll_with_ref_uses_element_center() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script("cdp:Page.getFrameTree", vec![ok(frame_tree())])
        .script("cdp:Page.createIsolatedWorld", vec![ok(world(11))])
        .script("cdp:Runtime.evaluate", vec![ok(ref_hit())])
        .script("cdp:Runtime.callFunctionOn", vec![ok(rect_value())])
        .script("cdp:Input.dispatchMouseEvent", vec![ok(cdp_ok())]);
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(TOOL_SCROLL, r#"{"tabId": 7, "ref": "e5", "deltaY": -120}"#)
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out, json!({"scrolled": -120.0}));
    let wheels = cdp_params_of(&host, "Input.dispatchMouseEvent");
    assert_eq!(wheels[0]["type"], "mouseWheel");
    assert_eq!(wheels[0]["x"], 60.0);
    assert_eq!(wheels[0]["y"], 40.0);
}
