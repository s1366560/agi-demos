//! Pure guest business rules. Never choose the authority, target session or operation key.
use serde_json::{json, Value};

pub(crate) fn process(topic: &str, v: Value) -> Result<Value, &'static str> {
    let text = |key: &str| v[key].as_str().ok_or("missing string");
    match topic {
        "schedule.create" => schedule(&v),
        "goal.set" => {
            let title = v["args"]["title"].as_str().ok_or("missing title")?;
            let criteria = v["args"]["acceptance_criteria"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            Ok(json!({"title":title,"acceptance_criteria":criteria,"updated_at_ms":v["now_ms"]}))
        }
        "goal.reminder" => {
            let title = text("title")?;
            let criteria: Vec<String> = serde_json::from_value(v["acceptance_criteria"].clone())
                .map_err(|_| "invalid goal")?;
            Ok(json!(format!(
                "Active Goal: {title}\nAcceptance Criteria: {}",
                criteria.join("; ")
            )))
        }
        "schedule.occurrence" => {
            let due = v["due_ms"].as_i64().ok_or("missing due")?;
            let now = v["now_ms"]
                .as_i64()
                .filter(|n| *n >= due)
                .ok_or("not due")?;
            let next_ms = match text("kind")? {
                "after" | "at" => None,
                "daily" | "weekly" | "every" | "cron" | "rrule" if v["projected_ms"].is_null() => {
                    None
                }
                "daily" | "weekly" | "every" | "cron" | "rrule" => Some(
                    v["projected_ms"]
                        .as_i64()
                        .filter(|n| *n > now)
                        .ok_or("invalid recurrence")?,
                ),
                _ => return Err("invalid schedule"),
            };
            let (id, title, prompt) = (text("id")?, text("title")?, text("prompt")?);
            let message =
                format!("[Scheduled Trigger: {title}]\n[Occurrence {id}@{due}]\n{prompt}");
            Ok(json!({"next_ms":next_ms,"message":message}))
        }
        "schedule.receipt" => {
            let r = &v["receipt"];
            let action = if r["operation_id"] != text("operation_id")?
                || r["session_id"] != text("session_id")?
            {
                "wait"
            } else {
                match r["status"].as_str() {
                    Some("not_found") => "send",
                    Some("completed" | "failed" | "rejected" | "cancelled") => "done",
                    _ => "wait",
                }
            };
            Ok(json!({"action":action}))
        }
        _ => Err("invalid operation"),
    }
}

// The session and tenant are deliberately absent. This normalizes a
// schedule definition, never its destination or its registration identity.
fn schedule(v: &Value) -> Result<Value, &'static str> {
    let a = &v["args"];
    if a.get("spec").is_some() {
        return Ok(json!({"title":a["title"],"prompt":a["prompt"],"spec":a["spec"]}));
    }
    let title = a["title"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("schedule title is required")?;
    let prompt = a["prompt"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(title);
    let tz = a["timezone"].as_str().unwrap_or("UTC");
    let now = &v["now"];
    let spec = match a["kind"].as_str().unwrap_or("every") {
        "every" => {
            let minimum = v["minimum"].as_u64().ok_or("missing minimum")?;
            let seconds = a
                .get("interval_secs")
                .or_else(|| a.get("every_seconds"))
                .or_else(|| a.get("interval_seconds"))
                .and_then(Value::as_u64)
                .unwrap_or(300)
                .max(minimum);
            json!({"kind":"every","every_seconds":seconds,"anchor_utc":now})
        }
        "after" => {
            let seconds = a
                .get("after_seconds")
                .or_else(|| a.get("delay_seconds"))
                .or_else(|| a.get("delay_secs"))
                .and_then(Value::as_u64)
                .unwrap_or(60)
                .max(1);
            json!({"kind":"after","after_seconds":seconds,"created_at_utc":now})
        }
        "weekdays" => {
            json!({"kind":"weekly","time_zone":tz,"time":a["time"].as_str().unwrap_or("09:00"),"weekdays":[1,2,3,4,5]})
        }
        "daily" => {
            json!({"kind":"daily","time_zone":tz,"time":a["time"].as_str().unwrap_or("09:00")})
        }
        "cron" => {
            json!({"kind":"cron","time_zone":tz,"expression":a["expression"].as_str().unwrap_or("0 9 * * 1-5")})
        }
        _ => return Err("unsupported shorthand schedule kind"),
    };
    Ok(json!({"title":title,"prompt":prompt,"spec":spec}))
}

#[cfg(feature = "in-host")]
pub(crate) fn schedule_input(args: Value) -> Value {
    json!({"args":args,"now":chrono::Utc::now(),"minimum":agistack_schedule::MIN_EVERY_SECONDS})
}

/// Calendar arithmetic lives in the native adapter because the time-zone
/// library depends on JS imports that are forbidden in a service guest.
#[cfg(feature = "in-host")]
pub(crate) fn projected(
    spec: &agistack_schedule::ScheduleSpec,
    observed_ms: i64,
) -> Result<Option<i64>, &'static str> {
    crate::service::next_after_occurrence(spec, observed_ms).ok_or("invalid recurrence")
}

