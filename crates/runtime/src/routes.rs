//! Host-owned dynamic HTTP/WS route registration & management (`wasm32-clean`).
//!
//! Every plugin route is strictly isolated under `/api/v1/p/{plugin_id}{relative_path}`.
//! No plugin may register outside its own namespace or shadow host system routes.
//! All routes automatically unregister when the owning plugin's [`EffectStack`] disposes.

use crate::registry::Registry;
use std::collections::BTreeMap;
use std::sync::Arc;

use agistack_plugin_abi as abi;
use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::{RuntimeError, RuntimeResult};
use crate::effect::EffectStack;
use crate::manifest::{PluginRouteSpec, RouteAuthMode};
use crate::security::PrincipalContext;

/// Normalized HTTP request passed by the Host transport layer into a plugin route handler.
#[derive(Debug, Clone)]
pub struct PluginHttpRequest {
    pub method: String,
    pub plugin_id: String,
    pub relative_path: String,
    pub full_path: String,
    pub path_params: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    pub principal: PrincipalContext,
    pub trace_id: String,
}

impl From<&PrincipalContext> for abi::CallContext {
    fn from(principal: &PrincipalContext) -> Self {
        Self {
            tenant_id: principal.tenant_id.clone(),
            user_id: principal.user_id.clone(),
            role: principal.role.clone(),
        }
    }
}

fn guest_header_allowed(name: &str) -> bool {
    !matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization"
            | "proxy-authorization"
            | "x-agistack-ipc-secret"
            | "x-api-key"
            | "cookie"
            | "set-cookie"
    )
}

impl From<&PluginHttpRequest> for abi::PluginHttpRequest {
    fn from(request: &PluginHttpRequest) -> Self {
        Self {
            method: request.method.clone(),
            plugin_id: request.plugin_id.clone(),
            relative_path: request.relative_path.clone(),
            full_path: request.full_path.clone(),
            path_params: request.path_params.clone(),
            query: request
                .query
                .iter()
                .filter(|(key, _)| {
                    !matches!(
                        key.to_ascii_lowercase().as_str(),
                        "ticket" | "token" | "api_key" | "access_token"
                    )
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            headers: request
                .headers
                .iter()
                .filter(|(key, _)| guest_header_allowed(key))
                .map(|(key, value)| (key.to_ascii_lowercase(), value.clone()))
                .collect(),
            body: request.body.clone(),
            principal: (&request.principal).into(),
            trace_id: request.trace_id.clone(),
        }
    }
}

impl PluginHttpRequest {
    pub fn json_body<T: serde::de::DeserializeOwned>(&self) -> Result<T, String> {
        serde_json::from_slice(&self.body).map_err(|e| format!("invalid JSON request body: {e}"))
    }

    pub fn json_body_or_default<T: serde::de::DeserializeOwned + Default>(
        &self,
    ) -> Result<T, String> {
        if self.body.is_empty() {
            return Ok(T::default());
        }
        serde_json::from_slice(&self.body).map_err(|e| format!("invalid JSON request body: {e}"))
    }

    pub fn json_value(&self) -> Result<Value, String> {
        if self.body.is_empty() {
            return Ok(json!({}));
        }
        serde_json::from_slice(&self.body).map_err(|e| format!("invalid JSON request body: {e}"))
    }

    pub fn param(&self, key: &str) -> Option<&str> {
        self.path_params.get(key).map(String::as_str)
    }

    pub fn query_param(&self, key: &str) -> Option<&str> {
        self.query.get(key).map(String::as_str)
    }
}

/// Boxed byte-chunk stream returned by streaming plugin HTTP/SSE route handlers (`wasm32-clean`).
pub type PluginBodyStream = BoxStream<'static, Result<Vec<u8>, String>>;

/// Response body returned by a plugin route handler (buffered bytes or live stream).
pub enum PluginHttpBody {
    Bytes(Vec<u8>),
    Stream(PluginBodyStream),
}

impl std::fmt::Debug for PluginHttpBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bytes(bytes) => f
                .debug_struct("PluginHttpBody::Bytes")
                .field("len", &bytes.len())
                .finish(),
            Self::Stream(_) => f.write_str("PluginHttpBody::Stream(..)"),
        }
    }
}

