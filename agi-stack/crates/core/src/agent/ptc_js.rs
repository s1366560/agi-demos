//! Pure-Rust deterministic JS/TS subset evaluator for Portable PTC (ADR-0014).
//!
//! Executes locally inside `agistack-core` (including `wasm32-unknown-unknown`)
//! without spawning OS processes or using wall-clock timers.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::agent::ptc::{
    cap_ptc_output, PtcOutcome, PtcRequest, PtcRuntimePort, PtcToolCallRecord, PtcToolInvoker,
};
use crate::agent::ptc_js_syntax::{
    apply_binary, extract_balanced, is_ident, is_truthy, parse_array_push, parse_for_of_header,
    parse_promise_all, parse_tool_invocation, parse_var_decl, split_assignment,
    split_binary_rightmost, split_key_value, split_member_chain, split_statements, split_top_level,
    strip_outer_parens, strip_word_prefix, unquote_str, unwrap_entry_function, MemberAccess,
    ToolTarget,
};
use crate::ports::{CoreError, CoreResult};

#[derive(Debug, Default, Clone)]
pub struct PortableJsPtcRuntime;

impl PortableJsPtcRuntime {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl PtcRuntimePort for PortableJsPtcRuntime {
    fn runtime_name(&self) -> &'static str {
        "portable_js"
    }

    async fn execute(
        &self,
        request: &PtcRequest,
        invoker: &dyn PtcToolInvoker,
    ) -> CoreResult<PtcOutcome> {
        let mut env = BTreeMap::new();
        let (param_name, body) = unwrap_entry_function(&request.source);
        if let Some(arg) = param_name {
            env.insert(arg, request.input.clone());
        }
        env.insert("input".to_string(), request.input.clone());

        let allowed: BTreeSet<String> = request.allowed_tools.iter().cloned().collect();
        let mut vm = JsVm {
            env,
            allowed,
            invoker,
            max_fuel: request.quota.max_fuel.max(1),
            max_tool_calls: request.quota.max_tool_calls,
            fuel_used: 0,
            records: Vec::new(),
            program_id: &request.program_id,
        };

        let result = vm.exec_block(&body).await?;
        let raw_out = match result {
            ExecControl::Return(v) => v,
            ExecControl::Continue => vm.env.get("result").cloned().unwrap_or(Value::Null),
        };
        let (output, output_truncated) = cap_ptc_output(raw_out, request.quota.max_output_bytes);
        Ok(PtcOutcome {
            output,
            output_truncated,
            tool_calls_used: vm.records.len(),
            fuel_used: vm.fuel_used,
            tool_records: vm.records,
            spill_id: None,
        })
    }
}

enum ExecControl {
    Continue,
    Return(Value),
}

struct JsVm<'a> {
    env: BTreeMap<String, Value>,
    allowed: BTreeSet<String>,
    invoker: &'a dyn PtcToolInvoker,
    max_fuel: u64,
    max_tool_calls: usize,
    fuel_used: u64,
    records: Vec<PtcToolCallRecord>,
    program_id: &'a str,
}

impl<'a> JsVm<'a> {
    fn charge_fuel(&mut self, units: u64) -> CoreResult<()> {
        self.fuel_used = self.fuel_used.saturating_add(units);
        if self.fuel_used > self.max_fuel {
            return Err(CoreError::Tool(format!(
                "PTC_FUEL_EXHAUSTED: used={} limit={}",
                self.fuel_used, self.max_fuel
            )));
        }
        Ok(())
    }

