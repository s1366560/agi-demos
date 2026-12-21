//! A session-bound sender may reconcile only its own existing session.
//! Reserve in the ordinary journal before the turn. Long model calls outlive
//! an HTTP disconnect or a guest deadline; a retry observes the same record.
use super::{error, valid_operation_id, Command, Operations, Store};
use agistack_plugin_sdk::native::{EventEnvelope, RuntimeResult, ScopedHostApi};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    session_id: String,
    session_created_at_ms: u64,
    operation_id: String,
    #[serde(default)]
    query_only: bool,
    #[serde(default)]
    require_existing: bool,
    message: Option<String>,
}

impl Operations {
    pub(super) async fn session_message(
        &self,
        host: &ScopedHostApi,
        env: &EventEnvelope,
        store: Store,
    ) -> RuntimeResult<Value> {
        let input: Input =
            serde_json::from_value(env.payload.clone()).map_err(|_| error("INVALID_OPERATION"))?;
        let sid = &input.session_id;
        let id = &input.operation_id;
        if !valid_operation_id(id) || !store.authorized() {
            return Err(error("INVALID_OPERATION"));
        }
        let (sender, binding) = host.session_sender(env, sid)?;
        sender.verify(sid).await?;
        let (_, created) = self.session(&store, sid, false).await?;
        if created != input.session_created_at_ms {
            return Err(error("STALE_OPERATION"));
        }
        if input.query_only {
            if input.message.is_some() {
                return Err(error("INVALID_OPERATION"));
            }
            return Ok(json!(
                self.query_scoped(&store, sid, id, Some(&sender)).await?
            ));
        }
        let message = input
            .message
            .filter(|m| input.require_existing && !m.trim().is_empty())
            .ok_or_else(|| error("INVALID_OPERATION"))?;
        let cmd = Command::SendMessage {
            session_id: sid.clone(),
            operation_id: Some(id.clone()),
            message,
            preset_id: None,
            attachment_ids: Vec::new(),
        };
        let ops = self.clone();
        let storage = store.clone();
        let origin = sender.clone();
        let task = tokio::spawn(async move {
            binding
                .run(ops.submit_scoped(storage, cmd, Some((origin, created)), None, None))
                .await
        });
        let receipt = match tokio::time::timeout(std::time::Duration::from_secs(1), task).await {
            Ok(result) => result.map_err(|_| error("OPERATION_UNCONFIRMED"))??,
            Err(_) => self.query_scoped(&store, sid, id, Some(&sender)).await?,
        };
        Ok(json!(receipt))
    }
}
