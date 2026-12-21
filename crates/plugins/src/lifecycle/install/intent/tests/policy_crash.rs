//! Test a real host process exit across the PostgreSQL and file commit points.
//! Run only against a fresh, disposable TEST_DATABASE_URL.
use super::*;
use agistack_runtime::journal::{JournalBatch, JournalEntry, ScopedJournal};
use agistack_storage_pg::PgStore;
use std::process::Command;
use uuid::Uuid;

const ROOT: &str = "AGISTACK_TEST_PARALLEL_ROOT";
const POINT: &str = "AGISTACK_TEST_PARALLEL_POINT";
const ACTION: &str = "AGISTACK_TEST_POLICY_ACTION";

async fn boot(root: &Path, db: &PgStore) -> Arc<PluginManager> {
    let pm = paired_manager(root, &Durable(paired_manifest(SERVICE), Default::default()));
    pm.kernel().attach_journal_port(Arc::new(db.journal()));
    pm.bootstrap_all(&[]).await;
    pm
}

async fn mutate(pm: &Arc<PluginManager>, install: Option<PluginInstallRequest>) {
    let task = match install {
        Some(req) => pm.enqueue_install(req),
        None => pm.enqueue_uninstall(ID),
    }
    .unwrap();
    let result = pm.tasks().wait_for(&task.id, 10000).await.unwrap();
    assert_eq!(result.status, PluginTaskStatus::Done, "{result:?}");
}

// A new owner for each probe excludes accidental rejection by the owner CAS.
// Terminal records do not pin the slot on behalf of a subsequent probe.
async fn probe(peer: &ScopedJournal, artifact: &str, open: bool) {
    let owner = Uuid::new_v4().to_string();
    let body = serde_json::json!({
        "run_id":owner, "status":"done", "checkpoint":{"artifact":artifact}
    });
    let batch = JournalBatch {
        policy_admission: Some((None, artifact.to_owned())),
        body: "{}".into(),
        append: vec![JournalEntry {
            category: "demo.run".into(),
            channel: owner.clone(),
            item: "session".into(),
            seq: 1,
            body: body.to_string(),
        }],
        ..Default::default()
    };
    let result = peer.compare_and_append("tenant", &owner, batch).await;
    if open {
        assert!(result.unwrap());
    } else {
        assert!(result.is_err(), "admitted closed artifact {artifact}");
    }
    assert_eq!(peer.load("tenant", &owner).await.unwrap().is_some(), open);
}

async fn exercise(db: &PgStore, peer_db: &PgStore, action: &str, point: &str) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pm = boot(root, db).await;
    let key = publisher(root, &pm);
    let suffix = Uuid::new_v4().as_fields().0;
    let signed = |major| {
        let mut manifest = paired_manifest(SERVICE);
        manifest.version = format!("{major}.{suffix}.0");
        package(root, &manifest, &key)
    };
    let mut original = Vec::new();
    if action != "install" {
        for major in [1, 2] {
            mutate(&pm, Some(signed(major))).await;
            original.push(pm.parallel_entry(ID).unwrap().0);
        }
    }
    let revision = pm.patch_revision().unwrap();
    let peer = ScopedJournal::owned(ID, Arc::new(peer_db.journal()));
    let mut candidate = None;
    if action != "uninstall" {
        // Retire the incoming package on an independent host first. Aborting
        // the interrupted installation must restore that exact closed state.
        let other = tempfile::tempdir().unwrap();
        let second = boot(other.path(), peer_db).await;
        fs::copy(
            pm.profile_dir.join("trusted_publishers.json"),
            second.profile_dir.join("trusted_publishers.json"),
        )
        .unwrap();
        mutate(&second, Some(signed(3))).await;
        let digest = second.parallel_entry(ID).unwrap().0;
        mutate(&second, None).await;
        probe(&peer, &digest, false).await;
        candidate = Some(digest);
        second.kernel().dispose().await;
    }
    pm.kernel().dispose().await;
    drop(pm);

    // Let the parent pool flush pending rollbacks while the child runs.
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--ignored",
            "postgres_policy_publication_recovers_on_restart",
        ])
        .env(ROOT, root)
        .env(ACTION, action)
        .env(POINT, point);
    let status = tokio::task::spawn_blocking(move || child.status())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.code(), Some(86), "{action} {point}");
    if action == "evict" && point == "policy_prepared" {
        // Valid JSON, but neither witnessed snapshot. Do not silently undo
        // the fence or lose the intent when the local evidence disagrees.
        let path = root.join("profiles/cloud/installed-versions.json");
        let bytes = fs::read(&path).unwrap();
        let mut different = bytes.clone();
        different.push(b' ');
        fs::write(&path, different).unwrap();
        let blocked = boot(root, db).await;
        assert!(blocked.patch_path.with_extension("policy-change").exists());
        probe(&peer, &original[0], false).await;
        blocked.kernel().dispose().await;
        fs::write(path, bytes).unwrap();
    }
    let committed = matches!(point, "ledger" | "policy_settled");
    for attempt in 0..=2 {
        let settled = attempt > 0 || point == "policy_settled";
        if attempt > 0 {
            let restored = boot(root, db).await;
            assert_eq!(
                restored.patch_revision().unwrap(),
                revision + u64::from(committed)
            );
            let expected = if committed {
                candidate.as_ref()
            } else {
                original.last()
            };
            let actual = restored.release_view(ID);
            assert_eq!(actual.as_ref().map(|r| &r.artifact), expected);
            assert_eq!(
                restored.kernel().active_manifest(ID).is_some(),
                expected.is_some()
            );
            let previous = if committed && action == "evict" {
                original.last()
            } else if !committed {
                original.first()
            } else {
                None
            };
            assert_eq!(
                actual.as_ref().and_then(|r| r.previous_artifact.as_ref()),
                previous
            );
            restored.kernel().dispose().await;
        }
        for (idx, digest) in original.iter().enumerate() {
            let retained = idx == 1 && action == "evict";
            probe(&peer, digest, retained || (settled && !committed)).await;
        }
        if let Some(digest) = &candidate {
            probe(&peer, digest, settled && committed).await;
        }
    }
}

#[tokio::test]
#[ignore = "requires a fresh disposable TEST_DATABASE_URL"]
async fn postgres_policy_publication_recovers_on_restart() {
    let url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = PgStore::connect(&url, 2).await.unwrap();
    if let Some(root) = std::env::var_os(ROOT) {
        let root = Path::new(&root);
        let pm = boot(root, &db).await;
        let install =
            (std::env::var(ACTION).unwrap() != "uninstall").then(|| PluginInstallRequest {
                spec: root.join("notes.agipkg").display().to_string(),
                allow_incompatible: false,
                accept_risk: false,
                risk_reason: None,
            });
        mutate(&pm, install).await;
        panic!("did not reach the requested process exit");
    }
    db.migrate().await.unwrap();
    let peer = PgStore::connect(&url, 2).await.unwrap();
    for action in ["install", "evict", "uninstall"] {
        for point in ["policy_prepared", "patch", "ledger", "policy_settled"] {
            eprintln!("signed {action} interrupted at {point}");
            exercise(&db, &peer, action, point).await;
        }
    }
}
