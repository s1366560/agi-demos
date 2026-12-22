//! A model selects repository scope. Only the runtime can advance its cursor.
//! No source code is copied into the scheduler or accepted from model output.
use super::*;
mod dispatch;
mod inference;
mod packing;
mod reading;
mod recheck;

#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Cursor {
    file: usize,
    line: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Plan {
    read: String,
    list: String,
    zh: bool,
    revision: u32,
    snapshot: Option<Snapshot>,
    cursor: Cursor,
    last_file: Option<(String, String, u32)>,
    lines: u64,
    batches: usize,
    notes: Vec<Note>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending: Vec<Batch>,
    #[serde(default)]
    focus: Option<recheck::Focus>,
    pub(super) accepted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Snapshot {
    fingerprint: String,
    count: usize,
    bytes: u64,
    groups: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Note {
    #[serde(default)]
    citations: Vec<String>,
    level: u32,
    text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Verdict {
    arguments: Value,
    usage: u32,
    input: u32,
    output: u32,
    corrections: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Batch {
    end: Cursor,
    proof: Vec<Value>,
    verdict: Verdict,
}

// Only produced by the worker after reading, checking scope and calling
// the bound model. Model responses occupy the arguments field alone.
#[derive(Serialize, Deserialize)]
enum Step {
    Inventory(Snapshot),
    Review(Vec<Batch>),
    Interrupted(Vec<Batch>, String),
    Reduce {
        start: usize,
        count: usize,
        verdict: Verdict,
    },
    Select {
        verdict: Verdict,
        targets: Vec<String>,
    },
    Check {
        verdict: Verdict,
        path: String,
        version: String,
        calls: Vec<String>,
        entire: bool,
    },
    Accept(Verdict),
}

pub(super) fn eligible(j: &Job, tools: &[Value]) -> bool {
    j.depth == 0
        && j.task.routine_id.is_none()
        && j.task.memory_receipt.is_none()
        && j.task.control != Some(true)
        && j.task.parent_task_id.is_none()
        && !j.config.workspace.is_empty()
        && !j.context.report
        && j.reviews.is_empty()
        && j.context.repository.is_none()
        && j.context.archives.is_empty()
        && matches!(j.phase, Phase::Decide | Phase::Review)
        && ["read", "list"]
            .iter()
            .all(|&name| tools.iter().any(|t| t["name"] == name))
}

pub(super) fn offer(system: &mut String, tool: &mut Value) {
    system.push_str(r#"
First choose work_scope based on THIS request. Use repository for an authorized full project code review or code audit, including a general request to audit code without a narrower scope. In that case call bot_decide with action repository_review, work_scope repository, locale zh or en, and a short plan in text. This starts an exhaustive read-only review of eligible workspace source, tests and build configurations in batches, with coverage tracking and final verification. Do not sample, start with an individual tool, ask for scope or reuse any earlier review. Use focused for explicitly limited reviews (e.g. a change set, module or sample), other for all other work including questions, controls and tasks prohibiting tools. Respect exclusions, explicit limits and user privacy."#);
    let schema = &mut tool["parameters"];
    schema["required"]
        .as_array_mut()
        .unwrap()
        .push(json!("work_scope"));
    let p = &mut schema["properties"];
    p["work_scope"] = json!({"type":"string","enum":["repository","focused","other"]});
    p["locale"] = json!({"type":"string","enum":["zh","en"]});
    p["action"]["enum"]
        .as_array_mut()
        .unwrap()
        .push(json!("repository_review"));
}

impl Account {
    pub(super) fn start_repository(
        &mut self,
        j: &mut Job,
        d: &Value,
        tools: &[Value],
    ) -> Result<()> {
        if d["work_scope"] != "repository" || !eligible(j, tools) {
            return Err("Repository review was not offered for this operation".into());
        }
        let binding = |name: &str| -> Result<String> {
            if !self.permits_tool_for(j, self.active(&j.config.id)?, name) {
                return Err("Workspace permission revoked".into());
            }
            tools
                .iter()
                .find(|t| t["name"] == name)
                .and_then(|t| t["binding"].as_str())
                .filter(|x| !x.is_empty())
                .map(String::from)
                .ok_or("Missing workspace tool binding".into())
        };
        let zh = d["locale"] == "zh";
        j.context.repository = Some(Plan {
            read: binding("read")?,
            list: binding("list")?,
            zh,
            revision: j.context.revision,
            snapshot: None,
            cursor: Cursor::default(),
            last_file: None,
            lines: 0,
            batches: 0,
            notes: vec![],
            pending: vec![],
            focus: None,
            accepted: false,
        });
        let plan=d["text"].as_str().filter(|s|!s.trim().is_empty()).unwrap_or(if zh {
            "我会先确认仓库范围，再逐批阅读源码和测试，核对覆盖情况后交付报告。"
        }else{"I will inventory the workspace, review the code in batches and check coverage before reporting."});
        self.progress(j, plan, true);
        j.set(BotState::Running, Phase::Review);
        Ok(())
    }

    pub(super) fn accept_repository_step(&mut self, j: &mut Job, raw: &Value) -> Result<()> {
        let step: Step =
            serde_json::from_value(raw.clone()).map_err(|_| "Invalid review checkpoint")?;
        let mut p = j.context.repository.take().ok_or("Missing review plan")?;
        // Restore the plan even on rejection. Recovery must never bypass it.
        let result = self.advance(j, &mut p, step);
        j.context.repository = Some(p);
        if let Some(response) = result? {
            self.decide(j, response, &[])?;
        }
        Ok(())
    }

    fn advance(&mut self, j: &mut Job, p: &mut Plan, step: Step) -> Result<Option<Value>> {
        let (text, announce) = match step {
            Step::Inventory(s) if s.count > 0 => {
                let n = s.count;
                let text = if p.zh {
                    format!("已确定范围，共 {n} 个源码、测试和工程文件。将逐批静态审阅，最后复核覆盖范围与发现。")
                } else {
                    format!("Found {n} source, test and project files. I will review each batch and verify coverage before delivery.")
                };
                p.snapshot = Some(s);
                p.revision = j.context.revision;
                p.cursor = Cursor::default();
                p.last_file = None;
                p.batches = 0;
                p.lines = 0;
                p.notes.clear();
                p.focus = None;
                p.pending.clear();
                j.audit.push(json!({"action":"repository_inventory","count":n,"revision":p.revision,"at":now()}));
                (text, true)
            }
            Step::Interrupted(ready, reason) => {
                // No coverage is credited across a gap. A subsequent explicit
                // recovery can reuse the verified siblings after fresh reads.
                j.audit
                    .push(json!({"action":"review_interrupted","stored":ready.len(),"at":now()}));
                p.pending = ready;
                return Err(reason);
            }
            Step::Review(batches) if !batches.is_empty() => {
                p.pending.clear();
                let total = p.snapshot.as_ref().ok_or("No inventory")?.count;
                let prior = p.cursor.file;
                for b in batches {
                    p.record_batch(&b)?;
                    record(j, "review_sources", &b.verdict);
                    self.record_verdict_usage(
                        j,
                        b.verdict.input,
                        b.verdict.output,
                        b.verdict.usage,
                    );
                    let seq = self.tick();
                    self.additions.push(store::Entry{seq, category:"source_review",channel:j.task.task_id.clone(),
                        item:p.batches.to_string(),body:json!({"scope":p.snapshot.as_ref().unwrap().fingerprint,
                        "revision":p.revision,"proof":b.proof,"review":b.verdict.arguments["complete_review"],"attestation":"complete_review"}).to_string()});
                }
                let n = p.cursor.file;
                let lines = p.lines;
                let text = if p.zh {
                    format!("已审阅 {n}/{total} 个文件，共 {lines} 行。")
                } else {
                    format!("Reviewed {n}/{total} files, {lines} lines covered.")
                };
                (text, n * 4 / total > prior * 4 / total)
            }
            Step::Reduce {
                start,
                count,
                verdict,
            } if count >= 2 && start.saturating_add(count) <= p.notes.len() => {
                let text = review(&verdict)?;
                let citations = matched(&text, &references(&p.notes[start..start + count]))?;
                let level = p.notes[start..start + count]
                    .iter()
                    .map(|n| n.level)
                    .max()
                    .unwrap()
                    + 1;
                p.notes.splice(
                    start..start + count,
                    [Note {
                        level,
                        text,
                        citations,
                    }],
                );
                record(j, "review_digest", &verdict);
                self.record_verdict_usage(j, verdict.input, verdict.output, verdict.usage);
                (String::new(), false)
            }
            Step::Select { verdict, targets } if p.complete() => {
                let n = targets.len();
                let (v_in, v_out, v_use) = (verdict.input, verdict.output, verdict.usage);
                recheck::select(j, p, verdict, targets)?;
                self.record_verdict_usage(j, v_in, v_out, v_use);
                (
                    if p.zh {
                        format!(
                            "全仓静态审阅已覆盖清单。正在回读 {n} 个重点文件，核对候选发现后汇总。"
                        )
                    } else {
                        format!("All source ranges reviewed. Rechecking findings against {n} files before delivery.")
                    },
                    true,
                )
            }
            Step::Check {
                verdict,
                path,
                version,
                calls,
                entire,
            } if p.complete() => {
                let (v_in, v_out, v_use) = (verdict.input, verdict.output, verdict.usage);
                recheck::checked(j, p, verdict, path, version, calls, entire)?;
                self.record_verdict_usage(j, v_in, v_out, v_use);
                (String::new(), false)
            }
            Step::Accept(verdict) if p.complete() && p.revision == j.context.revision => {
                let d = &verdict.arguments;
                if d["verified"] != true
                    || ["verification", "text"]
                        .iter()
                        .any(|&k| d[k].as_str().is_none_or(|s| s.trim().is_empty()))
                {
                    return Err(
                        "Repository acceptance failed. Findings preserved for review.".into(),
                    );
                }
                let verified = p.focus.as_ref().ok_or(UNGROUNDED)?.verified_names()?;
                matched(d["text"].as_str().unwrap(), &verified)?;
                p.accepted = true;
                let mut text = d["text"].as_str().unwrap().to_owned();
                let (files, lines, batches) = (p.cursor.file, p.lines, p.batches);
                let scope = if p.zh {
                    format!("静态审阅覆盖 {files}/{files} 个源码、测试及工程文件，{lines} 行，{batches} 批。未运行构建或测试。")
                } else {
                    format!("Static review coverage: {files}/{files} source, test and project files, {lines} lines in {batches} batches. No builds or tests executed.")
                };
                text.push_str(&format!("\n\n{scope}"));
                j.audit.push(json!({"action":"repository_accepted","files":files,"lines":lines,"batches":batches,"at":now()}));
                self.record_verdict_usage(j, verdict.input, verdict.output, verdict.usage);
                return Ok(Some(
                    json!({"usage":verdict.usage,"input_tokens":verdict.input,"output_tokens":verdict.output,
                    "arguments":{"action":"answer","verified":true,"verification":d["verification"],"text":text}}),
                ));
            }
            _ => return Err("Out-of-order repository review step".into()),
        };
        self.progress(j, &text, announce);
        j.set(
            if p.complete() {
                BotState::Reviewing
            } else {
                BotState::Running
            },
            Phase::Review,
        );
        Ok(None)
    }
}

// Evidence is tied to the actual input, never to the model's own list
// of files. The model assesses the substance of a finding. We check
// that its citations can be carried through each level of reduction.
const UNGROUNDED: &str = "MISSING_REVIEW_EVIDENCE";
fn source_names(proof: &[Value]) -> Vec<String> {
    proof
        .iter()
        .filter_map(|row| row["path"].as_str()?.rsplit('/').next().map(str::to_string))
        .collect()
}
fn references(notes: &[Note]) -> Vec<String> {
    notes
        .iter()
        .flat_map(|n| n.citations.iter().cloned())
        .collect()
}
fn matched(text: &str, names: &[String]) -> Result<Vec<String>> {
    let mut bound = names
        .iter()
        .filter(|n| !n.is_empty() && text.contains(n.as_str()) && text.trim() != n.as_str())
        .cloned()
        .collect::<Vec<_>>();
    bound.sort();
    bound.dedup();
    if bound.is_empty() {
        return Err(UNGROUNDED.into());
    }
    Ok(bound)
}

fn review(v: &Verdict) -> Result<String> {
    if v.arguments.get("reviewed_all").is_some_and(|v| v != true) {
        return Err(UNGROUNDED.into());
    }

    v.arguments["complete_review"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or("Missing reviewed evidence".into())
}
fn record(j: &mut Job, action: &str, v: &Verdict) {
    j.task.tokens = j.task.tokens.saturating_add(v.usage);
    j.steps = j.steps.saturating_add(1);
    j.audit.push(
        json!({"action":action,"usage":v.usage,"input_tokens":v.input,"output_tokens":v.output,
        "corrections":v.corrections,"at":now()}),
    );
}

impl Batch {
    fn covers(&self, end: &Cursor, proof: &[Value]) -> bool {
        self.end == *end
            && review(&self.verdict).is_ok()
            && !proof.is_empty()
            && self.proof.len() == proof.len()
            && self.proof.iter().zip(proof).all(|(old, new)| {
                ["path", "version", "from", "through", "total"]
                    .iter()
                    .all(|&key| !old[key].is_null() && old[key] == new[key])
            })
    }
}

impl Plan {
    fn complete(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| s.count > 0 && s.count == self.cursor.file)
            && self.cursor.line == 0
            && self.batches > 0
            && !self.notes.is_empty()
    }
    fn record_batch(&mut self, b: &Batch) -> Result<()> {
        let invalid = "Missing or non-contiguous source coverage";
        let mut cursor = self.cursor.clone();
        let mut previous = self.last_file.clone();
        let mut lines = 0;
        for row in &b.proof {
            let get = |key: &str| {
                row[key]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or(invalid)
            };
            let (first, last, total) = (get("from")?, get("through")?, get("total")?);
            let path = row["path"]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or(invalid)?;
            let version = row["version"]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or(invalid)?;
            if previous.as_ref().is_some_and(|(old, v, n)| {
                if cursor.line == 0 {
                    old.as_str() >= path
                } else {
                    old != path || v != version || *n != total
                }
            }) || first != cursor.line.checked_add(1).ok_or(invalid)?
                || last < cursor.line
                || last > total
                || (total != 0 && last < first)
                || row["calls"].as_array().is_none_or(|v| v.is_empty())
            {
                return Err(invalid.into());
            }
            previous = Some((path.into(), version.into(), total));
            lines += u64::from(last - cursor.line);
            if last == total {
                cursor.file += 1;
                cursor.line = 0;
            } else {
                cursor.line = last;
            }
        }
        if cursor == self.cursor
            || cursor != b.end
            || cursor.file > self.snapshot.as_ref().ok_or(invalid)?.count
        {
            return Err(invalid.into());
        }
        let text = review(&b.verdict)?;
        let citations = matched(&text, &source_names(&b.proof))?;
        self.notes.push(Note {
            level: 0,
            text,
            citations,
        });
        self.cursor = cursor;
        self.last_file = previous;
        self.lines += lines;
        self.batches += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn batch(path: &str, version: &str, from: u32, through: u32, file: usize, line: u32) -> Batch {
        Batch {
            proof: vec![
                json!({"path":path,"version":version,"calls":["x"],"from":from,"through":through,"total":600}),
            ],
            end: Cursor { file, line },
            verdict: Verdict {
                arguments: json!({"complete_review":format!("Verified source lines in {path}")}),
                usage: 1,
                input: 1,
                output: 0,
                corrections: 0,
            },
        }
    }
    #[test]
    fn ungrounded_notes_cannot_advance_or_survive_synthesis() {
        let files = vec!["foo.rs".to_string()];
        for text in ["review", "foo.rs", "read unrelated.rs"] {
            assert!(matched(text, &files).is_err());
        }
        let cites = matched("foo.rs:1 returns 3", &files).unwrap();
        assert_eq!(cites, files);
        let mut source = batch("foo.rs", "v", 1, 1, 0, 1);
        source.verdict.arguments["reviewed_all"] = json!(false);
        assert!(review(&source.verdict).is_err());
    }
    #[test]
    fn reuse_requires_exact_ranges_and_versions_but_fresh_read_ids() {
        let b = batch("a", "v", 1, 400, 0, 400);
        let mut reread = b.proof.clone();
        reread[0]["calls"] = json!(["new"]);
        assert!(b.covers(&b.end, &reread));
        reread[0]["version"] = json!("other");
        assert!(!b.covers(&b.end, &reread));
        assert!(!b.covers(&b.end, &batch("a", "v", 2, 400, 0, 400).proof));
    }
    #[test]
    fn partial_pages_overlap_gaps_and_replaced_versions_cannot_close_a_review() {
        let mut plan = Plan {
            read: "r".into(),
            list: "l".into(),
            zh: false,
            revision: 0,
            snapshot: Some(Snapshot {
                count: 2,
                bytes: 2000,
                groups: BTreeMap::new(),
                fingerprint: "f".into(),
            }),
            cursor: Cursor::default(),
            last_file: None,
            lines: 0,
            batches: 0,
            notes: vec![],
            pending: vec![],
            focus: None,
            accepted: false,
        };
        plan.record_batch(&batch("a", "one", 1, 400, 0, 400))
            .unwrap();
        assert!(!plan.complete());
        let mut plan: Plan = serde_json::from_value(serde_json::to_value(plan).unwrap()).unwrap();
        for next in [
            batch("a", "one", 1, 600, 1, 0),
            batch("a", "two", 401, 600, 1, 0),
            batch("a", "one", 402, 600, 1, 0),
            batch("b", "one", 401, 600, 1, 0),
        ] {
            assert!(plan.record_batch(&next).is_err());
            assert!(!plan.complete());
        }
        plan.record_batch(&batch("a", "one", 401, 600, 1, 0))
            .unwrap();
        assert!(plan.record_batch(&batch("a", "one", 1, 600, 2, 0)).is_err());
        assert!(!plan.complete());
        plan.record_batch(&batch("b", "two", 1, 600, 2, 0)).unwrap();
        assert!(plan.complete());
        assert_eq!(plan.lines, 1200);
    }

    #[test]
    fn repository_review_usage_skips_inventory_and_meters_verdict_steps() {
        let mut acct = Account::default();
        let def = BotDefinition {
            id: "reviewer".into(),
            name: "Reviewer".into(),
            provider: "openai".into(),
            model: "gpt-4o".into(),
            workspace: ".".into(),
            tools: vec!["read".into(), "list".into()],
            ..Default::default()
        };
        acct.bots.insert(def.id.clone(), def.clone());
        let mut job = Job::new(
            def,
            Value::Null,
            "bot:reviewer".into(),
            "Review repo".into(),
        );
        job.phase = Phase::Review;
        job.task.state = BotState::Running;
        job.fence = "lease-1".into();
        job.due = now() + 60_000;
        job.context.repository = Some(Plan {
            read: "r".into(),
            list: "l".into(),
            zh: false,
            revision: 0,
            snapshot: None,
            cursor: Cursor::default(),
            last_file: None,
            lines: 0,
            batches: 0,
            notes: vec![],
            pending: vec![],
            focus: None,
            accepted: false,
        });
        acct.jobs.insert(job.task.task_id.clone(), job.clone());

        // 1) Step::Inventory performs zero LLM calls -> must emit 0 "usage" rows.
        let inv = Step::Inventory(Snapshot {
            count: 1,
            bytes: 100,
            groups: BTreeMap::new(),
            fingerprint: "fp1".into(),
        });
        let inv_val = serde_json::to_value(inv).unwrap();
        acct.complete(&job, &Ok((inv_val, vec![]))).unwrap();
        let usage_after_inv: Vec<_> = acct
            .additions
            .iter()
            .filter(|e| e.category == crate::usage::USAGE_CATEGORY)
            .collect();
        assert_eq!(
            usage_after_inv.len(),
            0,
            "Step::Inventory must not log a bogus 0-token usage row"
        );

        // 2) Step::Review with real Verdict token counts -> logs exact usage row.
        let mut job2 = acct.jobs.get(&job.task.task_id).unwrap().clone();
        job2.fence = "lease-2".into();
        job2.due = now() + 60_000;
        acct.jobs.insert(job2.task.task_id.clone(), job2.clone());
        let mut b = batch("lib.rs", "v1", 1, 600, 1, 0);
        b.verdict.input = 320;
        b.verdict.output = 80;
        b.verdict.usage = 400;
        let rev_val = serde_json::to_value(Step::Review(vec![b])).unwrap();
        acct.complete(&job2, &Ok((rev_val, vec![]))).unwrap();

        let usage_rows: Vec<crate::usage::UsageRecord> = acct
            .additions
            .iter()
            .filter(|e| e.category == crate::usage::USAGE_CATEGORY)
            .map(|e| serde_json::from_str(&e.body).unwrap())
            .collect();
        assert_eq!(usage_rows.len(), 1);
        assert_eq!(usage_rows[0].input_tokens, 320);
        assert_eq!(usage_rows[0].output_tokens, 80);
        assert_eq!(usage_rows[0].total_tokens, 400);
        assert_eq!(usage_rows[0].provider, "openai");
        assert_eq!(usage_rows[0].model, "gpt-4o");
        assert_eq!(usage_rows[0].kind, BotUsageKind::Turn);

        // 3) Step::Select + Step::Check + Step::Accept each meter real Verdict tokens.
        let mut job3 = acct.jobs.get(&job.task.task_id).unwrap().clone();
        job3.fence = "lease-3".into();
        job3.due = now() + 60_000;
        acct.jobs.insert(job3.task.task_id.clone(), job3.clone());
        let sel = Step::Select {
            verdict: Verdict {
                arguments: json!({"complete_review": "Check lib.rs:1"}),
                input: 150,
                output: 50,
                usage: 200,
                corrections: 0,
            },
            targets: vec!["lib.rs".into()],
        };
        acct.complete(&job3, &Ok((serde_json::to_value(sel).unwrap(), vec![])))
            .unwrap();

        let mut job4 = acct.jobs.get(&job.task.task_id).unwrap().clone();
        job4.fence = "lease-4".into();
        job4.due = now() + 60_000;
        acct.jobs.insert(job4.task.task_id.clone(), job4.clone());
        let chk = Step::Check {
            verdict: Verdict {
                arguments: json!({"complete_review": "Confirmed lib.rs:1"}),
                input: 110,
                output: 40,
                usage: 150,
                corrections: 0,
            },
            path: "lib.rs".into(),
            version: "v1".into(),
            calls: vec!["c1".into()],
            entire: true,
        };
        acct.complete(&job4, &Ok((serde_json::to_value(chk).unwrap(), vec![])))
            .unwrap();

        let mut job5 = acct.jobs.get(&job.task.task_id).unwrap().clone();
        job5.fence = "lease-5".into();
        job5.due = now() + 60_000;
        acct.jobs.insert(job5.task.task_id.clone(), job5.clone());
        let acc = Step::Accept(Verdict {
            arguments: json!({
                "verified": true,
                "verification": "checked lib.rs",
                "text": "Findings for lib.rs"
            }),
            input: 210,
            output: 90,
            usage: 300,
            corrections: 0,
        });
        acct.complete(&job5, &Ok((serde_json::to_value(acc).unwrap(), vec![])))
            .unwrap();

        let all_usage: Vec<crate::usage::UsageRecord> = acct
            .additions
            .iter()
            .filter(|e| e.category == crate::usage::USAGE_CATEGORY)
            .map(|e| serde_json::from_str(&e.body).unwrap())
            .collect();
        assert_eq!(all_usage.len(), 4);
        assert_eq!(
            all_usage.iter().map(|r| r.total_tokens).collect::<Vec<_>>(),
            vec![400, 200, 150, 300]
        );
    }
}
