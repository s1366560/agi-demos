//! A response and a cancellation race for exactly one local registration.
//! No tombstone or notification can cross to a replacement transport.
use crate::McpError;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

type Reply = oneshot::Sender<Result<Value, McpError>>;
#[derive(Default, Clone)]
pub(crate) struct Pending(Arc<Mutex<HashMap<i64, Reply>>>);

struct InFlight<'a> {
    id: i64,
    requests: &'a Pending,
    writer: &'a mpsc::Sender<String>,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if self.requests.remove(self.id).is_some() {
            // Best effort. A saturated or closed connection must not block
            // cancellation, and its late reply cannot satisfy a new request.
            let _ = self.writer.try_send(
                json!({
                    "jsonrpc":"2.0","method":"notifications/cancelled",
                    "params":{"requestId":self.id}
                })
                .to_string(),
            );
        }
    }
}

impl Pending {
    fn remove(&self, id: i64) -> Option<Reply> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&id)
    }

    pub(crate) fn resolve(&self, id: i64, result: Result<Value, McpError>) {
        if let Some(tx) = self.remove(id) {
            let _ = tx.send(result);
        }
    }

    pub(crate) fn close(&self) {
        let pending = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        for tx in pending.into_values() {
            let _ = tx.send(Err(McpError::Disconnected("MCP connection closed".into())));
        }
    }

    pub(crate) async fn request(
        &self,
        writer: &mpsc::Sender<String>,
        id: i64,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> Result<Value, McpError> {
        let payload = serde_json::to_string(
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )?;
        tokio::time::timeout(limit, async {
            let permit = writer
                .reserve()
                .await
                .map_err(|_| McpError::Disconnected("MCP writer closed".into()))?;
            let (tx, rx) = oneshot::channel();
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id, tx);
            let _live = InFlight {
                id,
                requests: self,
                writer,
            };
            permit.send(payload);
            rx.await
                .map_err(|_| McpError::Disconnected("MCP response channel closed".into()))?
        })
        .await
        .map_err(|_| McpError::TimedOut(limit.as_millis() as u64))?
    }
}
