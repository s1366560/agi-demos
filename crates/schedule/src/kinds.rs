//! All 7 DSH-compatible civil-time scheduling primitives with DST-safe resolution:
//! `after`, `at`, `every`, `daily`, `weekly`, `cron`, and `rrule`.
//!
//! DST Policy (matching DeepSeek Harness & AGI Stack):
//! - Spring-forward gap (non-existent wall-clock time): skip that calendar day.
//! - Fall-back fold (ambiguous wall-clock time): choose the earliest UTC instant.

use std::str::FromStr;

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use croner::Cron;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::next_cron_fire;

pub const MIN_EVERY_SECONDS: u64 = 60;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ScheduleError {
    #[error("invalid time zone '{0}'")]
    InvalidTimeZone(String),
    #[error("invalid time '{0}' (expected HH:MM or HH:MM:SS)")]
    InvalidTime(String),
    #[error("invalid date '{0}' (expected YYYY-MM-DD)")]
    InvalidDate(String),
    #[error("invalid interval: {0}")]
    InvalidInterval(String),
    #[error("invalid weekdays: expected unique ISO weekdays 1..=7")]
    InvalidWeekdays,
    #[error("invalid cron expression '{0}'")]
    InvalidCron(String),
    #[error("schedule has no remaining future occurrence")]
    Exhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RRuleFreq {
    Daily,
    Weekly,
    Monthly,
}

/// Complete 7-kind schedule specification matching DSH timing kinds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleSpec {
    /// One-shot delayed fire (`after_seconds > 0`).
    After {
        after_seconds: u64,
        created_at_utc: DateTime<Utc>,
    },
    /// One-shot absolute instant (RFC 3339 UTC or local civil date+time+tz).
    At {
        #[serde(default)]
        timestamp_utc: Option<DateTime<Utc>>,
        #[serde(default)]
        local_date: Option<String>,
        #[serde(default)]
        local_time: Option<String>,
        #[serde(default)]
        time_zone: Option<String>,
    },
    /// Fixed-rate recurring interval (`every_seconds >= 60`), anchor-aligned.
    Every {
        every_seconds: u64,
        anchor_utc: DateTime<Utc>,
    },
    /// Daily wall-clock reminder (`HH:MM` or `HH:MM:SS`) in an explicit IANA time zone.
    Daily { time: String, time_zone: String },
    /// Weekly wall-clock reminder on unique ISO weekdays `1..=7` (Mon..Sun).
    Weekly {
        time: String,
        time_zone: String,
        weekdays: Vec<u8>,
    },
    /// Standard 5-field Vixie cron in an explicit IANA time zone.
    Cron {
        expression: String,
        time_zone: String,
    },
    /// RFC-5545 recurrence rule subset (`DAILY` | `WEEKLY` | `MONTHLY`) in IANA time zone.
    #[serde(rename = "rrule", alias = "r_rule")]
    RRule {
        freq: RRuleFreq,
        #[serde(default = "default_interval")]
        interval: u32,
        #[serde(default)]
        by_weekday: Vec<u8>,
        #[serde(default)]
        by_month_day: Vec<u32>,
        time: String,
        time_zone: String,
        #[serde(default)]
        until_utc: Option<DateTime<Utc>>,
        #[serde(default)]
        dtstart_utc: Option<DateTime<Utc>>,
        #[serde(default)]
        dtstart_ms: Option<i64>,
    },
}

fn default_interval() -> u32 {
    1
}

