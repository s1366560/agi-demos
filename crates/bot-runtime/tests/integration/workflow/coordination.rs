//! Real scheduler and journal, deterministic model decisions. A long peer
//! turn must not block independent answers, progress, steering or cancellation.
use super::*;
use tokio::sync::Notify;

struct SlowReview {
    delay: Duration,
    started: Notify,
    done: Notify,
    saw_supplement: Notify,
}

#[async_trait]
impl Ports for SlowReview {
    async fn request(&self, _: &Caller, topic: &str, data: Value) -> Result<Value> {
        assert_eq!(topic, "llm.bot.generate");
        let p: Value = serde_json::from_str(data["prompt"].as_str().unwrap()).unwrap();
        let target = |query: &str| {
            p["active_tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|task| task["objective"] == query)
                .unwrap()["task_id"]
                .clone()
        };
        let answer = |text: &str| json!({"action":"answer","verified":true,"verification":"checked mock evidence","text":text});
        let primary = "coordinate slow review";
        let d = match p["request"].as_str().unwrap() {
            "coordinate slow review" if p["observe"] == true => {
                assert!(p["requirements"].to_string().contains("include formulas"));
                self.saw_supplement.notify_one();
                json!({"action":"update","text":"The revised criteria are recorded."})
            }
            "coordinate slow review" if p["review"] == true => {
                assert_eq!(p["revision"], 1);
                assert!(p["requirements"].to_string().contains("include formulas"));
                assert_eq!(p["reviews"][0]["evidence"], "peer result");
                let mut d = answer("checked formulas");
                d["review_applicability"] =
                    json!([{"task_id":p["reviews"][0]["task_id"],"applies":true}]);
                d
            }
            "coordinate slow review" => {
                json!({"action":"delegate","text":"reviewing","report_first":"en",
                "assignments":[{"target":p["targets"][0]["target"],"excerpts":["slow review"]}]})
            }
            "slow review" => {
                self.started.notify_one();
                sleep(self.delay).await;
                self.done.notified().await;
                answer("peer result")
            }
            "progress?" => json!({"action":"status","task_id":target(primary),"text":"pending"}),
            "include formulas" => {
                json!({"action":"append","task_id":target(primary),"text":"updated"})
            }
            "clarify" => json!({"action":"ask","text":"more details?"}),
            "cancel other" => json!({"action":"cancel","task_id":target("clarify"),"text":""}),
            "independent" => answer("independent result"),
            _ => panic!("unexpected request"),
        };
        Ok(json!({"arguments":d,"usage":20}))
    }
}

async fn exercise(delay: Duration) {
    let ports = Arc::new(SlowReview {
        delay,
        started: Notify::new(),
        done: Notify::new(),
        saw_supplement: Notify::new(),
    });
    let r = Runtime::new(sqlite::open(":memory:".as_ref()).unwrap(), ports.clone());
    let c = user();
    let reviewer = r
        .define(
            &c.owner,
            BotDefinition {
                name: "reviewer".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let bot = r
        .define(
            &c.owner,
            BotDefinition {
                name: "lead".into(),
                concurrency: 1,
                targets: vec![format!("bot:{}", reviewer.id)],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let worker = serve(&r);
    let start = tokio::time::Instant::now();
    let submit = |text: &str| r.send(&c, msg(&bot, text));
    let root = submit("coordinate slow review").await.unwrap();
    timeout(Duration::from_secs(5), ports.started.notified())
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        for (text, action) in [
            ("independent", None),
            ("progress?", Some("status")),
            ("include formulas", Some("append")),
        ] {
            let t = submit(text).await.unwrap();
            let result = wait(&r, &c, &t.task_id, BotState::Completed).await;
            assert_eq!(result.control_action.as_deref(), action);
            if action.is_some() {
                assert_eq!(result.related_task_id.as_ref(), Some(&root.task_id));
            }
        }
        ports.saw_supplement.notified().await;
        let other = submit("clarify").await.unwrap();
        wait(&r, &c, &other.task_id, BotState::WaitingInput).await;
        let cancel = submit("cancel other").await.unwrap();
        wait(&r, &c, &cancel.task_id, BotState::Completed).await;
        wait(&r, &c, &other.task_id, BotState::Cancelled).await;
        let parent = wait(&r, &c, &root.task_id, BotState::WaitingChildren).await;
        assert_eq!(parent.requirements_revision, Some(1));
    })
    .await
    .unwrap();
    ports.done.notify_one();
    tokio::time::sleep_until(start + delay).await;
    let result = wait(&r, &c, &root.task_id, BotState::Completed).await;
    assert_eq!(result.result, "checked formulas");
    assert_eq!(result.satisfied_reviews, Some(1));
    worker.abort();
}

#[tokio::test]
async fn independent_controls_during_review() {
    exercise(Duration::ZERO).await;
}

#[tokio::test]
#[ignore = "wall-clock 30 second acceptance run"]
async fn independent_controls_during_30_second_review() {
    exercise(Duration::from_secs(30)).await;
}