    fn exec_block<'b>(
        &'b mut self,
        src: &'b str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = CoreResult<ExecControl>> + Send + 'b>>
    {
        Box::pin(async move {
            for stmt in split_statements(src) {
                self.charge_fuel(1)?;
                let trimmed = stmt.trim();
                if trimmed.is_empty() || trimmed.starts_with("//") {
                    continue;
                }
                if let Some(ret_expr) = strip_word_prefix(trimmed, "return") {
                    let val = if ret_expr.is_empty() {
                        Value::Null
                    } else {
                        self.eval_expr(ret_expr).await?
                    };
                    return Ok(ExecControl::Return(val));
                }
                if let Some(ctrl) = self.try_exec_control(trimmed).await? {
                    if let ExecControl::Return(v) = ctrl {
                        return Ok(ExecControl::Return(v));
                    }
                    continue;
                }
                if let Some((var, expr)) = parse_var_decl(trimmed) {
                    let val = self.eval_expr(expr).await?;
                    self.env.insert(var.to_string(), val);
                    continue;
                }
                if let Some((target, item_expr)) = parse_array_push(trimmed) {
                    let item = self.eval_expr(item_expr).await?;
                    match self.env.get_mut(target) {
                        Some(Value::Array(arr)) => arr.push(item),
                        _ => {
                            return Err(CoreError::Tool(format!(
                                "cannot push onto non-array binding '{target}'"
                            )));
                        }
                    }
                    continue;
                }
                if let Some((lhs, rhs)) = split_assignment(trimmed) {
                    let val = self.eval_expr(rhs).await?;
                    self.env.insert(lhs.to_string(), val);
                    continue;
                }
                let _ = self.eval_expr(trimmed).await?;
            }
            Ok(ExecControl::Continue)
        })
    }

    async fn try_exec_control(&mut self, stmt: &str) -> CoreResult<Option<ExecControl>> {
        if let Some(rest) = stmt.strip_prefix("if") {
            let after = rest.trim_start();
            if after.starts_with('(') {
                let (cond_src, after_cond) = extract_balanced(after, '(', ')')?;
                let (then_body, after_then) = extract_balanced(after_cond.trim_start(), '{', '}')?;
                let cond = is_truthy(&self.eval_expr(cond_src).await?);
                if cond {
                    return self.exec_block(then_body).await.map(Some);
                }
                let rem = after_then.trim_start();
                if let Some(else_rest) = rem.strip_prefix("else") {
                    let (else_body, _) = extract_balanced(else_rest.trim_start(), '{', '}')?;
                    return self.exec_block(else_body).await.map(Some);
                }
                return Ok(Some(ExecControl::Continue));
            }
        }
        if let Some(rest) = stmt.strip_prefix("for") {
            let after = rest.trim_start();
            if after.starts_with('(') {
                let (head, after_head) = extract_balanced(after, '(', ')')?;
                let (body, _) = extract_balanced(after_head.trim_start(), '{', '}')?;
                if let Some((var, iter_expr)) = parse_for_of_header(head) {
                    let iterable = self.eval_expr(iter_expr).await?;
                    let items = iterable.as_array().cloned().unwrap_or_default();
                    for item in items {
                        self.charge_fuel(1)?;
                        self.env.insert(var.to_string(), item);
                        if let ExecControl::Return(v) = self.exec_block(body).await? {
                            return Ok(Some(ExecControl::Return(v)));
                        }
                    }
                    return Ok(Some(ExecControl::Continue));
                }
            }
        }
        if let Some(rest) = stmt.strip_prefix("while") {
            let after = rest.trim_start();
            if after.starts_with('(') {
                let (cond_src, after_cond) = extract_balanced(after, '(', ')')?;
                let (body, _) = extract_balanced(after_cond.trim_start(), '{', '}')?;
                loop {
                    self.charge_fuel(1)?;
                    if !is_truthy(&self.eval_expr(cond_src).await?) {
                        break;
                    }
                    if let ExecControl::Return(v) = self.exec_block(body).await? {
                        return Ok(Some(ExecControl::Return(v)));
                    }
                }
                return Ok(Some(ExecControl::Continue));
            }
        }
        Ok(None)
    }

