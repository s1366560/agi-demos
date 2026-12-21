//! A reservation precedes every supervisor request. A retry never regenerates the
//! main step, repeats routing or grants authority to execute a tool.
use super::*;
use crate::agent::{
    doom_loop::{SupervisorAttempt, SupervisorVerdict},
    session::{RequestContext, TokenUsage},
    types::TranscriptEntry,
};
use crate::ports::CoreError;
use futures::future::{select, Either};

const MAX_ATTEMPTS: u32 = 6;
const WINDOW_MS: u64 = 120_000;
const ATTEMPT_MS: u64 = 60_000;
const TIMEOUT: &str = "SUPERVISOR_TIMEOUT";
const CANCELLED: &str = "SUPERVISOR_CANCELLED";
const DENIED: &str = "SUPERVISOR_ACCESS_DENIED";

struct Failure {
    code: &'static str,
    retry_ms: Option<u64>,
}

impl Failure {
    fn permanent(code: &'static str) -> Self {
        Self {
            code,
            retry_ms: None,
        }
    }

    fn classify(error: &CoreError, attempt: u32) -> Self {
        if error.is_cancelled() {
            return Self::permanent(CANCELLED);
        }
        let backoff = 250u64 << (attempt - 1);
        let retry = |code| Self {
            code,
            retry_ms: Some(backoff),
        };
        let msg = match error {
            CoreError::ModelNetwork(e) if e.code == "dns_error" => {
                return retry("SUPERVISOR_TRANSPORT_FAILED")
            }
            CoreError::Llm(msg) => msg,
            _ => return Self::permanent(DENIED),
        };
        let (code, detail) = msg.split_once(':').unwrap_or((msg, ""));
        match code {
            "FIRST_TOKEN_TIMEOUT" | "STREAM_IDLE_TIMEOUT" | TIMEOUT => retry(TIMEOUT),
            "CONNECT_FAILED" | "TRANSPORT_FAILED" | "STREAM_INTERRUPTED" => {
                retry("SUPERVISOR_TRANSPORT_FAILED")
            }
            "PROVIDER_FAILURE"
                if detail
                    .trim()
                    .strip_prefix("HTTP ")
                    .and_then(|s| s.parse::<u16>().ok())
                    .is_some_and(|status| matches!(status, 408 | 425 | 500..=599)) =>
            {
                retry("SUPERVISOR_PROVIDER_FAILURE")
            }
            "RATE_LIMITED" => {
                let hint = detail
                    .trim()
                    .strip_prefix("retry_after_ms=")
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or_default();
                Self {
                    code: "SUPERVISOR_RATE_LIMITED",
                    retry_ms: Some(hint.max(backoff)),
                }
            }
            "SUPERVISOR_TRUNCATED" | "OUTPUT_LIMIT" => retry("SUPERVISOR_TRUNCATED"),
            "EMPTY_RESPONSE" | "SUPERVISOR_MISSING_VERDICT" => retry("SUPERVISOR_MISSING_VERDICT"),
            "SUPERVISOR_MULTIPLE_VERDICTS" => retry("SUPERVISOR_MULTIPLE_VERDICTS"),
            "INVALID_STREAM" | "INCOMPLETE_TOOL_CALL" | "SUPERVISOR_INVALID_VERDICT" => {
                retry("SUPERVISOR_INVALID_VERDICT")
            }
            "AUTH_ERROR" => Self::permanent("SUPERVISOR_AUTH_ERROR"),
            "INSUFFICIENT_QUOTA" => Self::permanent("SUPERVISOR_INSUFFICIENT_QUOTA"),
            "CONTEXT_WINDOW_EXCEEDED" => Self::permanent("SUPERVISOR_CONTEXT_WINDOW_EXCEEDED"),
            "SUPERVISOR_ROUTE_UNAVAILABLE" => Self::permanent("SUPERVISOR_ROUTE_UNAVAILABLE"),
            "SUPERVISOR_REFUSAL" => Self::permanent("SUPERVISOR_REFUSAL"),
            "TLS_FAILED" => Self::permanent(DENIED),
            _ => Self::permanent("SUPERVISOR_PROVIDER_FAILURE"),
        }
    }
}

pub(super) struct Evaluation {
    pub started_ms: u64,
    pub deadline_ms: u64,
    pub attempt: u32,
    pub truncations: u32,
    pub format_errors: u32,
    pub code: Option<&'static str>,
    pub exhausted: bool,
    pub usage: Option<TokenUsage>,
    pub verdict: Option<SupervisorVerdict>,
}

impl Evaluation {
    pub fn new(now: u64) -> Self {
        Self {
            started_ms: now,
            deadline_ms: now.saturating_add(WINDOW_MS),
            attempt: 0,
            truncations: 0,
            format_errors: 0,
            code: None,
            exhausted: false,
            usage: None,
            verdict: None,
        }
    }

    pub fn cancelled(&self) -> bool {
        self.code == Some(CANCELLED)
    }

    pub fn stop(&mut self, code: &'static str, exhausted: bool) {
        self.code = Some(code);
        self.exhausted = exhausted;
        self.verdict = None;
    }

    fn charge(&mut self, usage: TokenUsage) {
        let total = self.usage.get_or_insert_with(TokenUsage::default);
        total.prompt_tokens = total.prompt_tokens.saturating_add(usage.prompt_tokens);
        total.completion_tokens = total
            .completion_tokens
            .saturating_add(usage.completion_tokens);
        total.cached_tokens = total.cached_tokens.saturating_add(usage.cached_tokens);
        total.cache_write_tokens = total
            .cache_write_tokens
            .saturating_add(usage.cache_write_tokens);
    }
}

