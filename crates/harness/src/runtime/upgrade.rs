//! Only park between complete steps. In-flight requests, approval waits and
//! unresolved writes keep the old generation pinned until the installer times out.
use std::{collections::BTreeSet, path::PathBuf, sync::Weak};

use agistack_core::{
    agent::{
        compaction_seam::SyncedSessionJournal,
        loop_driver::LoopCancellation,
        session::{SessionEventPayload as Event, SessionHeader, SessionLog},
    },
    ports::{CoreError, CoreResult},
};
use agistack_runtime::upgrade::Execution;

use super::HarnessRuntime;

/// One-shot ownership reserved before a command is journaled and transferred
/// into its turn. Nothing about this token grants session or tool permissions.
pub struct AgentAdmission(pub(super) Execution);

impl HarnessRuntime {
    pub fn reserve_plugin_input(&self) -> CoreResult<Option<AgentAdmission>> {
        self.event_bus
            .as_ref()
            .map(|bus| {
                bus.enter_execution("agistack.agent-runtime")
                    .map(AgentAdmission)
            })
            .transpose()
            .map_err(|_| CoreError::Harness("PLUGIN_UPDATING".into()))
    }
}

pub(super) struct TurnUpgrade {
    pub execution: Option<Execution>,
    pub cancel: LoopCancellation,
    pub journal: SyncedSessionJournal,
    pub header: Option<SessionHeader>,
    pub roots: Vec<PathBuf>,
    pub harness: Weak<HarnessRuntime>,
}

fn denied() -> CoreError {
    CoreError::Harness("PLUGIN_REVALIDATION_REQUIRED".into())
}

impl TurnUpgrade {
    pub fn check(&self) -> CoreResult<()> {
        if self.cancel.is_cancelled() {
            return Err(CoreError::Cancelled("ABORTED".into()));
        }
        if self
            .execution
            .as_ref()
            .is_some_and(|token| !token.authorized())
        {
            return Err(denied());
        }
        Ok(())
    }

    pub async fn before_step(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
    ) -> CoreResult<bool> {
        let Some(execution) = self.execution.as_ref().filter(|e| e.requested()) else {
            return Ok(true);
        };
        let mark = |session: &mut SessionLog, state: &str| {
            let tail = session.next_seq();
            let payload =
                serde_json::json!({"turn": turn, "step": step, "tail": tail, "state": state});
            session.append(
                Event::PluginCustom {
                    plugin_id: "agistack.agent-runtime".into(),
                    event_type: "upgrade.checkpoint.v1".into(),
                    payload,
                },
                chrono::Utc::now().timestamp_millis().max(0) as u64,
                None,
                vec![],
                "harness-v2",
                true,
            )
        };
        if self.check().is_err() || !settled(session, turn) {
            return Ok(false);
        }
        mark(session, "paused")?;
        self.journal.flush_pending(session).await?;
        let waiting = self.cancel.until_cancelled(execution.checkpoint()).await;
        let ready = matches!(waiting, Some(Ok(_))) && self.revalidate(session).await.is_ok();
        let state = if self.cancel.is_cancelled() {
            "cancelled"
        } else if ready {
            "resumed"
        } else {
            "verification_required"
        };
        mark(session, state)?;
        self.journal.flush_pending(session).await?;
        Ok(ready)
    }

    async fn revalidate(&self, session: &SessionLog) -> CoreResult<()> {
        let rt = self.harness.upgrade().ok_or_else(denied)?;
        let old = self.header.as_ref().ok_or_else(denied)?;
        let current = rt
            .verify_session_tenant(session.id(), &old.tenant_id)
            .await?;
        if current.created_at_ms != old.created_at_ms
            || current.archived
            || current.visibility != old.visibility
            || current.workspace_root != old.workspace_root
            || current.workspace_binding != old.workspace_binding
        {
            return Err(denied());
        }
        let pinned = session.fold_workspace_root(current.workspace_root.as_deref());
        let roots = rt
            .resolve_turn_workspace(&old.tenant_id, pinned, current.workspace_binding.as_ref())
            .await?;
        if roots != self.roots {
            return Err(denied());
        }
        self.check()
    }
}

fn settled(session: &SessionLog, turn: u32) -> bool {
    let mut pending = BTreeSet::new();
    for event in session.events().iter().rev() {
        if matches!(event.payload,Event::TurnStart {turn:t} if t==turn) {
            break;
        }
        match &event.payload {
            Event::ToolResult {
                turn: t,
                call_id,
                error,
                ..
            } if *t == turn => {
                if error.as_ref().is_some_and(|e| e.outcome_unknown()) {
                    return false;
                }
                pending.insert(call_id);
            }
            Event::ToolCall {
                turn: t, call_id, ..
            } if *t == turn && !pending.remove(call_id) => return false,
            _ => {}
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::tests_m2c_iter5_support::{mk_reclaim_cfg, GatedEchoTool, GatedStepModel};
    use agistack_adapters_mem::InMemorySessionPersistence;
    use agistack_core::agent::session::TurnEndReason;
    use agistack_runtime::HostEventBus;
    use std::{sync::Arc, time::Duration};

    #[tokio::test]
    async fn checkpoint_after_tool_precedes_switch_and_resumes_only_verified_work() {
        for (verified, revoked, reason) in [
            (true, false, TurnEndReason::Completed),
            (false, false, TurnEndReason::Error),
            (true, true, TurnEndReason::Aborted),
        ] {
            let bus = HostEventBus::new();
            let tool = Arc::new(GatedEchoTool::new());
            let rt = HarnessRuntime::new(
                mk_reclaim_cfg(),
                Arc::new(InMemorySessionPersistence::new()),
                Arc::new(GatedStepModel::new(None, Some("echo"))),
            )
            .with_tool_provider(tool.clone())
            .with_event_bus(bus.clone())
            .into_arc();
            rt.create_session_header("one", None, None, None)
                .await
                .unwrap();
            let turn = tokio::spawn({
                let rt = rt.clone();
                async move {
                    rt.send_message_with_attachments_for_tenant("one", "default", "once", None, &[])
                        .await
                }
            });
            tool.wait_entered(1).await;
            let guard = bus
                .begin_replacement(&["agistack.agent-runtime".into()])
                .unwrap();
            assert!(!guard.ready());
            tool.release();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !guard.ready() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let progress = rt.load_session("one").await.unwrap();
            assert!(
                matches!(progress.events().last().map(|e|&e.payload),Some(Event::PluginCustom{event_type,payload,..}) if event_type=="upgrade.checkpoint.v1" && payload["state"]=="paused")
            );
            assert!(!turn.is_finished());
            if revoked {
                bus.revoke_executions("agistack.agent-runtime");
            }
            guard.finish(verified);
            let result = tokio::time::timeout(Duration::from_secs(5), turn)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(result.reason, reason);
            let log = rt.load_session("one").await.unwrap();
            assert_eq!(
                log.iter_events()
                    .filter(|e| matches!(e.payload, Event::ToolResult { .. }))
                    .count(),
                1
            );
            assert_eq!(
                log.iter_events()
                    .filter(|e| matches!(e.payload, Event::UserMessage { .. }))
                    .count(),
                1
            );
            assert_eq!(log.iter_events().filter(|e|matches!(&e.payload, Event::PluginCustom{event_type,payload,..} if event_type=="upgrade.checkpoint.v1" && payload["state"]=="resumed")).count(),usize::from(verified && !revoked));
        }
    }
}
