use super::tests_common::*;
use super::*;
use crate::host::test_support::{ok, MockEndpoint};
use crate::protocol::{
    METHOD_ASSIGN_TAB, METHOD_ATTACH, METHOD_CREATE_TAB, METHOD_ENSURE_TAB_GROUP, METHOD_GET_TABS,
    METHOD_TURN_ENDED,
};
use agistack_core::ports::{CoreError, ToolHost};

// ------------------------------------------------------------- navigate

/// Drive `host.call(TOOL_NAVIGATE, input)` while firing the load event as
/// soon as `Page.navigate` has been sent.
async fn navigate_firing_load(host: &BrowserToolHost<MockEndpoint>, input: &str) -> String {
    let driver = async {
        for _ in 0..200 {
            if cdp_count(host, "Page.navigate") == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        host.endpoint
            .notifications
            .send(cdp_event(7, "Page.loadEventFired", json!({})))
            .unwrap();
    };
    let (out, ()) = tokio::join!(host.call(TOOL_NAVIGATE, input), driver);
    out.unwrap()
}

fn script_navigate(endpoint: MockEndpoint, title: &str) -> MockEndpoint {
    endpoint
        .script(METHOD_ATTACH, vec![ok(json!({}))])
        .script("cdp:Page.enable", vec![ok(cdp_ok())])
        .script(
            "cdp:Page.navigate",
            vec![ok(json!({"result": {"frameId": "F1"}}))],
        )
        .script("cdp:Page.getFrameTree", vec![ok(frame_tree())])
        .script("cdp:Page.createIsolatedWorld", vec![ok(world(11))])
        .script(
            "cdp:Runtime.evaluate",
            vec![ok(
                json!({"result": {"result": {"type": "string", "value": title}}}),
            )],
        )
}

#[tokio::test]
async fn navigate_waits_for_load_and_returns_title() {
    let endpoint = script_navigate(MockEndpoint::new(), "Example");
    let host = BrowserToolHost::new(endpoint);
    let out = navigate_firing_load(&host, r#"{"tabId": 7, "url": "https://example.com"}"#).await;
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        out,
        json!({"url": "https://example.com", "title": "Example"})
    );

    // The title was read inside the cached isolated world.
    let evaluates = cdp_params_of(&host, "Runtime.evaluate");
    assert_eq!(evaluates[0]["expression"], "document.title");
    assert_eq!(evaluates[0]["contextId"], 11);

    // navigate caches the URL for the consent wrapper (no getTabs scripted).
    assert_eq!(host.current_url(7).await.unwrap(), "https://example.com");
}

#[tokio::test]
async fn navigate_output_stays_under_2000_chars() {
    let huge_title = "t".repeat(5000);
    let endpoint = script_navigate(MockEndpoint::new(), &huge_title);
    let host = BrowserToolHost::new(endpoint);
    let out = navigate_firing_load(&host, r#"{"tabId": 7, "url": "https://example.com"}"#).await;
    assert!(
        out.len() <= 2000,
        "tool output must stay within budget, got {} chars",
        out.len()
    );
}

// --------------------------------------------------------------- leases

fn script_new_tab(endpoint: MockEndpoint) -> MockEndpoint {
    endpoint
        .script(METHOD_CREATE_TAB, vec![ok(json!({"tabId": 42}))])
        .script(METHOD_ENSURE_TAB_GROUP, vec![ok(json!({"groupId": 3}))])
        .script(METHOD_ASSIGN_TAB, vec![ok(json!({}))])
}

#[tokio::test]
async fn new_tab_creates_groups_assigns_and_leases() {
    let endpoint = script_new_tab(MockEndpoint::new());
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(
            TOOL_NEW_TAB,
            r#"{"url": "https://example.com", "_run_id": "run-1"}"#,
        )
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out, json!({"tabId": 42, "groupId": 3}));

    assert_eq!(
        host.endpoint.params_of(METHOD_CREATE_TAB),
        vec![json!({"active": false, "url": "https://example.com"})]
    );
    assert_eq!(
        host.endpoint.params_of(METHOD_ENSURE_TAB_GROUP),
        vec![json!({"key": "run-1", "title": "AGI Stack Agent"})]
    );
    assert_eq!(
        host.endpoint.params_of(METHOD_ASSIGN_TAB),
        vec![json!({"tabId": 42, "groupId": 3})]
    );
    let leases = host.state.leases.lock().unwrap();
    let run = &leases["run-1"];
    assert_eq!(run.len(), 1);
    assert_eq!(run[0].tab_id, 42);
    assert_eq!(run[0].origin, LeaseOrigin::Agent);
}

#[tokio::test]
async fn turn_ended_sends_leases_and_cleans_local_state() {
    let endpoint = script_new_tab(MockEndpoint::new()).script(
        METHOD_TURN_ENDED,
        vec![ok(json!({"closed": 1, "ungrouped": 1}))],
    );
    let host = BrowserToolHost::new(endpoint);
    host.call(
        TOOL_NEW_TAB,
        r#"{"url": "https://example.com", "_run_id": "run-1"}"#,
    )
    .await
    .unwrap();
    host.call(
        TOOL_MARK_TAB,
        r#"{"tabId": 42, "mark": "deliverable", "_run_id": "run-1"}"#,
    )
    .await
    .unwrap();

    host.turn_ended("run-1").await;
    assert_eq!(
        host.endpoint.params_of(METHOD_TURN_ENDED),
        vec![json!({"leases": [{"tabId": 42, "origin": "agent", "mark": "deliverable"}]})]
    );
    assert!(host.state.leases.lock().unwrap().is_empty());
}

#[tokio::test]
async fn turn_ended_sends_one_payload_per_backend() {
    // Same tab id leased on both backends under one run.
    let endpoint = MockEndpoint::new()
        .script(
            METHOD_CREATE_TAB,
            vec![ok(json!({"tabId": 7})), ok(json!({"tabId": 7}))],
        )
        .script(
            METHOD_ENSURE_TAB_GROUP,
            vec![ok(json!({"groupId": 3})), ok(json!({"groupId": 3}))],
        )
        .script(METHOD_ASSIGN_TAB, vec![ok(json!({})), ok(json!({}))])
        .script(
            METHOD_TURN_ENDED,
            vec![
                ok(json!({"closed": 1, "ungrouped": 0})),
                ok(json!({"closed": 1, "ungrouped": 0})),
            ],
        );
    let host = BrowserToolHost::new(endpoint);
    host.call(TOOL_NEW_TAB, r#"{"_run_id": "run-1"}"#)
        .await
        .unwrap();
    host.call(TOOL_NEW_TAB, r#"{"_run_id": "run-1", "backend": "iab"}"#)
        .await
        .unwrap();
    // The iab tab's bridge calls went through request_on.
    assert_eq!(
        host.endpoint
            .backend_params_of("iab", METHOD_CREATE_TAB)
            .len(),
        1
    );

    host.turn_ended("run-1").await;

    // Two turnEnded calls, one per backend, each with only its own lease.
    assert_eq!(host.endpoint.count(METHOD_TURN_ENDED), 2);
    assert_eq!(
        host.endpoint.backend_params_of("iab", METHOD_TURN_ENDED),
        vec![json!({"leases": [{"tabId": 7, "origin": "agent"}], "turnId":"run-1"})]
    );
    let all = host.endpoint.params_of(METHOD_TURN_ENDED);
    assert_eq!(all.len(), 2);
    assert!(all
        .iter()
        .all(|p| p["leases"] == json!([{"tabId": 7, "origin": "agent"}])));
    assert!(host.state.leases.lock().unwrap().is_empty());
}

#[tokio::test]
async fn claim_tab_records_user_origin_without_grouping() {
    let endpoint = MockEndpoint::new()
        .script(
            METHOD_GET_TABS,
            vec![ok(
                json!({"tabs": [{"tabId": 7, "windowId": 1, "title": "t",
                "url": "https://example.com", "active": true}]}),
            )],
        )
        .script(
            METHOD_TURN_ENDED,
            vec![ok(json!({"closed": 0, "ungrouped": 0}))],
        );
    let host = BrowserToolHost::new(endpoint);
    let out = host
        .call(TOOL_CLAIM_TAB, r#"{"tabId": 7, "_run_id": "run-2"}"#)
        .await
        .unwrap();
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out, json!({"tabId": 7}));
    assert_eq!(host.endpoint.count(METHOD_ENSURE_TAB_GROUP), 0);

    host.turn_ended("run-2").await;
    assert_eq!(
        host.endpoint.params_of(METHOD_TURN_ENDED),
        vec![json!({"leases": [{"tabId": 7, "origin": "user"}]})]
    );
}

#[tokio::test]
async fn turn_ended_tolerates_bridge_error_and_still_cleans_up() {
    let endpoint = script_new_tab(MockEndpoint::new()).script(
        METHOD_TURN_ENDED,
        vec![Err(CoreError::Tool("extension gone".into()))],
    );
    let host = BrowserToolHost::new(endpoint);
    host.call(TOOL_NEW_TAB, r#"{"_run_id": "run-1"}"#)
        .await
        .unwrap();
    host.turn_ended("run-1").await; // must not panic or propagate
    assert!(host.state.leases.lock().unwrap().is_empty());
}

#[tokio::test]
async fn turn_ended_without_leases_is_a_noop() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    host.turn_ended("no-such-run").await; // no turnEnded scripted: a call would panic
    assert_eq!(host.endpoint.count(METHOD_TURN_ENDED), 0);
}

#[tokio::test]
async fn current_url_falls_back_to_get_tabs_and_caches() {
    let endpoint = MockEndpoint::new().script(
        METHOD_GET_TABS,
        vec![ok(
            json!({"tabs": [{"tabId": 7, "windowId": 1, "title": "t",
            "url": "https://example.com/page", "active": false}]}),
        )],
    );
    let host = BrowserToolHost::new(endpoint);
    assert_eq!(
        host.current_url(7).await.unwrap(),
        "https://example.com/page"
    );
    // Second call hits the cache — only one getTabs was scripted.
    assert_eq!(
        host.current_url(7).await.unwrap(),
        "https://example.com/page"
    );
    assert_eq!(host.endpoint.count(METHOD_GET_TABS), 1);
}

#[tokio::test]
async fn current_url_unknown_tab_errors() {
    let endpoint = MockEndpoint::new().script(METHOD_GET_TABS, vec![ok(json!({"tabs": []}))]);
    let host = BrowserToolHost::new(endpoint);
    let err = host.current_url(99).await.unwrap_err();
    assert!(err.to_string().contains("tab 99 not found"));
}

// ----------------------------------------------------------- validation

#[tokio::test]
async fn navigate_rejects_non_http_schemes() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    for url in [
        "chrome://newtab",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,hi",
    ] {
        let input = json!({"tabId": 7, "url": url}).to_string();
        let err = host.call(TOOL_NAVIGATE, &input).await.unwrap_err();
        assert!(err.to_string().contains("scheme"), "{url}: {err}");
    }
    assert!(host.endpoint.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn new_tab_rejects_bad_url_scheme() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    let err = host
        .call(TOOL_NEW_TAB, r#"{"url": "chrome://settings"}"#)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("scheme"));
    assert!(host.endpoint.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn click_and_type_reject_bad_ref_format() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    for bad in ["12", "x1", "", "e-3"] {
        let input = json!({"tabId": 7, "ref": bad}).to_string();
        let err = host.call(TOOL_CLICK, &input).await.unwrap_err();
        assert!(err.to_string().contains("ref"), "{bad}: {err}");
        let input = json!({"tabId": 7, "ref": bad, "text": "hi"}).to_string();
        let err = host.call(TOOL_TYPE, &input).await.unwrap_err();
        assert!(err.to_string().contains("ref"), "{bad}: {err}");
    }
    assert!(host.endpoint.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn scroll_requires_delta_y() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    let err = host.call(TOOL_SCROLL, r#"{"tabId": 7}"#).await.unwrap_err();
    assert!(err.to_string().contains("deltaY"));
    assert!(host.endpoint.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn mark_tab_rejects_bad_mark() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    let err = host
        .call(TOOL_MARK_TAB, r#"{"tabId": 7, "mark": "keep"}"#)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("mark"));
    assert!(host.endpoint.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn mark_tab_without_lease_errors() {
    let host = BrowserToolHost::new(MockEndpoint::new());
    let err = host
        .call(TOOL_MARK_TAB, r#"{"tabId": 7, "mark": "handoff"}"#)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no lease"));
}

#[tokio::test]
async fn claim_tab_refuses_browser_internal_url() {
    let endpoint = MockEndpoint::new().script(
        METHOD_GET_TABS,
        vec![ok(
            json!({"tabs": [{"tabId": 7, "windowId": 1, "title": "t",
            "url": "chrome://extensions/", "active": true}]}),
        )],
    );
    let host = BrowserToolHost::new(endpoint);
    let err = host
        .call(TOOL_CLAIM_TAB, r#"{"tabId": 7}"#)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("browser-internal"));
    assert!(host.state.leases.lock().unwrap().is_empty());
}
