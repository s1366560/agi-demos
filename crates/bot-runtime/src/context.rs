//! Build model requests from scoped, typed sources. Keep trusted requirements
//! and mandatory proof separate from disposable chat and progress.
use super::*;
use reasoning::{allows_artifact, contract};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct RequestContext {
    // Missing on pre-upgrade jobs. Version 1 retains the old action set.
    pub template_generation: Option<u8>,
    pub origin: Option<String>,
    pub revision: u32,
    pub report: bool,
    pub pending_reminder: bool,
    pub pending_preference_zh: Option<bool>,
    pub guarded: bool,
    pub offered_tasks: Option<Vec<String>>,
    pub historical_peers: BTreeMap<String, i64>,
    pub untrusted_material: bool,
    pub sources: BTreeMap<usize, Source>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Source {
    kind: Kind,
    reference: Option<String>,
    revision: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    User,
    Coordinator,
    Peer,
    Tool,
    Approval,
    Reconciliation,
    Draft,
    Report,
    Status,
}

impl RequestContext {
    pub fn generation(&self) -> Result<u8> {
        match self.template_generation.unwrap_or(1) {
            v @ (1 | 2) => Ok(v),
            _ => Err("Unsupported Bot context template. Restore the compatible runtime.".into()),
        }
    }

    pub fn retry(&self) -> Self {
        Self {
            guarded: false,
            ..self.clone()
        }
    }
}

impl Job {
    pub(super) fn record(&mut self, kind: Kind, reference: Option<String>, text: String) {
        if matches!(kind, Kind::User | Kind::Coordinator) {
            self.context.revision = self.context.revision.saturating_add(1);
        }
        self.context.sources.insert(
            self.input.len(),
            Source {
                kind,
                reference,
                revision: self.context.revision,
            },
        );
        self.input.push(text);
    }

    fn context_inputs(&self) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
        let mut requirements = Vec::new();
        let mut evidence = Vec::new();
        let mut optional = Vec::new();
        for (index, text) in self.input.iter().enumerate() {
            let Some(source) = self.context.sources.get(&index) else {
                // Old string updates have no reliable source identity.
                evidence.push(json!({"source":"legacy_untrusted","text":text}));
                continue;
            };
            let item = json!({"source":source.kind,"reference":source.reference,"revision":source.revision,"text":text});
            match source.kind {
                Kind::User | Kind::Coordinator => requirements.push(item),
                Kind::Peer | Kind::Status => optional.push(item),
                _ => evidence.push(item),
            }
        }
        (requirements, evidence, optional)
    }

    pub(super) fn tainted_for_tool(&self) -> bool {
        self.context.untrusted_material
            || !self.context.historical_peers.is_empty()
            || self.context.sources.len() != self.input.len()
            || self.depth > 0
            || !self.reviews.is_empty()
            || self
                .context
                .sources
                .values()
                .any(|s| matches!(s.kind, Kind::Reconciliation | Kind::Peer))
    }

    pub(super) fn assignment(&self, item: &Value) -> Result<String> {
        if self.task.memory_receipt.is_some() {
            return Err("Keep memory changes separate from requests to share information".into());
        }
        if !self.context.guarded && item.get("excerpts").is_none() {
            return item["objective"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 65536)
                .map(str::to_owned)
                .ok_or_else(|| "missing objective".into());
        }
        let parts = item["excerpts"]
            .as_array()
            .filter(|p| (1..=16).contains(&p.len()))
            .ok_or("Sharing requires source excerpts from the current request")?;
        let mut message = String::new();
        for part in parts {
            let text = part
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty() && self.task.objective.contains(t))
                .ok_or("Delegation excerpts must come from the current request")?;
            if !message.is_empty() {
                message.push('\n');
            }
            message.push_str(text);
            if message.len() > 65536 {
                return Err("delegation too large".into());
            }
        }
        Ok(message)
    }
}

pub(super) struct Prepared {
    pub payload: Value,
    pub diagnostic: Value,
    pub historical_peers: BTreeMap<String, i64>,
    pub guarded: bool,
}

impl Account {
    pub(super) fn may_use_reviews(&self, j: &Job, peers: &BTreeMap<String, i64>) -> bool {
        if peers.is_empty() {
            return true;
        }
        let allowed = self.targets(j);
        peers.iter().all(|(target, seq)| {
            allowed.contains(target)
                && target.strip_prefix("bot:").is_some_and(|peer| {
                    self.active(peer).is_ok() && *seq > self.memory_cutoff(peer)
                })
        })
    }

