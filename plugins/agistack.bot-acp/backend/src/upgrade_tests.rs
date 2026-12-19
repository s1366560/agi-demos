use crate::AcpBridge;
use agistack_bot_bridge::{Receipts, Request};
use agistack_runtime::{
    journal::{JournalBatch, JournalEntry, ScopedJournal},
    PluginFactory, PrincipalContext,
};
use agistack_storage_sqlite::SqliteStore;
use serde_json::json;
use std::{path::Path, sync::Arc};

#[test]
fn the_packaged_acp_policy_is_parallel_and_the_native_fallback_is_not() {
    let contract = AcpBridge.guest_contract();
    assert!(contract.runtime.parallel);
    assert_eq!(contract.version, crate::manifest().version);
    assert!(!PluginFactory::manifest(&AcpBridge).runtime.parallel);
}

fn receipts(db: &Path, key: &str) -> Receipts {
    let port = SqliteStore::open(db).unwrap().journal();
    let journal = ScopedJournal::owned(crate::PLUGIN_ID, Arc::new(port));
    Receipts::new(journal, &PrincipalContext::local_desktop(), key)
}

#[tokio::test]
async fn legacy_launch_after_restart_cannot_be_adopted_or_confirmed_by_a_new_process() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("legacy.db");
    let p = PrincipalContext::local_desktop();
    let port = SqliteStore::open(&path).unwrap().journal();
    let journal = ScopedJournal::owned(crate::PLUGIN_ID, Arc::new(port));
    let entry = JournalEntry {
        category: "delegation".into(),
        seq: 1,
        channel: String::new(),
        item: "turn".into(),
        body: json!({"stage":"session","session":"old-peer","digest":"same"}).to_string(),
    };
    assert!(journal
        .compare_and_append(
            &p.tenant_id,
            &p.user_id,
            JournalBatch {
                body: "{}".into(),
                append: vec![entry],
                ..Default::default()
            }
        )
        .await
        .unwrap());
    let restored = receipts(&path, "turn");
    let request: Request =
        serde_json::from_value(json!({"action":"approve","approval_id":"lost","approved":true}))
            .unwrap();
    let result = restored.recover_request(&request).await.unwrap();
    assert_eq!(result["status"], "unknown");
    assert_eq!(result["code"], "orphaned");
    assert_eq!(result["side_effects_possible"], true);
    assert!(!result.to_string().contains("old-peer"));
    assert_eq!(restored.reserve("same").await.unwrap(), Some(result));
    assert!(restored
        .finish(&json!({"status":"completed"}))
        .await
        .is_err());
    let mut other_user = p.clone();
    other_user.user_id = "other".into();
    let separate = Receipts::new(journal, &other_user, "turn");
    assert!(separate.reserve("same").await.unwrap().is_none());
}

#[tokio::test]
async fn two_connections_share_a_single_launch_and_only_its_worker_can_finish() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("acp.db");
    let a = receipts(&path, "turn");
    let b = receipts(&path, "turn");
    let (left, right) = tokio::join!(a.reserve("digest"), b.reserve("digest"));
    let (owner, observer, previous) = match (left.unwrap(), right.unwrap()) {
        (None, Some(value)) => (a, b, value),
        (Some(value), None) => (b, a, value),
        _ => panic!("exactly one ACP launch must win"),
    };
    assert_eq!(previous["status"], "unknown");
    assert!(observer.session("hijack").await.is_err());
    assert!(observer
        .finish(&json!({"status":"completed"}))
        .await
        .is_err());
    assert!(observer.reserve("changed").await.is_err());
    owner.session("remote").await.unwrap();
    owner.begin_dispatch(None).await.unwrap();
    let after_crash = receipts(&path, "turn");
    let uncertain = after_crash.reserve("digest").await.unwrap().unwrap();
    assert_eq!(uncertain["status"], "unknown");
    assert_eq!(uncertain["dispatch"]["prompt"], "sending");
    assert!(after_crash.dispatched(None).await.is_err());
    assert!(owner.begin_dispatch(None).await.is_err());
    owner.dispatched(None).await.unwrap();
    owner
        .finish(&json!({"status":"completed","text":"original"}))
        .await
        .unwrap();
    assert!(owner.finish(&json!({"status":"failed"})).await.is_err());
    assert_eq!(after_crash.recover().await.unwrap()["text"], "original");
    let missing_decision = serde_json::from_value(json!({
        "action":"approve","approval_id":"never-dispatched","approved":true
    }))
    .unwrap();
    let reply = after_crash
        .recover_request(&missing_decision)
        .await
        .unwrap();
    assert_eq!(reply["status"], "unknown");
    assert_eq!(reply["dispatch"]["prompt"], "sent");
}