impl From<Vec<u8>> for PluginHttpBody {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(bytes)
    }
}

impl PluginHttpBody {
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(bytes) => Some(bytes.as_slice()),
            Self::Stream(_) => None,
        }
    }

    pub fn is_stream(&self) -> bool {
        matches!(self, Self::Stream(_))
    }

    pub async fn into_bytes(self) -> Result<Vec<u8>, String> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            Self::Stream(mut stream) => {
                let mut out = Vec::new();
                while let Some(chunk) = stream.next().await {
                    out.extend_from_slice(&chunk?);
                }
                Ok(out)
            }
        }
    }
}

/// Format a single Server-Sent Events (SSE) frame with header-injection sanitization.
pub fn format_sse_frame(event: Option<&str>, id: Option<&str>, data: &str) -> Vec<u8> {
    let mut out = String::new();
    if let Some(id_val) = id {
        let clean: String = id_val
            .chars()
            .filter(|c| *c != '\r' && *c != '\n')
            .collect();
        if !clean.is_empty() {
            out.push_str("id: ");
            out.push_str(&clean);
            out.push('\n');
        }
    }
    if let Some(ev_val) = event {
        let clean: String = ev_val
            .chars()
            .filter(|c| *c != '\r' && *c != '\n')
            .collect();
        if !clean.is_empty() {
            out.push_str("event: ");
            out.push_str(&clean);
            out.push('\n');
        }
    }
    if data.is_empty() {
        out.push_str("data: \n");
    } else {
        let normalized = data.replace("\r\n", "\n").replace('\r', "\n");
        for line in normalized.split('\n') {
            out.push_str("data: ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push('\n');
    out.into_bytes()
}

/// Normalized HTTP response returned by a plugin route handler to the Host transport layer.
#[derive(Debug)]
pub struct PluginHttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: PluginHttpBody,
}

impl TryFrom<PluginHttpResponse> for abi::PluginHttpResponse {
    type Error = abi::PluginError;
    fn try_from(response: PluginHttpResponse) -> Result<Self, Self::Error> {
        let PluginHttpBody::Bytes(body) = response.body else {
            return Err(abi::PluginError::new(
                "streaming_body",
                "live streams require the host transport",
            ));
        };
        Ok(Self {
            status: response.status,
            headers: response.headers,
            body,
        })
    }
}

impl From<abi::PluginHttpResponse> for PluginHttpResponse {
    fn from(response: abi::PluginHttpResponse) -> Self {
        Self {
            status: response.status,
            headers: response
                .headers
                .into_iter()
                .filter(|(name, _)| {
                    guest_header_allowed(name)
                        && !matches!(
                            name.to_ascii_lowercase().as_str(),
                            "connection" | "content-length" | "transfer-encoding"
                        )
                })
                .collect(),
            body: PluginHttpBody::Bytes(response.body),
        }
    }
}

impl PluginHttpResponse {
    pub fn json(status: u16, value: &impl Serialize) -> Self {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), "application/json".to_string());
        let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
        Self {
            status,
            headers,
            body: PluginHttpBody::Bytes(body),
        }
    }

    pub fn ok_json(value: &impl Serialize) -> Self {
        Self::json(200, value)
    }

    pub fn error(status: u16, message: impl Into<String>) -> Self {
        Self::json(status, &json!({ "error": message.into() }))
    }

    pub fn bytes(status: u16, content_type: impl Into<String>, body: Vec<u8>) -> Self {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), content_type.into());
        Self {
            status,
            headers,
            body: PluginHttpBody::Bytes(body),
        }
    }

    pub fn stream(status: u16, content_type: impl Into<String>, stream: PluginBodyStream) -> Self {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), content_type.into());
        Self {
            status,
            headers,
            body: PluginHttpBody::Stream(stream),
        }
    }

    pub fn sse(stream: PluginBodyStream) -> Self {
        Self::stream(200, "text/event-stream; charset=utf-8", stream)
            .with_header("cache-control", "no-cache")
            .with_header("x-accel-buffering", "no")
    }

    pub fn body_bytes(&self) -> &[u8] {
        self.body.as_bytes().unwrap_or(&[])
    }

    pub async fn into_body_bytes(self) -> Result<Vec<u8>, String> {
        self.body.into_bytes().await
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }
}

