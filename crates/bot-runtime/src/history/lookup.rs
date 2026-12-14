//! Re-open chat evidence without authorizing a model to scan arbitrary IDs.
//! The next inference can see only a bounded portion of one previously shown
//! root task, under the same principal, Bot, cutoff and intake snapshot.
use super::*;
use std::collections::BTreeSet;

const OLDER: &str = "older:";
const INDEX_SIZE: usize = 8;
const CHARS: usize = 1536;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Selection {
    task_id: String,
    offset: usize,
}

impl Selection {
    fn cursor(&self) -> Option<i64> {
        self.task_id.strip_prefix(OLDER)?.parse().ok()
    }
    fn from(d: &Value) -> Result<Self> {
        let id = d["task_id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 128)
            .ok_or("missing historical task")?;
        let offset = match d.get("history_offset") {
            Some(n) => n
                .as_u64()
                .filter(|offset| *offset <= 512 * 1024)
                .ok_or("invalid history offset")? as usize,
            None => 0,
        };
        Ok(Self {
            task_id: id.into(),
            offset,
        })
    }
}

pub(crate) fn offer_read(j: &Job, tool: &mut Value) {
    if !private(j) || !matches!(j.phase, Phase::Decide | Phase::Review) {
        return;
    }
    let props = &mut tool["parameters"]["properties"];
    if let Some(actions) = props["action"]["enum"].as_array_mut() {
        actions.push(json!("read_history"));
    }
    if props.get("task_id").is_none() {
        props["task_id"] = json!({"type":"string"});
    }
    props["request_id"] = json!({"type":"string","description":"read_history: copy task_id or request_id from history to read the original chat. older: cursors list more tasks."});
    props["history_offset"] = json!({"type":"integer","minimum":0,"description":"read_history only. Start at 0 or next_offset."});
}

struct Target {
    task: String,
    request: Option<String>,
    next: Option<u64>,
}

pub(crate) struct Offered(Vec<Target>);

pub(crate) fn offered(request: &Value) -> Offered {
    if request["tool"]["parameters"]["properties"]["action"]["enum"]
        .as_array()
        .is_none_or(|actions| !actions.iter().any(|action| action == "read_history"))
    {
        return Offered(Vec::new());
    }
    let context = request["prompt"]
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_default();
    Offered(
        context["history"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                Some(Target {
                    task: v["task_id"].as_str()?.to_owned(),
                    request: v["request_id"].as_str().map(str::to_owned),
                    next: v["next_offset"].as_u64(),
                })
            })
            .collect(),
    )
}

impl Offered {
    pub(crate) fn validate(&self, response: &mut Value) -> Result<()> {
        if response["arguments"]["action"] != "read_history" {
            return Ok(());
        }
        let d = &mut response["arguments"];
        let task = d["task_id"].as_str().filter(|id| !id.is_empty());
        let request = d["request_id"].as_str().filter(|id| !id.is_empty());
        if task.is_none() && request.is_none() {
            return Err("missing history selection".into());
        }
        let offset = d["history_offset"].as_u64().unwrap_or(0);
        let canonical = self
            .0
            .iter()
            .find(|entry| {
                task.is_none_or(|id| entry.task == id)
                    && request.is_none_or(|id| entry.request.as_deref() == Some(id))
                    && (offset == 0 || entry.next == Some(offset))
            })
            .ok_or("history selection outside the presented conversation")?;
        d["task_id"] = json!(canonical.task);
        Ok(())
    }
}

impl Account {
    pub(crate) fn select_history(&self, j: &mut Job, d: &Value) -> Result<()> {
        let read = Selection::from(d)?;
        self.active(&j.config.id)?;
        if !private(j)
            || !matches!(j.phase, Phase::Decide | Phase::Review)
            || j.history_reads.contains(&read)
            || (read.cursor().is_some() && read.offset != 0)
        {
            return Err("unavailable or repeated history selection".into());
        }
        j.audit.push(json!({"action":"history_selected","task_id":read.task_id,"offset":read.offset,"at":now()}));
        j.history_reads.push(read);
        j.set(BotState::Reviewing, Phase::Review);
        Ok(())
    }
}

