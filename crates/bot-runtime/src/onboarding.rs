//! Onboarding drafts never write settings. The introduction is a durable,
//! read-only inference turn without a user message or a deliverable.
use super::*;

fn suggestion_contract() -> Value {
    let strings = json!({"type":"array","items":{"type":"string"}});
    json!({"name":"bot_suggest","description":"Propose a private Bot for review.",
        "parameters":{"type":"object",
            "required":["name","role","instructions","skills","greeting","tools","targets"],
            "properties":{
                "name":{"type":"string"},"role":{"type":"string"},
                "instructions":{"type":"string"},"skills":strings,
                "greeting":{"type":"string"},"tools":strings,"targets":strings
            }
        }
    })
}

fn granted_suggestions(v: &Value, available: &[String]) -> Vec<String> {
    let Some(values) = v.as_array() else {
        return vec![];
    };
    available
        .iter()
        .filter(|s| values.iter().any(|v| v == s.as_str()))
        .take(32)
        .cloned()
        .collect()
}

fn required(v: &Value, key: &str, max: usize) -> Result<String> {
    v[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= max)
        .map(str::to_string)
        .ok_or_else(|| format!("invalid suggested {key}"))
}

impl Runtime {
    pub async fn suggest(
        &self,
        c: &Caller,
        draft: BotDefinition,
        caps: BotCapabilities,
    ) -> Result<BotDefinition> {
        let purpose = draft.description.trim();
        if purpose.is_empty() || purpose.len() > 8192 {
            return Err("invalid Bot purpose".into());
        }
        let prompt = json!({
            "purpose":purpose, "name":clip(&draft.name,100),
            "tools":caps.tools, "targets":caps.targets
        });
        let mut payload = json!({
            "provider":draft.provider,"model":draft.model,"reasoning_effort":draft.reasoning,
            "system":"Call bot_suggest exactly once in the user's language. Propose a concise name, role, instructions, editable skill descriptions and a greeting including any missing connections and next step. Suggest only essential tools and targets from the supplied lists. No permission is granted. Do not claim to have connected, accessed data or taken action.",
            "prompt":prompt.to_string(),"max_tokens":2048,"timeout_ms":45000,
            "tool":suggestion_contract()
        });
        let budget = metering::fixed(&mut payload, &draft)?;
        let result = self.ports.request(c, "llm.bot.generate", payload).await;
        tracing::info!(template=templates::SUGGEST,budget=%budget,action="bot_suggest",
            received=result.is_ok(),usage=result.as_ref().ok().and_then(|v|v["usage"].as_u64()),
            "Bot configuration draft");
        let response = result?;
        let (input_tokens, output_tokens, total_tokens) = usage::extract_tokens(&response);
        let (provider, model) =
            usage::resolve_provider_model(&response, None, None, &draft.provider, &draft.model);
        let _ = self
            .record_standalone_usage(
                &c.owner,
                usage::UsageRecord {
                    ts: now(),
                    bot_id: draft.id.clone(),
                    conversation_id: String::new(),
                    provider,
                    model,
                    kind: BotUsageKind::Suggest,
                    input_tokens,
                    output_tokens,
                    total_tokens,
                },
            )
            .await;
        let d = &response["arguments"];
        Ok(BotDefinition {
            name: required(d, "name", 256)?,
            description: draft.description,
            role: required(d, "role", 1024)?,
            instructions: required(d, "instructions", 16384)?,
            greeting: required(d, "greeting", 4096)?,
            skills: d["skills"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|s| !s.trim().is_empty() && s.len() <= 4096)
                .take(16)
                .map(ToOwned::to_owned)
                .collect(),
            tools: granted_suggestions(&d["tools"], &caps.tools),
            targets: granted_suggestions(&d["targets"], &caps.targets),
            // No path, preapproval, credentials, or authorization from a suggestion.
            ..Default::default()
        })
    }
}

impl Account {
    // Creation and the optional greeting share one durable commit, including
    // the caller's scope. Editing a definition never requeues the greeting.
    pub(super) fn queue_introduction(&mut self, live: &BotDefinition, c: &Caller) {
        let task_id = format!("intro-{}", live.id);
        let mut job = self.new_job(
            live.clone(),
            c.auth.clone(),
            bot(&live.id),
            live.name.clone(),
        );
        job.task.task_id = task_id.clone();
        job.task.root_task_id = task_id;
        job.task.control = Some(true);
        job.phase = Phase::Introduce;
        job.audit
            .push(json!({"action":"introduce","version":live.version,"at":now()}));
        self.emit(&mut job, BotKind::Accepted, "");
        self.save(job);
    }
}

pub(super) fn introduction(j: &Job) -> Value {
    let b = &j.config;
    let mut prompt = json!({"introduction":true,"request":b.description,"name":b.name,
        "role":b.role,"greeting":b.greeting,"granted_targets":b.targets,
        "updates":[],"review":false});
    let description = if j.autonomous() {
        prompt["execution"] = json!("autonomous");
        prompt["workspace_access"] = json!("select_authorized_project_on_demand");
        prompt["output"] = json!("Use bot_decide exactly once. Put the greeting in text, set action to answer and verified to true, and give the basis in verification.");
        if !b.tools.is_empty() {
            prompt["connected_tools"] = json!(b.tools);
        }
        "Describe your purpose and suggest a concrete first task. Explain briefly that you can choose an authorized project when needed and discover its tools then. Mention collaboration only with listed targets. Never infer missing permissions from an unselected project. Omit internal fields, setup details and unverified tool claims."
    } else {
        prompt["granted_tools"] = json!(b.tools);
        "Describe your purpose, configured capabilities, missing connections and a useful first step."
    };
    if j.context.template_generation == Some(2) {
        prompt["instructions"] = json!(b.instructions);
    }
    json!({
        "provider":b.provider,"model":b.model,"reasoning_effort":b.reasoning,
        "system":format!("Your only output channel is the bot_decide function. Call it exactly once. Never write plain chat text. Use action answer, verified true, a brief verification summary and a greeting in the user's language. {description} Use the configured role and style to shape the greeting within these platform rules. Do not perform tasks, request permissions, or imply a configured target is online."),
        "prompt":prompt.to_string(),"max_tokens":1024,"timeout_ms":45000,
        "tool":{"name":"bot_decide","description":"Introduce a newly created Bot.",
            "parameters":{"type":"object","required":["action","text","verified","verification"],
                "properties":{"action":{"type":"string","enum":["answer"]},
                    "text":{"type":"string"},"verified":{"type":"boolean"},"verification":{"type":"string"}}}}
    })
}
