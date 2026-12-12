//! Host-owned dynamic HTTP/WS route registration & management (`wasm32-clean`).
//!
//! Every plugin route is strictly isolated under `/api/v1/p/{plugin_id}{relative_path}`.
//! No plugin may register outside its own namespace or shadow host system routes.
//! All routes automatically unregister when the owning plugin's [`EffectStack`] disposes.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use futures::future::BoxFuture;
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

impl PluginHttpRequest {
    pub fn json_body<T: serde::de::DeserializeOwned>(&self) -> Result<T, String> {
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

/// Normalized HTTP response returned by a plugin route handler to the Host transport layer.
#[derive(Debug, Clone)]
pub struct PluginHttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl PluginHttpResponse {
    pub fn json(status: u16, value: &impl Serialize) -> Self {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), "application/json".to_string());
        let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
        Self {
            status,
            headers,
            body,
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
            body,
        }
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

struct RouteEntry {
    info: RegisteredRouteInfo,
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
    entries: Arc<RwLock<Vec<RouteEntry>>>,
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
        effects.push_sync(move || {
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
        for entry in guard.iter() {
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
}