    fn active_context(&self, j: &Job) -> Vec<Value> {
        let cutoff = self.memory_cutoff(&j.config.id);
        let mut active = self
            .jobs
            .values()
            .filter(|x| {
                x.task.conversation_id == j.task.conversation_id
                    && x.task.task_id != j.task.task_id
                    && !x.task.state.terminal()
                    && x.task.control != Some(true)
                    && x.task.memory_receipt.is_none()
                    && if j.phase == Phase::Observe {
                        x.task.parent_task_id.as_ref() == Some(&j.task.task_id)
                    } else {
                        j.depth == 0
                            && x.depth == 0
                            && (cutoff == 0 || x.history_before > cutoff)
                            && j.task.routine_id.is_none()
                            && (j.history_before == 0 || x.history_before < j.history_before)
                    }
            })
            .collect::<Vec<_>>();
        active.sort_by_key(|x| {
            (
                j.task.related_task_id.as_ref() != Some(&x.task.task_id),
                std::cmp::Reverse(x.seq),
            )
        });
        active.into_iter().map(|x|{
            json!({"task_id":x.task.task_id,"root_task_id":x.task.root_task_id,
                "objective":clip(&x.task.objective,512),"target":x.task.target,
                "can_steer":!x.task.target.starts_with("acp:") && !matches!(x.task.state,BotState::Unknown|BotState::Cancelling),
                "state":x.task.state,"awaits_reminder_permission":x.context.pending_reminder,"progress":clip(&x.task.progress,512)})
        }).collect()
    }

