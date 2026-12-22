//! Build model requests from scoped, typed sources. Keep trusted requirements
//! and mandatory proof separate from disposable chat and progress.
use super::*;
use reasoning::{allows_artifact, contract};
mod archive;
mod evidence;
pub(crate) use evidence::Presentation;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct RequestContext {
    // Missing on pre-upgrade jobs. Version 1 retains the old action set.
    pub template_generation: Option<u8>,
    pub origin: Option<String>,
    pub revision: u32,
    pub report: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<repository::Plan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_progress: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) question: Option<questions::Question>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) offered_questions: BTreeMap<String, String>,
    pub pending_reminder: bool,
    pub pending_preference_zh: Option<bool>,
    pub guarded: bool,
    pub offered_tasks: Option<Vec<String>>,
    pub historical_peers: BTreeMap<String, i64>,
    pub untrusted_material: bool,
    pub sources: BTreeMap<usize, Source>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) archives: BTreeMap<String, archive::Archive>,
    pub presentation: Presentation,
    pub(super) selected: Option<(String, usize)>,
    pub resume_review: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub billed: Option<metering::BilledDecision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metered_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metered_provider: Option<String>,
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
    Question,
    Peer,
    Tool,
    Approval,
    Reconciliation,
    Draft,
    Report,
    Status,
}

impl RequestContext {
    pub(super) fn verify_binding(&self, binding: &MeteringBinding) -> Result<()> {
        // Old persisted checkpoints only had a model name. Validate what
        // was recorded and pin the provider at the next authorized call.
        if binding.provider.len() > 256
            || binding.model.len() > 256
            || self
                .metered_model
                .as_ref()
                .is_some_and(|v| *v != binding.model)
            || self
                .metered_provider
                .as_ref()
                .is_some_and(|v| *v != binding.provider)
        {
            return Err("MODEL_BINDING_CHANGED".into());
        }
        Ok(())
    }
    pub fn generation(&self) -> Result<u8> {
        match self.template_generation.unwrap_or(1) {
            v @ (1 | 2) => Ok(v),
            _ => Err("Unsupported Bot context template. Restore the compatible runtime.".into()),
        }
    }

