//! Token usage metering ("usage" journal rows) and ranged analytics aggregation.
use super::*;
use agistack_runtime::journal::JournalQuery;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, TimeZone, Timelike, Utc};

pub(super) const USAGE_CATEGORY: &str = "usage";
const USAGE_PAGE_SIZE: i64 = 500;
const MAX_USAGE_ROWS: usize = 20_000;
const CLOCK_SKEW_MARGIN_MS: i64 = 60_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct UsageRecord {
    pub ts: i64,
    pub bot_id: String,
    pub conversation_id: String,
    pub provider: String,
    pub model: String,
    pub kind: BotUsageKind,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
}

fn kind_key_label(kind: BotUsageKind) -> (&'static str, &'static str) {
    match kind {
        BotUsageKind::Turn => ("turn", "Turn"),
        BotUsageKind::Observe => ("observe", "Observe"),
        BotUsageKind::Side => ("side", "Side Chat"),
        BotUsageKind::Suggest => ("suggest", "Suggest"),
        BotUsageKind::Intro => ("intro", "Intro"),
        BotUsageKind::Routine => ("routine", "Routine"),
    }
}

pub(super) fn extract_tokens(response: &Value) -> (u64, u64, u64) {
    let usage_obj = response.get("usage").filter(|v| v.is_object());
    let input = response["input_tokens"]
        .as_u64()
        .or_else(|| response["prompt_tokens"].as_u64())
        .or_else(|| usage_obj.and_then(|u| u["input_tokens"].as_u64()))
        .or_else(|| usage_obj.and_then(|u| u["prompt_tokens"].as_u64()))
        .unwrap_or(0);
    let output = response["output_tokens"]
        .as_u64()
        .or_else(|| response["completion_tokens"].as_u64())
        .or_else(|| usage_obj.and_then(|u| u["output_tokens"].as_u64()))
        .or_else(|| usage_obj.and_then(|u| u["completion_tokens"].as_u64()))
        .unwrap_or(0);
    let sum = input.saturating_add(output);
    let reported_total = response["total_tokens"]
        .as_u64()
        .or_else(|| response["usage"].as_u64())
        .or_else(|| usage_obj.and_then(|u| u["total_tokens"].as_u64()))
        .unwrap_or(0);
    let total = if reported_total > 0 {
        reported_total.max(sum)
    } else {
        sum
    };
    (input, output, total)
}

pub(super) fn resolve_provider_model(
    response: &Value,
    metered_provider: Option<&str>,
    metered_model: Option<&str>,
    fallback_provider: &str,
    fallback_model: &str,
) -> (String, String) {
    let pick = |a: Option<&str>, b: Option<&str>, c: &str| {
        a.map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| b.map(str::trim).filter(|s| !s.is_empty()))
            .or_else(|| {
                let t = c.trim();
                (!t.is_empty()).then_some(t)
            })
            .unwrap_or_default()
            .to_owned()
    };
    (
        pick(
            response["provider"].as_str(),
            metered_provider,
            fallback_provider,
        ),
        pick(response["model"].as_str(), metered_model, fallback_model),
    )
}

impl Account {
    pub(super) fn push_usage(&mut self, record: UsageRecord) {
        let Ok(body) = serde_json::to_string(&record) else {
            return;
        };
        let seq = self.tick();
        self.additions.push(store::Entry {
            category: USAGE_CATEGORY,
            seq,
            channel: record.conversation_id,
            item: record.bot_id,
            body,
        });
    }

    pub(super) fn record_job_usage(&mut self, claim: &Job, j: &Job, response: &Value) {
        if !matches!(
            claim.phase,
            Phase::Decide | Phase::Review | Phase::Observe | Phase::Introduce
        ) || claim.context.billed.is_some()
            || j.context.repository.is_some()
        {
            return;
        }
        let kind = match claim.phase {
            Phase::Observe => BotUsageKind::Observe,
            Phase::Introduce => BotUsageKind::Intro,
            _ if j.task.routine_id.is_some() => BotUsageKind::Routine,
            _ => BotUsageKind::Turn,
        };
        let (input_tokens, output_tokens, total_tokens) = extract_tokens(response);
        let (provider, model) = resolve_provider_model(
            response,
            j.context.metered_provider.as_deref(),
            j.context.metered_model.as_deref(),
            &j.config.provider,
            &j.config.model,
        );
        self.push_usage(UsageRecord {
            ts: now(),
            bot_id: j.task.bot_id.clone(),
            conversation_id: j.task.conversation_id.clone(),
            provider,
            model,
            kind,
            input_tokens,
            output_tokens,
            total_tokens,
        });
    }

