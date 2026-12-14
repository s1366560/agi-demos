//! The template, decision schema and rendered prompt all compete with output.
//! Tokenizers count text exactly for matched models. Provider framing remains
//! estimated until the actual input/output counters arrive with the decision.
use super::*;
use tiktoken_rs::{bpe_for_model, model::get_context_size, CoreBPE};

pub(super) const OVERFLOW: &str = "Required context exceeds the available model or task budget. Use a shorter request or increase the budget for a new request.";
pub(super) struct Meter {
    bpe: Option<&'static CoreBPE>,
    proxy: bool,
    pub limit: usize,
    pub reserve: usize,
    pub ceiling: usize,
}

impl Meter {
    pub fn new(b: &BotDefinition, used: u32, ceiling: usize) -> Self {
        let model = b.model.trim();
        let bpe = bpe_for_model(model).ok();
        // When no matching encoding ships, use a multilingual proxy with
        // headroom and a byte floor, never report this as model-exact.
        let proxy = bpe.is_none() && !model.is_empty();
        let bpe = if proxy {
            Some(tiktoken_rs::o200k_base_singleton())
        } else {
            bpe
        };
        let window = if b.context_tokens == 0 {
            16000
        } else {
            b.context_tokens as usize
        };
        let task = if b.token_budget == 0 {
            64000
        } else {
            b.token_budget as usize
        };
        let limit = window
            .min(get_context_size(model).unwrap_or(window))
            .min(task.saturating_sub(used as usize));
        Self {
            bpe,
            proxy,
            limit,
            reserve: ceiling.min(1024).min(limit / 4),
            ceiling,
        }
    }

    fn count(&self, s: &str) -> usize {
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
        let max = self.ceiling.min(self.limit - input);
        payload["max_tokens"] = json!(max);
        Ok(
            json!({"input_estimate":input,"max_output":max,"limit":self.limit,
            "meter": if self.proxy {"o200k_estimate_150pct"} else if self.bpe.is_some() {"model_bpe_plus_framing"} else {"utf8_upper_estimate"}}),
        )
    }
}
pub(super) fn fixed(payload: &mut Value, b: &BotDefinition, used: u32) -> Result<Value> {
    let m = Meter::new(
        b,
        used,
        payload["max_tokens"].as_u64().unwrap_or(1024) as usize,
    );
    let n = m.total(
        m.overhead(payload["system"].as_str().unwrap_or(""), &payload["tool"]),
        payload["prompt"].as_str().unwrap_or(""),
    );
    m.finish(payload, n)
}
