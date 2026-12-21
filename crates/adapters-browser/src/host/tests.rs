use super::test_support::{ok, MockEndpoint};
use super::*;
use crate::actions::{
    TOOL_CLAIM_TAB, TOOL_CLICK, TOOL_MARK_TAB, TOOL_NAVIGATE, TOOL_NEW_TAB, TOOL_SCROLL, TOOL_TYPE,
};
use crate::protocol::{NOTIFY_ON_CDP_DETACH, NOTIFY_ON_CDP_EVENT};
use agistack_core::ports::ToolHost;

#[tokio::test]
async fn list_tabs_returns_bridge_payload() {
    // No backend → aggregate: one getTabs per backend (the mock's
    // request_on shares the same scripted queues).
    let endpoint = MockEndpoint::new().script(
        METHOD_GET_TABS,
        vec![
            ok(json!({"tabs": [{"tabId": 7, "windowId": 1, "title": "T", "url": "https://x", "active": true}]})),
            ok(json!({"tabs": []})),
        ],
    );
    let host = BrowserToolHost::new(endpoint);
    let out = host.call(TOOL_LIST_TABS, "{}").await.unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["tabs"][0]["tabId"], 7);
    assert_eq!(out["tabs"][0]["backend"], "chrome");
    assert_eq!(host.list_tools().len(), 15);
}

#[tokio::test]
async fn snapshot_runs_cdp_sequence_and_truncates() {
    let long = "a".repeat(30);
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script(
            "cdp:Page.getFrameTree",
            vec![ok(
                json!({"result": {"frameTree": {"frame": {"id": "F1"}}}}),
            )],
        )
        .script(
            "cdp:Page.createIsolatedWorld",
            vec![ok(json!({"result": {"executionContextId": 11}}))],
        )
        .script(
            "cdp:Runtime.evaluate",
            vec![ok(
                json!({"result": {"result": {"type": "string", "value": long}}}),
            )],
        );
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(TOOL_SNAPSHOT, r#"{"tabId": 7, "maxChars": 10}"#)
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        out["snapshot"],
        format!("{}\n… [truncated at 10 chars]", "a".repeat(10))
    );
    assert_eq!(out["truncated"], true);

    // The evaluate call must have run inside the isolated world.
    let requests = host.endpoint.requests.lock().unwrap();
    let evaluate = requests
        .iter()
        .find(|(_, p)| p.get("method") == Some(&json!("Runtime.evaluate")))
        .unwrap();
    assert_eq!(evaluate.1["params"]["contextId"], 11);
    let create_world = requests
        .iter()
        .find(|(_, p)| p.get("method") == Some(&json!("Page.createIsolatedWorld")))
        .unwrap();
    assert_eq!(create_world.1["params"]["frameId"], "F1");
}

#[tokio::test]
async fn attach_is_memoized_per_tab() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script("cdp:Page.getLayoutMetrics", vec![
            ok(json!({"result": {"cssLayoutViewport": {"clientWidth": 800, "clientHeight": 600}}})),
            ok(json!({"result": {"cssLayoutViewport": {"clientWidth": 800, "clientHeight": 600}}})),
        ])
        .script("cdp:Page.captureScreenshot", vec![
            ok(json!({"result": {"data": "QUJD"}})),
            ok(json!({"result": {"data": "QUJD"}})),
        ]);
    let host = BrowserToolHost::new(endpoint);
    host.call(TOOL_SCREENSHOT, r#"{"tabId": 7}"#).await.unwrap();
    host.call(TOOL_SCREENSHOT, r#"{"tabId": 7}"#).await.unwrap();
    assert_eq!(
        host.endpoint.count(METHOD_ATTACH),
        1,
        "attach must be idempotent on the host"
    );
}

#[tokio::test]
async fn screenshot_full_page_uses_clip_and_beyond_viewport() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script(
            "cdp:Page.getLayoutMetrics",
            vec![ok(json!({
                "result": {"cssContentSize": {"width": 1200.0, "height": 5000.0}}
            }))],
        )
        .script(
            "cdp:Page.captureScreenshot",
            vec![ok(json!({"result": {"data": "QUJD"}}))],
        );
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(TOOL_SCREENSHOT, r#"{"tabId": 7, "fullPage": true}"#)
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["mimeType"], "image/jpeg");
    assert_eq!(out["dataBase64"], "QUJD");
    assert_eq!(out["width"], 1200);
    assert_eq!(out["height"], 5000);
    let requests = host.endpoint.requests.lock().unwrap();
    let capture = requests
        .iter()
        .find(|(_, p)| p.get("method") == Some(&json!("Page.captureScreenshot")))
        .unwrap();
    assert_eq!(capture.1["params"]["captureBeyondViewport"], true);
    assert_eq!(capture.1["params"]["clip"]["height"], 5000.0);
    assert_eq!(capture.1["params"]["format"], "jpeg");
    assert_eq!(capture.1["params"]["quality"], 80);
}

