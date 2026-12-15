//! Augment bounded JSON problems without buffering streams or changing legacy errors.
use agistack_contracts::recovery::{EffectStatus, FailureDomain, FailureInfo, RecoveryAction};
use axum::body::{Body, HttpBody};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE, RETRY_AFTER};
use axum::response::Response;

pub(crate) async fn annotate(response: Response, diagnostic_id: &str) -> Response {
    let status = response.status().as_u16();
    let json = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    if !(400..600).contains(&status)
        || !json
        || !matches!(response.body().size_hint().exact(), Some(1..=65536))
    {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 65536).await else {
        parts.headers.remove(CONTENT_LENGTH);
        return Response::from_parts(parts, Body::empty());
    };
    let Ok(serde_json::Value::Object(mut fields)) = serde_json::from_slice(&bytes) else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    if !fields.contains_key("error") || fields.contains_key("failure") {
        return Response::from_parts(parts, Body::from(bytes));
    }
    use FailureDomain::*;
    let (domain, code) = match status {
        401 => (Authentication, "AUTH_REQUIRED"),
        403 => (Permission, "ACCESS_DENIED"),
        409 => (Configuration, "CONFLICT"),
        429 => (Transport, "RATE_LIMITED"),
        502..=504 => (Transport, "UNAVAILABLE"),
        500..=599 => (Plugin, "INTERNAL_ERROR"),
        _ => (Client, "REQUEST_REJECTED"),
    };
    let mut failure = FailureInfo::new(domain, code);
    failure.diagnostic_id = diagnostic_id.to_owned();
    if matches!(status, 401 | 403) {
        failure.effect = EffectStatus::None;
    }
    if status == 409 {
        failure.actions = vec![RecoveryAction::Reconcile, RecoveryAction::CopyDiagnostic];
    }
    failure.retry_after_ms = parts
        .headers
        .get(RETRY_AFTER)
        .and_then(|x| x.to_str().ok()?.parse::<u32>().ok())
        .map(|s| u64::from(s) * 1000);
    fields.insert("failure".into(), serde_json::json!(failure));
    parts.headers.remove(CONTENT_LENGTH);
    Response::from_parts(
        parts,
        Body::from(serde_json::Value::Object(fields).to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::StatusCode, response::IntoResponse, Json};
    #[tokio::test]
    async fn preserves_legacy_error_without_copying_it_into_diagnostic() {
        let resp = (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":"original"})),
        )
            .into_response();
        let result = annotate(resp, "diag").await;
        assert_eq!(result.status(), 409);
        let bytes = axum::body::to_bytes(result.into_body(), 4096)
            .await
            .unwrap();
        let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(data["error"], "original");
        assert_eq!(data["failure"]["code"], "CONFLICT");
        assert!(!data["failure"].to_string().contains("original"));
    }
}
