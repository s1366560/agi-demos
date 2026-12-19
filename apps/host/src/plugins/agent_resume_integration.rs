//! Offline host integration. Only the model and tool provider are scripted.
//! The child runs real rustc, closes its process, and leaves SQLite and the
//! build artifacts for a fresh host. Signed guest coverage lives in e2e.
use super::*;
use agistack_core::{
    ports::{CoreError, CoreResult, ToolHost},
    DerivedModelMessage, EpochHeader, ModelStepOutput, StopReason, ToolCallSpec,
};
use agistack_runtime::{PluginFactory, PluginManifestV2, ScopedHostApi, ZeroPrivilegePlugin};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use tokio::sync::Notify;

const SOURCE: &str = "fn main() { println!(\"ok\"); }\n";
const CHILD: &str = "AGISTACK_TEST_BUILD_RESUME_CHILD";
const NEW_VERSION: &str = "0.2.999";

struct BuildTools(PathBuf);

#[async_trait::async_trait]
impl ToolHost for BuildTools {
    fn list_tools(&self) -> Vec<String> {
        [
            "fixture_edit",
            "fixture_compile",
            "fixture_report",
            "fixture_probe",
        ]
        .map(String::from)
        .to_vec()
    }

    async fn call(&self, name: &str, _: &str) -> CoreResult<String> {
        // Append-only observations expose any duplicate execution, including
        // a recompilation that would otherwise overwrite the same binary.
        let append = |file: &str, data: &str| {
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.0.join(file))
                .unwrap()
                .write_all(data.as_bytes())
                .unwrap();
        };
        let binary = self
            .0
            .join(format!("fixture{}", std::env::consts::EXE_SUFFIX));
        match name {
            "fixture_probe" => (),
            "fixture_edit" => append("fixture.rs", SOURCE),
            "fixture_compile" => {
                append("builds", "compiled\n");
                let result = Command::new("rustc")
                    .arg(self.0.join("fixture.rs"))
                    .arg("-o")
                    .arg(&binary)
                    .output()
                    .unwrap();
                assert!(
                    result.status.success(),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
            }
            "fixture_report" => {
                assert_eq!(
                    fs::read_to_string(self.0.join("fixture.rs")).unwrap(),
                    SOURCE
                );
                let output = Command::new(binary).output().unwrap();
                assert!(output.status.success());
                assert_eq!(output.stdout, b"ok\n");
                append("report", "ok\n");
            }
            _ => panic!("unknown fixture tool"),
        }
        Ok("ok".into())
    }
}

#[derive(Default)]
struct BuildModel {
    resumed: bool,
    calls: AtomicUsize,
    reached: Notify,
    release: Notify,
}

#[async_trait::async_trait]
impl SurfaceModelPort for BuildModel {
    async fn generate_step(
        &self,
        h: &EpochHeader,
        m: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let mut out = LocalEchoModel.generate_step(h, m).await?;
        let names = match (self.resumed, n) {
            (false, 0) => vec!["fixture_edit", "fixture_compile"],
            (false, _) => return Err(CoreError::Llm("FIRST_TOKEN_TIMEOUT: injected".into())),
            (true, 0) => {
                self.reached.notify_one();
                self.release.notified().await;
                // Deliberately ask for both successful effects under new IDs.
                vec!["fixture_edit", "fixture_compile"]
            }
            (true, 1) => vec!["fixture_report"],
            _ => return Ok(out),
        };
        out.content.clear();
        out.stream.clear();
        out.stop_reason = Some(StopReason::ToolUse);
        out.tool_calls = names
            .into_iter()
            .map(|name| ToolCallSpec {
                call_id: format!("{}-{name}", self.resumed),
                name: name.into(),
                raw_arguments: "{}".into(),
            })
            .collect();
        Ok(out)
    }
}

struct NextAgent(Arc<dyn ZeroPrivilegePlugin>);

#[async_trait::async_trait]
impl ZeroPrivilegePlugin for NextAgent {
    fn manifest(&self) -> PluginManifestV2 {
        let mut manifest = self.0.manifest();
        manifest.version = NEW_VERSION.into();
        manifest
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.0.activate(host).await
    }
}

