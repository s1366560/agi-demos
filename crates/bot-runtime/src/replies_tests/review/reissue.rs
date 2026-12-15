//! After changing the inputs of a partially successful operation, the old
//! result is historical only. Both reviews require fresh approval and proof.
use super::*;

use crate::store::postgres;

struct Offline;
#[async_trait]
impl Ports for Offline {
    async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
        panic!("Unexpected automatic execution")
    }
}

async fn open(path: Option<&std::path::Path>) -> Runtime {
    let db = match path {
        Some(file) => crate::store::sqlite::open(file).unwrap(),
        None => postgres::open(&std::env::var("BOT_TEST_PG").unwrap())
            .await
            .unwrap(),
    };
    Runtime::new(db, Arc::new(Offline))
}

async fn reissue_two(path: Option<&std::path::Path>) {
    let c = Caller {
        owner: Owner {
            tenant: id(),
            user: id(),
        },
        auth: Value::Null,
    };
    let rt = open(path).await;
    let root = rt
        .store
        .update(&c.owner, |account| {
            let (mut a, root, bot, peer) = team(true);
            end(&mut a, &bot, BotState::Completed, "only old evidence");
            end(&mut a, &peer, BotState::Failed, "unavailable");
            accept(&mut a, &root);
            assert_eq!(a.jobs[&root].task.state, BotState::Failed);
            *account = a;
            Ok(root)
        })
        .await
        .unwrap();
    let cmd = BotControl {
        operation_id: Some(id()),
        action: "retry".into(),
        task_id: root,
        ..Default::default()
    };
    let (r1, r2) = tokio::join!(
        rt.submit_control(&c, cmd.clone()),
        rt.submit_control(&c, cmd)
    );
    let receipt = r1.unwrap().unwrap();
    assert_eq!(r2.unwrap(), Some(receipt.clone()));
    let successor = receipt.task_id;
    let old = rt.store.read(&c.owner).await.unwrap();
    let before = &old.jobs[&successor].task;
    let old_pending = before.pending_reviews.as_ref().unwrap();
    assert_eq!(old_pending.len(), 1);
    let stale = BotControl {
        action: "retry_review".into(),
        operation_id: Some(id()),
        review_id: Some(old_pending[0].review_id.clone()),
        expected_revision: before.revision,
        task_id: successor.clone(),
        ..Default::default()
    };
    let supplement = BotMessage {
        conversation_id: before.conversation_id.clone(),
        text: "count 37 instead".into(),
        reply_to: Some(successor.clone()),
        message_id: id(),
        ..Default::default()
    };
    let reply = rt.send(&c, supplement.clone()).await.unwrap();
    assert_eq!(reply.task_id, successor);
    assert_eq!(reply, rt.send(&c, supplement).await.unwrap());
    assert!(rt.control(&c, stale).await.is_err());
    drop(rt);

    for n in 0..2 {
        let rt = open(path).await;
        let a = rt.store.read(&c.owner).await.unwrap();
        let task = &a.jobs[&successor].task;
        assert_eq!(task.state, BotState::WaitingInput);
        assert_eq!(task.required_reviews, Some(2));
        assert_eq!(task.satisfied_reviews, Some(n));
        assert_eq!(task.requirements_revision, Some(1));
        assert!(!a
            .review_context(&a.jobs[&successor])
            .iter()
            .any(|v| v["evidence"] == "only old evidence"));
        assert_eq!(
            a.events
                .iter()
                .find(|e| e.message_id == reply.message_id)
                .unwrap()
                .requirements_revision,
            Some(1)
        );
        let pending = task.pending_reviews.as_ref().unwrap();
        assert_eq!(pending.len(), 2 - n as usize);
        let choice = &pending[0];
        assert!(choice.objective.contains("count 37 instead"));
        let cmd = BotControl {
            action: "retry_review".into(),
            operation_id: Some(id()),
            review_id: Some(choice.review_id.clone()),
            expected_revision: task.revision,
            task_id: successor.clone(),
            ..Default::default()
        };
        rt.control(&c, cmd.clone()).await.unwrap();
        drop(rt);
        let rt = open(path).await;
        rt.control(&c, cmd).await.unwrap();
        rt.store
            .update(&c.owner, |a| {
                let children: Vec<_> = a
                    .jobs
                    .values()
                    .filter(|j| j.task.parent_task_id.as_ref() == Some(&successor))
                    .collect();
                assert_eq!(children.len(), 1 + n as usize);
                let peer = children.iter().find(|j| !j.task.state.terminal()).unwrap();
                assert_eq!(peer.task.target, choice.target);
                assert_eq!(peer.task.objective, choice.objective);
                assert_eq!(peer.task.requirements_revision, Some(1));
                let child = peer.task.task_id.clone();
                end(a, &child, BotState::Completed, "revised verification");
                if n == 1 {
                    assert_eq!(a.jobs[&successor].phase, Phase::Review);
                    accept(a, &successor);
                } else {
                    assert_eq!(a.jobs[&successor].task.state, BotState::WaitingInput);
                    assert!(!a.jobs[&successor].runnable());
                }
                Ok(())
            })
            .await
            .unwrap();
    }
    let rt = open(path).await;
    let a = rt.store.read(&c.owner).await.unwrap();
    assert_eq!(a.jobs[&successor].task.satisfied_reviews, Some(2));
    assert_eq!(a.jobs[&successor].task.state, BotState::Completed);
    assert_eq!(
        a.events
            .iter()
            .filter(|e| e.root_task_id == successor && e.kind == BotKind::Delegate)
            .count(),
        2
    );
    assert_eq!(
        a.events
            .iter()
            .filter(|e| e.task_id == successor && e.kind == BotKind::Result)
            .count(),
        1
    );
}

#[tokio::test]
async fn sqlite_two_reissues_after_revision_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    reissue_two(Some(&dir.path().join("reissue.db"))).await;
}

#[tokio::test]
#[ignore = "requires a disposable database in BOT_TEST_PG"]
async fn postgres_two_reissues_after_revision_and_restart() {
    reissue_two(None).await;
}
