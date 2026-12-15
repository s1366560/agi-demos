use super::*;

fn stamp(ts: &str) -> i64 {
    DateTime::parse_from_rfc3339(ts).unwrap().timestamp_millis()
}

fn occurrence(rule: BotSchedule, start: &str, expect: &str) {
    let t = stamp(start);
    assert_eq!(next(&rule, t, t).unwrap(), Some(stamp(expect)));
}

#[test]
fn schedules_use_host_timezone_policy_and_skip_missing_dates() {
    let time_zone = "America/New_York".to_owned();
    occurrence(
        BotSchedule::Daily {
            time: "02:30".into(),
            time_zone: time_zone.clone(),
        },
        "2026-03-08T06:00:00Z",
        "2026-03-09T06:30:00Z",
    );
    occurrence(
        BotSchedule::Weekly {
            weekdays: vec![7],
            time: "01:30".into(),
            time_zone,
        },
        "2026-11-01T04:00:00Z",
        "2026-11-01T05:30:00Z",
    );
    occurrence(
        BotSchedule::Monthly {
            day: 31,
            time: "09:00".into(),
            time_zone: "Asia/Shanghai".into(),
        },
        "2026-02-01T00:00:00Z",
        "2026-03-31T01:00:00Z",
    );
    occurrence(
        BotSchedule::Cron {
            expression: "0 9 * * 1-5".into(),
            time_zone: "UTC".into(),
        },
        "2026-03-07T12:00:00Z",
        "2026-03-09T09:00:00Z",
    );
    for invalid in [
        BotSchedule::Weekly {
            weekdays: vec![1, 1],
            time: "08:00".into(),
            time_zone: "UTC".into(),
        },
        BotSchedule::Monthly {
            day: 32,
            time: "09:00".into(),
            time_zone: "UTC".into(),
        },
        BotSchedule::Daily {
            time: "09:00".into(),
            time_zone: "bad_zone".into(),
        },
        BotSchedule::Cron {
            expression: "* * * * * *".into(),
            time_zone: "UTC".into(),
        },
        BotSchedule::Interval { minutes: 0 },
    ] {
        assert!(next(&invalid, 0, 0).is_err());
    }
}

fn setup(rule: BotSchedule, anchor: i64) -> Account {
    let mut account = Account::default();
    account.bots.insert(
        "b".into(),
        BotDefinition {
            id: "b".into(),
            name: "Assistant".into(),
            ..Default::default()
        },
    );
    let mut s = Scheduled {
        reminder: false,
        routine: BotRoutine {
            id: "daily".into(),
            conversation_id: "bot:b".into(),
            name: "run".into(),
            objective: "task".into(),
            schedule: rule,
            enabled: true,
            ..Default::default()
        },
        host_id: "b".into(),
        auth: json!({}),
        anchor,
    };
    s.validate(anchor).unwrap();
    account.save_schedule(s);
    account
}

#[test]
fn catch_up_once_without_overlap_or_anchor_drift() {
    let mut a = setup(BotSchedule::Interval { minutes: 1 }, 0);
    assert_eq!(a.next_due(), Some(60_000));
    assert!(a.fire_due(640_000));
    assert_eq!(a.routines["daily"].routine.next_run_at, Some(660_000));
    assert_eq!(a.routine_due(), None);
    assert!(!a.fire_due(800_000));
    let mut a: Account = serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap();
    assert_eq!(a.jobs.len(), 1);
    let job = a.jobs.values_mut().next().unwrap();
    job.set(BotState::Completed, Phase::Idle);
    assert_eq!(a.routine_due(), Some(660_000));
    assert!(a.fire_due(800_000));
    assert_eq!(a.routines["daily"].routine.next_run_at, Some(840_000));
    assert_eq!(a.jobs.len(), 2);
}

#[test]
fn due_one_shot_is_consumed_and_disabled_host_is_never_invoked() {
    let mut a = setup(
        BotSchedule::Once {
            date: "2026-12-12".into(),
            time: "10:00".into(),
            time_zone: "Asia/Shanghai".into(),
        },
        0,
    );
    let deadline = stamp("2026-12-12T02:00:00Z");
    assert_eq!(a.routine_due(), Some(deadline));
    assert!(!a.fire_due(deadline - 1));
    assert!(a.fire_due(deadline));
    assert!(!a.routines["daily"].routine.enabled);
    assert_eq!(a.jobs.len(), 1);

    let mut a = setup(BotSchedule::Interval { minutes: 1 }, 0);
    a.bots.get_mut("b").unwrap().disabled = true;
    assert!(a.fire_due(60_000));
    assert!(!a.routines["daily"].routine.last_error.is_empty());
    assert!(a.jobs.is_empty());
    assert_eq!(a.next_due(), None);
}