#[tokio::test]
async fn console_logs_are_collected_from_notifications() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script("cdp:Runtime.enable", vec![ok(json!({"result": {}}))])
        .script("cdp:Log.enable", vec![ok(json!({"result": {}}))]);
    let host = BrowserToolHost::new(endpoint);

    // Inject one consoleAPICalled and one entryAdded event for tab 7.
    let tx = &host.endpoint.notifications;
    tx.send(BridgeNotification {
        method: NOTIFY_ON_CDP_EVENT.into(),
        params: json!({
            "tabId": 7,
            "method": "Runtime.consoleAPICalled",
            "params": {"type": "warn", "args": [{"value": "careful"}, {"value": 42}], "timestamp": 10.0}
        }),
    })
    .unwrap();
    tx.send(BridgeNotification {
        method: NOTIFY_ON_CDP_EVENT.into(),
        params: json!({
            "tabId": 7,
            "method": "Log.entryAdded",
            "params": {"entry": {"level": "error", "text": "boom", "timestamp": 11.0}}
        }),
    })
    .unwrap();

    // The feeder task is async; poll the tool until both entries land.
    let mut entries = Vec::new();
    for _ in 0..50 {
        let out = host
            .call(TOOL_CONSOLE_LOGS, r#"{"tabId": 7}"#)
            .await
            .unwrap();
        let out: Value = serde_json::from_str(&out).unwrap();
        entries = out["entries"].as_array().unwrap().clone();
        if entries.len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["level"], "warn");
    assert_eq!(entries[0]["text"], "careful 42");
    assert_eq!(entries[1]["level"], "error");
    assert_eq!(entries[1]["text"], "boom");
}

#[tokio::test]
async fn detach_notification_clears_attach_memo() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({})), ok(json!({}))])
        .script(
            "cdp:Page.getLayoutMetrics",
            vec![
                ok(json!({"result": {"cssLayoutViewport": {"clientWidth": 1, "clientHeight": 1}}})),
                ok(json!({"result": {"cssLayoutViewport": {"clientWidth": 1, "clientHeight": 1}}})),
            ],
        )
        .script(
            "cdp:Page.captureScreenshot",
            vec![
                ok(json!({"result": {"data": "QUJD"}})),
                ok(json!({"result": {"data": "QUJD"}})),
            ],
        );
    let host = BrowserToolHost::new(endpoint);
    host.call(TOOL_SCREENSHOT, r#"{"tabId": 7}"#).await.unwrap();
    host.endpoint
        .notifications
        .send(BridgeNotification {
            method: NOTIFY_ON_CDP_DETACH.into(),
            params: json!({"tabId": 7, "reason": "target_closed"}),
        })
        .unwrap();
    // Let the feeder process the detach, then the next call re-attaches.
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        if !host
            .state
            .attached
            .lock()
            .unwrap()
            .contains(&(Backend::Chrome, 7))
        {
            break;
        }
    }
    host.call(TOOL_SCREENSHOT, r#"{"tabId": 7}"#).await.unwrap();
    assert_eq!(host.endpoint.count(METHOD_ATTACH), 2);
}