    pub fn retry(&self) -> Self {
        Self {
            question: None,
            initial_progress: None,
            offered_questions: BTreeMap::new(),
            guarded: false,
            selected: None,
            presentation: Default::default(),
            resume_review: false,
            billed: None,
            metered_model: None,
            metered_provider: None,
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

    pub(super) fn context_inputs(&self) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
        let mut requirements = Vec::new();
        let mut evidence = Vec::new();
        let mut optional = Vec::new();
        for (index, text) in self.input.iter().enumerate() {
            let Some(source) = self.context.sources.get(&index) else {
                // Old string updates have no reliable source identity.
                evidence.push(json!({"source":"legacy_untrusted","text":text}));
                continue;
            };
            // Observers copy excerpts verbatim. Show the same user text the
            // forwarding check sees, without the journal's internal prefix.
            let text = if self.phase == Phase::Observe {
                source.user_text(text).unwrap_or(text)
            } else {
                text
            };
            let mut item = json!({"source":source.kind,"reference":source.reference,"revision":source.revision,"text":text});
            match source.kind {
                Kind::User | Kind::Coordinator => requirements.push(item),
                Kind::Peer | Kind::Status => optional.push(item),
                Kind::Tool => {
                    if let Some(id) = source.reference.as_ref() {
                        self.tool_row(id, &mut item);
                    }
                    evidence.push(item);
                }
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
        if !self.context.guarded && !self.is_strictly_guarded() && item.get("excerpts").is_none() {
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
                .filter(|t| {
                    !t.is_empty()
                        && (self.task.objective.contains(t)
                            || self.context.sources.iter().any(|(i, source)| {
                                source.revision == self.context.revision
                                    && self
                                        .input
                                        .get(*i)
                                        .is_some_and(|v| source.user_excerpt(v, t))
                            }))
                })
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
    pub presentation: Presentation,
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
                    && x.task.pending_control.is_none()
                    && x.task.memory_receipt.is_none()
                    && if j.phase == Phase::Observe {
                        x.task.parent_task_id.as_ref() == Some(&j.task.task_id)
                    } else {
                        j.depth == 0
                            && x.task.bot_id == j.task.bot_id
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
            let mut row=json!({"task_id":x.task.task_id,"root_task_id":x.task.root_task_id,"revision":x.task.revision,
                "objective":clip(&x.task.objective,512),"target":x.task.target,
                "can_steer":!x.task.target.starts_with("acp:") && !matches!(x.task.state,BotState::Unknown|BotState::Cancelling),
                "state":x.task.state,"awaits_reminder_permission":x.context.pending_reminder,"progress":clip(&x.task.progress,512)});
            if j.steps == 0 {
                if let Some(q)=self.question_for(j,x) {
                    row["question"]=json!(q);
                    row.as_object_mut().unwrap().remove("progress");
                }
            }
            row
        }).collect()
    }

    #[cfg(test)]
    pub(super) fn prepare_context(
        &self,
        j: &Job,
        tools: &[Value],
        reference: String,
        history: Vec<Value>,
    ) -> metering::Preparation<Prepared> {
        self.assemble_context(j, tools, reference, history, None, None)
    }

    pub(super) fn direct_decision(&self, j: &Job, tools: &[Value]) -> bool {
        let isolated = j.task.memory_receipt.is_some() || j.check_prior_work();
        j.phase != Phase::Observe
            && self.targets(j).is_empty()
            && (isolated || (tools.is_empty() && self.active_context(j).is_empty()))
    }

    pub(crate) fn assemble_context(
        &self,
        j: &Job,
        tools: &[Value],
        mut reference: String,
        history: Vec<Value>,
        binding: Option<&MeteringBinding>,
        policy: Option<(String, Value)>,
    ) -> metering::Preparation<Prepared> {
        let metered_model = binding.map(|b| b.model.as_str()).filter(|m| !m.is_empty());
        let observe = j.phase == Phase::Observe;
        let b = &j.config;
        let personal = j.task.memory_receipt.is_some();
        let recovery = j.check_prior_work();
        let tools = if personal || recovery { &[][..] } else { tools };
        let tasks = if personal || recovery {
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
        let has_history = !history.is_empty();
        let guarded = j.is_strictly_guarded();
        let generation = j.context.generation()?;
        let (instruction, base) = policy.unwrap_or_else(|| {
            (
                agistack_bot_contracts::decisions::instruction(observe, direct || j.context.report)
                    .into(),
                contract(observe, direct),
            )
        });
        let (version, mut system, mut tool) = if recovery {
            templates::recovery()
        } else {
            let (version, system) =
                templates::select(j, direct, guarded, has_history, generation, &instruction);
            (
                version,
                system,
                decision_tool(j, base, direct, guarded, !reference.is_empty()),
            )
        };
        if !tools.is_empty() && !observe {
            system.push_str(templates::TOOL_DECISIONS);
            if !tools.iter().any(|t| t["name"] == "bash") {
                system.push_str("\nNo terminal is available. Use the listed tools only. Do not claim command execution.");
            }
            if !j.context.archives.is_empty() {
                system.push_str(templates::CONTINUE_WORK);
            }
            let mut names = tools
                .iter()
                .filter_map(|t| t["name"].as_str())
                .collect::<Vec<_>>();
            names.push("");
            tool["parameters"]["properties"]["tool"]["enum"] = json!(names);
            if j.correction() == Some("tool_arguments_required") {
                tool["parameters"]["required"] = json!(["action", "tool", "arguments", "text"]);
                system.push_str(templates::CORRECT_TOOL);
            }
        }
        if !recovery && generation == 2 && !history.is_empty() {
            history::offer_read(j, &mut tool);
        }
        j.restrict_decision(&mut tool, !tasks.is_empty());
        self.restrict_team_action(j, &mut system, &mut tool, direct);
        if !recovery && repository::eligible(j, &tools) {
            repository::offer(&mut system, &mut tool);
        }
        let (requirements, mut updates, mut optional) = j.context_inputs();
        // Completed receipts have a versioned authoritative source below.
        // Do not re-add the same response as another unversioned update.
        optional.retain(|v| {
            !v["reference"].as_str().is_some_and(|id| {
                v["source"] == "peer"
                    && self
                        .jobs
                        .get(id)
                        .is_some_and(|p| p.task.state == BotState::Completed)
            })
        });
        let counts = [history.len(), tasks.len(), memories.len(), optional.len()];
        let (required_history, mut chat): (Vec<_>, Vec<_>) = history
            .into_iter()
            .partition(|h| h["source"] == "related" || h["source"] == "selected_history");
        history::focus_on_execution(j, &mut chat);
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
            "identity":{"name":b.name,"purpose":b.description,"role":b.role,"instructions":b.instructions,"skills":b.skills,"memory":[],"is_main":b.is_main==Some(true),"private":b.private==Some(true)},
            "request":j.task.objective,"request_source":if j.depth>0 {"delegation"}else if j.task.routine_id.is_some() {"routine"}else{"user"},
            "message_id":j.context.origin,"requirements":requirements,"revision":j.context.revision,"mentions":j.mentions,
            "updates":updates,"history":required_history,"active_tasks":[],"targets":targets,"tools":tools,
            "review":j.phase==Phase::Review,"observe":observe,"routine":j.task.routine_id.is_some(),
            "output":"Call bot_decide exactly once."});
        self.restrict_post_to_group(j, &mut ctx, &mut system, &mut tool, direct);
        self.inject_room_context(j, &mut ctx, &mut system);
        self.restrict_room_action(j, &mut ctx, &mut system, &mut tool, direct);
        self.restrict_memory_action(j, &mut system, &mut tool, direct);
        if !recovery && !observe && !personal {
            restrict_collaboration(&mut tool, &targets, &tools, j.autonomous());
            if j.autonomous()
                && !targets.is_empty()
                && tools
                    .iter()
                    .any(|t| matches!(t["name"].as_str(), Some("write" | "edit" | "patch")))
            {
                system.push_str("\nVerify simple file changes using your own read-back. Never delegate a completed write for verification. For an independent review, share only a read-only objective and the permitted inputs.");
            }
            j.offer_workspace(&mut ctx, &mut system, &mut tool);
            if targets.iter().any(|t| t["target"] == "agent:default") {
                system.push_str("\nDelegate to agent:default for session-based client capabilities such as web tools, computer use, skills, memory, retrieval, subagents and workflows. Select the workspace first for project work. Use only currently authorized capabilities. Only real receipts establish availability and results.");
            }
        }
        if recovery {
            ctx["targets"] = json!([]);
            ctx["review"] = json!(true);
        }
        if !j.context.archives.is_empty() && !j.task.progress.is_empty() {
            // Keep the last plan across tool pages, separate from verified
            // evidence and user instructions.
            ctx["prior_progress_unverified"] = json!(clip(&j.task.progress, 768));
            if let Some(initial) = &j.context.initial_progress {
                if ctx["prior_progress_unverified"] != *initial {
                    ctx["initial_progress_unverified"] = json!(initial);
                }
            }
        }
        match j.correction() {
            Some("tool_arguments_required") => {
                ctx["correction"] = json!("No tool ran for the last proposal. Supply both tool and arguments. Use tools[].parameters and include every required input. Keep prior results.");
            }
            Some(_) => {
                ctx["correction"] = json!("The last response was rejected in full. No tool ran. Return exactly one bot_decide call. Give a concise verified answer now if the evidence suffices, otherwise select just one next action.");
            }
            None => {}
        }
        if !reviews.is_empty() {
            ctx["reviews"] = json!(reviews);
        }
        if let Some(receipt) = &j.task.memory_receipt {
            ctx["memory_receipt"] = json!(receipt);
        }
        if guarded && !targets.is_empty() {
            ctx["restricted_sharing"] = json!(true);
        }
        let mut tasks = tasks;
        tasks.sort_by_key(|t| t["question"].is_null());
        let pages = evidence::Pages::collect(&mut ctx, j, &mut tool);
        let mut meter =
            metering::Meter::with_model(b, if observe { 768 } else { 8192 }, metered_model);
        if let Some(binding) = binding {
            meter.apply_limits(binding);
        }
        // Put open questions ahead of optional history, documents and status
        // lines. Offer the routing field only for questions that actually fit.
        let mut overhead = meter.overhead(&system, &tool);
        if tasks.first().is_some_and(|t| !t["question"].is_null()) {
            let mut with_questions = system.clone();
            let mut schema = tool.clone();
            templates::offer_questions(&mut with_questions, &mut schema);
            let cost = meter.overhead(&with_questions, &schema);
            let mut admitted = 0;
            let mut size = meter.total(cost, &ctx.to_string());
            for t in tasks.iter().take_while(|t| !t["question"].is_null()) {
                size += meter.total(1, &t.to_string());
                if !meter.fits(size) {
                    break;
                }
                admitted += 1;
            }
            if admitted > 0 {
                ctx["active_tasks"] = Value::Array(tasks.drain(..admitted).collect());
                overhead = cost;
                system = with_questions;
                tool = schema;
            }
            tasks.retain(|t| t["question"].is_null());
        }
        if !reference.is_empty() {
            ctx["untrusted_references"] = json!(reference);
            // Shrink optional library entries before they crowd out a newly
            // requested tool page or an outstanding peer receipt.
            let reserve = pages.reserve(meter.limit);
            while !meter.fits(meter.total(overhead, &ctx.to_string()) + reserve)
                && library::shrink(&mut reference)
            {
                ctx["untrusted_references"] = json!(reference);
            }
        }
        let fixed = meter.total(overhead, &ctx.to_string());
        if !meter.fits(fixed) {
            return Err(meter.block(fixed, j.task.tokens));
        }
        let presentation = pages.pack(&mut ctx, &meter, fixed, j)?;
        if presentation.pending() == 0 && ctx.get("evidence_policy").is_some() {
            // The model cannot request a page that was already shown in full.
            let props = &mut tool["parameters"]["properties"];
            if let Some(actions) = props["action"]["enum"].as_array_mut() {
                actions.retain(|v| v != "read_evidence");
            }
            if let Some(fields) = props.as_object_mut() {
                fields.remove("evidence_id");
                fields.remove("evidence_offset");
            }
            overhead = meter.overhead(&system, &tool);
        }
        // Optional data is added in whole records only. Keep the most recent
        // records in chronological order. Never split UTF-8 or a JSON document.
        let optional_limit = meter
            .limit
            .saturating_sub(meter.ceiling.min(meter.limit / 3));
        let packed = meter.total(overhead, &ctx.to_string());
        let mut measured = packed;
        for task in tasks {
            let delta = meter.total(1, &task.to_string());
            if measured.saturating_add(delta) > optional_limit {
                break;
            }
            ctx["active_tasks"]
                .as_array_mut()
                .expect("context array")
                .push(task);
            measured += delta;
        }
        if !j.coordinator_inbox.is_empty() {
            let inbox_json = json!(j.coordinator_inbox);
            let delta = meter.total(1, &inbox_json.to_string());
            if measured.saturating_add(delta) <= optional_limit {
                ctx["coordinator_inbox"] = inbox_json;
                measured += delta;
            }
        }
        let add = |ctx: &mut Value, measured: &mut usize, key: &str, item: Value, front: bool| {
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
            *measured += delta;
            true
        };
        for entry in optional.into_iter().rev() {
            if !add(&mut ctx, &mut measured, "updates", entry, true) {
                break;
            }
        }
        for memory in memories.into_iter().rev() {
            add(&mut ctx, &mut measured, "memory", json!(memory), true);
        }
        self.pack_scoped_memories(j, &mut ctx, &meter, &mut measured, optional_limit);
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
            if add(&mut ctx, &mut measured, "history", message.clone(), true)
                || message["source"] == "index"
            {
                continue;
            }
            // An omitted receipt must remain distinguishable from a task that
            // never had one. Keep the selector for scoped original readback.
            message.as_object_mut().and_then(|m| m.remove("reviews"));
            message["text"] = json!(clip(message["text"].as_str().unwrap_or(""), 96));
            message["truncated"] = json!(true);
            if add(&mut ctx, &mut measured, "history", message, true) {
                truncated_history += 1;
            }
        }
        if j.depth == 0 {
            if let Some(ledger) = self.mission_context_for(&j.task.conversation_id, &j.config.id) {
                let delta = meter.total(1, &ledger.to_string());
                if measured.saturating_add(delta) <= optional_limit {
                    ctx["mission_ledger"] = ledger;
                }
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
            "system":system,"prompt":prompt,"tool":tool,"timeout_ms":120_000});
        if let Some(model) = metered_model {
            payload["metered_model"] = json!(model);
        }
        let budget = meter
            .finish(&mut payload, input)
            .map_err(|_| meter.block(input, j.task.tokens))?;
        let diagnostic = json!({"action":"context","template":version,"definition_version":b.version,
            "revision":j.context.revision,"budget":budget,"candidates":counts,
            "estimated_tokens":{"system_and_schema":overhead,"base_context":fixed.saturating_sub(overhead),
                "evidence":packed.saturating_sub(fixed),"optional":input.saturating_sub(packed)},
            "pending_evidence_pages":presentation.pending(),"archived_tools":j.context.archives.len(),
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
            presentation,
        })
    }

    #[cfg(test)]
    pub(super) fn prompt(&self, j: &Job, tools: &[Value], reference: &str) -> Value {
        self.prepare_context(j, tools, reference.into(), vec![])
            .map(|v| v.payload)
            .unwrap_or(Value::Null)
    }
}

// Only expose actions supported by the current task's live collaborators and tools.
// The runtime independently rechecks membership and grants when applying the proposal.
fn restrict_collaboration(tool: &mut Value, targets: &[Value], tools: &[Value], autonomous: bool) {
    let props = &mut tool["parameters"]["properties"];
    let has_bot = targets
        .iter()
        .any(|t| t["target"].as_str().is_some_and(|s| s.starts_with("bot:")));
    if let Some(actions) = props["action"]["enum"].as_array_mut() {
        actions.retain(|v| match v.as_str() {
            Some("message") => has_bot,
            Some("delegate") => !targets.is_empty(),
            Some("tool") => !tools.is_empty(),
            _ => true,
        });
    }
    if let Some(fields) = props.as_object_mut() {
        if targets.is_empty() {
            fields.remove("assignments");
            fields.remove("report_first");
        }
        if tools.is_empty() {
            fields.remove("tool");
            fields.remove("arguments");
        }
    }
    if autonomous && !targets.is_empty() {
        if let Some(assignments) = props.get_mut("assignments") {
            assignments["items"]["properties"]["target"]["enum"] =
                Value::Array(targets.iter().map(|t| t["target"].clone()).collect());
        }
    }
}

fn decision_tool(j: &Job, mut tool: Value, direct: bool, guarded: bool, reference: bool) -> Value {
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
            props["memory"]["description"] =
                json!("For propose_memory: exact user preference excerpt from request.");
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
        item["properties"]["excerpts"] = json!({"type":"array","items":{"type":"string"},"minItems":1,"maxItems":16,"description":"Only exact excerpts from the current request or latest explicit user supplement. Never forward history, memory or answers."});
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
    pub(super) fn user_revision(&self) -> Option<u32> {
        (self.kind == Kind::User).then_some(self.revision)
    }
    pub(super) fn user_ref(&self) -> Option<&str> {
        (self.kind == Kind::User)
            .then_some(self.reference.as_deref())
            .flatten()
    }
    pub(super) fn peer_or_status(&self) -> bool {
        matches!(self.kind, Kind::Peer | Kind::Status)
    }
    fn user_text<'a>(&self, row: &'a str) -> Option<&'a str> {
        if self.kind != Kind::User {
            return None;
        }
        row.strip_prefix("Additional instructions: ")
    }
    pub(super) fn user_excerpt(&self, row: &str, text: &str) -> bool {
        self.user_text(row).is_some_and(|raw| raw.contains(text))
    }
}

#[cfg(test)]
mod checkpoint_tests;
