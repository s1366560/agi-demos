use agistack_bot_protocol::*;
use agistack_bot_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

#[path = "common/sqlite.rs"]
mod sqlite;

struct Offline;

#[async_trait]
impl Ports for Offline {
    async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
        Err("offline".into())
    }
}

fn fixture() -> (Runtime, Owner) {
    (
        Runtime::new(
            sqlite::open(":memory:".as_ref()).unwrap(),
            Arc::new(Offline),
        ),
        Owner {
            tenant: "test".into(),
            user: "user".into(),
        },
    )
}

fn mode(name: &str) -> BotDefinition {
    serde_json::from_value(json!({
        "name": "Writer", "workspace": "docs", "approval_mode": name
    }))
    .unwrap()
}

fn bindings(root: &str) -> BTreeMap<String, String> {
    ["write", "edit", "patch", "bash", "mcp__test__op"]
        .into_iter()
        .map(|tool| (tool.into(), format!("{root}-{tool}")))
        .collect()
}

#[test]
fn unsupported_approval_modes_cannot_fall_back_to_legacy_grants() {
    assert!(
        serde_json::from_value::<BotDefinition>(json!({"approval_mode":"allow_everything"}))
            .is_err()
    );
}

#[tokio::test]
async fn server_projects_only_workspace_grants_and_keeps_mcp_independent() {
    let (runtime, owner) = fixture();
    for name in ["read_only", "ask_before_action", "auto"] {
        let mut b = mode(name);
        b.tools = vec!["bash".into(), "mcp__test__op".into(), "other".into()];
        b.preapproved = vec!["bash".into()];
        let saved = runtime
            .define_bound(&owner, b, bindings("docs"))
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(&saved).unwrap()["approval_mode"], name);
        for tool in ["read", "list", "glob", "grep"] {
            assert!(saved.tools.iter().any(|t| t == tool));
        }
        for tool in ["write", "edit", "patch", "bash"] {
            assert_eq!(saved.tools.iter().any(|t| t == tool), name != "read_only");
            assert_eq!(saved.preapproved.iter().any(|t| t == tool), name == "auto");
        }
        assert!(saved.tools.contains(&"mcp__test__op".to_string()));
        assert!(!saved.tools.contains(&"other".to_string()));
        assert!(!saved.preapproved.contains(&"mcp__test__op".to_string()));
        assert!(!saved.allow_network);
    }
}

#[tokio::test]
async fn changing_roots_drops_local_automation_and_snapshot_grants() {
    let (runtime, owner) = fixture();
    let mut b = mode("auto");
    b.allow_network = true;
    b.targets = vec!["acp:proof".into()];
    b.acp_grants = Some(vec![BotEndpoint {
        target: "acp:proof".into(),
        transport: "docker_stdio".into(),
        workspace: "changes".into(),
        allow_network: true,
        binding: "pinned".into(),
        ..Default::default()
    }]);
    let mut b = runtime
        .define_bound(&owner, b, bindings("docs"))
        .await
        .unwrap();
    b.workspace = "other".into();
    assert!(runtime
        .define_bound(&owner, b.clone(), bindings("other"))
        .await
        .is_err());
    b.approval_mode = Some(BotApprovalMode::AskBeforeAction);
    let mut saved = runtime.define(&owner, b).await.unwrap();
    let acp = &saved.acp_grants.as_ref().unwrap()[0];
    assert_eq!(acp.workspace, "none");
    assert!(acp.allow_network);
    assert!(saved.preapproved.is_empty() && !saved.allow_network);
    saved.workspace.clear();
    assert!(runtime
        .define(&owner, saved)
        .await
        .unwrap()
        .tools
        .is_empty());
}

