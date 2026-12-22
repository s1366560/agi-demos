//! The template, decision schema and rendered prompt all compete with output.
//! Tokenizers count text exactly for matched models. Provider framing remains
//! estimated until the actual input/output counters arrive with the decision.
use super::*;
use tiktoken_rs::{bpe_for_model, model::get_context_size, CoreBPE};

pub(super) const OVERFLOW: &str =
    "Required context exceeds the model window. Reduce the scope or adjust the context window.";
/// Only local preparation can stop a job at a checkpoint. A provider string
/// must never be interpreted as permission to repeat an inference.
#[derive(Debug)]
pub(crate) enum Failure {
    Block(BotBudgetBlock, Box<MeteringBinding>),
    Other(String),
}
impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}
impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self::Other(message.into())
    }
}
pub(crate) type Preparation<T> = std::result::Result<T, Failure>;

pub(super) struct Meter {
    bpe: Option<&'static CoreBPE>,
    proxy: bool,
    pub limit: usize,
    model_window: usize,
    pub reserve: usize,
    pub ceiling: usize,
}

impl Meter {
    pub fn new(b: &BotDefinition, ceiling: usize) -> Self {
        Self::with_model(b, ceiling, None)
    }
    pub fn with_model(b: &BotDefinition, ceiling: usize, resolved: Option<&str>) -> Self {
        let model = resolved.unwrap_or(&b.model).trim();
        let bpe = bpe_for_model(model).ok();
        // When no matching encoding ships, use a multilingual proxy with
        // headroom and a byte floor, never report this as model-exact.
        let proxy = bpe.is_none() && !model.is_empty();
        let bpe = if proxy {
            Some(tiktoken_rs::o200k_base_singleton())
        } else {
            bpe
        };
        let limit = Self::window(b, model);
        Self {
            bpe,
            proxy,
            limit,
            model_window: limit,
            reserve: ceiling.min(1024).min(limit / 4),
            ceiling,
        }
    }

    pub fn apply_limits(&mut self, binding: &MeteringBinding) {
        // Only a trusted model catalog may provide more completion space.
        // Never expand the amount of history or evidence sent to the model.
        if let Some(window) = binding.context_limit.filter(|n| *n > 0) {
            self.model_window = window;
            self.limit = self.limit.min(window);
        }
        if let Some(input) = binding.input_limit.filter(|n| *n > 0) {
            self.limit = self.limit.min(input);
        }
        if let Some(output) = binding.output_limit.filter(|n| *n > 0) {
            self.ceiling = self.ceiling.min(output);
        }
        self.reserve = self.reserve.min(self.ceiling).min(self.limit / 4);
    }

    // Resume runs in a storage transaction. Check the same limits without
    // constructing a tokenizer or touching the model provider.
    fn window(b: &BotDefinition, model: &str) -> usize {
        let window = if b.context_tokens == 0 {
            16000
        } else {
            b.context_tokens as usize
        };
        window.min(get_context_size(model).unwrap_or(window))
    }

    pub fn block(&self, input: usize, used: u32) -> Failure {
        Failure::Block(
            BotBudgetBlock {
                reason: "window".into(),
                limit: self.limit as u32,
                input_estimate: input.min(u32::MAX as usize) as u32,
                reserve: self.reserve as u32,
                used,
            },
            Box::default(),
        )
    }
    pub(super) fn count(&self, s: &str) -> usize {
        let tokens = self.bpe.map_or(s.len(), |b| b.count_ordinary(s));
        if self.proxy {
            (tokens + tokens.div_ceil(2))
                .max(s.len().div_ceil(3))
                .min(s.len())
        } else {
            tokens
        }
    }

    pub fn overhead(&self, system: &str, tool: &Value) -> usize {
        // Two messages, one structured function definition and provider wrappers.
        self.count(system) + self.count(&tool.to_string()) + 128
    }
    pub fn total(&self, overhead: usize, rendered: &str) -> usize {
        overhead + self.count(rendered)
    }
    pub fn fits(&self, input: usize) -> bool {
        input + self.reserve <= self.limit && input < self.limit
    }
    pub fn finish(&self, payload: &mut Value, input: usize) -> Result<Value> {
        if !self.fits(input) {
            return Err(OVERFLOW.into());
        }
        let max = self.ceiling.min(self.model_window - input);
        payload["max_tokens"] = json!(max);
        Ok(
            json!({"input_estimate":input,"max_output":max,"limit":self.limit,"model_window":self.model_window,
            "meter": if self.proxy {"o200k_estimate_150pct"} else if self.bpe.is_some() {"model_bpe_plus_framing"} else {"utf8_upper_estimate"}}),
        )
    }
}
pub(super) fn fixed(payload: &mut Value, b: &BotDefinition) -> Result<Value> {
    let m = Meter::new(b, payload["max_tokens"].as_u64().unwrap_or(1024) as usize);
    let n = m.total(
        m.overhead(payload["system"].as_str().unwrap_or(""), &payload["tool"]),
        payload["prompt"].as_str().unwrap_or(""),
    );
    m.finish(payload, n)
}