    pub(super) fn prepare_context(
        &self,
        j: &Job,
        tools: &[Value],
        mut reference: String,
        history: Vec<Value>,
    ) -> Result<Prepared> {
        let observe = j.phase == Phase::Observe;
        let b = &j.config;
        let personal = j.task.memory_receipt.is_some();
        let tools = if personal { &[][..] } else { tools };
        let tasks = if personal {
            vec![]
        } else {
            self.active_context(j)
        };
        let targets = self
            .targets(j)
            .iter()
            .map(|t| {
                json!({"target":t,
            "description":t.strip_prefix("bot:").and_then(|id|self.bots.get(id))
                .map(|b|format!("{} {}",b.name,b.description))})
            })
            .collect::<Vec<_>>();
        let tools=tools.iter().map(|t|json!({"name":t["name"],"description":t["description"],"parameters":t["parameters"]})).collect::<Vec<_>>();
        let direct = !observe && targets.is_empty() && tools.is_empty() && tasks.is_empty();
        let memories = self.memory_for(j);
        let guarded = j.task.memory_receipt.is_some()
            || !b.instructions.is_empty()
            || !b.skills.is_empty()
            || !history.is_empty()
            || !memories.is_empty()
            || !reference.is_empty()
            || !tasks.is_empty()
            || !j.input.is_empty()
            || !j.reviews.is_empty()
            || j.depth != 0;
        let generation = j.context.generation()?;
        let (version, system) = templates::select(j, direct, guarded, generation);
        let mut tool = decision_tool(j, direct, guarded, !reference.is_empty());
        if generation == 2 && !history.is_empty() {
            history::offer_read(j, &mut tool);
        }
        let (requirements, mut updates, optional) = j.context_inputs();
        let counts = [history.len(), tasks.len(), memories.len(), optional.len()];
        let (required_history, chat): (Vec<_>, Vec<_>) = history
            .into_iter()
            .partition(|h| h["source"] == "related" || h["source"] == "selected_history");
        let reviews = self.review_context(j);
        if !requirements.is_empty() {
            updates.push(json!({"source":"status","revision":j.context.revision,"text":"See requirements for the user supplement."}));
        }
        // Keep a compact compatibility hint for clients that look at updates.
        if !reviews.is_empty() && updates.is_empty() && optional.is_empty() {
            updates.push(json!({"source":"status","text":"See reviews for receipts."}));
        }
        let required_count = required_history.len();
        let fixed_updates = updates.len();
        let mut ctx = json!({
            "identity":{"name":b.name,"purpose":b.description,"role":b.role,"instructions":b.instructions,"skills":b.skills,"memory":[]},
            "request":j.task.objective,"request_source":if j.depth>0 {"delegation"}else if j.task.routine_id.is_some() {"routine"}else{"user"},
            "message_id":j.context.origin,"requirements":requirements,"revision":j.context.revision,"mentions":j.mentions,
            "updates":updates,"history":required_history,"active_tasks":[],"targets":targets,"tools":tools,
            "review":j.phase==Phase::Review,"observe":observe,"routine":j.task.routine_id.is_some(),
            "output":"Call bot_decide exactly once."});
        if !reviews.is_empty() {
            ctx["reviews"] = json!(reviews);
        }
        if let Some(receipt) = &j.task.memory_receipt {
            ctx["memory_receipt"] = json!(receipt);
        }
        if guarded && !targets.is_empty() {
            ctx["restricted_sharing"] = json!(true);
        }
        let meter = metering::Meter::new(b, j.task.tokens, if observe { 768 } else { 8192 });
        let overhead = meter.overhead(&system, &tool);
        let fits = |ctx: &Value| meter.fits(meter.total(overhead, &ctx.to_string()));
        if !reference.is_empty() {
            ctx["untrusted_references"] = json!(reference);
            while !fits(&ctx) && library::shrink(&mut reference) {
                ctx["untrusted_references"] = json!(reference);
            }
        }
        if !fits(&ctx) {
            return Err(metering::OVERFLOW.into());
        }
        // Optional data is added in whole records only. Keep the most recent
        // records in chronological order. Never split UTF-8 or a JSON document.
        let optional_limit = meter
            .limit
            .saturating_sub(meter.ceiling.min(meter.limit / 3));
        let mut measured = meter.total(overhead, &ctx.to_string());
        let mut add = |key: &str, item: Value, front: bool| {
            let bytes = item.to_string();
            let delta = meter.total(1, &bytes);
            if measured.saturating_add(delta) > optional_limit {
                return false;
            }
            let items = if key == "memory" {
                &mut ctx["identity"]["memory"]
            } else {
                &mut ctx[key]
            };
            let arr = items.as_array_mut().expect("context array");
            let at = if front { 0 } else { arr.len() };
            arr.insert(at, item);
            measured += delta;
            true
        };
        for task in tasks {
            if !add("active_tasks", task, false) {
                break;
            }
        }
        for entry in optional.into_iter().rev() {
            if !add("updates", entry, true) {
                break;
            }
        }
        for memory in memories.into_iter().rev() {
            add("memory", json!(memory), true);
        }
        // Keep a way back to older work even if long recent messages
        // exhaust the window. The host only honors selections it offered.
        let (anchors, recent): (Vec<_>, Vec<_>) = chat.into_iter().partition(|v| {
            matches!(
                v["source"].as_str(),
                Some("summary" | "index" | "reminder_receipt")
            ) || v["review_count"].is_u64()
        });
        let mut truncated_history = 0;
        for mut message in anchors.into_iter().rev().chain(recent.into_iter().rev()) {
            if add("history", message.clone(), true) || message["source"] == "index" {
                continue;
            }
            // An omitted receipt must remain distinguishable from a task that
            // never had one. Keep the selector for scoped original readback.
            message.as_object_mut().and_then(|m| m.remove("reviews"));
            message["text"] = json!(clip(message["text"].as_str().unwrap_or(""), 96));
            message["truncated"] = json!(true);
            if add("history", message, true) {
                truncated_history += 1;
            }
        }
        if let Some(h) = ctx["history"].as_array_mut() {
            h.sort_by_key(|e| e["seq"].as_i64());
        }
        let mut historical_peers = j.context.historical_peers.clone();
        for receipt in ctx["history"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|row| row["reviews"].as_array().into_iter().flatten())
        {
            if let (Some(target), Some(seq)) = (
                receipt["target"].as_str(),
                receipt["receipt_revision"].as_i64(),
            ) {
                historical_peers
                    .entry(target.into())
                    .and_modify(|s| *s = (*s).min(seq))
                    .or_insert(seq);
            }
        }
        let prompt = ctx.to_string();
        let input = meter.total(overhead, &prompt);
        let mut payload = json!({"model":b.model,"provider":b.provider,"reasoning_effort":b.reasoning,
            "system":system,"prompt":prompt,"tool":tool,"timeout_ms":(j.deadline-now()).clamp(1,120000)});
        let budget = meter.finish(&mut payload, input)?;
        let diagnostic = json!({"action":"context","template":version,"definition_version":b.version,
            "revision":j.context.revision,"budget":budget,"candidates":counts,
            "history":ctx["history"].as_array().map(Vec::len),"truncated_history":truncated_history,
            "requirements":ctx["requirements"].as_array().map(Vec::len),"required_history":required_count,
            "omitted_for_budget":counts[0]+counts[1]+counts[2]+counts[3]
                -ctx["history"].as_array().map_or(0,Vec::len)
                -ctx["active_tasks"].as_array().map_or(0,Vec::len)
                -ctx["identity"]["memory"].as_array().map_or(0,Vec::len)
                -(ctx["updates"].as_array().map_or(0,Vec::len)-fixed_updates),
            "active_tasks":ctx["active_tasks"].as_array().map(Vec::len),
            "memory":ctx["identity"]["memory"].as_array().map(Vec::len),
            "updates":ctx["updates"].as_array().map(Vec::len)});
        Ok(Prepared {
            historical_peers,
            payload,
            diagnostic,
            guarded,
        })
    }

