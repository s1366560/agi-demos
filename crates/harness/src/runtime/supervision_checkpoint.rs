//! A supervisor pause is not an approval, a failed model step, or a grant.
//! Reconstruct the exact boundary from the leased log on each admission.
use super::{model::TurnModel, HarnessRuntime};
use agistack_contracts::recovery::{
    SupervisionAction, SupervisionRestriction as Restriction, SupervisionTarget,
};
use agistack_core::{
    agent::{
        doom_loop::TriggerReason,
        session::{
            ContentBlock, MessageSource, SessionEventPayload as Event, SessionLog, SurfaceOp,
            TurnEndReason,
        },
    },
    ports::CoreResult,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const RUNTIME: &str = "agistack.agent-runtime";

mod inbox;

#[cfg(test)]
#[path = "supervision_checkpoint_inbox_tests.rs"]
mod inbox_tests;

#[derive(Clone, PartialEq, Eq)]
pub struct SupervisionPause {
    /// Exclusive end of the paused turn, independent of later inbox appends.
    pub tail: u64,
    pub turn: u32,
    pub step: u32,
    pub consumed: u32,
    pub unavailable: bool,
    pub exhausted: bool,
    pub binding: Option<String>,
    policy: Option<String>,
    trigger: TriggerReason,
    original_turn: u32,
    original_step: u32,
    pub restriction: Option<Restriction>,
}

pub struct SupervisionIntervention {
    pub pause: SupervisionPause,
    pub action: SupervisionAction,
    pub confirmed_target: Option<SupervisionTarget>,
    pub guidance: Option<String>,
    pub binding: String,
}

fn number(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|n| n.try_into().ok())
}

impl SupervisionPause {
    pub(super) fn blocks_idle_wakeup(log: &SessionLog) -> bool {
        inbox::blocks_wakeup(log)
    }

    pub fn read(log: &SessionLog, parent: &str) -> Option<Self> {
        let (turn, tail) = inbox::boundary(log)?;
        let mut bound = None;
        let mut review = None;
        let mut upgrade_pending = false;
        let mut intervention = None;
        let mut generated = 0;
        let mut pending = BTreeSet::new();
        // Other user tasks have independent budgets and effect histories.
        // Core still fences each individual uncertain fingerprint on dispatch.
        // Walk just the active lineage. Do not flatten shared history or
        // rescan older independent turns on each status refresh.
        let mut ancestry = BTreeSet::from([turn]);
        let mut next = turn;
        let mut start = None;
        for event in log
            .iter_events()
            .rev()
            .take_while(|e| e.seq >= log.inherited_event_count())
        {
            let Event::PluginCustom {
                plugin_id,
                event_type,
                payload,
            } = &event.payload
            else {
                continue;
            };
            if plugin_id != RUNTIME || event_type != "operation.bound.v1" || payload["turn"] != next
            {
                continue;
            }
            if payload["parent"].is_null() {
                start = Some(event.seq);
                break;
            }
            next = number(&payload["parent"]["turn"]).filter(|n| *n < next)?;
            ancestry.insert(next);
        }
        let mut safe = true;
        for seq in start?..log.next_seq() {
            let e = log.event(seq)?;
            match &e.payload {
                Event::PluginCustom {
                    plugin_id,
                    event_type,
                    payload,
                } if plugin_id == RUNTIME && payload["turn"] == turn => match event_type.as_str() {
                    "operation.bound.v1" => bound = Some(payload),
                    "supervisor.review.v1" => review = Some(payload),
                    "supervisor.intervention.v1" => intervention = Some(payload),
                    "tool.dispatch.v1" => review = None,
                    "upgrade.checkpoint.v1" => upgrade_pending = payload["state"] != "resumed",
                    _ => (),
                },
                Event::AssistantMessage { turn: t, step, .. } if *t == turn => {
                    generated = generated.max(*step)
                }
                Event::ToolCall {
                    turn: t,
                    step,
                    call_id,
                    ..
                } if ancestry.contains(t) => {
                    if !pending.insert((*t, *step, call_id)) {
                        safe = false;
                    }
                }
                Event::ToolResult {
                    turn: t,
                    step,
                    call_id,
                    error,
                    ..
                } if ancestry.contains(t) => {
                    pending.remove(&(*t, *step, call_id));
                    if let Some(err) = error {
                        if err.outcome_unknown()
                            || (*t == turn
                                && matches!(
                                    err.code.as_str(),
                                    "APPROVAL_REQUIRED"
                                        | "AWAITING_HUMAN"
                                        | "TOOL_PROVIDER_CHANGED"
                                ))
                        {
                            safe = false;
                        }
                    }
                }
                _ => (),
            }
        }
        if upgrade_pending {
            return None;
        }
        let bound = bound?;
        let review = review?;
        let step = number(&review["step"])?;
        if step == 0 || bound["message"] != parent || review["tool"] != "submit_supervisor_verdict"
        {
            return None;
        }
        let trigger = serde_json::from_value(review["trigger"].clone()).ok()?;
        let unavailable = match review["decision"].as_str()? {
            "unavailable" if review["verdict"].is_null() => true,
            "paused" if review["verdict"].is_object() => false,
            _ => return None,
        };
        let (original_turn, original_step, consumed) =
            if let Some(i) = intervention.filter(|i| i["action"] == "reassess" && generated == 0) {
                (
                    number(&i["original_turn"])?,
                    number(&i["original_step"])?,
                    0,
                )
            } else {
                (turn, step, step)
            };
        Some(Self {
            tail,
            turn,
            step,
            consumed,
            unavailable,
            exhausted: review["exhausted"] == true,
            policy: bound["policy"].as_str().map(str::to_owned),
            binding: bound["model_binding"].as_str().map(str::to_owned),
            trigger,
            original_turn,
            original_step,
            restriction: if !safe || !pending.is_empty() {
                Some(Restriction::Effects)
            } else if generated != step && consumed != 0 || number(&bound["limit"]).is_none() {
                Some(Restriction::History)
            } else if trigger == TriggerReason::CostCeiling
                || number(&bound["limit"]).is_some_and(|n| n <= consumed)
            {
                Some(Restriction::Budget)
            } else {
                None
            },
        })
    }