#[cfg(feature = "in-host")]
pub(crate) async fn evaluate(
    host: &agistack_plugin_sdk::native::ScopedHostApi,
    actor: &agistack_plugin_sdk::native::PrincipalContext,
    topic: &str,
    v: Value,
) -> agistack_plugin_sdk::native::RuntimeResult<Value> {
    if host.has_stream_policy() {
        host.stream_policy(actor, topic, v).await
    } else {
        process(topic, v).map_err(|e| agistack_plugin_sdk::native::RuntimeError::Other(e.into()))
    }
}

#[cfg(all(test, feature = "in-host"))]
mod tests {
    use super::*;
    use chrono::DateTime;
    use serde_json::json;
    fn ms(at: &str) -> i64 {
        DateTime::parse_from_rfc3339(at).unwrap().timestamp_millis()
    }
    #[test]
    fn every_interval_skips_the_already_claimed_millisecond() {
        let anchor = DateTime::parse_from_rfc3339("2026-06-01T00:00:00.000901Z")
            .unwrap()
            .to_utc();
        let spec = agistack_schedule::ScheduleSpec::Every {
            every_seconds: 600,
            anchor_utc: anchor,
        };
        let due = anchor.timestamp_millis();
        assert_eq!(projected(&spec, due), Ok(Some(due + 600_000)));
    }

    #[test]
    fn occurrence_keeps_original_due_and_handles_spring_gap_and_autumn_fold() {
        for (at, time, next) in [
            ("2026-03-07T07:30:00Z", "02:30", "2026-03-09T06:30:00Z"),
            ("2026-10-31T05:30:00Z", "01:30", "2026-11-01T05:30:00Z"),
            ("2026-11-01T05:30:00Z", "01:30", "2026-11-02T06:30:00Z"),
        ] {
            let due = ms(at);
            let spec = agistack_schedule::ScheduleSpec::Daily {
                time: time.into(),
                time_zone: "America/New_York".into(),
            };
            let reply = process(
                "schedule.occurrence",
                json!({
                    "id":"a","title":"task","prompt":"work","due_ms":due,"now_ms":due+125,
                    "kind":spec.kind_name(),"projected_ms":projected(&spec,due+125).unwrap()
                }),
            )
            .unwrap();
            assert_eq!(reply["next_ms"], ms(next));
            assert_eq!(
                reply["message"],
                format!("[Scheduled Trigger: task]\n[Occurrence a@{due}]\nwork")
            );
        }
    }
    #[test]
    fn schedule_input_resolves_shorthand_with_the_supplied_clock_and_zone() {
        let call = |args| {
            process(
                "schedule.create",
                json!({"args":args,"now":"2026-01-01T00:00:00Z","minimum":60}),
            )
        };
        let recurring = call(json!({"title":"task","interval_secs":1})).unwrap();
        assert_eq!(
            recurring,
            json!({"title":"task","prompt":"task","spec":{"kind":"every","every_seconds":60,"anchor_utc":"2026-01-01T00:00:00Z"}})
        );
        let daily = call(json!({"title":"task","kind":"daily","timezone":"Asia/Tokyo"})).unwrap();
        assert_eq!(
            daily["spec"],
            json!({"kind":"daily","time_zone":"Asia/Tokyo","time":"09:00"})
        );
        let weekdays =
            call(json!({"title":"check","kind":"weekdays","time":"08:45","timezone":"Asia/Tokyo"}))
                .unwrap();
        assert_eq!(
            weekdays["spec"],
            json!({"kind":"weekly","weekdays":[1,2,3,4,5],"time_zone":"Asia/Tokyo","time":"08:45"})
        );
        let invalid = call(json!({"title":"task","kind":"not-a-kind"}));
        assert!(invalid.is_err());
        let canonical = json!({"title":"canonical","prompt":"work","spec":{"kind":"at","timestamp_utc":"2027-01-01T00:00:00Z"}});
        assert_eq!(call(canonical.clone()).unwrap(), canonical);
    }
    #[test]
    fn only_an_authenticated_negative_receipt_permits_a_send() {
        for (status, op, sid, decision) in [
            ("not_found", "o", "s", "send"),
            ("not_found", "x", "s", "wait"),
            ("not_found", "o", "x", "wait"),
            ("unknown", "o", "s", "wait"),
            ("completed", "o", "s", "done"),
            ("other", "o", "s", "wait"),
        ] {
            let reply=process("schedule.receipt",json!({"session_id":"s","operation_id":"o","receipt":{"session_id":sid,"operation_id":op,"status":status}})).unwrap();
            assert_eq!(reply["action"], decision);
        }
    }
}