async fn replace_agent(kernel: &HostKernel, rt: Arc<HarnessRuntime>, model: &BuildModel) {
    model.reached.notified().await;
    let id = AGENT_RUNTIME_PLUGIN_ID;
    let before = kernel.active_manifest(id).unwrap();
    let grants = kernel.permissions().plugin_grants(id);
    let replacement = kernel.events().begin_replacement(&[id.into()]).unwrap();
    assert!(!replacement.ready());
    model.release.notify_one();
    while !replacement.ready() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    kernel.unload_plugin(id, false).await.unwrap();
    let next = AgentRuntimeFactory::new(rt, "full_access".into()).build();
    kernel
        .mount_plugin(Arc::new(NextAgent(next)), None, Some(grants.clone()))
        .await
        .unwrap();
    let after = kernel.active_manifest(id).unwrap();
    assert_ne!(before.version, after.version);
    assert_eq!(after.version, NEW_VERSION);
    assert_eq!(kernel.permissions().plugin_grants(id), grants);
    replacement.finish(true);
}

async fn boot_build(
    dir: &Path,
    model: Arc<BuildModel>,
) -> (
    HostKernel,
    Arc<PluginManager>,
    Arc<HarnessRuntime>,
    SqliteStore,
) {
    let stack = boot_agent_with_model(dir, &dir.join("agent.db"), model).await;
    stack.0.attach_journal_port(Arc::new(stack.3.journal()));
    stack.0.attach_identity_port(Arc::new(Members));
    stack
        .2
        .register_dynamic_tool_provider("fixture", Arc::new(BuildTools(dir.into())));
    stack
}