    pub fn permits(&self, action: SupervisionAction) -> bool {
        match action {
            SupervisionAction::EndTask => true,
            SupervisionAction::Reassess => self.restriction.is_none() && self.unavailable,
            SupervisionAction::SkipOnce => {
                self.restriction.is_none() && self.unavailable && self.exhausted
            }
            SupervisionAction::Guide => self.restriction.is_none() && !self.unavailable,
        }
    }
}

impl TurnModel {
    pub(super) fn supervision_target(&self) -> Option<SupervisionTarget> {
        let endpoint = self.port.supervision_binding().filter(|s| !s.is_empty())?;
        let input = serde_json::to_string(&(&self.provider, &self.name, endpoint)).ok()?;
        Some(SupervisionTarget {
            provider: self.provider.clone(),
            model: self.name.clone(),
            binding: agistack_core::tool_permission::permission_input_digest(&input).ok()?,
        })
    }
}

impl HarnessRuntime {
    /// Validate the same execution environment both before reserving the
    /// decision and in the leased execution path. Avoid consuming the only
    /// successor key for a known stale workspace.
    pub async fn check_supervision_environment(
        &self,
        log: &SessionLog,
        pause: &SupervisionPause,
        tenant: &str,
        created: u64,
        preset_id: Option<&str>,
    ) -> Result<(), Restriction> {
        let header = self
            .verify_session_tenant(log.id(), tenant)
            .await
            .map_err(|_| Restriction::Access)?;
        if header.created_at_ms != created || header.archived || !header.visibility.is_public() {
            return Err(Restriction::History);
        }
        let workspace = header.workspace_binding.as_ref();
        let pinned = log.fold_workspace_root(header.workspace_root.as_deref());
        let roots = self
            .resolve_turn_workspace(tenant, pinned, workspace)
            .await
            .map_err(|_| Restriction::Access)?;
        let preset = preset_id
            .and_then(|id| self.presets().get(id))
            .or_else(|| self.presets().get(&self.config.default_preset_id))
            .cloned()
            .unwrap_or_else(crate::preset::AgentPreset::fallback_default);
        let data = serde_json::to_string(&(&roots, workspace, &preset))
            .map_err(|_| Restriction::History)?;
        let digest = agistack_core::tool_permission::permission_input_digest(&data)
            .map_err(|_| Restriction::History)?;
        if pause.policy.as_ref() != Some(&digest) {
            return Err(Restriction::Effects);
        }
        self.fs_observations
            .preflight_checkpoint(log, pause.turn, roots)
            .await
            .map_err(|_| Restriction::Effects)
    }