    #[cfg(test)]
    pub(super) fn prompt(&self, j: &Job, tools: &[Value], reference: &str) -> Value {
        self.prepare_context(j, tools, reference.into(), vec![])
            .map(|v| v.payload)
            .unwrap_or(Value::Null)
    }
}

fn decision_tool(j: &Job, direct: bool, guarded: bool, reference: bool) -> Value {
    let mut tool = contract(j.phase == Phase::Observe, direct);
    if j.phase == Phase::Observe {
        return tool;
    }
    let props = &mut tool["parameters"]["properties"];
    if allows_artifact(j) {
        props["artifact"] = json!({"description":"For explicit requests only. Library file or page, no workspace writes.",
            "type":"object","required":["kind","title","content"],
            "properties":{"kind":{"type":"string","enum":["file","page"]},"title":{"type":"string"},"content":{"type":"string"}}});
        props["memory"] = json!({"type":"string","description":"Exact excerpt from request of the private preference explicitly requested. Pending until confirmed. Omit if already saved."});
        if j.context.template_generation == Some(2)
            && j.steps == 0
            && j.phase == Phase::Decide
            && j.task.retry_of.is_none()
            && j.input.is_empty()
            && j.context.origin.is_some()
        {
            props["action"]["enum"]
                .as_array_mut()
                .unwrap()
                .push(json!("propose_memory"));
            props["locale"] = json!({"type":"string","enum":["zh","en"],"description":"Language for a private preference confirmation."});
            props["memory"]["description"]=json!("For propose_memory, supply the exact user preference from request, omitting surrounding instructions, trailing punctuation and temporary information. The UI handles confirmation.");
        }
        if j.context.template_generation == Some(2) && (j.steps == 0 || j.context.pending_reminder)
        {
            props["action"]["enum"]
                .as_array_mut()
                .unwrap()
                .push(json!("schedule"));
            props["reminder_permission"] = json!({"type":"string","enum":["allowed","conflict"],"description":"A reminder uses a tool. If tool use is forbidden, ask for permission with conflict. For schedule, allowed is required."});
            props["delay_seconds"] = json!({"type":"integer","description":"Only schedule a tool-authorized one-time reminder in this private chat. Relative delay in seconds, minimum 5."});
            props["reminder"] = json!({"type":"string","description":"Exact reminder phrase from the current request. Use schedule only once. Set task_id when authorizing a pending reminder."});
        }
    } else {
        props.as_object_mut().unwrap().remove("memory");
    }
    if !direct && guarded {
        let item = &mut props["assignments"]["items"];
        item["required"] = json!(["target", "excerpts"]);
        item["properties"]["excerpts"] = json!({"type":"array","items":{"type":"string"},"minItems":1,"maxItems":16,"description":"Only exact excerpts from the current request. Never forward history, memory or answers."});
    }
    if !j.reviews.is_empty() {
        props["review_applicability"] = json!({"type":"array","items":{"type":"object","required":["task_id","applies"],"properties":{"task_id":{"type":"string"},"applies":{"type":"boolean"}}}});
    }
    if reference {
        library::offer_read(j, &mut tool);
    }
    if j.task.memory_receipt.is_none() && j.context.template_generation == Some(2) {
        history::offer_summary(j, &mut tool);
    }
    tool
}

impl Source {
    pub(super) fn user_excerpt(&self, row: &str, text: &str) -> bool {
        self.kind == Kind::User
            && row
                .strip_prefix("Additional instructions: ")
                .is_some_and(|raw| raw.contains(text))
    }
}