#[tokio::test]
async fn unknown_tool_is_a_tool_error() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    let err = host.call("browser_eval", "{}").await.unwrap_err();
    assert!(matches!(err, CoreError::Tool(_)));
    assert!(err.to_string().contains("unknown browser tool"));
}

#[tokio::test]
async fn endpoint_errors_propagate_as_tool_errors() {
    let endpoint = MockEndpoint::new().script(
        METHOD_GET_TABS,
        vec![Err(CoreError::Tool("bridge exploded".into()))],
    );
    let host = BrowserToolHost::new(endpoint);
    let err = host.call(TOOL_LIST_TABS, "{}").await.unwrap_err();
    assert_eq!(err.to_string(), "tool error: bridge exploded");
}

#[tokio::test]
async fn missing_tab_id_is_rejected() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    let err = host.call(TOOL_SNAPSHOT, "{}").await.unwrap_err();
    assert!(err.to_string().contains("tabId"));
}

#[tokio::test]
async fn tool_host_advertises_browser_schemas_for_the_mcp_catalog() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    assert!(host.tool_definition("browser_unknown").is_none());
    let definitions = host.tool_definitions().unwrap();
    let metadata = list_tool_metadata();
    assert_eq!(definitions.len(), metadata.len());
    for (definition, item) in definitions.iter().zip(&metadata) {
        assert_eq!(definition.name, item["name"]);
        assert_eq!(
            definition.description.as_deref(),
            item["description"].as_str()
        );
        assert_eq!(definition.input_schema.as_ref(), Some(&item["inputSchema"]));
    }
}

#[test]
fn metadata_covers_all_tools_and_never_exposes_run_id() {
    let metadata = list_tool_metadata();
    assert_eq!(metadata.len(), 15);
    let names: Vec<&str> = metadata
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            TOOL_LIST_TABS,
            TOOL_SNAPSHOT,
            TOOL_SCREENSHOT,
            TOOL_CONSOLE_LOGS,
            crate::actions::TOOL_NAVIGATE,
            crate::actions::TOOL_CLICK,
            crate::actions::TOOL_TYPE,
            crate::actions::TOOL_SCROLL,
            crate::actions::TOOL_NEW_TAB,
            crate::actions::TOOL_CLAIM_TAB,
            crate::actions::TOOL_MARK_TAB,
            TOOL_CDP_RAW,
            crate::facade::TOOL_READ,
            crate::facade::TOOL_WRITE,
            crate::facade::TOOL_CDP,
        ]
    );
    for m in &metadata {
        assert_eq!(m["inputSchema"]["type"], "object");
        let serialized = m.to_string();
        assert!(
            !serialized.contains("_run_id"),
            "_run_id must never appear in advertised schemas: {serialized}"
        );
    }
    for m in &metadata[..4] {
        assert!(m["description"].as_str().unwrap().contains("read-only"));
    }
}

#[tokio::test]
async fn cdp_raw_round_trips_an_allowed_method() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script(
            "cdp:Runtime.evaluate",
            vec![ok(
                json!({"result": {"result": {"type": "number", "value": 2}}}),
            )],
        );
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(
            TOOL_CDP_RAW,
            r#"{"tabId": 7, "method": "Runtime.evaluate", "params": {"expression": "1+1"}}"#,
        )
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["result"]["result"]["value"], 2);
    assert!(out.get("truncated").is_none());

    // Params are forwarded to the bridge untouched.
    let params = host.endpoint.params_of(METHOD_EXECUTE_CDP);
    assert_eq!(params.len(), 1);
    assert_eq!(params[0]["tabId"], 7);
    assert_eq!(params[0]["method"], "Runtime.evaluate");
    assert_eq!(params[0]["params"]["expression"], "1+1");
}