impl ScheduleSpec {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::After { .. } => "after",
            Self::At { .. } => "at",
            Self::Every { .. } => "every",
            Self::Daily { .. } => "daily",
            Self::Weekly { .. } => "weekly",
            Self::Cron { .. } => "cron",
            Self::RRule { .. } => "rrule",
        }
    }

    pub fn is_one_shot(&self) -> bool {
        matches!(self, Self::After { .. } | Self::At { .. })
    }

    /// Compute the next strictly future fire instant after `observed_at`.
    pub fn next_fire_after(
        &self,
        observed_at: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, ScheduleError> {
        match self {
            Self::After {
                after_seconds,
                created_at_utc,
            } => {
                if *after_seconds == 0 {
                    return Err(ScheduleError::InvalidInterval(
                        "after_seconds must be positive".into(),
                    ));
                }
                let target = *created_at_utc + Duration::seconds(*after_seconds as i64);
                Ok((target > observed_at).then_some(target))
            }
            Self::At {
                timestamp_utc,
                local_date,
                local_time,
                time_zone,
            } => {
                let target = if let Some(ts) = timestamp_utc {
                    *ts
                } else {
                    let date_str = local_date
                        .as_deref()
                        .ok_or_else(|| ScheduleError::InvalidDate("missing local_date".into()))?;
                    let time_str = local_time
                        .as_deref()
                        .ok_or_else(|| ScheduleError::InvalidTime("missing local_time".into()))?;
                    let tz_str = time_zone.as_deref().ok_or_else(|| {
                        ScheduleError::InvalidTimeZone("missing time_zone".into())
                    })?;
                    let tz = parse_tz(tz_str)?;
                    let date = NaiveDate::parse_from_str(date_str.trim(), "%Y-%m-%d")
                        .map_err(|_| ScheduleError::InvalidDate(date_str.to_string()))?;
                    let time = parse_time(time_str)?;
                    let naive = NaiveDateTime::new(date, time);
                    tz.from_local_datetime(&naive)
                        .earliest()
                        .map(|dt| dt.with_timezone(&Utc))
                        .ok_or(ScheduleError::Exhausted)?
                };
                Ok((target > observed_at).then_some(target))
            }
            Self::Every {
                every_seconds,
                anchor_utc,
            } => {
                if *every_seconds < MIN_EVERY_SECONDS {
                    return Err(ScheduleError::InvalidInterval(format!(
                        "every_seconds must be >= {MIN_EVERY_SECONDS}"
                    )));
                }
                let step = *every_seconds as i64;
                if *anchor_utc > observed_at {
                    return Ok(Some(*anchor_utc));
                }
                let elapsed = (observed_at - *anchor_utc).num_seconds();
                let steps = (elapsed / step) + 1;
                Ok(Some(*anchor_utc + Duration::seconds(steps * step)))
            }
            Self::Daily { time, time_zone } => {
                let tz = parse_tz(time_zone)?;
                let naive_time = parse_time(time)?;
                next_wall_clock_matching(observed_at, tz, naive_time, 366 * 4, |_| true).map(Some)
            }
            Self::Weekly {
                time,
                time_zone,
                weekdays,
            } => {
                let tz = parse_tz(time_zone)?;
                let naive_time = parse_time(time)?;
                let valid = validate_weekdays(weekdays)?;
                next_wall_clock_matching(observed_at, tz, naive_time, 366 * 4, |date| {
                    let iso = date.weekday().number_from_monday() as u8;
                    valid.contains(&iso)
                })
                .map(Some)
            }
            Self::Cron {
                expression,
                time_zone,
            } => {
                let tz = parse_tz(time_zone)?;
                let cron = Cron::from_str(expression.trim())
                    .map_err(|_| ScheduleError::InvalidCron(expression.clone()))?;
                next_cron_fire(&cron, tz, observed_at)
                    .map(Some)
                    .map_err(|_| ScheduleError::InvalidCron(expression.clone()))
            }
            Self::RRule {
                freq,
                interval,
                by_weekday,
                by_month_day,
                time,
                time_zone,
                until_utc,
                dtstart_utc,
                dtstart_ms,
            } => {
                if *interval == 0 {
                    return Err(ScheduleError::InvalidInterval(
                        "rrule interval must be >= 1".into(),
                    ));
                }
                let tz = parse_tz(time_zone)?;
                let naive_time = parse_time(time)?;
                let weekdays = if by_weekday.is_empty() {
                    Vec::new()
                } else {
                    validate_weekdays(by_weekday)?
                };
                let start_date = dtstart_utc
                    .or_else(|| dtstart_ms.and_then(DateTime::from_timestamp_millis))
                    .unwrap_or(observed_at)
                    .with_timezone(&tz)
                    .date_naive();
                let anchor_monday = start_date
                    - Duration::days(i64::from(start_date.weekday().num_days_from_monday()));
                let candidate = next_wall_clock_matching(
                    observed_at,
                    tz,
                    naive_time,
                    366 * 4,
                    |date| match freq {
                        RRuleFreq::Daily => {
                            let days = (date - start_date).num_days();
                            days >= 0 && (days as u32).is_multiple_of(*interval)
                        }
                        RRuleFreq::Weekly => {
                            let date_monday = date
                                - Duration::days(i64::from(date.weekday().num_days_from_monday()));
                            let week_days = (date_monday - anchor_monday).num_days();
                            let iso = date.weekday().number_from_monday() as u8;
                            week_days >= 0
                                && ((week_days / 7) as u32).is_multiple_of(*interval)
                                && (weekdays.is_empty() || weekdays.contains(&iso))
                        }
                        RRuleFreq::Monthly => {
                            let month_diff = (date.year() - start_date.year()) * 12
                                + (date.month() as i32 - start_date.month() as i32);
                            let day_match = if by_month_day.is_empty() {
                                date.day() == start_date.day()
                            } else {
                                by_month_day.contains(&date.day())
                            };
                            month_diff >= 0
                                && (month_diff as u32).is_multiple_of(*interval)
                                && day_match
                        }
                    },
                )?;
                if let Some(until) = until_utc {
                    if candidate > *until {
                        return Ok(None);
                    }
                }
                Ok(Some(candidate))
            }
        }
    }
}

