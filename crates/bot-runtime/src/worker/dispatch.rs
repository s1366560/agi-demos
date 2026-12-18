use super::*;

impl Runtime {
    async fn authorized_claim(&self, c: &Caller, j: &Job) -> Result<Account> {
        let a = self.store.read(&c.owner).await?;
        if !self.ports.authorized(c, j.provider())
            || !a.valid(j)
            || a.jobs.get(&j.task.task_id).is_none_or(|v| !v.holds(j))
        {
            return Err("Grant or lease expired".into());
        }
        Ok(a)
    }

    pub(super) async fn dispatch(
        &self,
        c: &Caller,
        j: &Job,
    ) -> metering::Preparation<(Value, Vec<Value>)> {
        let a = self.authorized_claim(c, j).await?;
        if j.context.repository.is_some() && matches!(j.phase, Phase::Decide | Phase::Review) {
            return self
                .review_repository(c, j)
                .await
                .map(|step| (step, vec![]))
                .map_err(Into::into);
        }
        let mut tools = vec![];
        let mut diagnostic = Value::Null;
        let mut guarded = false;
        let mut material = false;
        let mut presentation = context::Presentation::default();
        let mut historical_peers = j.context.historical_peers.clone();
        let (topic, payload) = match &j.phase {
            Phase::Introduce => {
                let mut payload = onboarding::introduction(j);
                let budget = metering::fixed(&mut payload, &j.config)?;
                diagnostic = json!({"action":"context","template":format!("introduce.v{}",j.context.generation()?),"budget":budget});
                ("llm.bot.generate", payload)
            }
            Phase::Decide | Phase::Review | Phase::Observe => {
                if j.phase != Phase::Observe
                    && j.task.memory_receipt.is_none()
                    && j.acp_selection.is_none()
                    && !j.config.tools.is_empty()
                {
                    let catalog = self
                        .ports
                        .request(
                            c,
                            "tools.catalog",
                            json!({"workspace":j.config.workspace,
                            "check_terminal":j.config.tools.iter().any(|t|t=="bash")}),
                        )
                        .await?;
                    j.check_once(&catalog)?;
                    tools = catalog["tools"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|t| {
                            let name = t["name"].as_str().unwrap_or_default();
                            a.active(&j.task.bot_id)
                                .is_ok_and(|live| j.permits_tool(live, name))
                        })
                        .cloned()
                        .collect();
                }
                // Private library excerpts belong to this Bot's own conversation.
                // Group and delegated requests have a separate audience.
                let reference = if j.phase == Phase::Observe
                    || j.context.report
                    || j.task.routine_id.is_some()
                    || j.task.memory_receipt.is_some()
                    || j.depth != 0
                    || j.task.conversation_id != bot(&j.config.id)
                {
                    String::new()
                } else {
                    self.reference_context(&c.owner, &a, j).await?
                };
                material = !reference.is_empty();
                let history = self.history_context(&c.owner, &a, j).await?;
                // Initial tokenizer construction and large contexts are CPU-bound.
                let mut job = j.clone();
                self.restore_evidence(c, &mut job, &tools).await?;
                // Temporary outages do not revoke bindings or invalidate
                // receipts. Filter only future proposals, after verification.
                let unavailable = j
                    .audit
                    .iter()
                    .any(|r| r["action"] == "terminal_not_started");
                tools.retain(|t| t["available"] != false && !(unavailable && t["name"] == "bash"));
                let binding = self
                    .ports
                    .metering_binding(c, &job.config.provider, &job.config.model)
                    .await?;
                j.context.verify_binding(&binding)?;
                if j.context.billed.is_some() {
                    return Ok((j.consume_billed(&tools)?, tools));
                }
                let policy = self
                    .ports
                    .decision_policy(
                        c,
                        job.phase == Phase::Observe,
                        a.direct_decision(&job, &tools),
                        job.context.report,
                    )
                    .await?;
                let resolved = binding.clone();
                let catalog = tools.clone();
                let result = tokio::task::spawn_blocking(move || {
                    a.assemble_context(
                        &job,
                        &catalog,
                        reference,
                        history,
                        Some(&resolved),
                        Some(policy),
                    )
                })
                .await
                .map_err(|_| "Context preparation unavailable")?;
                let mut prepared = match result {
                    Err(metering::Failure::Block(block, _)) => {
                        return Err(metering::Failure::Block(block, Box::new(binding)))
                    }
                    other => other?,
                };
                if !binding.provider.is_empty() {
                    prepared.payload["metered_provider"] = json!(binding.provider);
                }
                guarded = prepared.guarded;
                historical_peers = prepared.historical_peers;
                diagnostic = prepared.diagnostic;
                presentation = prepared.presentation;
                ("llm.bot.generate", prepared.payload)
            }
            Phase::Tool(call) => ("tools.invoke", call.clone()),
            Phase::Bridge(action) => {
                let topic = if j.task.target.starts_with("acp:") {
                    "bot.acp.v1"
                } else {
                    "bot.agent.v1"
                };
                if self.ports.delegation_topic(c, &j.task.target).await? != topic {
                    return Err("invalid delegation transport".into());
                }
                (topic, j.bridge_command(action))
            }
            Phase::Idle => return Err("job paused".into()),
        };
        let mut payload = payload;
        if topic == "bot.acp.v1" && payload["action"] == "start" {
            payload["grant"] = json!(j
                .config
                .acp_grants
                .iter()
                .flatten()
                .find(|e| e.target == j.task.target));
            payload["directory"] = json!(j.config.workspace);
            payload["tools"] = json!(j.config.tools);
            if let Some(selection) = &j.acp_selection {
                payload["selection"] = json!(selection);
            }
        }
        // Bind one model dispatch to this lease after local preparation.
        if topic == "llm.bot.generate" {
            let ctx = serde_json::from_str::<Value>(payload["prompt"].as_str().unwrap_or(""))
                .unwrap_or_default();
            let active = ctx["active_tasks"].as_array().into_iter().flatten();
            let offered: Vec<_> = active
                .clone()
                .filter_map(|v| v["task_id"].as_str().map(String::from))
                .collect();
            let questions: BTreeMap<String, String> = active
                .clone()
                .filter_map(|v| {
                    Some((
                        v["task_id"].as_str()?.to_owned(),
                        v["question"]["message_id"].as_str()?.to_owned(),
                    ))
                })
                .collect();
            let offered_revisions: BTreeMap<String, i64> = active
                .filter_map(|v| Some((v["task_id"].as_str()?.to_owned(), v["revision"].as_i64()?)))
                .collect();
            self.store
                .update_guarded(&c.owner, None, None, Some(j.expires()), |a| {
                    if !self.ports.authorized(c, topic)
                        || !a.valid(j)
                        || !j.archived_authorized(self.ports.as_ref(), c)
                        || !a.may_use_reviews(j, &historical_peers)
                    {
                        return Err("Grant revoked".into());
                    }
                    let current = a
                        .jobs
                        .get_mut(&j.task.task_id)
                        .filter(|job| job.holds(j) && !job.inference_started)
                        .ok_or("stale lease")?;
                    current.context.offered_tasks = Some(offered.clone());
                    current.context.offered_questions.clone_from(&questions);
                    current.context.metered_model =
                        payload["metered_model"].as_str().map(str::to_owned);
                    current.context.metered_provider =
                        payload["metered_provider"].as_str().map(str::to_owned);
                    current.offered_revisions.clone_from(&offered_revisions);
                    current.context.presentation.clone_from(&presentation);
                    current
                        .context
                        .historical_peers
                        .clone_from(&historical_peers);
                    current.context.guarded = guarded;
                    current.context.untrusted_material |= material;
                    current.audit.push(diagnostic.clone());
                    current.inference_started = true;
                    Ok(())
                })
                .await?;
        }
        let materials = (topic == "llm.bot.generate").then(|| library::offered(&payload));
        let history = (topic == "llm.bot.generate").then(|| history::offered(&payload));
        if matches!(j.phase, Phase::Bridge(_)) {
            // Routing awaits the package policy. A cancellation or takeover
            // during that wait must fence the RPC itself, not just its reply.
            self.authorized_claim(c, j).await?;
        }
        let mut response = self.ports.request(c, topic, payload).await?;
        if let Some(offered) = history {
            offered.validate(&mut response)?;
        }
        if let Some(offered) = materials {
            offered.validate(&response)?;
        }
        Ok((response, tools))
    }
}