    fn eval_expr<'b>(
        &'b mut self,
        raw: &'b str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = CoreResult<Value>> + Send + 'b>> {
        Box::pin(async move {
            self.charge_fuel(1)?;
            let expr = strip_outer_parens(raw.trim());
            if expr.is_empty() {
                return Ok(Value::Null);
            }
            if let Some(inner) = strip_word_prefix(expr, "await") {
                return self.eval_expr(inner).await;
            }
            if let Some(arg) = parse_promise_all(expr) {
                return self.eval_expr(arg).await;
            }
            for ops in [
                vec!["||"],
                vec!["&&"],
                vec!["===", "!==", "==", "!="],
                vec!["<=", ">=", "<", ">"],
                vec!["+", "-"],
                vec!["*"],
            ] {
                if let Some((lhs, op, rhs)) = split_binary_rightmost(expr, &ops) {
                    let lv = self.eval_expr(lhs).await?;
                    let rv = self.eval_expr(rhs).await?;
                    return Ok(apply_binary(op, lv, rv));
                }
            }
            if let Some(inner) = expr.strip_prefix('!') {
                let v = self.eval_expr(inner).await?;
                return Ok(Value::Bool(!is_truthy(&v)));
            }
            if let Some((tool, arg_expr)) = parse_tool_invocation(expr) {
                let tool_name = match tool {
                    ToolTarget::Literal(name) => name.to_string(),
                    ToolTarget::Expr(e) => self
                        .eval_expr(e)
                        .await?
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                };
                let args = if arg_expr.trim().is_empty() {
                    json!({})
                } else {
                    self.eval_expr(arg_expr).await?
                };
                return self.call_tool(&tool_name, args).await;
            }
            if expr.starts_with('[') && expr.ends_with(']') {
                let inner = &expr[1..expr.len() - 1];
                let mut items = Vec::new();
                for part in split_top_level(inner, ',') {
                    if !part.trim().is_empty() {
                        items.push(self.eval_expr(part).await?);
                    }
                }
                return Ok(Value::Array(items));
            }
            if expr.starts_with('{') && expr.ends_with('}') {
                let inner = &expr[1..expr.len() - 1];
                let mut map = serde_json::Map::new();
                for part in split_top_level(inner, ',') {
                    let p = part.trim();
                    if p.is_empty() {
                        continue;
                    }
                    if let Some((k, v)) = split_key_value(p) {
                        let key = unquote_str(k.trim()).unwrap_or_else(|| k.trim().to_string());
                        map.insert(key, self.eval_expr(v).await?);
                    } else if is_ident(p) {
                        let val = self.env.get(p).cloned().unwrap_or(Value::Null);
                        map.insert(p.to_string(), val);
                    }
                }
                return Ok(Value::Object(map));
            }
            if let Some(s) = unquote_str(expr) {
                return Ok(Value::String(s));
            }
            match expr {
                "null" | "undefined" => return Ok(Value::Null),
                "true" => return Ok(Value::Bool(true)),
                "false" => return Ok(Value::Bool(false)),
                _ => {}
            }
            if let Ok(n) = expr.parse::<i64>() {
                return Ok(json!(n));
            }
            if let Ok(f) = expr.parse::<f64>() {
                return Ok(json!(f));
            }
            self.eval_member_chain(expr).await
        })
    }

    async fn eval_member_chain(&mut self, expr: &str) -> CoreResult<Value> {
        let mut parts = split_member_chain(expr);
        if parts.is_empty() {
            return Err(CoreError::Tool(format!("invalid PTC expression: {expr}")));
        }
        let root = match parts.remove(0) {
            MemberAccess::Prop(r) => r,
            MemberAccess::Index(_) => return Ok(Value::Null),
        };
        let mut cur = if let Some(val) = self.env.get(root) {
            val.clone()
        } else if root == "tools" {
            Value::Null
        } else {
            return Ok(Value::Null);
        };
        for access in parts {
            match access {
                MemberAccess::Prop(p) => {
                    if p == "length" {
                        cur = match &cur {
                            Value::Array(a) => json!(a.len()),
                            Value::String(s) => json!(s.chars().count()),
                            Value::Object(o) => json!(o.len()),
                            _ => json!(0),
                        };
                    } else {
                        cur = cur.get(p).cloned().unwrap_or(Value::Null);
                    }
                }
                MemberAccess::Index(idx_expr) => {
                    let idx_val = self.eval_expr(idx_expr).await?;
                    cur = if let Some(idx) = idx_val.as_u64() {
                        cur.get(idx as usize).cloned().unwrap_or(Value::Null)
                    } else if let Some(key) = idx_val.as_str() {
                        cur.get(key).cloned().unwrap_or(Value::Null)
                    } else {
                        Value::Null
                    };
                }
            }
        }
        Ok(cur)
    }