fn parse_tz(raw: &str) -> Result<Tz, ScheduleError> {
    Tz::from_str(raw.trim()).map_err(|_| ScheduleError::InvalidTimeZone(raw.to_string()))
}

fn parse_time(raw: &str) -> Result<NaiveTime, ScheduleError> {
    let trimmed = raw.trim();
    NaiveTime::parse_from_str(trimmed, "%H:%M:%S%.f")
        .or_else(|_| NaiveTime::parse_from_str(trimmed, "%H:%M:%S"))
        .or_else(|_| NaiveTime::parse_from_str(trimmed, "%H:%M"))
        .map_err(|_| ScheduleError::InvalidTime(raw.to_string()))
}

fn validate_weekdays(days: &[u8]) -> Result<Vec<u8>, ScheduleError> {
    if days.is_empty() {
        return Err(ScheduleError::InvalidWeekdays);
    }
    let mut out = days.to_vec();
    out.sort_unstable();
    out.dedup();
    if out.len() != days.len() || out.iter().any(|&d| !(1..=7).contains(&d)) {
        return Err(ScheduleError::InvalidWeekdays);
    }
    Ok(out)
}

fn next_wall_clock_matching(
    observed_at: DateTime<Utc>,
    tz: Tz,
    time: NaiveTime,
    max_days: i64,
    predicate: impl Fn(NaiveDate) -> bool,
) -> Result<DateTime<Utc>, ScheduleError> {
    let start_date = observed_at.with_timezone(&tz).date_naive();
    for offset in 0..=max_days {
        let Some(date) = start_date.checked_add_days(chrono::Days::new(offset as u64)) else {
            break;
        };
        if !predicate(date) {
            continue;
        }
        let naive = NaiveDateTime::new(date, time);
        // DST gap returns None -> skip that day cleanly; DST fold returns earliest instant.
        if let Some(local) = tz.from_local_datetime(&naive).earliest() {
            let utc = local.with_timezone(&Utc);
            if utc > observed_at {
                return Ok(utc);
            }
        }
    }
    Err(ScheduleError::Exhausted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_seven_kinds_compute_dst_safe_next_fire_instants() {
        let now = DateTime::parse_from_rfc3339("2026-03-08T06:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        // 1. After
        let after = ScheduleSpec::After {
            after_seconds: 120,
            created_at_utc: now,
        };
        assert_eq!(
            after.next_fire_after(now).unwrap(),
            Some(now + Duration::seconds(120))
        );

        // 2. At
        let at = ScheduleSpec::At {
            timestamp_utc: Some(now + Duration::hours(1)),
            local_date: None,
            local_time: None,
            time_zone: None,
        };
        assert_eq!(
            at.next_fire_after(now).unwrap(),
            Some(now + Duration::hours(1))
        );

        // 3. Every (anchor-aligned)
        let every = ScheduleSpec::Every {
            every_seconds: 300,
            anchor_utc: now - Duration::seconds(100),
        };
        assert_eq!(
            every.next_fire_after(now).unwrap(),
            Some(now + Duration::seconds(200))
        );

        // 4. Daily across US spring-forward gap (2026-03-08 02:30 America/New_York does not exist!)
        let daily = ScheduleSpec::Daily {
            time: "02:30:00".into(),
            time_zone: "America/New_York".into(),
        };
        let next_daily = daily.next_fire_after(now).unwrap().unwrap();
        // Skips 2026-03-08 gap and fires on 2026-03-09 02:30 EDT = 06:30 UTC!
        assert_eq!(next_daily.to_rfc3339(), "2026-03-09T06:30:00+00:00");

        // 5. Weekly (Mon=1, Wed=3)
        let weekly = ScheduleSpec::Weekly {
            time: "09:00".into(),
            time_zone: "UTC".into(),
            weekdays: vec![1, 3],
        };
        let next_weekly = weekly.next_fire_after(now).unwrap().unwrap();
        assert_eq!(next_weekly.weekday().number_from_monday(), 1);

        // 6. Cron
        let cron = ScheduleSpec::Cron {
            expression: "0 9 * * 1-5".into(),
            time_zone: "UTC".into(),
        };
        assert!(cron.next_fire_after(now).unwrap().is_some());

        // 7. RRule (monthly on the 15th)
        let rrule = ScheduleSpec::RRule {
            freq: RRuleFreq::Monthly,
            interval: 1,
            by_weekday: vec![],
            by_month_day: vec![15],
            time: "10:00".into(),
            time_zone: "UTC".into(),
            until_utc: None,
            dtstart_utc: None,
            dtstart_ms: None,
        };
        let next_rrule = rrule.next_fire_after(now).unwrap().unwrap();
        assert_eq!(next_rrule.day(), 15);
    }

    #[test]
    fn rrule_weekly_interval_gt_1_preserves_dtstart_anchor() {
        let anchor = DateTime::parse_from_rfc3339("2026-03-02T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc); // Monday
        let rrule = ScheduleSpec::RRule {
            freq: RRuleFreq::Weekly,
            interval: 2,
            by_weekday: vec![1, 3], // Mon, Wed
            by_month_day: vec![],
            time: "09:00".into(),
            time_zone: "UTC".into(),
            until_utc: None,
            dtstart_utc: Some(anchor),
            dtstart_ms: None,
        };
        // After Monday week 0 -> Wednesday week 0 (2026-03-04)
        let wed_w0 = rrule.next_fire_after(anchor).unwrap().unwrap();
        assert_eq!(wed_w0.to_rfc3339(), "2026-03-04T09:00:00+00:00");
        // After Wednesday week 0 -> MUST skip week 1 and fire Monday week 2 (2026-03-16)
        let mon_w2 = rrule.next_fire_after(wed_w0).unwrap().unwrap();
        assert_eq!(mon_w2.to_rfc3339(), "2026-03-16T09:00:00+00:00");
        // After Monday week 2 -> Wednesday week 2 (2026-03-18)
        let wed_w2 = rrule.next_fire_after(mon_w2).unwrap().unwrap();
        assert_eq!(wed_w2.to_rfc3339(), "2026-03-18T09:00:00+00:00");
    }

    #[test]
    fn rrule_dtstart_ms_preserves_biweekly_anchor() {
        let anchor = DateTime::parse_from_rfc3339("2026-03-02T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let rrule = ScheduleSpec::RRule {
            freq: RRuleFreq::Weekly,
            interval: 2,
            by_weekday: vec![1],
            by_month_day: vec![],
            time: "09:00".into(),
            time_zone: "UTC".into(),
            until_utc: None,
            dtstart_utc: None,
            dtstart_ms: Some(anchor.timestamp_millis()),
        };
        let mon_w2 = rrule.next_fire_after(anchor).unwrap().unwrap();
        assert_eq!(mon_w2.to_rfc3339(), "2026-03-16T09:00:00+00:00");
    }
}
