use agistack_core::ports::{CoreResult, EmbeddingPort, MemoryRepository, VectorIndexPort};
use agistack_storage_sqlite::SqliteStore;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::Notify;

#[derive(Default)]
struct Delay {
    arrived: Notify,
    resume: Notify,
}
#[async_trait::async_trait]
impl EmbeddingPort for Delay {
    async fn embed(&self, _text: &str) -> CoreResult<Vec<f32>> {
        self.arrived.notify_one();
        self.resume.notified().await;
        Ok(vec![1., 0.])
    }
}

#[tokio::test]
async fn delayed_embeddings_cannot_overwrite_an_edit_or_recreate_deleted_vectors() {
    for action in ["delete", "edit", "recreate"] {
        let store = SqliteStore::open_in_memory().unwrap();
        let repo: Arc<dyn MemoryRepository> = Arc::new(store.memories());
        let index: Arc<dyn VectorIndexPort> = Arc::new(store.vectors());
        let gate = Arc::new(Delay::default());
        let old = {
            let source = repo.clone();
            let delayed: Arc<dyn EmbeddingPort> = gate.clone();
            let vectors = index.clone();
            tokio::spawn(async move {
                let raw = agistack_tools_builtin::memory_tools::tool_memory_save(
                    "tenant:p",
                    &source,
                    Some(&vectors),
                    Some(&delayed),
                    r#"{"title":"test","content":"v1"}"#,
                )
                .await
                .unwrap();
                serde_json::from_str::<Value>(&raw).unwrap()
            })
        };
        gate.arrived.notified().await;
        let mut body = repo
            .list_by_project("tenant:p", 1, 0)
            .await
            .unwrap()
            .pop()
            .expect("body must commit before indexing");
        if action != "edit" {
            assert!(repo.delete(&body.id).await.unwrap());
        }
        if action == "edit" {
            body.version += 1;
            body.content = "v2".into();
        }
        if action != "delete" {
            repo.save(body.clone()).await.unwrap();
            index.upsert("tenant:p", &body.id, &[0., 1.]).await.unwrap();
        }
        gate.resume.notify_one();
        let outcome = old.await.unwrap();
        assert_eq!(outcome["index_status"], "superseded");
        let hits = index.query("tenant:p", &[0., 1.], 10).await.unwrap();
        let current = repo.find_by_id(&body.id).await.unwrap();
        if action == "delete" {
            assert!(hits.is_empty() && current.is_none());
        } else {
            assert_eq!(hits[0].score, 1.);
            assert_eq!(current.unwrap().content, body.content);
        }
    }
}