#[tokio::test]
async fn file_build_restart_competing_resume_and_hot_swap() {
    let p = make_principal("tenant-a", "member");
    let test_dir = |id: uuid::Uuid| std::env::temp_dir().join(format!("agent-build-{id}"));
    if let Ok(child) = std::env::var(CHILD) {
        let dir = test_dir(uuid::Uuid::parse_str(&child).unwrap());
        fs::create_dir(&dir).unwrap();
        let model = Arc::new(BuildModel::default());
        let (kernel, _pm, _rt, _db) = boot_build(&dir, model.clone()).await;
        let (_, r) = submit(&kernel, &p, "edit, compile and report").await;
        assert_eq!(r["failure"]["code"], "FIRST_TOKEN_TIMEOUT", "{r}");
        assert_eq!(model.calls.load(Ordering::SeqCst), 7);
        return;
    }
    let id = uuid::Uuid::new_v4();
    let dir = test_dir(id);
    assert!(Command::new(std::env::current_exe().unwrap())
        .arg("file_build_restart_competing_resume_and_hot_swap")
        .env(CHILD, id.to_string())
        .status()
        .unwrap()
        .success());
    let check_build = || {
        assert_eq!(fs::read_to_string(dir.join("fixture.rs")).unwrap(), SOURCE);
        assert_eq!(
            fs::read_to_string(dir.join("builds")).unwrap(),
            "compiled\n"
        );
    };
    check_build();
    assert!(!dir.join("report").exists());
    let model = Arc::new(BuildModel {
        resumed: true,
        ..Default::default()
    });
    let (kernel, _pm, rt, _db) = boot_build(&dir, model.clone()).await;
    let (_, before) = lookup(&kernel, &p).await;
    let resume = |id: &str| {
        call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/operations/op123/review",
            BTreeMap::from([("action".into(), "resume".into())]),
            p.clone(),
            Some(
                json!({"session_id":"demo","request_id":id,"expected_revision":before["revision"]}),
            ),
        )
    };
    let (a, b, ()) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(
            resume("client-a"),
            resume("client-b"),
            replace_agent(&kernel, rt.clone(), &model)
        )
    })
    .await
    .expect("resume did not cross upgrade checkpoint");
    let settled = resume("client-a").await;
    assert_eq!(settled.1["status"], "completed", "{settled:?} {a:?} {b:?}");
    assert_eq!(
        lookup(&kernel, &p).await.1["successor_id"],
        settled.1["operation_id"]
    );
    // Teardown revokes the old callback's journal handle. The new
    // registration must reconcile the durable turn for BOTH clients.
    assert!(
        a.0 == 403 || b.0 == 403,
        "old callback retained access: {a:?} {b:?}"
    );
    for reply in [a, b] {
        match reply.0 {
            200 => assert_eq!(reply.1["operation_id"], settled.1["operation_id"]),
            403 => assert_eq!(reply.1["error"], "PERMISSION_DENIED"),
            _ => panic!("unexpected callback: {reply:?}"),
        }
    }
    let other = resume("client-b").await;
    assert_eq!(other.1["operation_id"], settled.1["operation_id"]);
    assert_eq!(other.1["status"], "completed");
    check_build();
    assert_eq!(fs::read_to_string(dir.join("report")).unwrap(), "ok\n");
    let session = rt.load_session("demo").await.unwrap();
    assert_eq!(
        session
            .iter_events()
            .filter(|e| matches!(e.payload, SessionEventPayload::TurnStart { .. }))
            .count(),
        2
    );
    assert_eq!(
        session
            .iter_events()
            .filter(|e| matches!(e.payload, SessionEventPayload::UserMessage { .. }))
            .count(),
        1
    );
    let skipped = session.iter_events().filter(|e| {
        matches!(&e.payload, SessionEventPayload::ToolResult {error:Some(error),..}
            if error.code == "TOOL_ALREADY_COMPLETED")
    });
    assert_eq!(skipped.count(), 2);
    kernel.dispose().await;
    drop((rt, _db, _pm, kernel));
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn upgrade_restart_recovers_exact_paused_tail_only_once() {
    const ENV: &str = "AGISTACK_UPGRADE_RESTART_CHILD";
    let id = std::env::var(ENV)
        .ok()
        .map(|v| uuid::Uuid::parse_str(&v).unwrap());
    let run = id.unwrap_or_else(uuid::Uuid::new_v4);
    let dir = std::env::temp_dir().join(format!("upgrade-restart-{run}"));
    let p = make_principal("tenant-a", "member");
    if id.is_some() {
        fs::create_dir(&dir).unwrap();
        let model = Arc::new(BuildModel {
            resumed: true,
            ..Default::default()
        });
        let (kernel, _pm, _rt, _db) = boot_build(&dir, model.clone()).await;
        let crash = async {
            model.reached.notified().await;
            let guard = kernel
                .events()
                .begin_recoverable_replacement(
                    &[AGENT_RUNTIME_PLUGIN_ID.into()],
                    Some(Arc::new(move |_| {
                        Some(agistack_runtime::upgrade::RestartTicket::new(
                            run.to_string(),
                            || {},
                        ))
                    })),
                )
                .unwrap();
            model.release.notify_one();
            while !guard.ready() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // No destructors, release notification, receipt commit or host shutdown.
            std::process::exit(0);
        };
        tokio::select! {
            _ = crash => unreachable!(),
            r = submit(&kernel, &p, "build") => panic!("premature return: {r:?}"),
            _ = tokio::time::sleep(Duration::from_secs(30)) => panic!("no checkpoint"),
        }
    }
    assert!(Command::new(std::env::current_exe().unwrap())
        .arg("upgrade_restart_recovers_exact")
        .env(ENV, run.to_string())
        .status()
        .unwrap()
        .success());
    // A stop accepted while the process was down retires the pending
    // witness even if the in-memory actor is already gone.
    let cancelled = dir.with_extension("cancelled");
    fs::create_dir(&cancelled).unwrap();
    for f in fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|f| f.path().is_file())
    {
        fs::copy(f.path(), cancelled.join(f.file_name())).unwrap();
    }
    {
        let model = Arc::new(BuildModel {
            resumed: true,
            calls: AtomicUsize::new(1),
            ..Default::default()
        });
        let (kernel, _pm, rt, _db) = boot_build(&cancelled, model.clone()).await;
        let log = rt.load_session("demo").await.unwrap();
        let SessionEventPayload::PluginCustom {
            event_type,
            payload,
            ..
        } = &log.events().last().unwrap().payload
        else {
            panic!("missing checkpoint")
        };
        assert_eq!(event_type, "upgrade.checkpoint.v1");
        assert_eq!(payload["witness"], run.to_string());
        let result = call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/sessions/demo/cancel",
            BTreeMap::new(),
            p.clone(),
            Some(json!({"operation_id":"stop","expected_turn":payload["turn"]})),
        )
        .await;
        assert!(matches!(result.0, 200 | 409), "{result:?}");
        kernel
            .events()
            .restore_replacements(AGENT_RUNTIME_PLUGIN_ID, vec![run.to_string()])
            .await;
        assert_eq!(model.calls.load(Ordering::SeqCst), 1);
        kernel.dispose().await;
    }
    fs::remove_dir_all(&cancelled).unwrap();
    for first in [true, false] {
        let model = Arc::new(BuildModel {
            resumed: true,
            calls: AtomicUsize::new(1),
            ..Default::default()
        });
        let (kernel, pm, rt, db) = boot_build(&dir, model.clone()).await;
        // Simulate the installer's verified package decision. A witness for
        // a different upgrade must never authorize this checkpoint.
        kernel
            .events()
            .restore_replacements(AGENT_RUNTIME_PLUGIN_ID, vec!["other".into()])
            .await;
        assert_eq!(model.calls.load(Ordering::SeqCst), 1);
        if first {
            let (_, pending) = lookup(&kernel, &p).await;
            assert_eq!(pending["failure"]["code"], "PLUGIN_REVALIDATION_REQUIRED");
        }
        kernel
            .events()
            .restore_replacements(AGENT_RUNTIME_PLUGIN_ID, vec![run.to_string()])
            .await;
        let (_, receipt) = lookup(&kernel, &p).await;
        assert_eq!(receipt["status"], "completed", "{receipt}");
        assert_eq!(
            model.calls.load(Ordering::SeqCst),
            if first { 3 } else { 1 }
        );
        assert_eq!(
            fs::read_to_string(dir.join("builds")).unwrap(),
            "compiled\n"
        );
        assert_eq!(fs::read_to_string(dir.join("report")).unwrap(), "ok\n");
        kernel.dispose().await;
        drop((rt, db, pm, kernel));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn dropping_resume_http_future_does_not_abandon_an_admitted_build() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let p = make_principal("tenant-a", "member");
    {
        let (kernel, _pm, _rt, _db) = boot_build(dir, Arc::default()).await;
        let (_, failed) = submit(&kernel, &p, "build").await;
        assert_eq!(failed["failure"]["code"], "FIRST_TOKEN_TIMEOUT");
        kernel.dispose().await;
    }
    let model = Arc::new(BuildModel {
        resumed: true,
        ..Default::default()
    });
    let (kernel, _pm, _rt, _db) = boot_build(dir, model.clone()).await;
    let (_, parent) = lookup(&kernel, &p).await;
    let post = || {
        call_route(
            &kernel,
            AGENT_RUNTIME_PLUGIN_ID,
            "POST",
            "/operations/op123/review",
            BTreeMap::from([("action".into(), "resume".into())]),
            p.clone(),
            Some(json!({
                "session_id":"demo", "request_id":"disconnect", "expected_revision":parent["revision"]
            })),
        )
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            reply = post() => panic!("request returned before model barrier: {reply:?}"),
            () = model.reached.notified() => (),
        }
        // The response consumer has gone away without requesting cancellation.
        model.release.notify_one();
        while !dir.join("report").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        loop {
            let (_, reply) = post().await;
            if reply["status"] == "completed" {
                assert_eq!(
                    reply["operation_id"],
                    lookup(&kernel, &p).await.1["successor_id"]
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("connection loss stranded the admitted operation");
    assert_eq!(fs::read_to_string(dir.join("report")).unwrap(), "ok\n");
    kernel.dispose().await;
}

#[tokio::test]
async fn upgrade_restart_does_not_queue_an_owners_sessions_behind_a_blocked_model() {
    use tokio::sync::Barrier;

    struct PairModel {
        initial: bool,
        gate: Barrier,
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl SurfaceModelPort for PairModel {
        async fn generate_step(
            &self,
            h: &EpochHeader,
            m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.gate.wait().await;
            let mut out = LocalEchoModel.generate_step(h, m).await?;
            if self.initial {
                // Hold both requests until the host has staged replacement.
                self.gate.wait().await;
                out.content.clear();
                out.stream.clear();
                out.stop_reason = Some(StopReason::ToolUse);
                out.tool_calls.push(ToolCallSpec {
                    name: "fixture_probe".into(),
                    call_id: "probe".into(),
                    raw_arguments: "{}".into(),
                });
            }
            Ok(out)
        }
    }

    const ENV: &str = "AGISTACK_PAIR_CHECKPOINT_CHILD";
    let child = std::env::var(ENV)
        .ok()
        .map(|v| uuid::Uuid::parse_str(&v).unwrap());
    let run = child.unwrap_or_else(uuid::Uuid::new_v4);
    let dir = std::env::temp_dir().join(format!("upgrade-pair-{run}"));
    if child.is_some() {
        fs::create_dir(&dir).unwrap();
    } else {
        assert!(Command::new(std::env::current_exe().unwrap())
            .arg("upgrade_restart_does_not_queue")
            .env(ENV, run.to_string())
            .status()
            .unwrap()
            .success());
    }
    let model = Arc::new(PairModel {
        initial: child.is_some(),
        gate: Barrier::new(3),
        calls: AtomicUsize::new(0),
    });
    let (kernel, pm, rt, db) =
        boot_agent_with_model(&dir, &dir.join("agent.db"), model.clone()).await;
    kernel.attach_journal_port(Arc::new(db.journal()));
    kernel.attach_identity_port(Arc::new(Members));
    rt.register_dynamic_tool_provider("fixture", Arc::new(BuildTools(dir.clone())));
    let plugin = AGENT_RUNTIME_PLUGIN_ID;
    let ticket = move |n| format!("{run}-{n}");
    let p = make_principal("tenant-a", "member");
    if child.is_some() {
        let crash = async {
            model.gate.wait().await;
            let next = AtomicUsize::new(0);
            let guard = kernel
                .events()
                .begin_recoverable_replacement(
                    &[plugin.into()],
                    Some(Arc::new(move |_| {
                        Some(agistack_runtime::upgrade::RestartTicket::new(
                            ticket(next.fetch_add(1, Ordering::SeqCst)),
                            || {},
                        ))
                    })),
                )
                .unwrap();
            model.gate.wait().await;
            while !guard.ready() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            std::process::exit(0);
        };
        tokio::select! {
            _ = crash => unreachable!(),
            r = submit(&kernel, &p, "first") => panic!("premature return: {r:?}"),
            r = call_route(&kernel, plugin, "POST", "/sessions/peer/messages",
                BTreeMap::new(), p.clone(), Some(json!({"operation_id":"op456","message":"second"}))) =>
                panic!("premature return: {r:?}"),
            _ = tokio::time::sleep(Duration::from_secs(30)) => panic!("missing pair of checkpoints"),
        }
    }

    // The first model request will not return until its peer has started.
    let restore = || {
        kernel
            .events()
            .restore_replacements(plugin, vec![ticket(0), ticket(1)])
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(restore(), model.gate.wait());
        restore().await;
    })
    .await
    .expect("a blocked model held another session's recovery");
    assert_eq!(model.calls.load(Ordering::SeqCst), 2);
    for sid in ["demo", "peer"] {
        let log = rt.load_session(sid).await.unwrap();
        assert!(matches!(
            log.events().last().unwrap().payload,
            SessionEventPayload::TurnEnd {
                reason: agistack_core::TurnEndReason::Completed,
                ..
            }
        ));
    }
    kernel.dispose().await;
    drop((rt, db, pm, kernel));
    fs::remove_dir_all(dir).unwrap();
}

#[path = "agent_resume_revision.rs"]
mod revision;
