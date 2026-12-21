//! Scope project instructions to one turn without changing the persisted
//! SystemMessage, surface sequence numbers, or Stage-2 compaction anchors.
use super::{
    prompt_assembler::RUNTIME_REMINDER_PRODUCER, step_hooks::DynamicEventBusToolStepProvider,
};
use crate::event_bridge::collect_bound_prompt_sections;
use agistack_core::agent::{
    loop_driver::{
        LoopCancellation, ModelStepOutput, ModelStepRequest, StepRoute, SurfaceModelPort,
    },
    session::{
        CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader,
        MessageSource, SessionEventPayload, SessionLog, SessionSeq,
    },
};
use agistack_core::ports::CoreResult;
use agistack_runtime::{HostEventBus, PrincipalContext};
use async_trait::async_trait;
use std::{collections::BTreeSet, sync::Arc};

pub(super) struct WorkspaceModel {
    inner: Arc<dyn SurfaceModelPort>,
    session_id: String,
    principal: PrincipalContext,
    bus: HostEventBus,
    root: Option<String>,
    digest: Option<String>,
    binding: Option<Arc<agistack_core::agent::session::SessionWorkspaceBinding>>,
    legacy_reminders: BTreeSet<SessionSeq>,
}

impl WorkspaceModel {
    pub(super) fn for_turn(
        inner: Arc<dyn SurfaceModelPort>,
        step: &DynamicEventBusToolStepProvider,
        session: &SessionLog,
    ) -> Arc<dyn SurfaceModelPort> {
        let Some(bus) = step.event_bus.clone() else {
            return inner;
        };
        let legacy_reminders = session
            .surface()
            .nodes()
            .iter()
            .copied()
            .filter(|seq| {
                matches!(
                    session.event(*seq).map(|event| &event.payload),
                    Some(SessionEventPayload::UserMessage {
                        source: MessageSource::Injected { producer, .. }, ..
                    }) if producer == RUNTIME_REMINDER_PRODUCER
                )
            })
            .collect();
        Arc::new(Self {
            inner,
            session_id: step.session_id.clone(),
            principal: step.tool_principal.clone(),
            bus,
            root: step.effective_workspace_root.clone(),
            digest: step.workspace_snapshot.clone(),
            binding: step.workspace_binding.clone(),
            legacy_reminders,
        })
    }

    async fn scoped(
        &self,
        history: &[DerivedModelMessage],
        turn: u32,
        step: u32,
    ) -> Vec<DerivedModelMessage> {
        let mut messages = history.to_vec();
        for message in &mut messages {
            for block in &mut message.content {
                let ContentBlock::Text { text } = block else {
                    continue;
                };
                if message.role == DerivedRole::System {
                    strip_legacy_rules(text);
                } else if self.legacy_reminders.contains(&message.seq) {
                    // Only change previously injected reminders, never user-authored content.
                    const LEGACY_SKILLS: [&str; 2] = [
                        "Available Skills (call `load_skill` to read full instructions when relevant):",
                        "Available Skills (call `skill` to read full instructions when relevant):",
                    ];
                    for marker in LEGACY_SKILLS {
                        if let Some((prefix, tail)) = text.split_once(marker) {
                            let suffix = tail
                                .split_once("\n\n")
                                .map(|(_, section)| section)
                                .unwrap_or("</system-reminder>");
                            *text = format!("{prefix}{suffix}");
                        }
                    }
                }
            }
        }
        let Some(root) = self.root.as_deref() else {
            return messages;
        };
        let sections = collect_bound_prompt_sections(
            &self.bus,
            &self.session_id,
            &self.principal,
            "workspace",
            turn,
            step,
            (Some(root), self.digest.as_deref(), self.binding.as_ref()),
        )
        .await;
        if !sections.is_empty() {
            let block = ContentBlock::Text {
                text: sections.join("\n\n"),
            };
            if let Some(first) = messages
                .first_mut()
                .filter(|m| m.role == DerivedRole::System)
            {
                first.content.push(block);
            } else {
                messages.insert(
                    0,
                    DerivedModelMessage {
                        seq: 0,
                        role: DerivedRole::System,
                        content: vec![block],
                        tool_calls: vec![],
                        call_id: None,
                        is_error: false,
                    },
                );
            }
        }
        messages
    }
}

fn strip_legacy_rules(text: &mut String) {
    const HEADING: &str = "# Workspace Project Rules\n";
    if text.starts_with(HEADING) {
        text.clear();
    } else if let Some((head, _)) = text.split_once("\n\n# Workspace Project Rules\n") {
        text.truncate(head.len());
    }
}

#[async_trait]
impl SurfaceModelPort for WorkspaceModel {
    fn supervision_binding(&self) -> Option<String> {
        self.inner.supervision_binding()
    }

    async fn generate_step(
        &self,
        header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let view = self.scoped(messages, 0, 0).await;
        self.inner.generate_step(header, &view).await
    }
    async fn stream_step(
        &self,
        request: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        self.stream_attempt(request, on_frame, cancel, &StepRoute::default())
            .await
    }

    async fn stream_attempt(
        &self,
        request: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
        route: &StepRoute,
    ) -> CoreResult<ModelStepOutput> {
        if route.supervisor_target.is_some() {
            // Supervision receives only the bounded transcript, even if this
            // adapter wraps a supervised port at the time of a rebind.
            return self
                .inner
                .stream_attempt(request, on_frame, cancel, route)
                .await;
        }
        let view = self
            .scoped(request.messages, request.turn, request.step)
            .await;
        self.inner
            .stream_attempt(
                &ModelStepRequest {
                    messages: &view,
                    ..request.clone()
                },
                on_frame,
                cancel,
                route,
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn old_workspace_suffix_is_not_replayed_as_authority() {
        let original = "Primary instruction\n\n# Workspace Project Rules\n\n## B/AGENTS.md\nsecret";
        let mut projection = original.to_owned();
        super::strip_legacy_rules(&mut projection);
        assert_eq!(projection, "Primary instruction");
        assert!(original.contains("secret"));
    }
}