#[test]
fn report_collects_only_this_conversations_work_and_cannot_delegate() {
    let mut a = setup(BotSchedule::default(), 0);
    let r = a.routines.get_mut("daily").unwrap();
    r.routine.report = true;
    let due = r.routine.next_run_at.unwrap();
    let mut source = a.bots["b"].clone();
    source.tools = vec!["write".into()];
    source.allow_network = true;
    source.max_depth = 3;
    source.targets = vec!["bot:other".into()];
    a.bots.insert("b".into(), source.clone());
    for (conversation, label, control) in [
        ("bot:b", "onboarding complete", false),
        ("bot:b", "private control", true),
        ("bot:other", "private other", false),
    ] {
        let mut j = Job::new(
            source.clone(),
            Value::Null,
            conversation.into(),
            label.into(),
        );
        j.task.control = Some(control);
        j.set(BotState::Completed, Phase::Idle);
        a.save(j);
    }
    assert!(a.fire_due(due));
    let job = a
        .jobs
        .values()
        .find(|j| j.task.routine_id.is_some())
        .unwrap();
    assert!(!job.config.allow_network);
    assert!(job.config.tools.is_empty());
    assert!(job.config.targets.is_empty());
    assert_eq!(job.config.max_depth, 0);
    let facts: Value = serde_json::from_str(&job.input[0]).unwrap();
    assert_eq!(facts["total"], 1);
    assert_eq!(facts["tasks"][0]["objective"], "onboarding complete");
}

#[test]
fn suspended_member_keeps_missed_occurrences_until_restored() {
    let mut account = setup(BotSchedule::Interval { minutes: 1 }, 0);
    let version = account.routines["daily"].routine.version;
    assert!(account.claim_slot(false, false, |_, _| false).is_err());
    assert_eq!(account.next_due(), Some(60_000));
    assert_eq!(account.routines["daily"].routine.version, version);
    assert!(account.jobs.is_empty());
    let _ = account.claim_slot(false, false, |_, _| true).unwrap();
    assert_eq!(account.jobs.len(), 1);
    assert_eq!(account.routines["daily"].routine.version, version + 1);
    assert!(account.routines["daily"].routine.next_run_at.unwrap() > now());
}

struct Offline;
#[async_trait]
impl Ports for Offline {
    async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
        panic!("a reminder needs no model or tool")
    }
}

#[tokio::test]
async fn private_reminder_receipts_separate_acceptance_and_delivery() {
    let key = Owner {
        tenant: "synthetic".into(),
        user: id(),
    };
    let rt = Runtime::new(
        crate::store::sqlite::open(":memory:".as_ref()).unwrap(),
        Arc::new(Offline),
    );
    let b = rt
        .define(
            &key,
            BotDefinition {
                name: "Coordinator".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let make = || Job::new(b.clone(), Value::Null, bot(&b.id), "send literal".into());
    let (r,before)=rt.store.update(&key,|a|{
        let mut j=make();
        a.emit(&mut j,BotKind::Message,"send literal");
        a.decide(&mut j,json!({"arguments":{"action":"schedule","text":"created","reminder_permission":"allowed","delay_seconds":120,"reminder":"literal"}}),&[])?;
        a.save(j);
        Ok((a.routines.values().next().unwrap().routine.clone(),a.seq+1))
    }).await.unwrap();
    let caller = Caller {
        owner: key.clone(),
        auth: Value::Null,
    };
    let run = |version| BotRoutineControl {
        id: r.id.clone(),
        action: BotRoutineAction::Run,
        version,
    };
    let completed = rt.control_routine(&caller, run(r.version)).await.unwrap();
    assert!(completed.exhausted && !completed.enabled);
    assert!(rt
        .control_routine(&caller, run(completed.version))
        .await
        .is_err());
    rt.store
        .update(&key, |a| {
            assert!(!a.fire_due(r.next_run_at.unwrap()));
            assert_eq!(
                a.jobs
                    .values()
                    .filter(|j| j.task.routine_id.is_some())
                    .count(),
                1
            );
            Ok(())
        })
        .await
        .unwrap();
    let a = rt.store.read(&key).await.unwrap();
    let mut follower = make();
    follower.history_before = before;
    let first = rt.history_context(&key, &a, &follower).await.unwrap();
    assert!(first.iter().any(|x| x["reminder_status"] == "scheduled"));
    assert!(!first
        .iter()
        .any(|x| x["reminder_status"] == "delivered_to_chat"));
    follower.history_before = a.seq + 1;
    let later = rt.history_context(&key, &a, &follower).await.unwrap();
    assert_eq!(
        later
            .iter()
            .filter(|x| x["reminder_status"] == "delivered_to_chat" && x["routine_id"] == r.id)
            .count(),
        1
    );
    follower.depth = 1;
    assert!(rt
        .history_context(&key, &a, &follower)
        .await
        .unwrap()
        .is_empty());
}
