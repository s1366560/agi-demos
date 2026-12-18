//! A host-only two-phase rendezvous. Neither tool output nor plugin events can
//! acknowledge a mutation. The adapter waits for a durable intent before commit.
use super::*;
use crate::agent::session::ToolCallSpec;
use crate::ports::{CoreError, ToolResult};
use crate::tool_permission::permission_input_digest;
use async_trait::async_trait;
use futures::{
    channel::oneshot,
    future::{select, Either},
};
use serde_json::{json, Value};
use std::sync::OnceLock;

pub type EffectWork<'a> = futures::future::BoxFuture<'a, CoreResult<ToolResult>>;
pub struct EffectReporter(oneshot::Sender<(Value, oneshot::Sender<()>)>);
impl EffectReporter {
    pub async fn prepare(self, receipt: Value) -> bool {
        let (tx, rx) = oneshot::channel();
        self.0.send((receipt, tx)).is_ok() && rx.await.is_ok()
    }
}
#[async_trait]
pub trait EffectCapture: Send + Sync {
    async fn observe(
        &self,
        reporter: EffectReporter,
        work: EffectWork<'_>,
    ) -> CoreResult<ToolResult>;
}
#[async_trait]
pub trait EffectAuthority: Send + Sync {
    fn capture(&self, provider: &str, call: &ToolCallSpec) -> Option<&dyn EffectCapture>;
    async fn verify(&self, sid: &str, call: &ToolCallSpec, receipt: &Value) -> Option<String>;
}

pub(crate) struct EffectDispatch<'a> {
    observer: &'a dyn EffectCapture,
    authority: &'a dyn EffectAuthority,
    provider: String,
    reporter: EffectReporter,
    prepared: &'a OnceLock<Value>,
}

impl EffectDispatch<'_> {
    /// Only wrap the actual dispatch. A pre-policy response or an approval
    /// handler cannot claim the host's commit token. Resolve a lost response
    /// before presentation so post policies still run exactly once.
    pub(crate) async fn run(
        self,
        ctx: &ToolCallContext<'_>,
        call: &ToolCallSpec,
        work: EffectWork<'_>,
    ) -> CoreResult<ToolResult> {
        let outcome = self.observer.observe(self.reporter, work).await;
        if matches!(outcome, Err(CoreError::ToolTimeout(_) | CoreError::Tool(_)))
            && self.provider == ctx.host.dispatch_provider(&call.name)
            && !ctx.cancel.is_some_and(LoopCancellation::is_cancelled)
        {
            if let Some(receipt) = self.prepared.get() {
                if let Some(result) = self.authority.verify(ctx.session_id, call, receipt).await {
                    if self.provider == ctx.host.dispatch_provider(&call.name)
                        && !ctx.cancel.is_some_and(LoopCancellation::is_cancelled)
                    {
                        return Ok(ToolResult::text(result));
                    }
                }
            }
        }
        outcome
    }
}