#[tokio::test]
async fn legacy_subset_survives_rename_but_preapproval_cannot_follow_a_new_root() {
    let (runtime, owner) = fixture();
    let b: BotDefinition = serde_json::from_value(json!({
        "name":"Legacy","workspace":"docs","tools":["write","mcp__test__op"],
        "preapproved":["write","mcp__test__op"]
    }))
    .unwrap();
    let mut saved = runtime
        .define_bound(&owner, b.clone(), bindings("docs"))
        .await
        .unwrap();
    saved.name = "New title".into();
    let mut saved = runtime
        .define_bound(&owner, saved, bindings("changed"))
        .await
        .unwrap();
    assert_eq!(saved.tools, b.tools);
    assert_eq!(saved.preapproved, b.preapproved);
    assert!(serde_json::to_value(&saved)
        .unwrap()
        .get("approval_mode")
        .is_none());
    saved.workspace = "other".into();
    let saved = runtime
        .define_bound(&owner, saved, bindings("other"))
        .await
        .unwrap();
    assert_eq!(saved.tools, b.tools);
    assert_eq!(saved.preapproved, ["mcp__test__op"]);
}

#[tokio::test]
async fn enabling_an_unbound_automatic_grant_requires_a_verified_provider() {
    let (runtime, owner) = fixture();
    let mut draft = mode("auto");
    draft.disabled = true;
    let mut b = runtime.define(&owner, draft).await.unwrap();
    b.disabled = false;
    assert!(runtime.define(&owner, b.clone()).await.is_err());
    let saved = runtime
        .define_bound(&owner, b, bindings("docs"))
        .await
        .unwrap();
    assert!(!saved.disabled);
}

struct WorkspaceCatalog {
    root: String,
    offline: AtomicBool,
}

#[async_trait]
impl Ports for WorkspaceCatalog {
    async fn request(&self, _: &Caller, topic: &str, input: Value) -> Result<Value> {
        assert_eq!(topic, "tools.catalog");
        assert!(std::path::Path::new(input["workspace"].as_str().unwrap()).is_absolute());
        if self.offline.load(Ordering::SeqCst) {
            return Err("offline".into());
        }
        Ok(json!({"root":self.root,"tools":[{"name":"read","binding":"pinned"}]}))
    }
}

fn absolute_fixture() -> (Runtime, Caller, Arc<WorkspaceCatalog>) {
    let catalog = Arc::new(WorkspaceCatalog {
        root: std::env::temp_dir()
            .join("项目 files")
            .to_string_lossy()
            .into_owned(),
        offline: AtomicBool::new(false),
    });
    let runtime = Runtime::new(sqlite::open(":memory:".as_ref()).unwrap(), catalog.clone());
    let caller = Caller {
        owner: Owner {
            tenant: "test".into(),
            user: "user".into(),
        },
        auth: Value::Null,
    };
    (runtime, caller, catalog)
}

#[tokio::test]
async fn absolute_workspace_must_match_the_live_provider_even_for_legacy_or_supplied_grants() {
    let (runtime, caller, catalog) = absolute_fixture();
    let mut bot = mode("ask_before_action");
    bot.workspace = catalog.root.clone();
    let saved = runtime.save_definition(&caller, bot, false).await.unwrap();
    assert_eq!(saved.workspace, catalog.root);
    for disabled in [false, true] {
        let mut other = saved.clone();
        other.workspace.push_str("/different");
        other.disabled = disabled;
        assert!(runtime
            .save_definition(&caller, other.clone(), false)
            .await
            .is_err());
        other.approval_mode = None;
        assert!(runtime
            .save_definition(&caller, other.clone(), false)
            .await
            .is_err());
        assert!(runtime
            .define_bound(&caller.owner, other, bindings("untrusted"))
            .await
            .is_err());
    }
    for path in [
        format!("{}/../other", catalog.root),
        "../other".into(),
        "bad\0folder".into(),
    ] {
        let mut invalid = saved.clone();
        invalid.workspace = path;
        assert_eq!(
            runtime
                .save_definition(&caller, invalid, false)
                .await
                .unwrap_err(),
            "invalid workspace"
        );
    }
}