pub type PluginRouteHandler =
    Arc<dyn Fn(PluginHttpRequest) -> BoxFuture<'static, PluginHttpResponse> + Send + Sync>;

/// Serializable inspection metadata for a live dynamically registered plugin route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredRouteInfo {
    #[serde(default)]
    pub response_mode: crate::RouteResponseMode,
    pub plugin_id: String,
    pub method: String,
    pub relative_path: String,
    pub full_path: String,
    pub auth: RouteAuthMode,
    pub permission: Option<String>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Segment {
    Static(String),
    Param(String),
    Wildcard(String),
}

#[derive(Clone)]
pub(crate) struct RouteEntry {
    pub(crate) info: RegisteredRouteInfo,
    segments: Vec<Segment>,
    handler: PluginRouteHandler,
}

pub struct MatchedRoute {
    pub info: RegisteredRouteInfo,
    pub path_params: BTreeMap<String, String>,
    pub handler: PluginRouteHandler,
}

/// Dynamic plugin route registry strictly scoped to `/api/v1/p/{plugin_id}/*`.
#[derive(Clone, Default)]
pub struct HostRouteRegistry {
    pub(crate) entries: Arc<Registry<Vec<RouteEntry>>>,
}

impl std::fmt::Debug for HostRouteRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.entries.read().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("HostRouteRegistry")
            .field("routes", &count)
            .finish()
    }
}

