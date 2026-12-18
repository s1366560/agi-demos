//! Event-driven lifecycle emission from Bot bridges to `HostEventBus`.
use agistack_bot_protocol::{
    BotApproval, BotApprovalKind, BotDomainEvent, BotEventPayload, BotFileChange,
    TOPIC_BRIDGE_EVENT_V2,
};
use agistack_plugin_sdk::native::{PrincipalContext, ScopedHostApi};
use serde_json::Value;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

static EVENT_SEQ: AtomicI64 = AtomicI64::new(1);

#[derive(Clone)]
pub(crate) struct EventContext {
    pub host: ScopedHostApi,
    pub principal: PrincipalContext,
    pub source: String,
    pub delegation_key: String,
    pub conversation_id: String,
    pub root_task_id: String,
    pub parent_task_id: Option<String>,
    pub task_id: String,
    pub target: String,
}

impl EventContext {
    pub fn can_publish(&self) -> bool {
        self.host
            .require_capability(
                &self.principal.tenant_id,
                &format!("event:publish:{TOPIC_BRIDGE_EVENT_V2}"),
            )
            .is_ok()
    }

    pub async fn emit(&self, stage: &str, payload: BotEventPayload) {
        if !self.can_publish() {
            return;
        }
        let seq = EVENT_SEQ.fetch_add(1, Ordering::Relaxed);
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let event = BotDomainEvent {
            event_id: Uuid::new_v4().to_string(),
            seq,
            idempotency_key: format!("{}:{}:{}", self.delegation_key, stage, seq),
            correlation_id: if self.root_task_id.is_empty() {
                self.task_id.clone()
            } else {
                self.root_task_id.clone()
            },
            causation_id: Some(self.delegation_key.clone()),
            conversation_id: self.conversation_id.clone(),
            task_id: self.task_id.clone(),
            parent_task_id: self.parent_task_id.clone(),
            target: self.target.clone(),
            source: self.source.clone(),
            timestamp_ms: now_ms,
            payload,
        };
        if let Ok(body) = serde_json::to_value(&event) {
            let _ = self
                .host
                .events_publish(&self.principal, TOPIC_BRIDGE_EVENT_V2, body)
                .await;
        }
    }

    pub async fn track(&self, mut watch_rx: tokio::sync::watch::Receiver<Value>) {
        use super::{HEARTBEAT_INTERVAL, HEARTBEAT_LEASE_MS};
        let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                changed = watch_rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let val = watch_rx.borrow_and_update().clone();
                    self.emit_progress_value(&val).await;
                }
                _ = ticker.tick() => {
                    let now_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as i64;
                    let summary = watch_rx
                        .borrow()
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .chars()
                        .take(240)
                        .collect::<String>();
                    self
                        .emit_heartbeat(now_ms + HEARTBEAT_LEASE_MS, summary)
                        .await;
                }
            }
        }
    }

    pub async fn emit_accepted(&self) {
        self.emit(
            "accepted",
            BotEventPayload::TaskAccepted {
                delegation_key: self.delegation_key.clone(),
                worker_owner: None,
            },
        )
        .await;
    }

    pub async fn emit_heartbeat(&self, lease_until_ms: i64, summary: String) {
        self.emit(
            "heartbeat",
            BotEventPayload::TaskHeartbeat {
                delegation_key: self.delegation_key.clone(),
                lease_until_ms,
                summary,
            },
        )
        .await;
    }

    pub async fn emit_progress_value(&self, value: &Value) {
        let status = value["status"].as_str().unwrap_or("");
        let text = value["text"].as_str().unwrap_or_default().to_string();
        match status {
            "waiting_approval" => {
                let approval_id = value["approval_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let kind = match value["approval_kind"].as_str() {
                    Some("question") => BotApprovalKind::Question,
                    Some("peer") => BotApprovalKind::Peer,
                    _ => BotApprovalKind::Unknown,
                };
                self.emit(
                    &format!("approval:{approval_id}"),
                    BotEventPayload::TaskApprovalRequired {
                        approval_id,
                        text,
                        approval: Some(BotApproval {
                            kind,
                            target: self.target.clone(),
                            ..Default::default()
                        }),
                        changes: parse_changes(value),
                    },
                )
                .await;
            }
            "running" if !text.trim().is_empty() => {
                self.emit(
                    "progress",
                    BotEventPayload::TaskProgress {
                        text,
                        progress_code: None,
                        announce: false,
                    },
                )
                .await;
            }
            _ => {}
        }
    }

    pub async fn emit_terminal_value(&self, value: &Value, elapsed_ms: i64) {
        let status = value["status"].as_str().unwrap_or("unknown");
        let text = value["text"].as_str().unwrap_or_default().to_string();
        let code = value["code"].as_str().unwrap_or_default().to_string();
        let side_effects = value["side_effects_possible"].as_bool().unwrap_or(false);
        let (stage, payload) = match status {
            "completed" => (
                "completed",
                BotEventPayload::TaskCompleted {
                    result: text,
                    evidence: None,
                    changes: parse_changes(value),
                    tokens: 0,
                },
            ),
            "cancelled" => ("cancelled", BotEventPayload::TaskCancelled { reason: text }),
            "failed" => (
                "failed",
                BotEventPayload::TaskFailed {
                    code,
                    message: text,
                    retryable: !side_effects,
                    side_effects_possible: side_effects,
                },
            ),
            _ if code == "timeout" || text.to_ascii_lowercase().contains("timed out") => (
                "timeout",
                BotEventPayload::TaskTimedOut {
                    elapsed_ms,
                    side_effects_possible: true,
                },
            ),
            _ => (
                "orphaned",
                BotEventPayload::TaskOrphaned {
                    reason: if text.is_empty() {
                        "External worker stopped without a terminal receipt".into()
                    } else {
                        text
                    },
                    last_heartbeat_ms: Some(
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis() as i64,
                    ),
                    side_effects_possible: value["side_effects_possible"].as_bool().unwrap_or(true),
                },
            ),
        };
        self.emit(stage, payload).await;
    }
}

fn parse_changes(value: &Value) -> Option<Vec<BotFileChange>> {
    value
        .get("changes")
        .and_then(|v| serde_json::from_value::<Vec<BotFileChange>>(v.clone()).ok())
        .filter(|v| !v.is_empty())
}