#[tokio::test]
async fn cdp_raw_rejects_hard_denied_methods() {
    let endpoint = MockEndpoint::new().script(METHOD_ATTACH, vec![ok(json!({}))]);
    let host = BrowserToolHost::new(endpoint);
    let err = host
        .call(
            TOOL_CDP_RAW,
            r#"{"tabId": 7, "method": "Storage.getCookies"}"#,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("blocked by policy"));
    assert!(err.to_string().contains("Storage.getCookies"));
    assert_eq!(
        host.endpoint.count(METHOD_EXECUTE_CDP),
        0,
        "denied calls must never reach the bridge"
    );
}

#[tokio::test]
async fn cdp_raw_allows_conservative_only_methods_in_full_access() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script(
            "cdp:Page.setDownloadBehavior",
            vec![ok(json!({"result": {}}))],
        );
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(
            TOOL_CDP_RAW,
            r#"{"tabId": 7, "method": "Page.setDownloadBehavior", "params": {"behavior": "allow"}}"#,
        )
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["result"], json!({}));
}

#[tokio::test]
async fn cdp_raw_truncates_oversized_output() {
    let big = "x".repeat(5000);
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script(
            "cdp:Runtime.evaluate",
            vec![ok(json!({"result": {"data": big}}))],
        );
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(
            TOOL_CDP_RAW,
            r#"{"tabId": 7, "method": "Runtime.evaluate"}"#,
        )
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["truncated"], true);
    let result = out["result"].as_str().unwrap();
    assert!(
        result.contains("… [truncated at 4000 chars]"),
        "truncated output must carry the marker: {result}"
    );
    assert!(result.len() <= 4100);
}

#[tokio::test]
async fn cdp_raw_validates_method_and_tab_id() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    for bad in [
        "",
        "runtime.evaluate",
        "RuntimeEvaluate",
        "Runtime.eval.u8",
        "Runtime.",
        "A.b",
    ] {
        let input = json!({"tabId": 7, "method": bad}).to_string();
        let err = host.call(TOOL_CDP_RAW, &input).await.unwrap_err();
        assert!(err.to_string().contains("invalid 'method'"), "{bad}: {err}");
    }
    for bad_tab in [
        json!({}),
        json!({"tabId": 0}),
        json!({"tabId": -3}),
        json!({"tabId": "7"}),
    ] {
        let mut input = bad_tab;
        input["method"] = json!("Runtime.evaluate");
        let err = host
            .call(TOOL_CDP_RAW, &input.to_string())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("tabId"), "{input}: {err}");
    }
    // Validation failures must never reach the bridge.
    assert_eq!(host.endpoint.count(METHOD_EXECUTE_CDP), 0);
    assert_eq!(host.endpoint.count(METHOD_ATTACH), 0);
}

// ------------------------------------------------------------- backend

