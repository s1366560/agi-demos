//! Large outputs are immutable entries in the calling owner's journal. The
//! scheduling document contains scoped locators, never a second copy of them.
use super::*;
use agistack_runtime::journal::JournalQuery;

const CATEGORY: &str = "tool_result";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Archive {
    pub task: String,
    pub seq: i64,
    pub tool: String,
    pub binding: Value,
    pub chars: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prior_file: Option<BotReadReceipt>,
    #[serde(skip)]
    pub loaded: Option<String>,
}

impl Job {
    pub(crate) fn capture_read(&mut self, call: &Value, response: &Value) {
        if call["tool"] != "read" {
            return;
        }
        let Some(call_id) = call["call_id"].as_str() else {
            return;
        };
        let mut receipt =
            serde_json::from_value::<BotReadReceipt>(response["read_receipt"].clone())
                .unwrap_or_else(|_| BotReadReceipt {
                    failed: true,
                    ..Default::default()
                });
        if !receipt.failed && receipt.path.is_empty() {
            return;
        }
        receipt.failed |= response["denied"] == true;
        receipt.call_id = call_id.into();
        receipt.model_lines = 0;
        receipt.model_ranges = None;
        let receipts = self.task.read_receipts.get_or_insert_default();
        if !receipts.iter().any(|r| r.call_id == call_id) {
            receipts.push(receipt);
        }
    }

    pub(crate) fn archived_grants(&self, account: &Account, live: &BotDefinition) -> bool {
        if self.context.repository.is_some()
            && !(account.permits_tool_for(self, live, "read")
                && account.permits_tool_for(self, live, "list"))
        {
            return false;
        }
        self.context
            .archives
            .values()
            .all(|r| account.permits_tool_for(self, live, &r.tool))
    }

    pub(crate) fn archived_authorized(&self, ports: &dyn Ports, caller: &Caller) -> bool {
        if self.context.repository.is_some()
            && !ports.authorized(caller, "tools.invoke.bot_workspace")
        {
            return false;
        }
        self.context.archives.values().all(|r| {
            let topic = if r.tool.starts_with("mcp__") {
                "tools.invoke.bot_mcp"
            } else {
                "tools.invoke.bot_workspace"
            };
            ports.authorized(caller, topic)
        })
    }

    pub(super) fn review_pages(&self) -> std::collections::BTreeSet<i64> {
        if !self.check_prior_work() {
            // A list, the original read, a write and its read-back must be
            // comparable in one turn. Otherwise selecting one saved result
            // evicts the previous one and even two small reads can alternate
            // indefinitely. Bound journal I/O independently of token packing.
            let mut recent = std::collections::BTreeSet::new();
            for source in self.context.archives.values() {
                if source.task == self.task.task_id && source.chars <= 1024 {
                    recent.insert(source.seq);
                    if recent.len() > 8 {
                        recent.pop_first();
                    }
                }
            }
            return recent;
        }
        let mut by_file = BTreeMap::new();
        for (id, a) in &self.context.archives {
            if let Some(r) = self
                .task
                .read_receipts
                .iter()
                .flatten()
                .find(|r| r.call_id == *id)
                .or(a.prior_file.as_ref())
                .filter(|r| !r.failed)
            {
                let seq = by_file.entry(&r.path).or_insert(a.seq);
                *seq = (*seq).max(a.seq);
            }
        }
        let mut seqs = by_file.into_values().collect::<Vec<_>>();
        seqs.sort_unstable();
        seqs.into_iter().rev().take(5).collect()
    }

    pub(crate) fn inherit_read_index(&mut self, previous: &Job) {
        // Preserve file identities alongside the immutable historical pages.
        // No fresh read or observation is attributed to the new execution.
        for r in previous
            .task
            .read_receipts
            .iter()
            .flatten()
            .filter(|r| !r.failed)
        {
            if let Some(archive) = self
                .context
                .archives
                .get_mut(&r.call_id)
                .filter(|a| a.task == previous.task.task_id && a.tool == "read")
            {
                archive.prior_file = Some(r.clone());
            }
        }
    }

