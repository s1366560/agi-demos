//! Transport-agnostic, wasm32-clean WebSocket route registration & session frames.
//!
//! Plugins never depend on Axum or Tokio WebSocket types. Instead they register
//! `WS` handlers through [`crate::ScopedHostApi::ws_register`], which validates
//! manifest route declarations and capability grants, binds automatic teardown
//! to [`EffectStack`], and exposes bounded [`WsFrame`] streams/sinks.

use crate::registry::Registry;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use futures::channel::mpsc::{self, Receiver, Sender};
use futures::future::BoxFuture;
use futures::{SinkExt, StreamExt};

use crate::context::{RuntimeError, RuntimeResult};
use crate::effect::EffectStack;
use crate::manifest::{PluginRouteSpec, RouteAuthMode};
use crate::routes::{
    match_segments, normalize_relative_path, parse_template, route_specificity_key,
    split_request_path, RegisteredRouteInfo, Segment,
};
use crate::security::PrincipalContext;

/// Default bounded capacity per direction for plugin WebSocket channels.
pub const DEFAULT_WS_CHANNEL_CAPACITY: usize = 256;

/// Transport-agnostic WebSocket frame exchanged between the Host shell and a plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsFrame {
    Text(String),
    Binary(Vec<u8>),
    Close,
}

/// Incoming transport-agnostic WebSocket frame stream.
#[async_trait]
pub trait WsStream: Send {
    async fn next_frame(&mut self) -> Option<WsFrame>;
}

/// Outgoing transport-agnostic WebSocket frame sink.
#[async_trait]
pub trait WsSink: Send {
    async fn send_frame(&mut self, frame: WsFrame) -> RuntimeResult<()>;
    async fn close(&mut self) -> RuntimeResult<()>;
}

/// Bounded `futures::channel::mpsc` implementation of [`WsStream`].
pub struct ChannelWsStream {
    rx: Receiver<WsFrame>,
}

impl ChannelWsStream {
    pub fn new(rx: Receiver<WsFrame>) -> Self {
        Self { rx }
    }
}

#[async_trait]
impl WsStream for ChannelWsStream {
    async fn next_frame(&mut self) -> Option<WsFrame> {
        self.rx.next().await
    }
}

/// Bounded `futures::channel::mpsc` implementation of [`WsSink`].
pub struct ChannelWsSink {
    tx: Sender<WsFrame>,
}

impl ChannelWsSink {
    pub fn new(tx: Sender<WsFrame>) -> Self {
        Self { tx }
    }
}

#[async_trait]
impl WsSink for ChannelWsSink {
    async fn send_frame(&mut self, frame: WsFrame) -> RuntimeResult<()> {
        self.tx
            .send(frame)
            .await
            .map_err(|_| RuntimeError::Other("plugin websocket sink closed".into()))
    }

    async fn close(&mut self) -> RuntimeResult<()> {
        let _ = self.tx.send(WsFrame::Close).await;
        let _ = self.tx.close().await;
        Ok(())
    }
}

/// Create a bidirectional bounded WebSocket channel pair `(transport_side, plugin_side)`.
pub fn ws_channel_pair(
    capacity: usize,
) -> (
    (ChannelWsSink, ChannelWsStream),
    (ChannelWsSink, ChannelWsStream),
) {
    let cap = capacity.max(1);
    let (to_plugin_tx, to_plugin_rx) = mpsc::channel(cap);
    let (from_plugin_tx, from_plugin_rx) = mpsc::channel(cap);
    (
        (
            ChannelWsSink::new(to_plugin_tx),
            ChannelWsStream::new(from_plugin_rx),
        ),
        (
            ChannelWsSink::new(from_plugin_tx),
            ChannelWsStream::new(to_plugin_rx),
        ),
    )
}

/// Active authenticated WebSocket session handed to a plugin handler.
pub struct PluginWsSession {
    pub plugin_id: String,
    pub relative_path: String,
    pub path_params: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
    pub principal: PrincipalContext,
    pub stream: Box<dyn WsStream>,
    pub sink: Box<dyn WsSink>,
}

impl PluginWsSession {
    pub fn param(&self, key: &str) -> Option<&str> {
        self.path_params.get(key).map(String::as_str)
    }

    pub fn query_param(&self, key: &str) -> Option<&str> {
        self.query.get(key).map(String::as_str)
    }
}

/// Async handler invoked when an authenticated WebSocket connects to a plugin route.
pub type ScopedWsHandler = Arc<dyn Fn(PluginWsSession) -> BoxFuture<'static, ()> + Send + Sync>;

/// Result of matching a WebSocket upgrade request against [`ScopedWsPort`].
pub struct MatchedWsRoute {
    pub info: RegisteredRouteInfo,
    pub path_params: BTreeMap<String, String>,
    pub handler: ScopedWsHandler,
}

