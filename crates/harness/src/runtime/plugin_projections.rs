//! Bind the currently active plugin set before choosing a restore floor,
//! replaying a tail, or broadcasting a live projection.
use std::sync::Arc;

use agistack_core::{
    ProjectionUnit, SessionEventEnvelope, SessionEventPayload, SessionProjectionRegistry,
};
use agistack_runtime::{HostEventBus, RegisteredProjection};
use serde_json::Value;
use tokio::sync::{Mutex, MutexGuard};

struct PluginUnit(Arc<RegisteredProjection>);

impl ProjectionUnit for PluginUnit {
    fn key(&self) -> &str {
        &self.0.key
    }
    fn state_version(&self) -> u32 {
        self.0.state_version
    }
    fn init(&self, _: &str, _: u64) -> Value {
        self.0.spec.initial_state.clone()
    }
    fn apply_event(&self, state: Value, event: &SessionEventEnvelope) -> Value {
        // Never hand a different plugin's data, private messages or tool
        // arguments to a projector. Structural markers carry no content.
        let kind = match &event.payload {
            SessionEventPayload::PluginCustom {
                plugin_id,
                event_type,
                ..
            } if plugin_id == &self.0.owner => event_type.as_str(),
            SessionEventPayload::TurnStart { .. } => "turn_start",
            SessionEventPayload::TurnEnd { .. } => "turn_end",
            SessionEventPayload::StepStart { .. } => "step_start",
            SessionEventPayload::StepEnd { .. } => "step_end",
            SessionEventPayload::SessionEndSeed { .. } => "session_end_seed",
            _ => return state,
        };
        let matches = self.0.spec.event_types.iter().any(|t| {
            t == kind
                || (t == "plugin_custom"
                    && matches!(event.payload, SessionEventPayload::PluginCustom { .. }))
        });
        if !matches {
            return state;
        }
        match serde_json::to_value(event) {
            Ok(value) => self.0.fold(state, &value),
            Err(_) => state,
        }
    }
}

pub(super) async fn registry<'a>(
    slot: &'a Mutex<SessionProjectionRegistry>,
    bus: Option<&HostEventBus>,
) -> MutexGuard<'a, SessionProjectionRegistry> {
    let mut registry = slot.lock().await;
    if let Some(bus) = bus {
        registry.set_units(
            bus.session_projections()
                .into_iter()
                .map(|unit| Arc::new(PluginUnit(unit)) as Arc<dyn ProjectionUnit>),
        );
    }
    registry
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginEvent {
    session_id: String,
    event_type: String,
    payload: Value,
}

impl super::HarnessRuntime {
    pub async fn append_plugin_event(
        &self,
        env: &agistack_runtime::EventEnvelope,
    ) -> agistack_core::ports::CoreResult<u64> {
        use super::{HarnessEvent, SessionSlot};
        use agistack_core::ports::CoreError;
        let denied = || CoreError::Storage("unauthorized plugin session event".into());
        let input: PluginEvent =
            serde_json::from_value(env.payload.clone()).map_err(|_| denied())?;
        if env.topic != agistack_agent_runtime_contracts::TOPIC_AGENT_CMD_PLUGIN_EVENT
            || input.event_type.trim().is_empty()
            || input.event_type.len() > 128
            || input.payload.to_string().len() > 65536
        {
            return Err(denied());
        }
        let sid = &input.session_id;
        let unit = self
            .event_bus
            .as_ref()
            .ok_or_else(denied)?
            .session_projections()
            .into_iter()
            .find(|unit| unit.accepts(env, &input.event_type))
            .ok_or_else(denied)?;
        let slot = self.slot_for(sid).await;
        // Re-entrant calls from a running turn must not wait on that turn's own actor.
        let _guard = SessionSlot::try_lock_slot(&slot)
            .ok_or_else(|| CoreError::Storage("session busy".into()))?;
        if !self.actors.is_current_slot(sid, &slot).await {
            return Err(denied());
        }
        let (lease, store) = self
            .acquire_turn_lease_and_persistence(sid, Some(&env.tenant_id))
            .await?;
        let result = async {
            let header = self.verify_session_tenant(sid, &env.tenant_id).await?;
            if !header.visibility.is_public() {
                return Err(denied());
            }
            let mut log = self.load_session(sid).await?;
            if !unit.accepts(env, &input.event_type) {
                return Err(denied());
            }
            let event = log.append(
                SessionEventPayload::PluginCustom {
                    plugin_id: env.source_plugin.clone(),
                    event_type: input.event_type,
                    payload: agistack_runtime::redact_event_payload(&input.payload),
                },
                chrono::Utc::now().timestamp_millis().max(0) as u64,
                None,
                vec![],
                "",
                true,
            )?;
            store
                .append_events_for_tenant(sid, &env.tenant_id, std::slice::from_ref(&event))
                .await?;
            let seq = event.seq;
            let tenant_id = Some(env.tenant_id.clone());
            self.broadcast_event(HarnessEvent::SessionEvent {
                session_id: sid.clone(),
                tenant_id: tenant_id.clone(),
                event,
            });
            if let Ok(snapshot) = registry(&slot.projections, self.event_bus.as_ref())
                .await
                .snapshot(&log)
            {
                self.broadcast_event(HarnessEvent::Projection {
                    session_id: sid.clone(),
                    tenant_id,
                    snapshot,
                });
            }
            Ok(seq)
        }
        .await;
        if let Some(lease) = lease {
            lease.release().await;
        }
        result
    }
}