    pub(super) fn record_verdict_usage(&mut self, j: &Job, input: u32, output: u32, usage: u32) {
        let kind = if j.task.routine_id.is_some() {
            BotUsageKind::Routine
        } else {
            BotUsageKind::Turn
        };
        let input_tokens = u64::from(input);
        let output_tokens = u64::from(output);
        let total_tokens = u64::from(usage).max(input_tokens.saturating_add(output_tokens));
        let (provider, model) = resolve_provider_model(
            &Value::Null,
            j.context.metered_provider.as_deref(),
            j.context.metered_model.as_deref(),
            &j.config.provider,
            &j.config.model,
        );
        self.push_usage(UsageRecord {
            ts: now(),
            bot_id: j.task.bot_id.clone(),
            conversation_id: j.task.conversation_id.clone(),
            provider,
            model,
            kind,
            input_tokens,
            output_tokens,
            total_tokens,
        });
    }
}

fn build_buckets(range: BotUsageRange, now_ms: i64) -> Vec<BotUsageBucket> {
    let dt = DateTime::<Utc>::from_timestamp_millis(now_ms).unwrap_or(DateTime::UNIX_EPOCH);
    let make = |label: String, start_ms: i64| BotUsageBucket {
        label,
        start_ms,
        input_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        calls: 0,
        by_bot: BTreeMap::new(),
        by_model: BTreeMap::new(),
    };
    match range {
        BotUsageRange::Hours24 => {
            let end_hour = dt
                .date_naive()
                .and_hms_opt(dt.hour(), 0, 0)
                .map(|n| Utc.from_utc_datetime(&n))
                .unwrap_or(dt);
            let start = end_hour - ChronoDuration::hours(23);
            (0..24)
                .map(|i| {
                    let b = start + ChronoDuration::hours(i);
                    make(b.format("%H:00").to_string(), b.timestamp_millis())
                })
                .collect()
        }
        BotUsageRange::Days7 => daily_buckets(dt, 7),
        BotUsageRange::Days30 => daily_buckets(dt, 30),
        BotUsageRange::Weeks12 => {
            let today = dt
                .date_naive()
                .and_hms_opt(0, 0, 0)
                .map(|n| Utc.from_utc_datetime(&n))
                .unwrap_or(dt);
            let days_from_mon = i64::from(dt.weekday().num_days_from_monday());
            let this_monday = today - ChronoDuration::days(days_from_mon);
            let start = this_monday - ChronoDuration::weeks(11);
            (0..12)
                .map(|i| {
                    let b = start + ChronoDuration::weeks(i);
                    make(b.format("%G-W%V").to_string(), b.timestamp_millis())
                })
                .collect()
        }
        BotUsageRange::Months12 => {
            let cur_total_months = dt.year() * 12 + (dt.month() as i32 - 1);
            (0..12)
                .map(|i| {
                    let total = cur_total_months - (11 - i);
                    let year = total.div_euclid(12);
                    let month = (total.rem_euclid(12) + 1) as u32;
                    let start_ms = Utc
                        .with_ymd_and_hms(year, month, 1, 0, 0, 0)
                        .single()
                        .map_or(0, |d| d.timestamp_millis());
                    make(format!("{year:04}-{month:02}"), start_ms)
                })
                .collect()
        }
    }
}

fn daily_buckets(dt: DateTime<Utc>, days: i64) -> Vec<BotUsageBucket> {
    let today = dt
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .map(|n| Utc.from_utc_datetime(&n))
        .unwrap_or(dt);
    let start = today - ChronoDuration::days(days - 1);
    (0..days)
        .map(|i| {
            let b = start + ChronoDuration::days(i);
            BotUsageBucket {
                label: b.format("%Y-%m-%d").to_string(),
                start_ms: b.timestamp_millis(),
                input_tokens: 0,
                output_tokens: 0,
                total_tokens: 0,
                calls: 0,
                by_bot: BTreeMap::new(),
                by_model: BTreeMap::new(),
            }
        })
        .collect()
}

fn sort_breakdowns(map: BTreeMap<String, BotUsageBreakdown>) -> Vec<BotUsageBreakdown> {
    let mut rows: Vec<BotUsageBreakdown> = map.into_values().collect();
    rows.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| b.calls.cmp(&a.calls))
            .then_with(|| a.key.cmp(&b.key))
    });
    rows
}