/// Read legacy checkpoints without generating or charging for the same
/// structured decision again. No new job creates this record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct BilledDecision {
    arguments: Value,
    revision: u32,
    tool_binding: Option<Value>,
}

impl Job {
    fn check_window_change(&self, live: &BotDefinition, block: &BotBudgetBlock) -> Result<()> {
        // Only reuse an actual failed preflight for the same input. An
        // explicit supplement invalidates the estimate until the next check.
        if block.input_estimate.saturating_add(block.reserve) <= block.limit
            || self
                .audit
                .iter()
                .rev()
                .take_while(|entry| entry["action"] != "context_limit")
                .any(|entry| entry["action"] == "budget_supplement")
        {
            return Ok(());
        }
        let model = self
            .context
            .metered_model
            .as_deref()
            .unwrap_or(&self.config.model);
        if Meter::window(live, model.trim()) > block.limit as usize {
            return Ok(());
        }
        Err("Insufficient context window. Increase the context window or narrow the scope before continuing.".into())
    }

    pub(super) fn consume_billed(&self, tools: &[Value]) -> Result<Value> {
        let saved = self
            .context
            .billed
            .as_ref()
            .ok_or("Missing saved decision")?;
        if saved.revision != self.context.revision {
            return Err("Saved decision was superseded".into());
        }
        if saved.arguments["action"] == "tool"
            && !tools.iter().any(|t| {
                t["name"] == saved.arguments["tool"]
                    && Some(&t["binding"]) == saved.tool_binding.as_ref()
            })
        {
            return Err("Tool or workspace changed since the model decision".into());
        }
        // Re-enter the normal validation/approval path with no new usage.
        Ok(json!({"arguments":saved.arguments}))
    }

    pub(crate) fn resume_budget(&mut self, account: &Account) -> Result<()> {
        let block = self
            .task
            .budget_block
            .as_ref()
            .ok_or("no budget checkpoint")?;
        if !account.valid(self) {
            return Err("Grant revoked".into());
        }
        let live = account.active(&self.task.bot_id)?;
        match (block.reason.as_str(), self.context.billed.as_ref()) {
            ("window", None) => self.check_window_change(live, block)?,
            // The previous cumulative cap no longer applies. Resume the
            // original phase, with its exact inputs and recorded usage.
            ("task", None) => {}
            ("billed", Some(saved)) if saved.revision == self.context.revision => {
                if saved.arguments["action"] == "tool"
                    && !saved.arguments["tool"]
                        .as_str()
                        .is_some_and(|name| account.permits_tool_for(self, live, name))
                {
                    return Err("Grant revoked".into());
                }
            }
            ("billed", _) => return Err("Saved decision missing or superseded".into()),
            _ => return Err("Invalid context checkpoint".into()),
        }
        self.config.context_tokens = live.context_tokens;
        self.audit.push(json!({"action":"resume_budget","reason":block.reason,"used":self.task.tokens,"at":now()}));
        if self.context.resume_review {
            self.set(BotState::Reviewing, Phase::Review);
        } else {
            self.set(BotState::Planning, Phase::Decide);
        }
        Ok(())
    }
}

impl Account {
    pub(crate) fn pause_budget(&mut self, job: &mut Job, block: &BotBudgetBlock) {
        let note = "Required context exceeds the model window. Progress is saved. Reduce the scope or adjust the context window to continue.";
        job.context.resume_review = job.phase == Phase::Review;
        job.audit
            .push(json!({"action":"context_limit","budget":block,"at":now()}));
        job.task.budget_block = Some(block.clone());
        job.set(BotState::WaitingInput, Phase::Idle);
        self.emit(job, BotKind::Input, note);
        self.wake_owner(job, note);
    }
}
