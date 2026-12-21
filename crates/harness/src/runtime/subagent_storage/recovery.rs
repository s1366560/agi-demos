use super::*;
use agistack_subagent_team_contracts::SPAWN_SUBAGENT_TOOL;

// Only scan the parent's own history. Forked events do not give a child
// authority over siblings, and path reuse must not select an arbitrary child.
pub(super) fn settlement(
    log: &SessionLog,
    target: &str,
) -> CoreResult<Option<SubagentSettledEvent>> {
    let mut found: Option<SubagentSettledEvent> = None;
    for event in log.iter_events().skip(log.inherited_event_count() as usize) {
        let SessionEventPayload::InboxSpliced { inserted, .. } = &event.payload else {
            continue;
        };
        for input in inserted {
            if let Some(record) = pause::parse(input, log.id())
                .filter(|r| r.child_session_id == target || r.path == target)
            {
                let receipt = pause::waiting(record);
                if found.as_ref().is_some_and(|prev| prev != &receipt) {
                    return Err(CoreError::Plan(
                        "ambiguous subagent receipt; verify child session id".into(),
                    ));
                }
                found = Some(receipt);
                continue;
            }
            let MessageSource::SubagentSettled {
                sender_session_id,
                summary,
                stop_reason,
            } = &input.source
            else {
                continue;
            };
            let Some(data) = input.message_id.strip_prefix("sub-settled-v2:") else {
                continue;
            };
            let Ok((id, path, parent_path, failed)) =
                serde_json::from_str::<(String, String, String, bool)>(data)
            else {
                continue;
            };
            if &id != sender_session_id || (id != target && path != target) {
                continue;
            }
            let receipt = SubagentSettledEvent {
                path,
                parent_path,
                failed,
                child_session_id: id,
                summary: summary.clone(),
                stop_reason: stop_reason.clone(),
            };
            if found.as_ref().is_some_and(|prev| {
                prev != &receipt
                    && !(prev.waiting() && prev.child_session_id == receipt.child_session_id)
            }) {
                return Err(CoreError::Plan(
                    "ambiguous subagent receipt; verify child session id".into(),
                ));
            }
            found = Some(receipt);
        }
    }
    Ok(found)
}

impl HarnessRuntime {
    pub(super) async fn parent_history(
        &self,
        sid: &str,
        tenant: Option<&str>,
    ) -> CoreResult<SessionLog> {
        let before = match tenant {
            Some(t) => Some(self.verify_session_tenant(sid, t).await?),
            None => self.persistence.read_header(sid).await?,
        };
        let log = self.load_session(sid).await?;
        let after = self.persistence.read_header(sid).await?;
        let identity = |h: SessionHeader| (h.tenant_id, h.created_at_ms, h.visibility);
        if before.map(identity) != after.map(identity) {
            return Err(CoreError::Storage(
                "parent session changed during recovery".into(),
            ));
        }
        Ok(log)
    }

    pub(in crate::runtime) async fn stored_child_receipt(
        &self,
        sid: &str,
        target: &str,
        tenant: Option<&str>,
    ) -> CoreResult<Option<SubagentSettledEvent>> {
        let mut result = settlement(&self.parent_history(sid, tenant).await?, target)?;
        if let Some(receipt) = &mut result {
            self.reconcile_child_end(sid, tenant, receipt).await?;
        }
        Ok(result)
    }
}