fn add_breakdown(
    map: &mut BTreeMap<String, BotUsageBreakdown>,
    key: String,
    label: String,
    provider: Option<String>,
    rec: &UsageRecord,
) {
    let entry = map.entry(key.clone()).or_insert_with(|| BotUsageBreakdown {
        key,
        label,
        provider,
        input_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        calls: 0,
    });
    entry.input_tokens = entry.input_tokens.saturating_add(rec.input_tokens);
    entry.output_tokens = entry.output_tokens.saturating_add(rec.output_tokens);
    entry.total_tokens = entry.total_tokens.saturating_add(rec.total_tokens);
    entry.calls = entry.calls.saturating_add(1);
}

pub(super) fn aggregate_usage(
    records: &[UsageRecord],
    bots: &BTreeMap<String, BotDefinition>,
    range: BotUsageRange,
    now_ms: i64,
) -> BotUsageReport {
    let mut buckets = build_buckets(range, now_ms);
    let from_ms = buckets.first().map_or(now_ms, |b| b.start_ms);
    let to_ms = now_ms;

    let mut total_input = 0u64;
    let mut total_output = 0u64;
    let mut total_tokens = 0u64;
    let mut total_calls = 0u32;
    let mut by_bot = BTreeMap::new();
    let mut by_model = BTreeMap::new();
    let mut by_kind = BTreeMap::new();

    for rec in records {
        if rec.ts < from_ms || rec.ts > to_ms {
            continue;
        }
        let bot_key = if rec.bot_id.trim().is_empty() {
            "_draft".to_owned()
        } else {
            rec.bot_id.clone()
        };
        let bot_label = if rec.bot_id.trim().is_empty() {
            "Onboarding Draft".to_owned()
        } else {
            bots.get(&rec.bot_id)
                .map(|b| b.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| rec.bot_id.clone())
        };

        let prov = rec.provider.trim();
        let mdl = rec.model.trim();
        let model_key = match (prov.is_empty(), mdl.is_empty()) {
            (false, false) => format!("{prov}/{mdl}"),
            (true, false) => mdl.to_owned(),
            (false, true) => prov.to_owned(),
            (true, true) => "default".to_owned(),
        };
        let model_label = if !mdl.is_empty() {
            mdl.to_owned()
        } else {
            model_key.clone()
        };
        let model_provider = (!prov.is_empty()).then(|| prov.to_owned());

        let (kind_key, kind_label) = kind_key_label(rec.kind);

        total_input = total_input.saturating_add(rec.input_tokens);
        total_output = total_output.saturating_add(rec.output_tokens);
        total_tokens = total_tokens.saturating_add(rec.total_tokens);
        total_calls = total_calls.saturating_add(1);

        if !buckets.is_empty() {
            let idx = buckets
                .partition_point(|b| b.start_ms <= rec.ts)
                .saturating_sub(1);
            let bucket = &mut buckets[idx];
            bucket.input_tokens = bucket.input_tokens.saturating_add(rec.input_tokens);
            bucket.output_tokens = bucket.output_tokens.saturating_add(rec.output_tokens);
            bucket.total_tokens = bucket.total_tokens.saturating_add(rec.total_tokens);
            bucket.calls = bucket.calls.saturating_add(1);
            let bot_slot = bucket.by_bot.entry(bot_key.clone()).or_insert(0);
            *bot_slot = bot_slot.saturating_add(rec.total_tokens);
            let model_slot = bucket.by_model.entry(model_key.clone()).or_insert(0);
            *model_slot = model_slot.saturating_add(rec.total_tokens);
        }

        add_breakdown(&mut by_bot, bot_key, bot_label, None, rec);
        add_breakdown(&mut by_model, model_key, model_label, model_provider, rec);
        add_breakdown(
            &mut by_kind,
            kind_key.to_owned(),
            kind_label.to_owned(),
            None,
            rec,
        );
    }

    BotUsageReport {
        range,
        from_ms,
        to_ms,
        input_tokens: total_input,
        output_tokens: total_output,
        total_tokens,
        calls: total_calls,
        buckets,
        by_bot: sort_breakdowns(by_bot),
        by_model: sort_breakdowns(by_model),
        by_kind: sort_breakdowns(by_kind),
    }
}

impl Runtime {
    pub(super) async fn record_standalone_usage(
        &self,
        owner: &Owner,
        record: UsageRecord,
    ) -> Result<()> {
        self.store
            .update(owner, |a| {
                a.push_usage(record.clone());
                Ok(())
            })
            .await
    }