    pub(super) fn tool_row(&self, id: &str, row: &mut Value) {
        let Some(source) = self.context.archives.get(id) else {
            return;
        };
        row["tool"] = json!(source.tool);
        row["text"] = json!(source.loaded);
        row["chars"] = json!(source.chars);
        if source.task != self.task.task_id {
            row["historical"] = json!(true);
        }
        if let Some(r) = self
            .task
            .read_receipts
            .iter()
            .flatten()
            .find(|r| r.call_id == id && !r.failed)
            .or(source.prior_file.as_ref())
        {
            row["file"] = json!({"path":r.path,"first_line":r.offset_line,"returned_lines":r.returned_lines,"delivered_lines":r.delivered_lines,"source_truncated":r.truncated});
            if let Some(ranges) = &r.model_ranges {
                let file = &mut row["file"];
                file["model_ranges"] = json!(&ranges[..ranges.len().min(8)]);
                if ranges.len() > 8 {
                    file["more_ranges"] = json!(true);
                }
            }
        }
    }
}

impl Account {
    pub(crate) fn archive_tool(&mut self, job: &mut Job, call: &Value, output: &str) {
        let Some(call_id) = call["call_id"].as_str() else {
            return;
        };
        let name = call["tool"].as_str().unwrap_or_default();
        let seq = self.tick();
        // Keep the authorized post-policy result, not the tool arguments.
        // Only the trusted read provider can supply numbered file contents.
        let body = if name == "read"
            && job
                .task
                .read_receipts
                .iter()
                .flatten()
                .any(|r| r.call_id == call_id && !r.failed)
        {
            serde_json::from_str::<Value>(output)
                .ok()
                .and_then(|v| v["content"].as_str().map(str::to_owned))
                .unwrap_or_default()
        } else {
            output.to_owned()
        };
        let archive = Archive {
            task: job.task.task_id.clone(),
            seq,
            tool: name.into(),
            binding: call["binding"].clone(),
            chars: body.chars().count(),
            prior_file: None,
            loaded: None,
        };
        self.additions.push(store::Entry {
            category: CATEGORY,
            seq,
            channel: archive.task.clone(),
            item: call_id.into(),
            // A valid JSON string is also safe for PostgreSQL TEXT even
            // when a tool returns embedded NULs.
            body: json!(body).to_string(),
        });
        job.context.archives.insert(call_id.into(), archive);
        job.record(
            Kind::Tool,
            Some(call_id.into()),
            format!("{name} completed. Output available by reference."),
        );
    }
}

impl Runtime {
    pub(crate) async fn restore_evidence(
        &self,
        c: &Caller,
        job: &mut Job,
        tools: &[Value],
    ) -> Result<()> {
        if job.context.archives.is_empty() || job.phase == Phase::Observe {
            return Ok(());
        }
        if !job.archived_authorized(self.ports.as_ref(), c) {
            return Err("Grant revoked".into());
        }
        let selected = job.context.selected.as_ref().map(|x| x.0.as_str());
        let latest = job.context.archives.values().map(|v| v.seq).max();
        // Keep the recent receipts and recovery excerpts together. Each
        // page still goes through the usual identity,
        // tool binding, journal and total context checks below.
        let review = job.review_pages();
        for (id, source) in &mut job.context.archives {
            if !tools
                .iter()
                .any(|t| t["name"] == source.tool && t["binding"] == source.binding)
            {
                return Err("Tool or workspace changed since collection".into());
            }
            if Some(source.seq) != latest
                && selected != Some(id.as_str())
                && !review.contains(&source.seq)
            {
                continue;
            }
            let query = JournalQuery {
                category: CATEGORY.into(),
                channel: source.task.clone(),
                item: id.clone(),
                after: source.seq - 1,
                through: source.seq,
                limit: 1,
                ..Default::default()
            };
            let row = self
                .store
                .journal_rows(&c.owner, query)
                .await?
                .pop()
                .filter(|r| {
                    r.seq == source.seq
                        && r.channel == source.task
                        && r.item == *id
                        && r.category == CATEGORY
                })
                .ok_or("Missing task evidence. Do not repeat prior operations.")?;
            let text: String =
                serde_json::from_str(&row.body).map_err(|_| "Invalid task evidence")?;
            if text.chars().count() != source.chars {
                return Err("Incomplete task evidence".into());
            }
            source.loaded = Some(text);
        }
        Ok(())
    }
}
