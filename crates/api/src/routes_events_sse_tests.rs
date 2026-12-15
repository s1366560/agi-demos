use std::sync::Arc;

use agistack_plugins::PluginManager;
use agistack_runtime::HostKernel;
use agistack_vault_auth::TenantUserStore;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use super::{parse_query_topic_patterns, parse_topic_patterns};
use crate::routes::build_router;
use crate::state::ApiState;
use crate::tests::NoopWasmJsExecutor;

#[test]
fn parse_topic_patterns_rejects_crlf_whitespace_empty_segments_and_duplicate_dos() {
    // Valid defaults & deduplication
    assert_eq!(parse_topic_patterns(None).unwrap(), vec!["*"]);
    assert_eq!(parse_topic_patterns(Some("")).unwrap(), vec!["*"]);
    assert_eq!(
        parse_topic_patterns(Some("probe.*,probe.a,probe.*")).unwrap(),
        vec!["probe.*", "probe.a"]
    );

    // Exactly 64 raw segments (even with duplicates) is allowed; 65 or 100 is rejected BEFORE dedup.
    let dup_64 = vec!["probe.dup"; 64].join(",");
    assert_eq!(
        parse_topic_patterns(Some(&dup_64)).unwrap(),
        vec!["probe.dup"]
    );
    let dup_65 = vec!["probe.dup"; 65].join(",");
    assert!(parse_topic_patterns(Some(&dup_65)).is_err());
    let dup_100 = vec!["probe.dup"; 100].join(",");
    assert!(parse_topic_patterns(Some(&dup_100)).is_err());

    // Pattern length boundary: 128 allowed, 129 rejected.
    let len_128 = "a".repeat(128);
    assert_eq!(parse_topic_patterns(Some(&len_128)).unwrap(), vec![len_128]);
    let len_129 = "a".repeat(129);
    assert!(parse_topic_patterns(Some(&len_129)).is_err());

    // CRLF, tab, space, NUL in leading, trailing, pure, or mid-segment positions MUST fail.
    for bad in [
        "probe.a\r\n",
        "\r\nprobe.a",
        "\r\n",
        "probe.a,\r\n,probe.b",
        "probe.a\t",
        "\tprobe.a",
        "probe.a ",
        " probe.a",
        "probe.a\0",
        "probe.a\rprobe.b",
    ] {
        assert!(
            parse_topic_patterns(Some(bad)).is_err(),
            "expected control/whitespace rejection for {bad:?}"
        );
    }

    // Empty segments in non-empty comma lists MUST fail (never widen to "*").
    for bad in [",,,,,", ",", "a,,b", ",a", "a,"] {
        assert!(
            parse_topic_patterns(Some(bad)).is_err(),
            "expected empty-segment rejection for {bad:?}"
        );
    }

    // Both `topics` and `topic` params MUST be validated even when one is empty.
    assert!(parse_query_topic_patterns(Some(""), Some("bad\r\n")).is_err());
    assert!(parse_query_topic_patterns(Some("good.a"), Some("bad\r\n")).is_err());
    assert!(parse_query_topic_patterns(Some("good.a"), Some(",,,,,")).is_err());
    assert!(parse_query_topic_patterns(Some("bad\t"), Some("good.a")).is_err());
    assert_eq!(
        parse_query_topic_patterns(Some(""), Some("alpha.*")).unwrap(),
        vec!["alpha.*"]
    );
}

#[tokio::test]
async fn sse_http_route_returns_400_for_crlf_empty_commas_and_duplicate_segment_dos() {
    let dir = std::env::temp_dir().join(format!("agistack-sse-val-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("desktop");
    let pm = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(NoopWasmJsExecutor),
    );
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let state = ApiState::new("desktop", kernel, pm, identity).with_require_auth(false);
    let app = build_router(state, None);

    let dup_100 = vec!["probe.dup"; 100].join(",");
    let bad_uris = [
        "/api/v1/events/stream?topics=probe.a%0d%0a".to_string(),
        "/api/v1/events/stream?topics=%0d%0aprobe.a".to_string(),
        "/api/v1/events/stream?topics=%0d%0a".to_string(),
        "/api/v1/events/stream?topics=probe.a,%0d%0a,probe.b".to_string(),
        "/api/v1/events/stream?topics=probe.a%09".to_string(),
        "/api/v1/events/stream?topics=,,,,,".to_string(),
        "/api/v1/events/stream?topics=a,,b".to_string(),
        format!("/api/v1/events/stream?topics={dup_100}"),
        "/api/v1/events/stream?topics=&topic=bad%0d%0a".to_string(),
    ];

    for uri in bad_uris {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "expected 400 Bad Request for {uri}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