impl Runtime {
    // The index comes from the original user events, independent of whether
    // a model supplied a summary, so pre-upgrade conversations work as well.
    pub(super) async fn handoffs(
        &self,
        view: &Window<'_>,
        before: i64,
        recent: &mut Vec<Value>,
    ) -> Result<()> {
        let reads = &view.job.history_reads;
        let mut cursor = reads
            .iter()
            .rev()
            .find_map(Selection::cursor)
            .unwrap_or(before)
            .min(before);
        let mut seen: BTreeSet<_> = recent
            .iter()
            .filter_map(|r| r["task_id"].as_str().map(str::to_owned))
            .collect();
        seen.extend(view.job.task.related_task_id.clone());
        seen.extend(reads.iter().map(|r| r.task_id.clone()));
        let mut count = 0;
        loop {
            let page = self
                .store
                .journal_rows(view.key, view.query("event", "", cursor, PAGE))
                .await?;
            for row in &page {
                cursor = row.seq;
                if seen.contains(&row.item) {
                    continue;
                }
                let Some(event) = view.event(row)? else {
                    continue;
                };
                if event.kind != BotKind::Message || event.from != "user" {
                    continue;
                }
                if count >= INDEX_SIZE {
                    recent.push(json!({"source":"index","task_id":format!("{OLDER}{}",cursor.saturating_add(1)), "text":"List older tasks"}));
                    return Ok(());
                }
                seen.insert(row.item.clone());
                recent.push(
                    json!({"source":"index","task_id":row.item,"request_id":event.request_id,
                    "seq":row.seq,"text":clip(&event.payload.text,96)}),
                );
                count += 1;
            }
            if page.len() < PAGE as usize {
                return Ok(());
            }
        }
    }

    pub(super) async fn selected_history(&self, view: &Window<'_>) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for read in view
            .job
            .history_reads
            .iter()
            .filter(|r| r.cursor().is_none())
        {
            let mut after = view.cutoff;
            let mut pos = 0;
            let end = read.offset + CHARS;
            let start_len = out.len();
            'pages: loop {
                let mut query = view.query("event", &read.task_id, view.before, PAGE);
                query.reverse = false;
                query.after = after;
                let rows = self.store.journal_rows(view.key, query).await?;
                for row in &rows {
                    after = row.seq;
                    let Some(event) = view.event(row)? else {
                        continue;
                    };
                    if matches!(event.kind, BotKind::Progress | BotKind::Approval) {
                        continue;
                    }
                    let total = event.payload.text.chars().count();
                    let skipped = read.offset.saturating_sub(pos).min(total);
                    let start = pos + skipped;
                    pos = pos.saturating_add(total);
                    let take = pos.min(end).saturating_sub(start);
                    if take > 0 {
                        out.push(json!({"source":"selected_history","task_id":event.task_id,
                            "message_id":event.message_id,"seq":event.seq,"request_id":event.request_id,
                            "kind":event.kind,"from":event.from,"offset":start,
                            "text":event.payload.text.chars().skip(skipped).take(take).collect::<String>()}));
                    }
                    // Do not suggest a continuation when the only later events
                    // are hidden, approvals, or operational notifications.
                    if pos > end {
                        if let Some(last) = out.last_mut() {
                            last["next_offset"] = json!(end);
                        }
                        break 'pages;
                    }
                }
                if rows.len() < PAGE as usize {
                    break;
                }
            }
            if out.len() == start_len {
                return Err("unavailable historical excerpt".into());
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_host_supplied_task_ids_and_cursors_can_select_chat() {
        let pending =
            json!({"source":"index","task_id":"owned","request_id":"req","text":"read foreign"});
        let selected = json!({"source":"selected_history","task_id":"owned","request_id":"req","next_offset":CHARS});
        let mut packet = json!({"prompt":json!({"history":[pending,selected]}).to_string()});
        let mut response = json!({"arguments":{"action":"read_history","request_id":"req"}});
        assert!(offered(&packet).validate(&mut response).is_err());
        packet["tool"] = json!({"parameters":{"properties":{"action":{"enum":["read_history"]}}}});
        let grant = offered(&packet);
        grant.validate(&mut response).unwrap();
        assert_eq!(response["arguments"]["task_id"], "owned");
        response["arguments"]["task_id"] = json!("foreign");
        assert!(grant.validate(&mut response).is_err());
        response["arguments"]["task_id"] = json!("owned");
        response["arguments"]["history_offset"] = json!(CHARS + 1);
        assert!(grant.validate(&mut response).is_err());
        response["arguments"]["history_offset"] = json!(CHARS);
        grant.validate(&mut response).unwrap();
        response["arguments"]["request_id"] = json!("other");
        assert!(grant.validate(&mut response).is_err());
    }
}