// A new user input opens a new task. Within one task the same successful
// spawn is an immutable receipt, even after a new model-generated call ID.
pub(in crate::runtime) fn previous_spawn(
    log: &SessionLog,
    req: &SubagentSpawnRequest,
) -> CoreResult<Option<SubagentSpawnOutcome>> {
    use std::collections::BTreeMap;
    let mut results = BTreeMap::new();
    for event in log
        .iter_events()
        .rev()
        .take_while(|e| e.seq >= log.inherited_event_count())
    {
        match &event.payload {
            SessionEventPayload::InboxSpliced {
                target: InboxTarget::NextTurn,
                inserted,
                ..
            } if inserted
                .iter()
                .any(|input| input.source == MessageSource::User) =>
            {
                break
            }
            SessionEventPayload::UserMessage {
                source: MessageSource::User,
                ..
            } => break,
            SessionEventPayload::ToolResult {
                turn,
                step,
                call_id,
                is_error: false,
                content,
                ..
            } => {
                results.insert((turn, step, call_id), content);
            }
            SessionEventPayload::ToolCall {
                turn,
                step,
                call_id,
                name,
                raw_arguments,
            } if name == SPAWN_SUBAGENT_TOOL && req.matches_arguments(raw_arguments) => {
                let Some(content) = results.get(&(turn, step, call_id)) else {
                    continue;
                };
                let unknown = || {
                    CoreError::Tool(
                        "Subagent receipt unavailable; verify original execution".into(),
                    )
                };
                let [ContentBlock::Text { text }] = content.as_slice() else {
                    return Err(unknown());
                };
                let mut outcome: SubagentSpawnOutcome =
                    serde_json::from_str(text).map_err(|_| unknown())?;
                if SubagentSettledEvent::is_pause(&outcome.reason) {
                    outcome.status = "awaiting_human".into();
                    outcome.final_text = None;
                }
                if matches!(outcome.status.as_str(), "active" | "awaiting_human") {
                    if let Some(receipt) = settlement(log, &outcome.child_session_id)? {
                        outcome = settled_spawn_outcome(
                            outcome.child_session_id,
                            outcome.path,
                            outcome.preset_id,
                            outcome.turn,
                            outcome.steps_executed,
                            receipt,
                        );
                    } else if outcome.status == "active" {
                        outcome.status = "unknown".into();
                        outcome.reason = "verify_original_execution".into();
                    }
                }
                return Ok(Some(outcome));
            }
            _ => {}
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn same_request_after_result_loss_recovers_the_child_even_with_another_call_id() {
        let mut log = SessionLog::new("parent");
        let args = json!({"prompt":"write","external_backend":"peer"});
        let intent = |id: &str| SessionEventPayload::ToolCall {
            turn: 1,
            step: 1,
            call_id: id.into(),
            name: SPAWN_SUBAGENT_TOOL.into(),
            raw_arguments: args.to_string(),
        };
        log.append(intent("first"), 1, None, vec![], "g", false)
            .unwrap();
        let receipt = json!({"child_session_id":"sub-one","path":"lead/worker","status":"active",
            "preset_id":"peer","turn":0,"steps_executed":0,"reason":"running","summary":null});
        log.append(
            SessionEventPayload::ToolResult {
                turn: 1,
                step: 1,
                call_id: "first".into(),
                is_error: false,
                content: vec![ContentBlock::Text {
                    text: receipt.to_string(),
                }],
                error: None,
                meta: None,
            },
            2,
            Some(agistack_core::agent::session::SurfaceOp::Append),
            vec![],
            "g",
            false,
        )
        .unwrap();
        log.append(intent("second"), 3, None, vec![], "g", false)
            .unwrap();
        let mut req = SubagentSpawnRequest::simple("parent", "write", None, 1);
        req.mode = SubagentMode::External;
        req.external_backend = Some("peer".into());
        let prior = previous_spawn(&log, &req).unwrap().unwrap();
        assert_eq!(prior.child_session_id, "sub-one");
        assert_eq!(prior.status, "unknown");
        req.prompt = "different".into();
        assert!(previous_spawn(&log, &req).unwrap().is_none());
    }

    #[test]
    fn missing_external_confirmation_never_reports_definite_failure() {
        let receipt = SubagentSettledEvent {
            child_session_id: "sub-1".into(),
            path: "lead/worker".into(),
            parent_path: "lead".into(),
            summary: "verify result".into(),
            failed: true,
            stop_reason: "provider_error".into(),
        };
        let result = settled_spawn_outcome(
            "sub-1".into(),
            "lead/worker".into(),
            "peer".into(),
            1,
            0,
            receipt,
        );
        assert_eq!(result.status, "unknown");
    }
}
