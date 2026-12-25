//! A desktop session keeps its selected checkouts and project instructions
//! across a cold SQLite restart, a global workspace switch, and a fork.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, SessionWorkspaceBinding,
    SessionWorkspaceFolder, StopReason,
};
use agistack_core::ports::CoreResult;
use agistack_harness::event_bridge::resolve_call_roots;
use agistack_harness::event_contracts::TOPIC_PROMPT_ASSEMBLE;
use agistack_harness::{HarnessConfig, HarnessRuntime, WorktreeService};
use agistack_runtime::{EffectStack, HostEventBus};
use agistack_storage_sqlite::SqliteStore;
use async_trait::async_trait;
use serde_json::json;

struct RecordingModel;

#[async_trait]
impl SurfaceModelPort for RecordingModel {
    async fn generate_step(
        &self,
        _: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        // Record only instructions injected into this turn's system message.
        // A previous assistant reply in the fork cannot satisfy the assertion.
        let content = messages
            .iter()
            .filter(|m| m.role == DerivedRole::System)
            .flat_map(|m| &m.content)
            .filter(|block| matches!(block, ContentBlock::Text { text } if text.starts_with("Project rules: ")))
            .cloned()
            .collect();
        Ok(ModelStepOutput {
            content,
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(agistack_core::HARDENED_GIT_ARGS)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn recorded_multi_repo_workspace_survives_sqlite_restart_and_fork() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let db = root.join("workspace.db");
    let [api, ui, notes, other] = ["api", "ui", "notes", "unrelated"].map(|name| {
        let dir = root.join(name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), name).unwrap();
        dir
    });
    for repo in [&api, &ui] {
        git(repo, &["init", "-b", "main"]);
        git(repo, &["add", "AGENTS.md"]);
        git(repo, &["commit", "-m", "initial"]);
    }
    let review = WorktreeService::new(&api)
        .create("review/api", "review")
        .unwrap();
    let primary = Path::new(&review.path);
    std::fs::write(primary.join("AGENTS.md"), "review").unwrap();
    let ui_main = WorktreeService::new(&ui).list().unwrap().pop().unwrap();
    let binding = SessionWorkspaceBinding {
        workspace_id: "integration".into(),
        revision: 7,
        folders: vec![
            SessionWorkspaceFolder {
                source_root: api.display().to_string(),
                path: review.path.clone(),
                branch: Some("review/api".into()),
                head: Some(review.head),
            },
            SessionWorkspaceFolder {
                source_root: ui.display().to_string(),
                path: ui_main.path,
                branch: Some("main".into()),
                head: Some(ui_main.head),
            },
            SessionWorkspaceFolder {
                source_root: notes.display().to_string(),
                path: notes.display().to_string(),
                branch: None,
                head: None,
            },
        ],
    };

    let effects = EffectStack::new();
    let boot = |active: Vec<PathBuf>, revision| {
        let store = SqliteStore::open(&db).unwrap();
        let bus = HostEventBus::new();
        let available = active.clone();
        bus.intercept(
            TOPIC_PROMPT_ASSEMBLE,
            20,
            Arc::new(move |mut env, next| {
                let available = available.clone();
                Box::pin(async move {
                    if env.payload["phase"] == "workspace" {
                        let roots = resolve_call_roots(&env, available, false)?;
                        let rules = roots
                            .iter()
                            .map(|dir| std::fs::read_to_string(dir.join("AGENTS.md")).unwrap())
                            .collect::<Vec<_>>();
                        env.payload["sections"] =
                            json!([format!("Project rules: {}", rules.join(", "))]);
                    }
                    next(env).await
                })
            }),
            &effects,
        );
        let runtime = HarnessRuntime::new(
            HarnessConfig::default(),
            Arc::new(store.sessions()),
            Arc::new(RecordingModel),
        )
        .with_projection_checkpoints(Arc::new(store.projection_checkpoints()))
        .with_event_bus(bus);
        runtime.apply_workspace_snapshot(&active[0], &active[1..], revision);
        runtime
    };

    let expected_parent = {
        let runtime = boot(vec![ui, api, notes], binding.revision);
        assert!(runtime
            .create_bound_session_if_absent("parent", "default", None, None, binding.clone())
            .await
            .unwrap());
        let turn = runtime
            .send_message("parent", "Check the integration", None)
            .await
            .unwrap();
        assert_eq!(
            turn.final_text.as_deref(),
            Some("Project rules: review, ui, notes")
        );
        runtime.snapshot("parent").await.unwrap()
    };
    assert_eq!(expected_parent.workspace_root.as_ref(), Some(&review.path));

    let runtime = boot(vec![other], 8);
    assert_eq!(runtime.snapshot("parent").await.unwrap(), expected_parent);
    runtime
        .fork_session_for_tenant("parent", "child", "default")
        .await
        .unwrap();
    for id in ["parent", "child"] {
        let (first, saved) = runtime.pinned_workspace(id, "default").await.unwrap();
        assert_eq!(first.as_ref(), Some(&review.path));
        assert_eq!(saved.as_ref(), Some(&binding));
    }
    std::fs::write(primary.join("AGENTS.md"), "updated review").unwrap();
    let child = runtime
        .send_message("child", "Check again", None)
        .await
        .unwrap();
    assert_eq!(
        child.final_text.as_deref(),
        Some("Project rules: updated review, ui, notes")
    );
    assert_eq!(runtime.snapshot("parent").await.unwrap(), expected_parent);

    // A changed checkout cannot silently redirect the next turn to main
    // or the current global workspace, even after the fork.
    let before = runtime.snapshot("child").await.unwrap();
    git(primary, &["switch", "-c", "other"]);
    assert!(runtime
        .send_message("child", "Wrong branch", None)
        .await
        .is_err());
    assert_eq!(runtime.snapshot("child").await.unwrap(), before);
}