    pub fn supervision_target(&self, sid: &str) -> Result<SupervisionTarget, Restriction> {
        if !self.approvals.allows_resume(sid) {
            return Err(Restriction::Approval);
        }
        let model = self.turn_model().map_err(|_| Restriction::Binding)?;
        if model.supervisor.is_none() {
            return Err(Restriction::Binding);
        }
        model.supervision_target().ok_or(Restriction::Binding)
    }
}

impl SupervisionIntervention {
    pub(super) fn record(&self, log: &mut SessionLog, turn: u32, now: u64) -> CoreResult<()> {
        let pause = &self.pause;
        log.append(Event::PluginCustom{
            plugin_id:RUNTIME.into(), event_type:"supervisor.intervention.v1".into(),
            payload:json!({"turn":turn,"step":1,"action":self.action,"trigger":pause.trigger,
                "original_turn":pause.original_turn,"original_step":pause.original_step,
                "confirmed_target":self.confirmed_target.as_ref().map(|t|json!({"provider":t.provider,"model":t.model})),
                "parent_turn":pause.turn,"parent_step":pause.step,"guided":self.guidance.is_some()})
        },now,None,vec![],"harness-v2",true)?;
        let mut text=String::from("[Runtime continuation, no new permissions] Resume the original task. The previous unissued batch was skipped. Check current state and prior effects before replanning. Never blindly repeat a write or start another background job.");
        if let Some(note) = &self.guidance {
            text.push_str("\nAdditional user guidance:\n");
            text.push_str(note);
        }
        log.append(
            Event::UserMessage {
                message_id: format!("intervention-{turn}"),
                source: MessageSource::Injected {
                    producer: "runtime-supervisor".into(),
                },
                content: vec![ContentBlock::Text { text }],
            },
            now,
            Some(SurfaceOp::Append),
            vec![],
            "harness-v2",
            false,
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn supervision_reads_only_the_owned_tail_of_long_history() {
    let mut log = SessionLog::new("history");
    let mut append = |payload| {
        let op = matches!(&payload, Event::AssistantMessage { .. }).then_some(SurfaceOp::Append);
        log.append(payload, 1, op, vec![], "test", true).unwrap()
    };
    let marker = |event_type: &str, payload| Event::PluginCustom {
        plugin_id: RUNTIME.into(),
        event_type: event_type.into(),
        payload,
    };
    for turn in 1..=10_000 {
        append(marker(
            "operation.bound.v1",
            json!({"turn":turn,"message":"unrelated","limit":32}),
        ));
        append(Event::TurnEnd {
            turn,
            reason: TurnEndReason::Completed,
        });
    }
    let turn = 10_001;
    append(marker(
        "operation.bound.v1",
        json!({"turn":turn,"message":"op-task","limit":32}),
    ));
    append(Event::AssistantMessage {
        turn,
        step: 8,
        content: vec![],
        tool_calls: vec![],
        stream: vec![],
        usage: None,
        interrupted: false,
    });
    append(marker(
        "supervisor.review.v1",
        json!({"turn":turn,"step":8,"trigger":"progress_check",
        "tool":"submit_supervisor_verdict","verdict":null,"decision":"unavailable"}),
    ));
    append(Event::TurnEnd {
        turn,
        reason: TurnEndReason::AwaitingHuman,
    });
    let started = std::time::Instant::now();
    for _ in 0..1000 {
        let pause = SupervisionPause::read(&log, "op-task").unwrap();
        assert_eq!(pause.consumed, 8);
        assert!(pause.permits(SupervisionAction::Reassess));
        assert!(!pause.permits(SupervisionAction::SkipOnce));
    }
    eprintln!(
        "1000 supervision boundary reads on {} events in {:?}",
        log.next_seq(),
        started.elapsed()
    );
    assert!(SupervisionPause::read(&log, "unrelated").is_none());
}
