//! Surface-derived `SystemPromptAssembler`: builds immutable leading system
//! prompts and change-only `<system-reminder>` blocks strictly from the active
//! `SessionLog::surface()` so cold restarts never duplicate reminders and
//! Stage-2 compaction automatically re-emits shadowed reminders.

use agistack_core::agent::session::{
    ContentBlock, MessageSource, SessionEventPayload, SessionLog, SurfaceOp,
};
use agistack_core::ports::CoreResult;
use agistack_runtime::{HostEventBus, PrincipalContext};
use uuid::Uuid;

use crate::event_bridge::collect_event_bus_prompt_sections;
use crate::preset::AgentPreset;

pub const RUNTIME_REMINDER_PRODUCER: &str = "runtime_reminder";

pub(crate) struct SystemPromptAssembler;

impl SystemPromptAssembler {
    /// Assemble the immutable leading `SystemMessage` once per session from the
    /// active preset plus all `prompt.assemble` (`phase = "static"`) interceptors.
    pub async fn assemble_static_prompt(
        bus: Option<&HostEventBus>,
        session_id: &str,
        principal: &PrincipalContext,
        preset: &AgentPreset,
    ) -> String {
        let mut static_prompt = preset.system_prompt.clone();
        if let Some(bus) = bus {
            for sec in
                collect_event_bus_prompt_sections(bus, session_id, principal, "static", 0, 0).await
            {
                if !static_prompt.trim().is_empty() {
                    static_prompt.push_str("\n\n");
                }
                static_prompt.push_str(&sec);
            }
        }
        static_prompt
    }

    /// Return the exact rendered text of the most recent active-surface
    /// `runtime_reminder` message, or `None` if no reminder is currently visible
    /// on `session.surface()` (e.g. fresh session or shadowed by Stage-2 compaction).
    pub fn last_active_surface_reminder(session: &SessionLog) -> Option<&str> {
        for &seq in session.surface().nodes().iter().rev() {
            let Some(ev) = session.event(seq) else {
                continue;
            };
            if let SessionEventPayload::UserMessage {
                source: MessageSource::Injected { producer },
                content,
                ..
            } = &ev.payload
            {
                if producer == RUNTIME_REMINDER_PRODUCER {
                    return content.iter().find_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    });
                }
            }
        }
        None
    }

    /// Collect dynamic `runtime_reminder` sections via `HostEventBus` and append
    /// a `<system-reminder>` message iff it differs from the latest active-surface
    /// reminder (or if prior reminders were compacted away).
    pub async fn maybe_append_runtime_reminder(
        session: &mut SessionLog,
        bus: Option<&HostEventBus>,
        session_id: &str,
        principal: &PrincipalContext,
        turn: u32,
        step: u32,
    ) -> CoreResult<bool> {
        let Some(bus) = bus else {
            return Ok(false);
        };
        let sections = collect_event_bus_prompt_sections(
            bus,
            session_id,
            principal,
            RUNTIME_REMINDER_PRODUCER,
            turn,
            step,
        )
        .await;
        if sections.is_empty() {
            return Ok(false);
        }
        let rendered = format!(
            "<system-reminder>\n{}\n</system-reminder>",
            sections.join("\n\n")
        );
        if Self::last_active_surface_reminder(session) == Some(rendered.as_str()) {
            return Ok(false);
        }
        session.append(
            SessionEventPayload::UserMessage {
                message_id: format!("reminder-{}", Uuid::new_v4()),
                content: vec![ContentBlock::Text { text: rendered }],
                source: MessageSource::Injected {
                    producer: RUNTIME_REMINDER_PRODUCER.into(),
                },
            },
            chrono::Utc::now().timestamp_millis().max(0) as u64,
            Some(SurfaceOp::Append),
            vec![],
            "harness-v2",
            false,
        )?;
        Ok(true)
    }
}