pub(super) struct Evidence<'a> {
    pub supervisor: &'a dyn SupervisorPort,
    pub transcript: &'a [TranscriptEntry],
    pub target: &'a RequestContext,
    pub trigger: TriggerReason,
    pub step: u32,
    pub original_step: u32,
}

impl AgentLoopDriver<'_> {
    pub(super) fn review_allowed(
        &self,
        cancel: Option<&LoopCancellation>,
        state: &mut Evaluation,
    ) -> bool {
        if cancel.is_some_and(LoopCancellation::is_cancelled) {
            state.stop(CANCELLED, false);
        } else if self.hooks.check_model_attempt().is_err() {
            state.stop(DENIED, false);
        } else if self.now_ms() >= state.deadline_ms {
            state.stop(TIMEOUT, true);
        } else {
            return true;
        }
        false
    }

    pub(super) async fn evaluate(
        &self,
        session: &mut SessionLog,
        options: &TurnRunOptions<'_>,
        evidence: Evidence<'_>,
        state: &mut Evaluation,
        tracker: &mut CostTracker,
    ) -> CoreResult<()> {
        let mut retry_at: Option<u64> = None;
        let cancel = options.cancel;
        for attempt in 1..=MAX_ATTEMPTS {
            if !self.review_allowed(cancel, state) {
                break;
            }
            session.append(
                SessionEventPayload::PluginCustom {
                    plugin_id: RUNTIME.into(),
                    event_type: ATTEMPT.into(),
                    payload: serde_json::json!({
                        "turn":options.turn, "step":evidence.step, "trigger":evidence.trigger,
                        "attempt":attempt, "deadline_ms":state.deadline_ms, "started_ms":state.started_ms,
                        "code":state.code, "retry_at_ms":retry_at, "usage":state.usage,
                        "truncations":state.truncations, "format_errors":state.format_errors,
                    }),
                },
                self.now_ms(),None,vec![],options.generation_digest,true,
            )?;
            self.hooks
                .on_session_progress(session, options.turn, evidence.step)
                .await?;
            if let Some(at) = retry_at {
                let wait = at.saturating_sub(self.now_ms());
                if wait > 0 {
                    let Some(timer) = self.clock.timer_ms(wait) else {
                        break;
                    };
                    if let Some(token) = cancel {
                        if token.until_cancelled(timer).await.is_none() {
                            state.stop(CANCELLED, false);
                            break;
                        }
                    } else {
                        timer.await;
                    }
                }
            }
            if !self.review_allowed(cancel, state) {
                break;
            }
            state.attempt = attempt;
            let deadline = state
                .deadline_ms
                .min(self.now_ms().saturating_add(ATTEMPT_MS));
            let mut usage = None;
            let evaluation = async {
                let request = SupervisorAttempt {
                    reason: evidence.trigger,
                    round: u64::from(evidence.original_step),
                    transcript: evidence.transcript,
                    turn: options.turn,
                    attempt,
                    target: evidence.target,
                    cancel,
                    usage: &mut usage,
                    truncations: state.truncations,
                    format_errors: state.format_errors,
                };
                let review = evidence.supervisor.review_attempt(request);
                let Some(timer) = self.clock.timer_ms(deadline.saturating_sub(self.now_ms()))
                else {
                    return review.await;
                };
                match select(review, timer).await {
                    Either::Left((result, _)) => result,
                    Either::Right(_) => Err(CoreError::Llm(TIMEOUT.into())),
                }
            };
            let result = match cancel {
                Some(token) => token.until_cancelled(evaluation).await,
                None => Some(evaluation.await),
            };
            if let Some(usage) = usage {
                tracker.add_tokens(usage.prompt_tokens.saturating_add(usage.completion_tokens));
                state.charge(usage);
            }
            if result
                .as_ref()
                .is_none_or(|r| r.as_ref().is_err_and(|e| e.is_cancelled()))
            {
                state.stop(CANCELLED, false);
                break;
            }
            if !self.review_allowed(cancel, state) {
                break;
            }
            let now = self.now_ms();
            let failure = match result {
                _ if now >= deadline => Failure::classify(&CoreError::Llm(TIMEOUT.into()), attempt),
                Some(Ok(verdict)) => {
                    state.code = None;
                    state.verdict = Some(verdict);
                    break;
                }
                Some(Err(error)) => Failure::classify(&error, attempt),
                None => break,
            };
            match failure.code {
                "SUPERVISOR_TRUNCATED" => state.truncations += 1,
                "SUPERVISOR_MISSING_VERDICT"
                | "SUPERVISOR_MULTIPLE_VERDICTS"
                | "SUPERVISOR_INVALID_VERDICT" => state.format_errors += 1,
                _ => (),
            }
            state.code = Some(failure.code);
            let Some(delay) = failure.retry_ms else {
                break;
            };
            if evidence.trigger == TriggerReason::CostCeiling || tracker.batch_denied() {
                break;
            }
            let at = now.saturating_add(delay);
            if attempt == MAX_ATTEMPTS || at >= state.deadline_ms {
                state.exhausted = true;
                break;
            }
            retry_at = Some(at);
        }
        Ok(())
    }
}
