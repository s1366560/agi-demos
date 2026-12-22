use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

const RELEASES: &str = "https://release.example/releases";

#[derive(Default)]
struct DelayedFirst {
    fixture: Fixture,
    requests: AtomicUsize,
    resume: Notify,
}

#[async_trait::async_trait]
impl Fetch for DelayedFirst {
    async fn get(
        &self,
        url: &str,
        accept: &str,
        auth: Option<&str>,
        limit: usize,
    ) -> Result<transport::Reply, String> {
        if url.ends_with(".agipkg") {
            self.requests.fetch_add(1, Ordering::SeqCst);
            if url.ends_with("/0.agipkg") {
                self.resume.notified().await;
            }
        }
        self.fixture.get(url, accept, auth, limit).await
    }
}

#[tokio::test]
async fn git_downloads_are_bounded_and_verify_duplicates_in_source_order() {
    let root = tempfile::tempdir().unwrap();
    let (bytes, keys) = signed_demo(root.path());
    let input = root.path().join("sources.yaml");
    let out = root.path().join("index.json");
    fs::write(root.path().join("trusted.json"), keys.to_string()).unwrap();
    fs::write(
        &input,
        format!("trusted_keys: trusted.json\nsources:\n  - kind: git\n    url: {RELEASES}\n"),
    )
    .unwrap();
    let mut mock = DelayedFirst::default();
    let mut assets = Vec::new();
    for i in 0..8 {
        let url = format!("{RELEASES}/{i}.agipkg");
        assets.push(json!({"browser_download_url":url}));
        mock.fixture.0.insert(url, bytes.clone());
    }
    let releases = json!([{"tag_name":"acme.demo@1.0.0","assets":assets}]);
    mock.fixture
        .0
        .insert(RELEASES.into(), releases.to_string().into_bytes());

    let opts = IndexGenOptions::default();
    let now = chrono::Utc::now();
    let mut run = Box::pin(generate_at(&input, &out, &opts, &mock, now));
    assert!(futures::poll!(&mut run).is_pending());
    // Three later replies are ready, but the first still holds the window open.
    assert_eq!(mock.requests.load(Ordering::SeqCst), 4);
    assert!(!out.exists());
    mock.resume.notify_one();
    assert_eq!(run.await.unwrap(), 1);
    assert_eq!(mock.requests.load(Ordering::SeqCst), 8);
    let before = fs::read(&out).unwrap();
    let index: Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(
        index["packages"][0]["versions"][0]["download_url"],
        format!("{RELEASES}/0.agipkg")
    );
    generate_at(&input, &out, &opts, &mock.fixture, now)
        .await
        .unwrap();
    assert_eq!(fs::read(&out).unwrap(), before);

    // A bad later duplicate must still fail verification and preserve the old index.
    mock.fixture
        .0
        .insert(format!("{RELEASES}/7.agipkg"), vec![0]);
    assert!(generate_at(&input, &out, &opts, &mock.fixture, now)
        .await
        .is_err());
    assert_eq!(fs::read(&out).unwrap(), before);
}