#[tokio::test]
async fn absolute_workspace_rechecks_on_activation_but_can_be_revoked_offline() {
    let (runtime, caller, catalog) = absolute_fixture();
    let mut bot = mode("read_only");
    bot.workspace = catalog.root.clone();
    bot.disabled = true;
    let mut saved = runtime.save_definition(&caller, bot, false).await.unwrap();
    catalog.offline.store(true, Ordering::SeqCst);
    saved.disabled = false;
    assert!(runtime
        .save_definition(&caller, saved.clone(), false)
        .await
        .is_err());
    catalog.offline.store(false, Ordering::SeqCst);
    let mut active = runtime
        .save_definition(&caller, saved, false)
        .await
        .unwrap();
    catalog.offline.store(true, Ordering::SeqCst);
    active.name = "Renamed".into();
    let mut renamed = runtime
        .save_definition(&caller, active, false)
        .await
        .unwrap();
    renamed.disabled = true;
    let mut disabled = runtime
        .save_definition(&caller, renamed, false)
        .await
        .unwrap();
    disabled.workspace.clear();
    assert!(runtime
        .save_definition(&caller, disabled, false)
        .await
        .unwrap()
        .workspace
        .is_empty());
}

#[tokio::test]
async fn one_time_access_requires_an_authorized_private_request_and_reconciles_offline() {
    let (runtime, caller, catalog) = absolute_fixture();
    let saved = runtime
        .save_definition(
            &caller,
            BotDefinition {
                name: "Once".into(),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let msg = BotMessage {
        message_id: "once-1".into(),
        text: "read".into(),
        conversation_id: format!("bot:{}", saved.id),
        workspace_once: Some(catalog.root.clone()),
        ..Default::default()
    };
    for invalid in [
        BotMessage {
            workspace_once: Some("../other".into()),
            ..msg.clone()
        },
        BotMessage {
            workspace_once: Some(format!("{}/other", catalog.root)),
            ..msg.clone()
        },
        BotMessage {
            reply_to: Some("active".into()),
            ..msg.clone()
        },
        BotMessage {
            conversation_id: "room:group".into(),
            ..msg.clone()
        },
        BotMessage {
            mentions: Some(vec!["other".into()]),
            ..msg.clone()
        },
        BotMessage {
            remember: Some("read".into()),
            ..msg.clone()
        },
    ] {
        assert!(runtime.send(&caller, invalid).await.is_err());
    }
    let receipt = runtime.send(&caller, msg.clone()).await.unwrap();
    let snapshot = runtime.snapshot(&caller.owner, 0).await.unwrap();
    let task = snapshot
        .tasks
        .iter()
        .find(|t| t.task_id == receipt.task_id)
        .unwrap();
    assert_eq!(task.once_workspace, Some(true));
    catalog.offline.store(true, Ordering::SeqCst);
    assert_eq!(
        runtime.send(&caller, msg.clone()).await.unwrap().request_id,
        receipt.request_id
    );
    assert!(runtime
        .send(
            &caller,
            BotMessage {
                workspace_once: None,
                ..msg.clone()
            }
        )
        .await
        .is_err());
    assert!(runtime
        .send(
            &caller,
            BotMessage {
                message_id: "once-2".into(),
                ..msg
            }
        )
        .await
        .is_err());
}

#[tokio::test]
async fn name_only_creation_is_autonomous_and_legacy_edits_retain_explicit_custom_mode() {
    let (runtime, owner) = fixture();
    let caller = Caller {
        owner,
        auth: Value::Null,
    };
    let cfg = BotDefinition {
        name: "review".into(),
        ..Default::default()
    };
    let mut saved = runtime.save_definition(&caller, cfg, false).await.unwrap();
    assert_eq!(saved.autonomous, Some(true));
    saved.autonomous = None;
    saved.tools.push("unverified".into());
    saved.preapproved.push("unverified".into());
    let mut edited = runtime
        .save_definition(&caller, saved, false)
        .await
        .unwrap();
    assert_eq!(edited.autonomous, Some(true));
    assert!(edited.tools.is_empty() && edited.preapproved.is_empty());
    edited.autonomous = Some(false);
    let mut custom = runtime
        .save_definition(&caller, edited, false)
        .await
        .unwrap();
    custom.autonomous = None;
    let legacy = runtime
        .save_definition(&caller, custom, false)
        .await
        .unwrap();
    assert_eq!(legacy.autonomous, Some(false));
}