    async fn call_tool(&mut self, tool: &str, arguments: Value) -> CoreResult<Value> {
        if !self.allowed.is_empty() && !self.allowed.contains(tool) {
            return Err(CoreError::Tool(format!("PTC_TOOL_NOT_ALLOWED: {tool}")));
        }
        if self.records.len() >= self.max_tool_calls {
            return Err(CoreError::Tool(format!(
                "PTC_TOOL_CALL_LIMIT: exceeded max_tool_calls={}",
                self.max_tool_calls
            )));
        }
        let call_id = format!("{}-{}", self.program_id, self.records.len() + 1);
        let record = self.invoker.invoke_tool(&call_id, tool, arguments).await?;
        let out = record.output.clone();
        self.records.push(record);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ptc::{PtcQuota, PtcRequest, ToolPtcDispatch};
    use crate::agent::tool_pipeline::SpillPolicyConfig;
    use crate::agent::tool_pipeline::{ToolExecutionPipeline, ToolStep};
    use crate::ports::ToolHost;
    use crate::tool_definition::ToolDefinition;

    struct CatalogHost;
    #[async_trait]
    impl ToolHost for CatalogHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["search".into(), "inspect".into(), "write_secret".into()]
        }
        async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
            match tool {
                "search" => Ok(json!({"items": [{"id": "a"}, {"id": "b"}]}).to_string()),
                "inspect" => Ok(json!({"inspected": input_json}).to_string()),
                _ => Ok(json!({"ok": true}).to_string()),
            }
        }
    }

    #[test]
    fn portable_js_chains_tools_and_enforces_fuel_count_and_allowlist() {
        let rt = PortableJsPtcRuntime::new();
        let pipe = ToolExecutionPipeline::new(SpillPolicyConfig::default());
        let step = ToolStep::from_definitions(
            vec![
                ToolDefinition::new("search", "search", json!({})),
                ToolDefinition::new("inspect", "inspect", json!({})),
            ],
            &["search", "inspect"],
        );
        let dispatch = ToolPtcDispatch::new(
            "sess-ptc",
            &pipe,
            &step,
            &CatalogHost,
            None,
            &["search".into(), "inspect".into()],
            8,
        );

        let req = PtcRequest {
            program_id: "p1".into(),
            source: r#"
                async function main(args) {
                    const res = await tools.search({ q: args.query });
                    const out = [];
                    for (const item of res.items) {
                        const detail = await callTool("inspect", { id: item.id });
                        out.push(detail);
                    }
                    const pair = await Promise.all([
                        tools.inspect({ id: "x" }),
                        tools.inspect({ id: "y" })
                    ]);
                    return { count: out.length, pairCount: pair.length };
                }
            "#
            .into(),
            input: json!({"query": "docs"}),
            allowed_tools: vec!["search".into(), "inspect".into()],
            quota: PtcQuota::default(),
        };
        let outcome = futures::executor::block_on(rt.execute(&req, &dispatch)).unwrap();
        assert_eq!(outcome.tool_calls_used, 5);
        assert_eq!(outcome.output["count"], 2);
        assert_eq!(outcome.output["pairCount"], 2);

        let runaway = PtcRequest {
            program_id: "p-loop".into(),
            source: "while (true) { let x = 1; }".into(),
            input: Value::Null,
            allowed_tools: vec![],
            quota: PtcQuota {
                max_fuel: 25,
                ..PtcQuota::default()
            },
        };
        let err = futures::executor::block_on(rt.execute(&runaway, &dispatch)).unwrap_err();
        assert!(err.to_string().contains("PTC_FUEL_EXHAUSTED"));

        let denied = PtcRequest {
            program_id: "p-deny".into(),
            source: "return await tools.write_secret({});".into(),
            input: Value::Null,
            allowed_tools: vec!["search".into()],
            quota: PtcQuota::default(),
        };
        let err2 = futures::executor::block_on(rt.execute(&denied, &dispatch)).unwrap_err();
        assert!(err2.to_string().contains("PTC_TOOL_NOT_ALLOWED"));
    }
}