    pub async fn usage_report(
        &self,
        owner: &Owner,
        range: BotUsageRange,
    ) -> Result<BotUsageReport> {
        let account = self.store.read(owner).await?;
        let now_ms = now();
        let from_ms = build_buckets(range, now_ms)
            .first()
            .map_or(now_ms, |b| b.start_ms);

        let mut records = Vec::new();
        let mut through = i64::MAX;
        let mut scanned = 0usize;
        while scanned < MAX_USAGE_ROWS && through > 0 {
            let batch = ((MAX_USAGE_ROWS - scanned) as i64).min(USAGE_PAGE_SIZE);
            let rows = self
                .store
                .journal_rows(
                    owner,
                    JournalQuery {
                        category: USAGE_CATEGORY.into(),
                        channel: String::new(),
                        item: String::new(),
                        after: i64::MIN,
                        through,
                        reverse: true,
                        limit: batch,
                        ..Default::default()
                    },
                )
                .await?;
            if rows.is_empty() {
                break;
            }
            scanned += rows.len();
            let mut min_seq = through;
            let mut reached_before_window = false;
            for row in &rows {
                min_seq = min_seq.min(row.seq);
                let rec: UsageRecord = serde_json::from_str(&row.body)
                    .map_err(|_| "corrupt journal record".to_owned())?;
                if rec.ts < from_ms.saturating_sub(CLOCK_SKEW_MARGIN_MS) {
                    reached_before_window = true;
                }
                records.push(rec);
            }
            through = min_seq.saturating_sub(1);
            if rows.len() < batch as usize || reached_before_window {
                break;
            }
        }

        let effective_now = records
            .iter()
            .map(|r| r.ts)
            .max()
            .unwrap_or(now_ms)
            .max(now_ms);
        Ok(aggregate_usage(
            &records,
            &account.bots,
            range,
            effective_now,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_tokens_handles_flat_and_nested_usage_shapes() {
        assert_eq!(
            extract_tokens(&json!({"input_tokens": 120, "output_tokens": 30, "usage": 150})),
            (120, 30, 150)
        );
        assert_eq!(
            extract_tokens(&json!({"prompt_tokens": 80, "completion_tokens": 20})),
            (80, 20, 100)
        );
        assert_eq!(
            extract_tokens(
                &json!({"usage": {"prompt_tokens": 40, "completion_tokens": 10, "total_tokens": 55}})
            ),
            (40, 10, 55)
        );
        assert_eq!(extract_tokens(&json!({"usage": 99})), (0, 0, 99));
    }

    #[test]
    fn aggregate_usage_buckets_all_ranges_including_year_boundary_months() {
        // Fixed timestamp: 2026-01-15T14:30:00Z
        let now_ms = Utc
            .with_ymd_and_hms(2026, 1, 15, 14, 30, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let dec_ms = Utc
            .with_ymd_and_hms(2025, 12, 20, 10, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let bots = BTreeMap::from([(
            "b1".to_owned(),
            BotDefinition {
                id: "b1".into(),
                name: "Chief".into(),
                ..Default::default()
            },
        )]);
        let records = vec![
            UsageRecord {
                ts: now_ms - 1_000,
                bot_id: "b1".into(),
                conversation_id: "bot:b1".into(),
                provider: "openai".into(),
                model: "gpt-4o".into(),
                kind: BotUsageKind::Turn,
                input_tokens: 100,
                output_tokens: 50,
                total_tokens: 150,
            },
            UsageRecord {
                ts: dec_ms,
                bot_id: "b1".into(),
                conversation_id: "bot:b1".into(),
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                kind: BotUsageKind::Side,
                input_tokens: 200,
                output_tokens: 100,
                total_tokens: 300,
            },
        ];

        let report_12m = aggregate_usage(&records, &bots, BotUsageRange::Months12, now_ms);
        assert_eq!(report_12m.buckets.len(), 12);
        assert_eq!(report_12m.buckets[0].label, "2025-02");
        assert_eq!(report_12m.buckets[10].label, "2025-12");
        assert_eq!(report_12m.buckets[10].total_tokens, 300);
        assert_eq!(report_12m.buckets[11].label, "2026-01");
        assert_eq!(report_12m.buckets[11].total_tokens, 150);
        assert_eq!(report_12m.total_tokens, 450);

        let report_24h = aggregate_usage(&records, &bots, BotUsageRange::Hours24, now_ms);
        assert_eq!(report_24h.buckets.len(), 24);
        assert_eq!(report_24h.total_tokens, 150);
        assert_eq!(report_24h.buckets[23].total_tokens, 150);

        let report_12w = aggregate_usage(&records, &bots, BotUsageRange::Weeks12, now_ms);
        assert_eq!(report_12w.buckets.len(), 12);
        assert_eq!(report_12w.total_tokens, 450);
    }
}