#[tokio::test]
async fn disconnected_peer_has_dispatch_evidence_but_no_terminal_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("acp.db");
    let owner = receipts(&path, "turn");
    assert!(owner.reserve("digest").await.unwrap().is_none());
    owner.session("remote").await.unwrap();
    let choice = owner.approval_digest("approval", true, "blue");
    assert!(owner.begin_dispatch(Some(&choice)).await.is_err());
    owner.begin_dispatch(None).await.unwrap();
    owner.dispatched(None).await.unwrap();
    owner.begin_dispatch(Some(&choice)).await.unwrap();
    owner.dispatched(Some(&choice)).await.unwrap();
    assert!(owner.begin_dispatch(Some(&choice)).await.is_err());
    drop(owner);
    let observer = receipts(&path, "turn");
    let request = |approved, text: &str| -> Request {
        serde_json::from_value(
            json!({"action":"approve","approval_id":"approval","approved":approved,"answer":text}),
        )
        .unwrap()
    };
    let reply = observer
        .recover_request(&request(true, "blue"))
        .await
        .unwrap();
    assert_eq!(reply["status"], "unknown");
    assert_eq!(
        reply["dispatch"],
        json!({"prompt":"sent","decision":"sent"})
    );
    assert!(!reply.to_string().contains("blue"));
    assert!(observer
        .recover_request(&request(false, "blue"))
        .await
        .is_err());
    assert!(observer
        .recover_request(&request(true, "red"))
        .await
        .is_err());
    assert_eq!(observer.reserve("digest").await.unwrap(), Some(reply));
}

#[tokio::test]
async fn reconnect_matches_each_earlier_choice_without_replaying_it() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("acp.db");
    let owner = receipts(&path, "turn");
    owner.reserve("launch").await.unwrap();
    owner.session("remote").await.unwrap();
    owner.begin_dispatch(None).await.unwrap();
    owner.dispatched(None).await.unwrap();
    let first = owner.approval_digest("first", true, "");
    let second = owner.approval_digest("second", false, "");
    owner.begin_dispatch(Some(&first)).await.unwrap();
    owner.dispatched(Some(&first)).await.unwrap();
    owner.begin_dispatch(Some(&second)).await.unwrap();
    let observer = receipts(&path, "turn");
    let retry = |id: &str, approved| -> Request {
        serde_json::from_value(json!({
            "action":"approve","approval_id":id,"approved":approved
        }))
        .unwrap()
    };
    for (id, approved, expected) in [("first", true, "sent"), ("second", false, "sending")] {
        let reply = observer
            .recover_request(&retry(id, approved))
            .await
            .unwrap();
        assert_eq!(reply["status"], "unknown");
        assert_eq!(reply["dispatch"]["decision"], expected);
        assert!(observer
            .recover_request(&retry(id, !approved))
            .await
            .is_err());
    }
    owner.dispatched(Some(&second)).await.unwrap();
    assert!(owner.begin_dispatch(Some(&first)).await.is_err());
    owner.finish(&json!({"status":"completed"})).await.unwrap();
    let saved = observer
        .recover_request(&retry("first", true))
        .await
        .unwrap();
    assert_eq!(saved["status"], "completed");
}

#[test]
fn a_permanent_or_ambiguous_option_cannot_be_selected() {
    let choose = |options| {
        crate::policy::dispatch("acp.permission", json!({"approved":true,"options":options}))
            .unwrap()
    };
    let always = json!({"kind":"allow_always","optionId":"shared"});
    let once = json!({"kind":"allow_once","optionId":"once"});
    assert_eq!(choose(json!([always, once])), "once");
    assert!(choose(json!([always])).is_null());
    assert!(choose(json!([always,{"kind":"allow_once","optionId":"shared"}])).is_null());
    let question = json!({"approved":true,"question":true,"answered":false});
    assert_eq!(
        crate::policy::dispatch("acp.resolve", question).unwrap(),
        "deny"
    );
}

#[tokio::test]
async fn restart_requires_both_the_delegation_run_and_the_original_launch() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("run.db");
    let pinned = |run: &str| {
        let journal = ScopedJournal::owned(
            crate::PLUGIN_ID,
            Arc::new(SqliteStore::open(&path).unwrap().journal()),
        );
        Receipts::for_run(
            journal,
            &PrincipalContext::local_desktop(),
            "turn",
            Some(run.to_owned()),
        )
    };
    let owner = pinned("first");
    owner.reserve("digest").await.unwrap();
    owner.session("private").await.unwrap();
    owner.begin_dispatch(None).await.unwrap();
    owner.dispatched(None).await.unwrap();
    let approval = owner.approval_digest("approve", true, "");
    owner.begin_dispatch(Some(&approval)).await.unwrap();
    let observer = pinned("first");
    let other = pinned("second");
    assert!(other.reserve("digest").await.is_err());
    assert!(observer.dispatched(Some(&approval)).await.is_err());
    owner.dispatched(Some(&approval)).await.unwrap();
    owner
        .finish(&json!({"status":"completed","text":"answer"}))
        .await
        .unwrap();
    drop(owner);
    let retry = |run| {
        serde_json::from_value(json!({
            "action":"approve","approval_id":"approve","approved":true,"run_id":run
        }))
        .unwrap()
    };
    assert_eq!(
        observer.recover_request(&retry("first")).await.unwrap()["text"],
        "answer"
    );
    assert!(observer.recover_request(&retry("second")).await.is_err());
    assert!(other.recover_request(&retry("second")).await.is_err());
    assert!(other.ack().await.is_err());
    assert_eq!(observer.recover().await.unwrap()["text"], "answer");
    let legacy = receipts(&path, "other");
    legacy.reserve("legacy").await.unwrap();
    legacy.finish(&json!({"status":"completed"})).await.unwrap();
    let port = SqliteStore::open(&path).unwrap().journal();
    let journal = ScopedJournal::owned(crate::PLUGIN_ID, Arc::new(port));
    let upgraded = Receipts::for_run(
        journal,
        &PrincipalContext::local_desktop(),
        "other",
        Some("first".into()),
    );
    assert_eq!(upgraded.recover().await.unwrap()["status"], "unknown");
    assert!(upgraded.reserve("legacy").await.is_err());
}