impl HostRouteRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Dynamically register a plugin route under `/api/v1/p/{plugin_id}{relative_path}`.
    /// Automatically unregisters when `effects.dispose()` runs.
    pub fn register(
        &self,
        plugin_id: &str,
        spec: &PluginRouteSpec,
        handler: PluginRouteHandler,
        effects: &EffectStack,
    ) -> RuntimeResult<RegisteredRouteInfo> {
        let method = spec.method.trim().to_ascii_uppercase();
        if !matches!(
            method.as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "WS"
        ) {
            return Err(RuntimeError::Other(format!(
                "unsupported route method '{method}'"
            )));
        }
        let rel = normalize_relative_path(&spec.path)?;
        let full_path = if rel == "/" {
            format!("/api/v1/p/{plugin_id}")
        } else {
            format!("/api/v1/p/{plugin_id}{rel}")
        };
        let segments = parse_template(&rel)?;

        let info = RegisteredRouteInfo {
            response_mode: spec.response_mode,
            plugin_id: plugin_id.to_string(),
            method: method.clone(),
            relative_path: rel.clone(),
            full_path: full_path.clone(),
            auth: spec.auth,
            permission: spec.permission.clone(),
            description: spec.description.clone(),
        };

        {
            let mut guard = self
                .entries
                .write()
                .map_err(|_| RuntimeError::Other("route registry lock poisoned".into()))?;
            if guard.iter().any(|e| {
                e.info.plugin_id == plugin_id
                    && e.info.method == method
                    && e.info.relative_path == rel
            }) {
                return Err(RuntimeError::Other(format!(
                    "duplicate route '{method} {full_path}'"
                )));
            }
            guard.push(RouteEntry {
                info: info.clone(),
                segments,
                handler,
            });
            guard.sort_by_key(|e| route_specificity_key(&e.segments));
        }

        let entries = Arc::clone(&self.entries);
        let pid = plugin_id.to_string();
        effects.push_registration(move || {
            if let Ok(mut guard) = entries.write() {
                guard.retain(|e| {
                    !(e.info.plugin_id == pid
                        && e.info.method == method
                        && e.info.relative_path == rel)
                });
            }
        });

        Ok(info)
    }

    /// Match an incoming HTTP request targeting `/api/v1/p/{plugin_id}{relative_path}`.
    pub fn match_route(
        &self,
        plugin_id: &str,
        method: &str,
        relative_path: &str,
    ) -> Option<MatchedRoute> {
        let method_upper = method.to_ascii_uppercase();
        let req_parts = split_request_path(relative_path);
        let guard = self.entries.read().ok()?;
        let previous = crate::event_bus::execution::routes(&self.entries, plugin_id);
        let entries = previous.as_deref().unwrap_or(&guard);
        for entry in entries {
            if entry.info.plugin_id != plugin_id || entry.info.method != method_upper {
                continue;
            }
            if let Some(params) = match_segments(&entry.segments, &req_parts) {
                return Some(MatchedRoute {
                    info: entry.info.clone(),
                    path_params: params,
                    handler: Arc::clone(&entry.handler),
                });
            }
        }
        None
    }

    pub fn list(&self) -> Vec<RegisteredRouteInfo> {
        self.entries
            .read()
            .map(|g| g.iter().map(|e| e.info.clone()).collect())
            .unwrap_or_default()
    }

    pub fn list_for_plugin(&self, plugin_id: &str) -> Vec<RegisteredRouteInfo> {
        self.entries
            .read()
            .map(|g| {
                g.iter()
                    .filter(|e| e.info.plugin_id == plugin_id)
                    .map(|e| e.info.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

pub(crate) fn normalize_relative_path(raw: &str) -> RuntimeResult<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') || trimmed.contains("..") {
        return Err(RuntimeError::Other(format!(
            "plugin route path '{raw}' must start with '/' and not contain '..'"
        )));
    }
    if trimmed.len() > 1 && trimmed.ends_with('/') {
        Ok(trimmed.trim_end_matches('/').to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

pub(crate) fn parse_template(path: &str) -> RuntimeResult<Vec<Segment>> {
    let mut out = Vec::new();
    for part in path.split('/').filter(|s| !s.is_empty()) {
        if let Some(inner) = part.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            if let Some(wild) = inner.strip_prefix('*') {
                out.push(Segment::Wildcard(wild.to_string()));
            } else {
                out.push(Segment::Param(inner.to_string()));
            }
        } else {
            out.push(Segment::Static(part.to_string()));
        }
    }
    Ok(out)
}

pub(crate) fn split_request_path(path: &str) -> Vec<&str> {
    path.split('/').filter(|s| !s.is_empty()).collect()
}

pub(crate) fn route_specificity_key(segments: &[Segment]) -> (u8, usize) {
    let mut wildcard_rank = 0u8;
    let mut param_count = 0usize;
    for seg in segments {
        match seg {
            Segment::Static(_) => {}
            Segment::Param(_) => param_count += 1,
            Segment::Wildcard(_) => wildcard_rank = 2,
        }
    }
    if wildcard_rank == 0 && param_count > 0 {
        wildcard_rank = 1;
    }
    (wildcard_rank, param_count)
}

pub(crate) fn match_segments(
    template: &[Segment],
    req: &[&str],
) -> Option<BTreeMap<String, String>> {
    let mut params = BTreeMap::new();
    let mut i = 0;
    while i < template.len() {
        match &template[i] {
            Segment::Wildcard(name) => {
                let rest = if i <= req.len() {
                    req[i..].join("/")
                } else {
                    String::new()
                };
                params.insert(name.clone(), rest);
                return Some(params);
            }
            Segment::Static(lit) => {
                let actual = *req.get(i)?;
                if actual != lit {
                    return None;
                }
            }
            Segment::Param(name) => {
                let actual = *req.get(i)?;
                params.insert(name.clone(), actual.to_string());
            }
        }
        i += 1;
    }
    if req.len() == template.len() {
        Some(params)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_beats_param_and_disposes_cleanly() {
        let reg = HostRouteRegistry::new();
        let fx = EffectStack::new();
        let noop: PluginRouteHandler =
            Arc::new(|_| Box::pin(async { PluginHttpResponse::ok_json(&json!({"ok": true})) }));

        reg.register(
            "demo",
            &PluginRouteSpec {
                response_mode: Default::default(),
                method: "GET".into(),
                path: "/sessions/{id}".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: String::new(),
                request_schema: None,
                response_schema: None,
            },
            Arc::clone(&noop),
            &fx,
        )
        .unwrap();

        reg.register(
            "demo",
            &PluginRouteSpec {
                response_mode: Default::default(),
                method: "GET".into(),
                path: "/sessions/search".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: String::new(),
                request_schema: None,
                response_schema: None,
            },
            noop,
            &fx,
        )
        .unwrap();

        let static_hit = reg.match_route("demo", "GET", "/sessions/search").unwrap();
        assert_eq!(static_hit.info.relative_path, "/sessions/search");

        let param_hit = reg.match_route("demo", "GET", "/sessions/abc-123").unwrap();
        assert_eq!(
            param_hit.path_params.get("id").map(String::as_str),
            Some("abc-123")
        );

        futures::executor::block_on(fx.dispose());
        assert!(reg.match_route("demo", "GET", "/sessions/search").is_none());
    }

    #[derive(Debug, Default, PartialEq, Deserialize)]
    struct SampleOptionalBody {
        #[serde(default)]
        name: Option<String>,
    }

    #[test]
    fn json_body_or_default_handles_empty_valid_and_invalid_json() {
        let mk = |body: &[u8]| PluginHttpRequest {
            method: "POST".into(),
            plugin_id: "demo".into(),
            relative_path: "/run".into(),
            full_path: "/api/v1/p/demo/run".into(),
            path_params: BTreeMap::new(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: body.to_vec(),
            principal: PrincipalContext::system(),
            trace_id: "t-1".into(),
        };
        assert_eq!(
            mk(b"")
                .json_body_or_default::<SampleOptionalBody>()
                .unwrap(),
            SampleOptionalBody { name: None }
        );
        assert_eq!(
            mk(br#"{"name":"ok"}"#)
                .json_body_or_default::<SampleOptionalBody>()
                .unwrap(),
            SampleOptionalBody {
                name: Some("ok".into())
            }
        );
        assert!(mk(b"{not-json")
            .json_body_or_default::<SampleOptionalBody>()
            .is_err());
    }

    #[test]
    fn plugin_http_body_stream_and_format_sse_frame() {
        let frame = format_sse_frame(Some("msg\r\ninjected"), Some("42\n99"), "line1\nline2");
        let text = String::from_utf8(frame).unwrap();
        assert_eq!(
            text,
            "id: 4299\nevent: msginjected\ndata: line1\ndata: line2\n\n"
        );

        let chunks: PluginBodyStream = Box::pin(futures::stream::iter(vec![
            Ok(b"hello ".to_vec()),
            Ok(b"stream".to_vec()),
        ]));
        let resp = PluginHttpResponse::sse(chunks);
        assert_eq!(resp.status, 200);
        assert!(resp.body.is_stream());
        assert_eq!(resp.body_bytes(), b"");
        assert_eq!(
            resp.headers.get("content-type").map(String::as_str),
            Some("text/event-stream; charset=utf-8")
        );
        assert_eq!(
            resp.headers.get("x-accel-buffering").map(String::as_str),
            Some("no")
        );
        let collected = futures::executor::block_on(resp.into_body_bytes()).unwrap();
        assert_eq!(collected, b"hello stream");
    }

    #[test]
    fn format_sse_frame_normalizes_bare_cr_to_prevent_frame_injection() {
        let injected = format_sse_frame(None, None, "ok\r\revent: evil\rdata: pwned");
        let injected_text = String::from_utf8(injected).unwrap();
        assert!(
            !injected_text.contains('\r'),
            "SSE frame must never contain raw CR bytes: {injected_text:?}"
        );
        assert_eq!(
            injected_text,
            "data: ok\ndata: \ndata: event: evil\ndata: data: pwned\n\n"
        );
        assert!(
            !injected_text.contains("\nevent: evil"),
            "bare CR must not inject a top-level event field"
        );

        let mixed = format_sse_frame(None, None, "a\rb\r\nc");
        let mixed_text = String::from_utf8(mixed).unwrap();
        assert!(!mixed_text.contains('\r'));
        assert_eq!(mixed_text, "data: a\ndata: b\ndata: c\n\n");
    }
}
