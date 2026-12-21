use agistack_bot_acp::{AcpBridge, PLUGIN_ID as ACP_PLUGIN, TOPIC as ACP};
use agistack_bot_agent_bridge::{AgentBridge, PLUGIN_ID as AGENT_PLUGIN, TOPIC as AGENT};
use agistack_bot_bridge::{approval, Request};
use agistack_runtime::{sandbox_duplex::DUPLEX_CAPABILITY, EventEnvelope, PrincipalContext};
use agistack_runtime::{EffectStack, HostKernel};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;

struct Identity;
impl agistack_runtime::ScopedIdentityPort for Identity {
    fn principal_for(&self, tenant: &str, user: &str) -> Option<PrincipalContext> {
        let mut p = PrincipalContext::local_desktop();
        p.tenant_id = tenant.to_string();
        p.user_id = user.to_string();
        Some(p)
    }
}
fn acp_kernel(profile: &str, config: &Value) -> HostKernel {
    let kernel = HostKernel::new(profile);
    kernel.attach_identity_port(Arc::new(Identity));
    kernel.attach_journal_port(Arc::new(
        agistack_storage_sqlite::SqliteStore::open_in_memory()
            .unwrap()
            .journal(),
    ));
    let adapter = crate::adapters::HostScopedSandboxAdapter::new(std::env::temp_dir())
        .with_endpoints(ACP_PLUGIN, &config.to_string());
    kernel.attach_sandbox_port(Arc::new(adapter));
    kernel
}

fn request(topic: &str, action: &str, target: &str) -> EventEnvelope {
    let p = PrincipalContext::local_desktop();
    EventEnvelope::new(
        topic,
        "agistack.bot",
        &p,
        json!({
            "task_id":"task-one","target":target, "action":action,
            "message":"hello","timeout_ms":10000
        }),
    )
}