/// Host-owned port managing plugin WebSocket routes strictly under `/api/v1/p/{plugin_id}/ws/*`.
pub trait ScopedWsPort: Send + Sync {
    fn register_ws(
        &self,
        plugin_id: &str,
        spec: &PluginRouteSpec,
        handler: ScopedWsHandler,
        effects: &EffectStack,
    ) -> RuntimeResult<RegisteredRouteInfo>;

    fn match_ws(&self, plugin_id: &str, relative_path: &str) -> Option<MatchedWsRoute>;

    fn list_ws(&self) -> Vec<RegisteredRouteInfo>;

    fn list_ws_for_plugin(&self, plugin_id: &str) -> Vec<RegisteredRouteInfo>;
}

#[derive(Clone)]
pub(crate) struct WsRouteEntry {
    pub(crate) registration_id: u64,
    pub(crate) info: RegisteredRouteInfo,
    segments: Vec<Segment>,
    handler: ScopedWsHandler,
}

/// Default in-memory wasm32-clean [`ScopedWsPort`] bound to plugin [`EffectStack`] lifecycles.
#[derive(Clone, Default)]
pub struct HostWsRouteRegistry {
    pub(crate) entries: Arc<Registry<Vec<WsRouteEntry>>>,
    next_id: Arc<AtomicU64>,
}

impl std::fmt::Debug for HostWsRouteRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.entries.read().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("HostWsRouteRegistry")
            .field("ws_routes", &count)
            .finish()
    }
}

impl HostWsRouteRegistry {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ScopedWsPort for HostWsRouteRegistry {
    fn register_ws(
        &self,
        plugin_id: &str,
        spec: &PluginRouteSpec,
        handler: ScopedWsHandler,
        effects: &EffectStack,
    ) -> RuntimeResult<RegisteredRouteInfo> {
        if !spec.method.trim().eq_ignore_ascii_case("WS") {
            return Err(RuntimeError::Other(format!(
                "expected WS route method, got '{}'",
                spec.method
            )));
        }
        let rel = normalize_relative_path(&spec.path)?;
        let full_path = if rel == "/" {
            format!("/api/v1/p/{plugin_id}/ws")
        } else {
            format!("/api/v1/p/{plugin_id}/ws{rel}")
        };
        let segments = parse_template(&rel)?;

        let info = RegisteredRouteInfo {
            response_mode: crate::RouteResponseMode::DuplexWs,
            plugin_id: plugin_id.to_string(),
            method: "WS".to_string(),
            relative_path: rel.clone(),
            full_path: full_path.clone(),
            auth: spec.auth,
            permission: spec.permission.clone(),
            description: spec.description.clone(),
        };

        let registration_id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let entry = WsRouteEntry {
            registration_id,
            info: info.clone(),
            segments,
            handler,
        };
        self.entries.try_edit(
            || RuntimeError::Other("ws route registry lock poisoned".into()),
            |guard| {
                if guard
                    .iter()
                    .any(|e| e.info.plugin_id == plugin_id && e.info.relative_path == rel)
                {
                    return Err(RuntimeError::Other(format!(
                        "duplicate WS route 'WS {full_path}'"
                    )));
                }
                Ok(())
            },
            |guard| {
                guard.push(entry.clone());
                guard.sort_by_key(|e| route_specificity_key(&e.segments));
            },
        )?;

        let entries = Arc::clone(&self.entries);
        effects.push_registration(move || {
            entries.edit(|guard| {
                guard.retain(|e| e.registration_id != registration_id);
            });
        });

        Ok(info)
    }

    fn match_ws(&self, plugin_id: &str, relative_path: &str) -> Option<MatchedWsRoute> {
        let req_parts = split_request_path(relative_path);
        let guard = self.entries.read().ok()?;
        let previous = crate::event_bus::execution::ws_routes(&self.entries, plugin_id);
        let entries = previous.as_deref().unwrap_or(&guard);
        for entry in entries {
            if entry.info.plugin_id != plugin_id {
                continue;
            }
            if let Some(params) = match_segments(&entry.segments, &req_parts) {
                return Some(MatchedWsRoute {
                    info: entry.info.clone(),
                    path_params: params,
                    handler: Arc::clone(&entry.handler),
                });
            }
        }
        None
    }

    fn list_ws(&self) -> Vec<RegisteredRouteInfo> {
        self.entries
            .read()
            .map(|g| g.iter().map(|e| e.info.clone()).collect())
            .unwrap_or_default()
    }

    fn list_ws_for_plugin(&self, plugin_id: &str) -> Vec<RegisteredRouteInfo> {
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

/// Helper verifying that runtime WS auth registration does not weaken the
/// manifest's declared `RouteAuthMode`.
pub(crate) fn auth_mode_is_at_least_as_strict(
    declared: RouteAuthMode,
    requested: RouteAuthMode,
) -> bool {
    let rank = |mode: RouteAuthMode| match mode {
        RouteAuthMode::Public => 0u8,
        RouteAuthMode::Optional => 1u8,
        RouteAuthMode::Required => 2u8,
    };
    rank(requested) >= rank(declared)
}