#[tokio::test]
async fn invalid_backend_is_rejected_before_any_bridge_call() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    let cases: [(&str, Value); 13] = [
        (TOOL_LIST_TABS, json!({"backend": "firefox"})),
        (TOOL_LIST_TABS, json!({"backend": 5})),
        (TOOL_SNAPSHOT, json!({"tabId": 7, "backend": "firefox"})),
        (TOOL_SCREENSHOT, json!({"tabId": 7, "backend": "firefox"})),
        (TOOL_CONSOLE_LOGS, json!({"tabId": 7, "backend": "firefox"})),
        (
            TOOL_NAVIGATE,
            json!({"tabId": 7, "url": "https://x", "backend": "firefox"}),
        ),
        (
            TOOL_CLICK,
            json!({"tabId": 7, "ref": "e1", "backend": "firefox"}),
        ),
        (
            TOOL_TYPE,
            json!({"tabId": 7, "ref": "e1", "text": "hi", "backend": "firefox"}),
        ),
        (
            TOOL_SCROLL,
            json!({"tabId": 7, "deltaY": 100, "backend": "firefox"}),
        ),
        (TOOL_NEW_TAB, json!({"backend": "firefox"})),
        (TOOL_CLAIM_TAB, json!({"tabId": 7, "backend": "firefox"})),
        (
            TOOL_MARK_TAB,
            json!({"tabId": 7, "mark": "handoff", "backend": "firefox"}),
        ),
        (
            TOOL_CDP_RAW,
            json!({"tabId": 7, "method": "Runtime.evaluate", "backend": "firefox"}),
        ),
    ];
    for (tool, input) in cases {
        let err = host.call(tool, &input.to_string()).await.unwrap_err();
        assert!(err.to_string().contains("invalid browser"), "{tool}: {err}");
    }
    assert!(host.endpoint.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn iab_backend_routes_bridge_calls_through_request_on() {
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script(
            "cdp:Page.getLayoutMetrics",
            vec![ok(
                json!({"result": {"cssLayoutViewport": {"clientWidth": 800, "clientHeight": 600}}}),
            )],
        )
        .script(
            "cdp:Page.captureScreenshot",
            vec![ok(json!({"result": {"data": "QUJD"}}))],
        );
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(TOOL_SCREENSHOT, r#"{"tabId": 7, "backend": "iab"}"#)
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["dataBase64"], "QUJD");

    // Every bridge call went through request_on("iab", …).
    let routed = host.endpoint.backend_requests.lock().unwrap();
    assert_eq!(routed.len(), 3);
    assert!(routed.iter().all(|(backend, _, _)| backend == "iab"));
    assert_eq!(routed[0].1, METHOD_ATTACH);
}

#[tokio::test]
async fn host_state_is_isolated_per_backend() {
    let frame_tree = || json!({"result": {"frameTree": {"frame": {"id": "F1"}}}});
    let snapshot_value = || json!({"result": {"result": {"type": "string", "value": "SNAP"}}});
    let endpoint = MockEndpoint::new()
        .script(METHOD_ATTACH, vec![ok(json!({})), ok(json!({}))])
        .script(
            "cdp:Page.getFrameTree",
            vec![ok(frame_tree()), ok(frame_tree())],
        )
        .script(
            "cdp:Page.createIsolatedWorld",
            vec![
                ok(json!({"result": {"executionContextId": 11}})),
                ok(json!({"result": {"executionContextId": 22}})),
            ],
        )
        .script(
            "cdp:Runtime.evaluate",
            vec![ok(snapshot_value()), ok(snapshot_value())],
        );
    let host = BrowserToolHost::new(endpoint);
    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7}"#).await.unwrap();
    host.call(TOOL_SNAPSHOT, r#"{"tabId": 7, "backend": "iab"}"#)
        .await
        .unwrap();

    // Same tabId on two backends: separate attach memos and world cache
    // entries.
    assert_eq!(host.endpoint.count(METHOD_ATTACH), 2);
    {
        let worlds = host.state.worlds.lock().unwrap();
        assert_eq!(worlds.len(), 2);
        assert_eq!(worlds[&(Backend::Chrome, 7, "F1".to_string())], 11);
        assert_eq!(worlds[&(Backend::Iab, 7, "F1".to_string())], 22);
    }
    // The iab snapshot ran entirely through request_on with its own
    // world (contextId 22).
    let iab_cdp = host.endpoint.backend_params_of("iab", METHOD_EXECUTE_CDP);
    assert_eq!(iab_cdp.len(), 3);
    let evaluate = iab_cdp
        .iter()
        .find(|p| p["method"] == "Runtime.evaluate")
        .unwrap();
    assert_eq!(evaluate["params"]["contextId"], 22);
}

#[tokio::test]
async fn list_tabs_without_backend_aggregates_and_annotates() {
    let endpoint = MockEndpoint::new().script(
        METHOD_GET_TABS,
        vec![
            ok(json!({"tabs": [{"tabId": 7, "windowId": 1, "title": "C", "url": "https://c", "active": true}]})),
            ok(json!({"tabs": [{"tabId": 3, "windowId": 0, "title": "I", "url": "https://i", "active": true}]})),
        ],
    );
    let host = BrowserToolHost::new(endpoint);
    let out = host.call(TOOL_LIST_TABS, "{}").await.unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    let tabs = out["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 2);
    assert_eq!(tabs[0]["tabId"], 7);
    assert_eq!(tabs[0]["backend"], "chrome");
    assert_eq!(tabs[1]["tabId"], 3);
    assert_eq!(tabs[1]["backend"], "iab");
    // Chrome went through `request`, iab through `request_on`.
    assert_eq!(host.endpoint.count(METHOD_GET_TABS), 2);
    assert_eq!(
        host.endpoint
            .backend_params_of("iab", METHOD_GET_TABS)
            .len(),
        1
    );
}

#[tokio::test]
async fn list_tabs_with_explicit_backend_queries_only_that_backend() {
    let endpoint = MockEndpoint::new().script(
        METHOD_GET_TABS,
        vec![ok(json!({"tabs": [{"tabId": 3, "windowId": 0, "title": "I", "url": "https://i", "active": true}]}))],
    );
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(TOOL_LIST_TABS, r#"{"backend": "iab"}"#)
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    let tabs = out["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0]["backend"], "iab");
    // A single getTabs, via request_on — no chrome call.
    assert_eq!(host.endpoint.count(METHOD_GET_TABS), 1);
    assert_eq!(
        host.endpoint
            .backend_params_of("iab", METHOD_GET_TABS)
            .len(),
        1
    );
}

#[tokio::test]
async fn list_tabs_tolerates_offline_iab_backend_when_aggregating() {
    // The sidecar registry fails closed for unregistered backends.
    let endpoint = MockEndpoint::new().script(
        METHOD_GET_TABS,
        vec![
            ok(json!({"tabs": [{"tabId": 7, "windowId": 1, "title": "C", "url": "https://c", "active": true}]})),
            Err(CoreError::Tool(
                "browser bridge backend 'iab' is not connected".into(),
            )),
        ],
    );
    let host = BrowserToolHost::new(endpoint);
    let out = host.call(TOOL_LIST_TABS, "{}").await.unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    let tabs = out["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0]["tabId"], 7);
    assert_eq!(tabs[0]["backend"], "chrome");
}

#[tokio::test]
async fn list_tabs_propagates_other_iab_errors() {
    let endpoint = MockEndpoint::new().script(
        METHOD_GET_TABS,
        vec![
            ok(json!({"tabs": []})),
            Err(CoreError::Tool("iab bridge exploded".into())),
        ],
    );
    let host = BrowserToolHost::new(endpoint);
    let err = host.call(TOOL_LIST_TABS, "{}").await.unwrap_err();
    assert!(err.to_string().contains("iab bridge exploded"), "{err}");

    // An explicit iab query never swallows the offline error either.
    let endpoint = MockEndpoint::new().script(
        METHOD_GET_TABS,
        vec![Err(CoreError::Tool(
            "browser bridge backend 'iab' is not connected".into(),
        ))],
    );
    let host = BrowserToolHost::new(endpoint);
    let err = host
        .call(TOOL_LIST_TABS, r#"{"backend": "iab"}"#)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("is not connected"), "{err}");
}

#[tokio::test]
async fn websocket_tab_list_only_uses_its_single_chrome_backend() {
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "ws://{}/api/v1/browser-bridge/ws",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        let mut ws = accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        let frame = ws.next().await.unwrap().unwrap();
        let request: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        assert_eq!(request["method"], METHOD_GET_TABS);
        let reply =
            json!({"jsonrpc": "2.0", "id": request["id"], "result": {"tabs":[{"tabId":7}]}});
        ws.send(Message::Text(reply.to_string())).await.unwrap();
        ws.next().await
    });
    let client = crate::BridgeWsClient::connect(&url, "").await.unwrap();
    let host = BrowserToolHost::new(client);
    let result = host.call(TOOL_LIST_TABS, "{}").await;
    let explicit = host.call(TOOL_LIST_TABS, r#"{"backend":"iab"}"#).await;
    host.endpoint.shutdown().await;
    server.await.unwrap();
    let tabs: Value = serde_json::from_str(&result.unwrap()).unwrap();
    assert_eq!(tabs["tabs"], json!([{"tabId":7,"backend":"chrome"}]));
    assert!(explicit
        .unwrap_err()
        .to_string()
        .contains("unsupported backend"));
}
