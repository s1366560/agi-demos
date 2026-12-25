//! Only the worker that started a private turn has its approval channel.
//! A second PostgreSQL worker may publish and take fresh jobs while it waits.
use super::*;
use agistack_bot_protocol::{BotControl, BotTask};
use std::{collections::BTreeSet, io::Write, sync::Mutex};

const TARGET: &str = "agent:default";

struct LocalAgent {
    dir: PathBuf,
    role: &'static str,
    pending: Mutex<BTreeSet<String>>,
}

#[async_trait]
impl Ports for LocalAgent {
    async fn request(&self, _: &Caller, topic: &str, data: Value) -> Result<Value> {
        if topic == "llm.bot.generate" {
            let input: Value = serde_json::from_str(data["prompt"].as_str().unwrap()).unwrap();
            let request = input["request"].as_str().unwrap();
            let decision = if input["observe"] == true {
                json!({"action":"wait","text":""})
            } else if input["review"] == false && request.starts_with("pending-") {
                json!({"action":"delegate","text":"Review",
                    "assignments":[{"target":TARGET,"objective":request}]})
            } else {
                json!({"action":"answer","verified":true,"verification":"checked","text":self.role})
            };
            return Ok(json!({"arguments":decision}));
        }
        assert_eq!(topic, "bot.agent.v1");
        assert_eq!(data["target"], TARGET);
        let key = data["task_id"].as_str().unwrap();
        let action = data["action"].as_str().unwrap();
        let mut pending = self.pending.lock().unwrap();
        // Keep the whole trace, including duplicates, even if a worker drops
        // a provider response after the side effect but before its commit.
        let mut trace = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.dir.join(self.role))
            .unwrap();
        writeln!(trace, "{key} {action}").unwrap();
        let choice = format!("{}-{key}", self.role);
        match action {
            "start" if pending.insert(key.into()) => {}
            _ if !pending.contains(key) => return Ok(json!({"status":"unknown"})),
            "poll" => {}
            "approve" if data["approved"] == true && data["approval_id"] == choice => {
                pending.remove(key);
                return Ok(json!({"status":"completed","text":"original accepted"}));
            }
            "cancel" => {
                pending.remove(key);
                return Ok(json!({"status":"cancelled","text":"original stopped"}));
            }
            _ => return Err("unexpected or repeated control".into()),
        }
        Ok(json!({"status":"waiting_approval","text":"Review action",
            "approval_kind":"peer","approval_id":choice}))
    }
}

pub(super) async fn child(role: &str, dir: &Path, journal: &ScopedJournal, releases: &Publication) {
    let version = if role == "pending-a" {
        "first"
    } else {
        "second"
    };
    let agent = Arc::new(LocalAgent {
        dir: dir.to_owned(),
        role: version,
        pending: Mutex::default(),
    });
    let make = |code: &str| {
        Runtime::new(Store::new(journal.clone()), agent.clone()).with_publication(releases, code)
    };
    let old = make("v1");
    old.publish().await.unwrap();
    if version == "first" {
        mark(dir, "first-ready");
        old.serve().await;
    } else {
        let current = make("v2");
        current.publish().await.unwrap();
        mark(dir, "second-ready");
        current.serve().await;
    }
}

async fn state(rt: &Runtime, c: &Caller, root: &str, expected: BotState) -> BotTask {
    timeout(Duration::from_secs(12), async {
        loop {
            let snapshot = rt.snapshot(&c.owner, 0).await.unwrap();
            if let Some(task) = snapshot
                .tasks
                .into_iter()
                .find(|task| task.root_task_id == root && task.target == TARGET)
            {
                if task.state == expected {
                    return task;
                }
                assert!(
                    !task.state.terminal() && task.state != BotState::Unknown,
                    "expected {expected:?}, got {:?}",
                    task.state
                );
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("delegation did not reach the expected state")
}

pub(super) async fn verify() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let c = owner();
    let namespace = format!("test.bot.{}", c.owner.user);
    let journal = database(&namespace).await;
    // This parent only writes to the inbox and reads receipts. Both serving
    // loops below must be in independent OS processes.
    let rt = worker(&journal, dir, "parent");
    let channel = room(&rt, &c).await;
    let mut first = Process::launch("pending-a", dir, &namespace);
    wait(dir, "first-ready").await;
    let mut original = Vec::new();
    for action in ["approve", "cancel"] {
        let bot = rt
            .define(
                &c.owner,
                BotDefinition {
                    name: format!("pending-{action}"),
                    concurrency: 8,
                    targets: vec![TARGET.into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let conversation = format!("bot:{}", bot.id);
        let root = rt
            .send(&c, message(&format!("pending-{action}"), &conversation))
            .await
            .unwrap();
        let task = state(&rt, &c, &root.task_id, BotState::WaitingApproval).await;
        assert_eq!(task.approval_id, Some(format!("first-{}", task.task_id)));
        let before = job(&journal, &c, &task.task_id).await;
        original.push((action, task, before["bridge_owner"].clone()));
    }
    let mut second = Process::launch("pending-b", dir, &namespace);
    wait(dir, "second-ready").await;
    let new = rt.send(&c, message("fresh", &channel)).await.unwrap();
    done(&rt, &c, &new.task_id, "second").await;

    // Let the entire eight-second ownership grace elapse while the two
    // processes stay alive. A stuck channel must not pass this assertion.
    sleep(Duration::from_millis(8500)).await;
    for (action, task, owner) in original {
        let current = job(&journal, &c, &task.task_id).await;
        let live = &current["bridge_owner"];
        assert_eq!(
            live["instance"], owner["instance"],
            "owner changed on publication"
        );
        assert_eq!(live["generation"], owner["generation"]);
        assert!(
            live["heartbeat"].as_i64() > owner["heartbeat"].as_i64(),
            "old owner stopped polling"
        );
        let vote = BotControl {
            operation_id: Some(format!("choice-{action}")),
            task_id: task.task_id.clone(),
            action: action.into(),
            approval_id: task.approval_id.clone(),
            ..Default::default()
        };
        let receipt = rt.submit_control(&c, vote.clone()).await.unwrap().unwrap();
        let again = rt.submit_control(&c, vote).await.unwrap().unwrap();
        assert_eq!(again.task_id, receipt.task_id);
        let expected = if action == "approve" {
            BotState::Completed
        } else {
            BotState::Cancelled
        };
        let terminal = state(&rt, &c, &task.root_task_id, expected).await;
        if action == "approve" {
            assert_eq!(terminal.result, "original accepted");
        }
        let trace = fs::read_to_string(dir.join("first")).unwrap();
        let verbs: Vec<_> = trace
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter_map(|(key, verb)| (key == task.task_id && verb != "poll").then_some(verb))
            .collect();
        assert_eq!(verbs, ["start", action]);
    }
    assert!(
        !dir.join("second").exists(),
        "new worker touched an old channel"
    );
    assert!(first.0.try_wait().unwrap().is_none());
    assert!(second.0.try_wait().unwrap().is_none());
}