fn host_event<'a>(event: &'a SessionEventPayload, kind: &str) -> Option<&'a Value> {
    match event {
        SessionEventPayload::PluginCustom {
            plugin_id,
            event_type,
            payload,
        } if plugin_id == "agistack.agent-runtime" && event_type == kind => Some(payload),
        _ => None,
    }
}
impl AgentLoopDriver<'_> {
    pub(super) fn capture(&self, call: &ToolCallSpec) -> Option<&dyn EffectCapture> {
        self.hooks
            .effect_authority()?
            .capture(&self.tools.dispatch_provider(&call.name), call)
    }
    pub(super) async fn execute_observed(
        &self,
        session: &mut SessionLog,
        ctx: ToolCallContext<'_>,
        call: &ToolCallSpec,
        barrier: Option<&'static str>,
        digest: &str,
    ) -> CoreResult<ToolPipelineOutcome> {
        let cancel = ctx.cancel;
        let provider = self.tools.dispatch_provider(&call.name);
        let Some((authority, observer)) = self
            .hooks
            .effect_authority()
            .and_then(|a| a.capture(&provider, call).map(|observer| (a, observer)))
            .filter(|_| barrier.is_none())
        else {
            return Ok(self
                .pipeline
                .execute_with_recovery(ctx, call, barrier)
                .await);
        };
        let (tx, rx) = oneshot::channel();
        let prepared = OnceLock::new();
        let dispatch = EffectDispatch {
            observer,
            authority,
            provider: provider.clone(),
            reporter: EffectReporter(tx),
            prepared: &prepared,
        };
        let op = Box::pin(
            self.pipeline
                .execute_or_settle(ctx, call, None, None, Some(dispatch)),
        );
        let selected = select(op, rx).await;
        match selected {
            Either::Left((out, _)) => Ok(out),
            Either::Right((proof, op)) => {
                if let Ok((receipt, ack)) = proof {
                    let persisted = self
                        .prepare_effect(session, call, receipt.clone(), digest)
                        .await;
                    if persisted.is_ok()
                        && provider == self.tools.dispatch_provider(&call.name)
                        && !cancel.is_some_and(LoopCancellation::is_cancelled)
                        && self.hooks.check_model_attempt().is_ok()
                    {
                        if ack.send(()).is_ok() {
                            let _ = prepared.set(receipt);
                        }
                    } else {
                        drop(ack);
                        // Allow the denied adapter to unwind through post policies.
                        let result = op.await;
                        persisted?;
                        return Ok(result);
                    }
                }
                Ok(op.await)
            }
        }
    }

    async fn prepare_effect(
        &self,
        session: &mut SessionLog,
        call: &ToolCallSpec,
        receipt: Value,
        digest: &str,
    ) -> CoreResult<()> {
        let invalid = || crate::ports::CoreError::Storage("missing original dispatch".into());
        let dispatch = session.next_seq().checked_sub(1).ok_or_else(invalid)?;
        let intent = host_event(
            &session.event(dispatch).ok_or_else(invalid)?.payload,
            "tool.dispatch.v1",
        )
        .ok_or_else(invalid)?;
        if intent["provider"] != self.tools.dispatch_provider(&call.name)
            || intent["call_id"] != call.call_id
            || intent["tool"] != call.name
        {
            return Err(invalid());
        }
        let turn =
            u32::try_from(intent["turn"].as_u64().ok_or_else(invalid)?).map_err(|_| invalid())?;
        let step =
            u32::try_from(intent["step"].as_u64().ok_or_else(invalid)?).map_err(|_| invalid())?;
        let arguments = permission_input_digest(&call.raw_arguments)?;
        session.append(
            SessionEventPayload::PluginCustom {
                plugin_id: "agistack.agent-runtime".into(),
                event_type: "tool.prepared.v1".into(),
                payload: json!({"dispatch":dispatch,"arguments":arguments,"receipt":receipt}),
            },
            self.now_ms(),
            None,
            vec![],
            digest,
            true,
        )?;
        self.hooks.on_session_progress(session, turn, step).await
    }

    pub(super) async fn verified_effect(
        &self,
        session: &SessionLog,
        turn: u32,
        step: u32,
        call: &ToolCallSpec,
    ) -> Option<String> {
        self.capture(call)?;
        let provider = self.tools.dispatch_provider(&call.name);
        let mut intents = session
            .iter_events()
            .filter(|ev| ev.seq >= session.inherited_event_count())
            .filter_map(|event| {
                let p = host_event(&event.payload, "tool.dispatch.v1")?;
                (p["turn"] == turn && p["step"] == step && p["call_id"] == call.call_id)
                    .then_some((event.seq, p))
            });
        let (seq, intent) = intents.next()?;
        if intents.next().is_some() || intent["provider"] != provider || intent["tool"] != call.name
        {
            return None;
        }
        let evidence = host_event(
            &session.event(seq.checked_add(1)?)?.payload,
            "tool.prepared.v1",
        )?;
        if evidence["dispatch"] != seq
            || evidence["arguments"] != permission_input_digest(&call.raw_arguments).ok()?
        {
            return None;
        }
        let result = self
            .hooks
            .effect_authority()?
            .verify(session.id(), call, &evidence["receipt"])
            .await?;
        (provider == self.tools.dispatch_provider(&call.name)).then_some(result)
    }
}
