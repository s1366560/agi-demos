//! Scripted bridge endpoint shared by the host and action-tool tests:
//! responses are queued per bridge method, with `executeCdp` further keyed by
//! the CDP method inside the params (`"cdp:<Method>"`).

use super::*;
use std::collections::VecDeque;

pub(crate) struct MockEndpoint {
    pub(crate) responses: Mutex<HashMap<String, VecDeque<CoreResult<Value>>>>,
    pub(crate) requests: Mutex<Vec<(String, Value)>>,
    /// `(backend, method, params)` of every `request_on` call, in order
    /// (those calls are also recorded in `requests` via the delegate).
    pub(crate) backend_requests: Mutex<Vec<(String, String, Value)>>,
    pub(crate) notifications: broadcast::Sender<BridgeNotification>,
}

impl MockEndpoint {
    pub(crate) fn new() -> Self {
        Self {
            responses: Mutex::new(HashMap::new()),
            requests: Mutex::new(Vec::new()),
            backend_requests: Mutex::new(Vec::new()),
            notifications: broadcast::channel(16).0,
        }
    }

    pub(crate) fn script(self, method: &str, results: Vec<CoreResult<Value>>) -> Self {
        self.responses
            .lock()
            .unwrap()
            .insert(method.to_string(), results.into_iter().collect());
        self
    }

    pub(crate) fn count(&self, method: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == method)
            .count()
    }

    /// Recorded params of every call to a bridge method, in order.
    pub(crate) fn params_of(&self, method: &str) -> Vec<Value> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p.clone())
            .collect()
    }

    /// Recorded params of every `request_on(backend, method)` call, in
    /// order.
    pub(crate) fn backend_params_of(&self, backend: &str, method: &str) -> Vec<Value> {
        self.backend_requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(b, m, _)| b == backend && m == method)
            .map(|(_, _, p)| p.clone())
            .collect()
    }
}

#[async_trait]
impl BridgeEndpoint for MockEndpoint {
    async fn request(&self, method: &str, params: Value) -> CoreResult<Value> {
        self.requests
            .lock()
            .unwrap()
            .push((method.to_string(), params.clone()));
        let key = if method == METHOD_EXECUTE_CDP {
            format!(
                "cdp:{}",
                params.get("method").and_then(Value::as_str).unwrap_or("")
            )
        } else {
            method.to_string()
        };
        let mut responses = self.responses.lock().unwrap();
        let queue = responses
            .get_mut(&key)
            .unwrap_or_else(|| panic!("no scripted responses for {key}"));
        queue
            .pop_front()
            .unwrap_or_else(|| panic!("scripted responses for {key} exhausted"))
    }

    /// Records the backend, then shares the `request` scripting queues.
    async fn request_on(&self, backend: &str, method: &str, params: Value) -> CoreResult<Value> {
        self.backend_requests.lock().unwrap().push((
            backend.to_string(),
            method.to_string(),
            params.clone(),
        ));
        self.request(method, params).await
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<BridgeNotification> {
        self.notifications.subscribe()
    }
}

pub(crate) fn ok(value: Value) -> CoreResult<Value> {
    Ok(value)
}