async fn poll(kernel: &HostKernel, topic: &str, target: &str, expected: &str) -> Value {
    let mut last = Value::Null;
    for _ in 0..300 {
        last = kernel
            .events()
            .request(request(topic, "poll", target))
            .await
            .unwrap();
        if last["status"] == expected {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("did not reach {expected}, last update {last}");
}

#[test]
fn internal_delegation_only_expires_on_explicit_timeout() {
    let mut req: Request = serde_json::from_value(json!({"action":"start"})).unwrap();
    let now = Instant::now();
    assert_eq!(req.deadline(now, None), None);
    req.timeout_ms = Some(42_000);
    assert_eq!(req.deadline(now, None), Some(now + Duration::from_secs(42)));
}

#[test]
fn acp_delegation_obeys_the_authorized_endpoint_timeout() {
    let mut req: Request = serde_json::from_value(json!({"action":"start"})).unwrap();
    let now = Instant::now();
    let limit = Some(900_000);
    assert_eq!(
        req.deadline(now, limit),
        Some(now + Duration::from_secs(900))
    );
    req.timeout_ms = Some(1_800_000);
    assert_eq!(
        req.deadline(now, limit),
        Some(now + Duration::from_secs(900))
    );
    req.timeout_ms = Some(42_000);
    assert_eq!(
        req.deadline(now, limit),
        Some(now + Duration::from_secs(42))
    );
}

#[tokio::test]
async fn internal_delegation_can_be_cancelled_without_a_deadline_or_by_explicit_timeout() {
    for explicit in [false, true] {
        let k = HostKernel::new("test");
        let effects = EffectStack::new();
        let started = Arc::new(tokio::sync::Notify::new());
        let aborted = Arc::new(tokio::sync::Notify::new());
        for topic in agistack_bot_agent_bridge::TOPICS {
            let started = started.clone();
            let aborted = aborted.clone();
            k.events()
                .handle(
                    "agistack.agent-runtime",
                    topic,
                    Arc::new(move |env| {
                        let started = started.clone();
                        let aborted = aborted.clone();
                        Box::pin(async move {
                            Ok(match env.topic.as_str() {
                                "agent.command.targets" => json!({"targets":["agent:default"]}),
                                "agent.command.open_private" => json!({"opened":true}),
                                "agent.session.events" => json!({"events":[]}),
                                "agent.command.send_message" => {
                                    started.notify_one();
                                    aborted.notified().await;
                                    json!({"reason":"aborted"})
                                }
                                "agent.command.cancel" => {
                                    aborted.notify_one();
                                    json!({"cancelled":true})
                                }
                                _ => unreachable!(),
                            })
                        })
                    }),
                    &effects,
                )
                .unwrap();
        }
        k.mount_plugin(Arc::new(AgentBridge), None, None)
            .await
            .unwrap();
        let target = "agent:default";
        let mut start = request(AGENT, "start", target);
        if explicit {
            start.payload["timeout_ms"] = json!(150);
        } else {
            start.payload.as_object_mut().unwrap().remove("timeout_ms");
        }
        k.events().request(start).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        if !explicit {
            k.events()
                .request(request(AGENT, "cancel", target))
                .await
                .unwrap();
        }
        poll(&k, AGENT, target, "cancelled").await;
        k.dispose().await;
    }
}

#[tokio::test]
async fn independent_bridges_guard_source_principal_and_unload() {
    let k = HostKernel::new("test");
    k.mount_plugin(Arc::new(AgentBridge), None, None)
        .await
        .unwrap();
    k.mount_plugin(Arc::new(AcpBridge), None, None)
        .await
        .unwrap();
    for topic in [ACP, AGENT] {
        let mut forged = request(topic, "list", "");
        forged.source_plugin = "other".into();
        assert!(k.events().request(forged).await.is_err());
        let mut mismatched = request(topic, "list", "");
        mismatched.payload["principal"] = json!(PrincipalContext::local_desktop());
        assert!(k.events().request(mismatched).await.is_err());
    }
    let list = k
        .events()
        .request(request(AGENT, "list", ""))
        .await
        .unwrap();
    assert_eq!(list["targets"], json!([]));
    k.unload_plugin(AGENT_PLUGIN, false).await.unwrap();
    assert!(!k.events().has_handler(AGENT));
    assert!(k.events().has_handler(ACP));
    k.dispose().await;
}

#[test]
fn legacy_clients_cannot_misread_permission_titles_as_questions() {
    for title in [
        "ask_user",
        "  ask_user  \r\nAllow access?",
        "\u{feff}ask_user\nOK?",
    ] {
        let card = approval("id", title, false);
        assert_eq!(card["approval_kind"], "peer");
        assert!(card["text"]
            .as_str()
            .unwrap()
            .starts_with("Permission request\n"));
    }
    let question = approval("id", "ask_user\nWhere?", true);
    assert_eq!(question["approval_kind"], "question");
    assert_eq!(question["text"], "ask_user\nWhere?");
}

#[tokio::test]
async fn internal_command_waits_for_approval_without_replaying() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let k = HostKernel::new("test");
    let calls = Arc::new(AtomicUsize::new(0));
    let effects = EffectStack::new();
    for topic in agistack_bot_agent_bridge::TOPICS {
        let calls = calls.clone();
        k.events().handle("agistack.agent-runtime", topic, Arc::new(move |env| {
            let n = calls.clone();
            Box::pin(async move {
                assert_eq!(env.source_plugin, AGENT_PLUGIN);
                let v = match env.topic.as_str() {
                    "agent.command.open_private" => json!({"opened":true}),
                    "agent.command.targets" => json!({"targets":["agent:default"]}),
                    "agent.session.events" => json!({"events":[],"pending_approvals":[{
                        "kind":"tool_approval","call_id":"c1","tool_name":"edit","reason":"modify file"
                    }]}),
                    "agent.command.send_message" => {
                        assert!(env.payload["session_id"].as_str().unwrap().starts_with("delegated-v1-"));
                        n.fetch_add(1,Ordering::Relaxed);
                        json!({"reason":"awaiting_human"})
                    },
                    "agent.command.resolve_approval" => {
                        assert_eq!(env.payload["decision"],"approve_once");
                        assert_eq!(env.payload["call_id"],"c1");
                        json!({"reason":"completed","final_text":"done"})
                    },
                    _ => unreachable!(),
                };
                Ok(v)
            })
        }),&effects).unwrap();
    }
    k.mount_plugin(Arc::new(AgentBridge), None, None)
        .await
        .unwrap();
    let target = "agent:default";
    let start = request(AGENT, "start", target);
    assert_eq!(
        k.events().request(start.clone()).await.unwrap()["status"],
        "running"
    );
    let waiting = poll(&k, AGENT, target, "waiting_approval").await;
    assert_eq!(waiting["approval_kind"], "peer");
    let mut approve = request(AGENT, "approve", target);
    approve.payload["approved"] = json!(true);
    approve.payload["approval_id"] = json!("stale");
    assert!(k.events().request(approve.clone()).await.is_err());
    approve.payload["approval_id"] = waiting["approval_id"].clone();
    let mut mistaken = approve.clone();
    mistaken.payload["answer"] = json!("A reply is not permission");
    assert!(k.events().request(mistaken).await.is_err());
    let mut other = approve.clone();
    other.payload["task_id"] = json!("another");
    assert_ne!(
        k.events().request(other).await.unwrap()["status"],
        "completed"
    );
    k.events().request(approve.clone()).await.unwrap();
    let done = poll(&k, AGENT, target, "completed").await;
    assert_eq!(done["text"], "done");
    assert_eq!(k.events().request(approve.clone()).await.unwrap(), done);
    approve.payload["approved"] = json!(false);
    assert!(k.events().request(approve).await.is_err());
    assert_eq!(
        k.events().request(start).await.unwrap()["status"],
        "completed"
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    k.dispose().await;
}

#[cfg(unix)]
#[tokio::test]
async fn real_stdio_child_streams_and_waits_for_explicit_permission() {
    let config = json!([{
        "name":"fixture","command":"/usr/bin/python3","args":["-u","-c",include_str!("../../../../../tests/bot_acp_fixture.py")],
        "cwd":"/tmp","tenant_id":"default","user_id":"local-owner"
    }]);
    let k = acp_kernel("desktop", &config);
    let bridge = AcpBridge;
    k.mount_plugin(Arc::new(bridge), None, None).await.unwrap();
    let target = "acp:fixture";
    let mut impostor = request(ACP, "list", "");
    impostor.tenant_id = "other".into();
    assert_eq!(
        k.events().request(impostor).await.unwrap()["targets"],
        json!([])
    );
    assert_eq!(
        k.events().request(request(ACP, "list", "")).await.unwrap()["targets"],
        json!([target])
    );
    // File preparation may be overtaken by cancellation. A late launch with
    // that key must not create a peer, or block the next unrelated request.
    for action in ["cancel", "start", "poll"] {
        let mut early = request(ACP, action, target);
        early.payload["task_id"] = json!("cancel-before-discovery");
        let result = k.events().request(early).await.unwrap();
        assert_eq!(result["status"], "unknown");
    }
    k.events()
        .request(request(ACP, "start", target))
        .await
        .unwrap();
    let pending = poll(&k, ACP, target, "waiting_approval").await;
    assert_eq!(pending["approval_kind"], "peer");
    assert_eq!(pending["text"], "Edit document");
    let mut approve = request(ACP, "approve", target);
    approve.payload["approval_id"] = pending["approval_id"].clone();
    approve.payload["approved"] = json!(true);
    k.events().request(approve).await.unwrap();
    assert_eq!(
        poll(&k, ACP, target, "completed").await["text"],
        "first second"
    );
    k.unload_plugin(ACP_PLUGIN, false).await.unwrap();
    k.mount_plugin(Arc::new(AcpBridge), None, None)
        .await
        .unwrap();
    assert_eq!(
        poll(&k, ACP, target, "completed").await["text"],
        "first second"
    );
    assert_eq!(
        k.events()
            .request(request(ACP, "start", target))
            .await
            .unwrap()["status"],
        "completed"
    );
    let mut conflict = request(ACP, "start", target);
    conflict.payload["message"] = json!("changed");
    assert!(k.events().request(conflict).await.is_err());
    let mut new_job = request(ACP, "start", target);
    new_job.payload["task_id"] = json!("task-two");
    k.events().request(new_job.clone()).await.unwrap();
    new_job.payload["action"] = json!("poll");
    // A plugin cannot forge a Host event and cancel other users' jobs.
    for source in ["other", "host"] {
        let event = EventEnvelope::new(
            "host.plugin.deactivated",
            source,
            &PrincipalContext::system(),
            json!({"plugin_id":"agistack.bot"}),
        );
        k.events().publish(event).await;
        if source == "other" {
            assert_ne!(
                k.events().request(new_job.clone()).await.unwrap()["status"],
                "cancelled"
            );
        }
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        while k.events().request(new_job.clone()).await.unwrap()["status"] != "cancelled" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    k.unload_plugin(ACP_PLUGIN, false).await.unwrap();
    k.dispose().await;
}

#[cfg(unix)]
#[tokio::test]
async fn acp_home_is_opt_in_scoped_and_canonicalized() {
    let script = r#"
import json, os, sys
assert os.environ.get("HOME") == (sys.argv[1] or None)
# Apple's Python launcher supplies SDK variables after exec. Check isolation
# against the parent process variables, independently of launcher defaults.
assert os.environ["PATH"] == "/usr/bin:/bin"
assert not set(os.environ).intersection({"USER","SHELL","CARGO","RUSTUP_HOME","CURSOR_API_KEY","AGISTACK_IPC_SECRET"})
assert all(k == "AGISTACK_MODELS_DEV_OFFLINE" for k in os.environ if k.startswith("AGISTACK_"))
req = json.loads(sys.stdin.readline())
assert req["method"] == "initialize"
print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":{"protocolVersion":0}}),flush=True)
"#;
    let chosen = std::path::Path::new("/tmp/../tmp");
    let endpoint = |name: &str, expected: &str| {
        json!({
            "name":name, "command":"/usr/bin/python3","args":["-u","-c",script,expected],
            "cwd":"/tmp","tenant_id":"default","user_id":"local-owner"
        })
    };
    let mut with_home = endpoint("chosen", chosen.canonicalize().unwrap().to_str().unwrap());
    with_home["home"] = json!(chosen);
    let config = json!([with_home, endpoint("default", "")]);
    let k = acp_kernel("desktop", &config);
    k.mount_plugin(Arc::new(AcpBridge), None, None)
        .await
        .unwrap();
    for target in ["acp:default", "acp:chosen"] {
        let mut start = request(ACP, "start", target);
        start.payload["home"] = json!("/untrusted");
        k.events().request(start).await.unwrap();
        let result = poll(&k, ACP, target, "failed").await;
        assert_eq!(result["text"], "Unsupported ACP protocol version");
    }
    k.dispose().await;
}

#[cfg(unix)]
#[tokio::test]
async fn acp_login_required_is_distinct_from_an_unknown_prompt_outcome() {
    // Authentication can fail before any work is accepted. Never surface raw
    // peer diagnostics or treat a later rejection as permission to replay.
    let script = r#"
import json,sys,time
phase = sys.argv[1]
dns = "Error: w: [unavailable] getaddrinfo ENOTFOUND agentn.global.api5.cursor.sh"
for line in sys.stdin:
    req = json.loads(line)
    msg = {"jsonrpc":"2.0","id":req["id"]}
    method = req["method"]
    if method == "initialize":
        auth = [] if phase == "generic" else [{"id":"cursor_login"}]
        msg["result"] = {"protocolVersion":1,"authMethods":auth}
        if phase == "paused":
            msg["result"]["agentInfo"] = {"name":"agistack-host"}
    elif method == "session/new" and phase != "new":
        msg["result"] = {"sessionId":"s"}
    elif method == "session/prompt" and phase != "prompt":
        msg["result"] = {"stopReason":"end_turn"}
        if phase == "paused":
            msg["result"] = {"stopReason":"awaiting_human","pauseCode":"SUPERVISOR_UNAVAILABLE","turn":1}
        elif phase == "timeout":
            msg["result"]["text"] = "Error: w: [unavailable] connect ETIMEDOUT 192.0.2.1:443"
        elif phase != "empty":
            diagnostics = {
                "closed":"\n\nError: w: WritableIterable is closed\n",
                "plan":"\n\nUpgrade your plan to continue",
                "payment":"\n\nAdd a payment method to continue",
                "ok":"Text discussing Upgrade your plan to continue in a longer answer",
                "dns":"\n\n" + dns,
                "generic":dns,
                "quoted":"Explanation of " + dns,
                "example":dns + "\nThe line above is a diagnostic example.",
            }
            text = diagnostics[phase]
            for chunk in [text[:6], text[6:]]:
                note = {"sessionUpdate":"agent_message_chunk",
                        "content":{"type":"text","text":chunk}}
                print(json.dumps({"jsonrpc":"2.0","method":"session/update",
                                  "params":{"sessionId":"s","update":note}}), flush=True)
            if phase == "dns":
                time.sleep(0.1)
    else:
        msg["error"] = {"code":-32000,"message":"sensitive peer detail"}
    print(json.dumps(msg), flush=True)
"#;
    for (phase, expected) in [
        ("new", "failed"),
        ("prompt", "unknown"),
        ("paused", "waiting_intervention"),
        ("closed", "unknown"),
        ("empty", "unknown"),
        ("plan", "failed"),
        ("payment", "failed"),
        ("ok", "completed"),
        ("dns", "unknown"),
        ("timeout", "unknown"),
        ("generic", "completed"),
        ("quoted", "completed"),
        ("example", "completed"),
    ] {
        let config = json!([{
            "name":"fixture","command":"/usr/bin/python3","args":["-u","-c",script,phase],
            "cwd":"/tmp","tenant_id":"default","user_id":"local-owner"
        }]);
        let k = acp_kernel("desktop", &config);
        let bridge = AcpBridge;
        k.mount_plugin(Arc::new(bridge), None, None).await.unwrap();
        let target = "acp:fixture";
        k.events()
            .request(request(ACP, "start", target))
            .await
            .unwrap();
        if phase == "dns" {
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    let progress = k
                        .events()
                        .request(request(ACP, "poll", target))
                        .await
                        .unwrap();
                    assert!(!progress.to_string().contains("cursor.sh"));
                    if progress["status"] != "running" {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
        let result = poll(&k, ACP, target, expected).await;
        assert!(!result.to_string().contains("sensitive peer detail"));
        if phase == "paused" {
            assert_eq!(result["code"], "SUPERVISOR_UNAVAILABLE");
            assert!(result["approval_id"].is_null());
        }
        if matches!(phase, "dns" | "timeout") {
            assert!(!result.to_string().contains("cursor.sh"));
            assert!(!result.to_string().contains("192.0.2.1"));
            assert_eq!(
                k.events()
                    .request(request(ACP, "start", target))
                    .await
                    .unwrap(),
                result
            );
        }
        if phase == "payment" {
            assert!(result["text"].as_str().unwrap().contains("payment method"));
        }
        if phase == "plan" {
            assert!(result["text"].as_str().unwrap().contains("Cursor plan"));
        }
        if phase == "new" {
            assert!(result["text"]
                .as_str()
                .unwrap()
                .contains("authentication required"));
        }
        k.dispose().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cancellation_needs_the_original_prompt_receipt() {
    for (message, expected) in [
        ("cancel-lost", "unknown"),
        ("cancel-bad-id", "unknown"),
        ("cancel-late", "completed"),
    ] {
        let config = json!([{
            "name":"fixture","command":"/usr/bin/python3","args":["-u","-c",include_str!("../../../../../tests/bot_acp_fixture.py")],
            "cwd":"/tmp","tenant_id":"default","user_id":"local-owner"
        }]);
        let k = acp_kernel("desktop", &config);
        let bridge = AcpBridge;
        k.mount_plugin(Arc::new(bridge), None, None).await.unwrap();
        let target = "acp:fixture";
        let mut start = request(ACP, "start", target);
        start.payload["message"] = json!(message);
        k.events().request(start).await.unwrap();
        poll(&k, ACP, target, "waiting_approval").await;
        let response = k
            .events()
            .request(request(ACP, "cancel", target))
            .await
            .unwrap();
        assert_ne!(response["status"], "cancelled");
        let result = poll(&k, ACP, target, expected).await;
        if expected == "completed" {
            assert_eq!(result["text"], "already done");
        }
        k.dispose().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cloud_skips_local_acp_even_after_reactivation() {
    let config = json!([{
        "name":"qa","command":"/bin/echo","cwd":"/tmp",
        "tenant_id":"default","user_id":"local-owner"
    }]);
    let kernel = acp_kernel("cloud", &config);
    for _ in 0..2 {
        let bridge = AcpBridge;
        kernel
            .mount_plugin(Arc::new(bridge), None, None)
            .await
            .unwrap();
        let list = kernel
            .events()
            .request(request(ACP, "list", ""))
            .await
            .unwrap();
        assert_eq!(list["targets"], json!([]));
        let start = kernel
            .events()
            .request(request(ACP, "start", "acp:qa"))
            .await;
        assert!(start.is_err());
        kernel.unload_plugin(ACP_PLUGIN, false).await.unwrap();
    }
    kernel.dispose().await;
}

#[tokio::test]
#[ignore = "requires local Docker and python:3.12-alpine"]
async fn cloud_docker_acp_verified_stream_cancel_disconnect_and_unload() {
    let script = include_str!("../../../../../tests/bot_acp_fixture.py")
        .replace(
            "    init = read()",
            r#"
    import os
    assert os.getuid()==65532
    assert os.getcwd()=="/workspace"
    assert not pathlib.Path("/var/run/docker.sock").exists()
    assert len(pathlib.Path("/proc/net/route").read_text().splitlines())==1
    assert os.environ.get("HOME")=="/tmp"
    init = read()"#,
        )
        .replace(
            "    if request == \"disconnect\":",
            r#"
    if request=="edit":
        assert pathlib.Path("doc").read_text()=="v1"
        pathlib.Path("doc").write_text("v2")
        pathlib.Path("new").write_text("new file")
    elif request=="read":
        assert pathlib.Path("doc").read_text()=="v1"
        assert not os.access("doc",os.W_OK)
    else:
        assert not os.listdir(".")
    if request == "disconnect":"#,
        )
        .replace("pathlib.Path(\"cancel-observed\").touch()", "pass");
    let config = json!([{
        "name":"fixture","transport":"docker_stdio","image":"python:3.12-alpine",
        "workspace":"changes","allow_network":true,
        "command":"/usr/local/bin/python3","args":["-u","-c",script],
        "tenant_id":"default","user_id":"local-owner"
    }]);
    let target = "acp:fixture";
    for message in ["edit", "read", "cancel", "disconnect", "unload"] {
        let k = acp_kernel("cloud", &config);
        k.mount_plugin(Arc::new(AcpBridge), None, None)
            .await
            .unwrap();
        let list = k.events().request(request(ACP, "list", "")).await.unwrap();
        assert_eq!(list["targets"], json!([target]));
        let desc = &list["endpoints"][0];
        assert_eq!(desc["allow_network"], false, "admin host network disabled");
        assert_eq!(desc["transport"], "docker_stdio");
        assert_eq!(desc["workspace"], "changes");
        let mut start = request(ACP, "start", target);
        start.payload["message"] = json!(message);
        assert!(
            k.events().request(start.clone()).await.is_err(),
            "unbound docker endpoint"
        );
        start.payload["binding"] = desc["binding"].clone();
        let mut widened = start.clone();
        widened.payload["allow_network"] = json!(true);
        assert!(k.events().request(widened).await.is_err());
        if matches!(message, "edit" | "read") {
            start.payload["files"] = json!([{"path":"doc","content":"v1","version":"original"}]);
            assert!(
                k.events().request(start.clone()).await.is_err(),
                "ungranted snapshot"
            );
            start.payload["workspace"] = json!(if message == "edit" { "changes" } else { "read" });
        }
        k.events().request(start).await.unwrap();
        if message == "disconnect" {
            let response = poll(&k, ACP, target, "unknown").await;
            assert!(response.get("changes").is_none());
        } else {
            let pending = poll(&k, ACP, target, "waiting_approval").await;
            assert_eq!(pending["text"], "Edit document");
            match message {
                "edit" | "read" => {
                    let mut decision = request(ACP, "approve", target);
                    decision.payload["approved"] = json!(true);
                    decision.payload["approval_id"] = pending["approval_id"].clone();
                    k.events().request(decision).await.unwrap();
                    let result = poll(&k, ACP, target, "completed").await;
                    assert_eq!(result["text"], "first second");
                    if message == "read" {
                        assert!(result.get("changes").is_none());
                    } else {
                        assert_eq!(
                            result["changes"],
                            json!([
                                {"path":"doc","content":"v2","version":"original"},
                                {"path":"new","content":"new file","version":null}
                            ])
                        );
                    }
                }
                "cancel" => {
                    k.events()
                        .request(request(ACP, "cancel", target))
                        .await
                        .unwrap();
                    assert!(poll(&k, ACP, target, "cancelled")
                        .await
                        .get("changes")
                        .is_none());
                }
                "unload" => (),
                _ => unreachable!(),
            }
        }
        k.unload_plugin(ACP_PLUGIN, false).await.unwrap();
        assert!(!k.events().has_handler(ACP));
        k.dispose().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn waiting_permission_obeys_endpoint_timeout_and_live_revocation() {
    // The endpoint clock includes launching Python and the ACP handshake.
    // Give the real subprocess time to reach its permission prompt on busy CI.
    const ENDPOINT_MS: u64 = 6_000;
    struct Removed;
    impl agistack_runtime::ScopedIdentityPort for Removed {
        fn principal_for(&self, _tenant: &str, _user: &str) -> Option<PrincipalContext> {
            None
        }
    }
    let target = "acp:fixture";
    for scenario in ["identity", "capability", "timeout"] {
        let config = json!([{
            "name":"fixture","command":"/usr/bin/python3","args":["-u","-c",include_str!("../../../../../tests/bot_acp_fixture.py")],
            "tenant_id":"default","user_id":"local-owner","cwd":"/tmp",
            "timeout_ms":if scenario=="timeout" {ENDPOINT_MS} else {10000}
        }]);
        let k = acp_kernel("desktop", &config);
        k.mount_plugin(Arc::new(AcpBridge), None, None)
            .await
            .unwrap();
        let mut start = request(ACP, "start", target);
        if scenario == "timeout" {
            start.payload.as_object_mut().unwrap().remove("timeout_ms");
        }
        let deadline = Instant::now() + Duration::from_millis(ENDPOINT_MS);
        k.events().request(start).await.unwrap();
        let previous = poll(&k, ACP, target, "waiting_approval").await;
        let last = if scenario == "timeout" {
            // An early disconnect also produces "unknown". Verify that this
            // specific prompt remains pending until the endpoint expires.
            tokio::time::timeout_at(deadline + Duration::from_secs(3), async {
                loop {
                    let next = k
                        .events()
                        .request(request(ACP, "poll", target))
                        .await
                        .unwrap();
                    if next["status"] == "unknown" {
                        assert!(Instant::now() >= deadline, "early termination: {next}");
                        break next;
                    }
                    assert_eq!(next["status"], "waiting_approval");
                    assert_eq!(next["approval_id"], previous["approval_id"]);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("pending approval outlived its endpoint timeout")
        } else {
            let mut decision = request(ACP, "approve", target);
            decision.payload["approved"] = json!(true);
            decision.payload["approval_id"] = previous["approval_id"].clone();
            let grants = k.permissions().plugin_grants(ACP_PLUGIN);
            if scenario == "identity" {
                k.attach_identity_port(Arc::new(Removed));
            } else {
                k.permissions().set_plugin_grants(
                    ACP_PLUGIN,
                    grants
                        .iter()
                        .filter(|g| g.as_str() != DUPLEX_CAPABILITY)
                        .cloned(),
                );
            }
            assert!(k.events().request(decision).await.is_err());
            tokio::time::sleep(Duration::from_millis(550)).await;
            k.permissions().set_plugin_grants(ACP_PLUGIN, grants);
            k.attach_identity_port(Arc::new(Identity));
            poll(&k, ACP, target, "unknown").await
        };
        assert!(last.get("changes").is_none());
        assert!(last.get("approval_id").is_none());
        k.dispose().await;
    }
}

#[path = "tests_parallel.rs"]
mod parallel;

#[path = "supervision_tests.rs"]
mod supervision;
