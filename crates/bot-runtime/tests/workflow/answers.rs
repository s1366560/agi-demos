//! A plain chat answer belongs to the question it answers, even across restarts.
use super::*;
const QUESTION: &str = "Which folders? My suggested scope is both packages.";
const REPLY: &str = "Both packages, please.";

#[derive(Default)]
struct Conversation(AtomicUsize);

#[async_trait]
impl Ports for Conversation {
    async fn request(&self, _: &Caller, topic: &str, data: Value) -> Result<Value> {
        assert_eq!(topic, "llm.bot.generate");
        self.0.fetch_add(1, Ordering::SeqCst);
        let p: Value = serde_json::from_str(data["prompt"].as_str().unwrap()).unwrap();
        let checked = |text: &str| json!({"action":"answer","text":text,"verified":true,"verification":"reviewed inputs"});
        let args = match p["request"].as_str().unwrap() {
            "compare" if p["requirements"].as_array().unwrap().is_empty() => {
                json!({"action":"ask","text":QUESTION})
            }
            "compare" => {
                assert_eq!(p["revision"], 1);
                assert!(p["requirements"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains(REPLY));
                assert!(!p["requirements"].to_string().contains(QUESTION));
                assert!(p["updates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|x| x["source"] == "question" && x["text"] == QUESTION));
                assert!(data["tool"]["parameters"]["properties"]
                    .get("reply_to_question")
                    .is_none());
                checked("Compared both packages")
            }
            "unrelated" | REPLY => {
                let waiting = &p["active_tasks"][0];
                if waiting["question"]["text"] != QUESTION {
                    // Reproduce a model treating the scope choice as a new final answer.
                    return Ok(json!({"arguments":checked("Scope confirmed"),"usage":8}));
                }
                assert!(data["tool"]["parameters"]["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("reply_to_question")));
                if p["request"] == "unrelated" {
                    let mut independent = checked("independent result");
                    independent["reply_to_question"] = json!("independent");
                    independent
                } else {
                    json!({"action":"append","reply_to_question":waiting["task_id"],"text":"Scope confirmed"})
                }
            }
            _ => panic!("unexpected request"),
        };
        Ok(json!({"arguments":args,"usage":8}))
    }
}

#[tokio::test]
async fn plain_answer_after_restart_resumes_question_without_a_second_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("answers.db");
    let c = user();
    let model = Arc::new(Conversation::default());
    let r = Runtime::new(sqlite::open(&file).unwrap(), model.clone());
    let b = r
        .define(
            &c.owner,
            BotDefinition {
                name: "Lead".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let worker = serve(&r);
    let root = r.send(&c, msg(&b, "compare")).await.unwrap();
    wait(&r, &c, &root.task_id, BotState::WaitingInput).await;
    worker.abort();
    let _ = worker.await;
    drop(r);
    let r = Runtime::new(sqlite::open(&file).unwrap(), model.clone());
    let worker = serve(&r);
    let side = r.send(&c, msg(&b, "unrelated")).await.unwrap();
    let side = wait(&r, &c, &side.task_id, BotState::Completed).await;
    assert_eq!(side.result, "independent result");
    wait(&r, &c, &root.task_id, BotState::WaitingInput).await;
    let message = msg(&b, REPLY);
    let answer = r.send(&c, message.clone()).await.unwrap();
    assert_eq!(r.send(&c, message).await.unwrap().task_id, answer.task_id);
    let applied = wait(&r, &c, &answer.task_id, BotState::Completed).await;
    assert_eq!(applied.control_action.as_deref(), Some("append"));
    assert_eq!(applied.related_task_id, Some(root.task_id.clone()));
    assert!(applied.result.is_empty());
    let done = wait(&r, &c, &root.task_id, BotState::Completed).await;
    assert_eq!(done.result, "Compared both packages");
    assert_eq!(done.request_id, root.request_id);
    assert_eq!(model.0.load(Ordering::SeqCst), 4);
    let snapshot = r.snapshot(&c.owner, 0).await.unwrap();
    assert!(!snapshot
        .messages
        .iter()
        .any(|m| m.payload.text == "Scope confirmed"));
    worker.abort();
}
