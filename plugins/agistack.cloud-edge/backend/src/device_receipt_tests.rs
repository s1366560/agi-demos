use super::*;
use agistack_cloud_edge_contracts::{DeviceTunnelFrame, ExecutionTarget};
use agistack_net_guard::NetGuardPolicy;
use agistack_plugin_sdk::native::{PluginManifestV2, ZeroPrivilegePlugin};
use agistack_runtime::HostKernel;
use async_trait::async_trait;
use tokio::sync::mpsc;

fn test_loopback_policy() -> NetGuardPolicy {
    NetGuardPolicy::unrestricted()
        .with_follow_redirects(false)
        .with_allow_system_proxy(false)
}

#[derive(Default)]
struct Capture(std::sync::OnceLock<ScopedHostApi>);

#[async_trait]
impl ZeroPrivilegePlugin for Capture {
    fn manifest(&self) -> PluginManifestV2 {
        crate::manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.0.get_or_init(|| host.clone());
        Ok(())
    }
}

#[tokio::test]
async fn query_only_returns_saved_result_for_original_binding_and_never_starts_an_agent() {
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(Capture::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap();
    let client = Arc::new(CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap());
    let frame = DeviceTunnelFrame::TaskDispatch {
        task_id: "job".into(),
        idempotency_key: "stable".into(),
        prompt: "write once".into(),
        preset_id: None,
        workspace_hint: None,
        timeout_ms: None,
    };
    let key = device_receipts::key("owner", "job");
    let result = DeviceTunnelFrame::TaskCompleted {
        task_id: "job".into(),
        final_text: "written".into(),
    };
    host.storage_set("default", &key, json!(result))
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::channel(4);
    let query = DeviceTunnelFrame::TaskReceiptQuery {
        task_id: "job".into(),
    };
    client
        .handle_incoming_tunnel_frame(query.clone(), tx.clone(), "other")
        .await;
    assert!(rx.try_recv().is_err());
    client
        .handle_incoming_tunnel_frame(query, tx.clone(), "owner")
        .await;
    assert_eq!(json!(rx.try_recv().unwrap()), json!(result));
    client
        .handle_incoming_tunnel_frame(frame, tx, "owner")
        .await;
    assert_eq!(json!(rx.try_recv().unwrap()), json!(result));
    assert!(client.dispatched_task_sessions.read().unwrap().is_empty());
    kernel.dispose().await;
}

#[tokio::test]
async fn lost_terminal_frame_queries_device_without_repeating_file_write() {
    use std::io::Write;
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(Capture::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap();
    let effects = agistack_runtime::EffectStack::new();
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().join("output.txt");
    let path = output.clone();
    kernel.events().handle("agistack.agent-runtime",TOPIC_AGENT_CMD_SEND,Arc::new(move |env|{
        let file=path.clone();
        Box::pin(async move{
            let mut f=std::fs::OpenOptions::new().create(true).append(true).open(file).unwrap();
            writeln!(f,"effect").unwrap();
            Ok(json!({"session_id":env.payload["session_id"],"reason":"completed","turn":1,"final_text":"written"}))
        })
    }),&effects).unwrap();
    let client = Arc::new(CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap());
    let frame = DeviceTunnelFrame::TaskDispatch {
        task_id: "job".into(),
        idempotency_key: "stable".into(),
        prompt: "write once".into(),
        preset_id: None,
        workspace_hint: None,
        timeout_ms: None,
    };
    let (tx, mut rx) = mpsc::channel(4);
    client
        .handle_incoming_tunnel_frame(frame.clone(), tx, "owner")
        .await;
    assert!(matches!(
        rx.try_recv(),
        Ok(DeviceTunnelFrame::TaskAck { .. })
    ));
    drop(rx);
    tokio::time::timeout(Duration::from_secs(3), async {
        while !client.dispatched_task_sessions.read().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(client);
    let replacement = Arc::new(CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap());
    let (tx, mut rx) = mpsc::channel(4);
    replacement
        .handle_incoming_tunnel_frame(
            DeviceTunnelFrame::TaskReceiptQuery {
                task_id: "job".into(),
            },
            tx.clone(),
            "owner",
        )
        .await;
    replacement
        .handle_incoming_tunnel_frame(frame, tx, "owner")
        .await;
    for _ in 0..2 {
        assert!(
            matches!(rx.try_recv(),Ok(DeviceTunnelFrame::TaskCompleted{final_text,..}) if final_text=="written")
        );
    }
    assert_eq!(std::fs::read_to_string(output).unwrap(), "effect\n");
    kernel.dispose().await;
}

#[tokio::test]
async fn lost_device_post_response_reconciles_by_get_without_posting_again() {
    use agistack_cloud_edge_contracts::DispatchTaskRequest;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(Capture::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap();
    let client = CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap();
    client.set_test_net_policy(Some(test_loopback_policy()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *client.binding.write().unwrap() = Some(CloudBinding {
        cloud_url: format!("http://{}", listener.local_addr().unwrap()),
        token: "test-only".into(),
        scope: "test".into(),
        user_email: None,
        tenant_id: Some("tenant".into()),
        user_id: "alice".into(),
        owner: ("default".into(), "local-owner".into()),
        owner_role: "owner".into(),
        owner_permissions: Default::default(),
        device_token_key_id: None,
        auth_required: false,
    });
    let mut outsider = PrincipalContext::local_desktop();
    outsider.user_id = "other".into();
    assert!(client
        .proxy_turn_to_cloud(
            &outsider,
            "s",
            &ExecutionTarget::Device {
                device_id: "dev".into()
            },
            RemoteTurn::Dispatch {
                message: "write",
                preset_id: None,
                operation_id: Some("op1")
            }
        )
        .await
        .is_err());
    let server = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        let (mut first, _) = listener.accept().await.unwrap();
        let mut n = 0;
        loop {
            let bytes = first.read(&mut buf[n..]).await.unwrap();
            assert_ne!(bytes, 0);
            n += bytes;
            if buf[..n].ends_with(b"}") {
                break;
            }
        }
        let text = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(text.starts_with("POST /api/v1/p/agistack.cloud-edge/tasks "));
        let req: DispatchTaskRequest =
            serde_json::from_str(text.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert!(req
            .idempotency_key
            .as_deref()
            .is_some_and(|k| k.starts_with("edge-")));
        let (key, id) = crate::task_dispatcher::dispatch_identity("tenant", "alice", &req);
        drop(first);
        let (mut second, _) = listener.accept().await.unwrap();
        let mut n = 0;
        loop {
            let bytes = second.read(&mut buf[n..]).await.unwrap();
            assert_ne!(bytes, 0);
            n += bytes;
            if buf[..n].ends_with(b"\r\n\r\n") {
                break;
            }
        }
        let text = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(text.starts_with(&format!("GET /api/v1/p/agistack.cloud-edge/tasks/{id} ")));
        let body=json!({"task_id":id,"idempotency_key":key,"target_device_id":"dev","source_session_id":"s","prompt":"write",
            "tenant_id":"tenant","user_id":"alice","status":"completed","final_text":"done","created_at_ms":1,"updated_at_ms":2}).to_string();
        second.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).as_bytes()).await.unwrap();
    });
    let target = ExecutionTarget::Device {
        device_id: "dev".into(),
    };
    let answer = tokio::time::timeout(
        Duration::from_secs(5),
        client.proxy_turn_to_cloud(
            &PrincipalContext::local_desktop(),
            "s",
            &target,
            RemoteTurn::Dispatch {
                message: "write",
                preset_id: None,
                operation_id: Some("op1"),
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    server.await.unwrap();
    assert_eq!(answer["operation_id"], "op1");
    assert_eq!(answer["reason"], "completed");
    assert_eq!(answer["final_text"], "done");
    kernel.dispose().await;
}

#[tokio::test]
async fn device_cancel_uses_the_original_task_and_waits_for_terminal_confirmation() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(Capture::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let client = CloudEdgeClient::new(probe.0.get().unwrap().clone(), "desktop".into()).unwrap();
    client.set_test_net_policy(Some(test_loopback_policy()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *client.binding.write().unwrap() = Some(CloudBinding {
        cloud_url: format!("http://{}", listener.local_addr().unwrap()),
        token: "test-only".into(),
        scope: "test".into(),
        user_email: None,
        tenant_id: Some("tenant".into()),
        user_id: "alice".into(),
        owner: ("default".into(), "local-owner".into()),
        owner_role: "owner".into(),
        owner_permissions: Default::default(),
        device_token_key_id: None,
        auth_required: false,
    });
    let server = tokio::spawn(async move {
        let id = "ctask-1234567890abcdef1234567890abcdef";
        let task = json!({"task_id":id,"idempotency_key":"key","target_device_id":"dev","source_session_id":"s","prompt":"write",
            "tenant_id":"tenant","user_id":"alice","status":"running","remote_session_id":"remote","created_at_ms":1,"updated_at_ms":2});
        for (path, body) in [
            (
                "GET /api/v1/p/agistack.cloud-edge/tasks ".to_string(),
                json!({"tasks":[task]}),
            ),
            (
                format!("POST /api/v1/p/agistack.cloud-edge/tasks/{id}/cancel "),
                task,
            ),
        ] {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0; 4096];
            let mut n = 0;
            loop {
                let count = stream.read(&mut buf[n..]).await.unwrap();
                assert_ne!(count, 0);
                n += count;
                let suffix: &[u8] = if path.starts_with("POST") {
                    b"{}"
                } else {
                    b"\r\n\r\n"
                };
                if buf[..n].ends_with(suffix) {
                    break;
                }
            }
            assert!(buf[..n].starts_with(path.as_bytes()));
            let body = body.to_string();
            stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).as_bytes()).await.unwrap();
        }
    });
    let target = ExecutionTarget::Device {
        device_id: "dev".into(),
    };
    let reply = tokio::time::timeout(
        Duration::from_secs(5),
        client.proxy_control_to_cloud(
            &PrincipalContext::local_desktop(),
            "s",
            &target,
            "cancel",
            None,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    server.await.unwrap();
    assert_eq!(reply["cancelled"], false);
    assert_eq!(reply["stop_requested"], true);
    kernel.dispose().await;
}

#[tokio::test]
async fn cloud_turn_queries_lost_receipt_without_promoting_acceptance_to_completion() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(Capture::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let mut client =
        CloudEdgeClient::new(probe.0.get().unwrap().clone(), "desktop".into()).unwrap();
    client.set_test_net_policy(Some(test_loopback_policy()));
    // This legacy raw TCP mock speaks sequential HTTP-only (/sessions -> /operations) without WS.
    client.cloud_ws_bridge_enabled = false;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *client.binding.write().unwrap() = Some(CloudBinding {
        cloud_url: format!("http://{}", listener.local_addr().unwrap()),
        token: "test-only".into(),
        scope: "test".into(),
        user_email: None,
        tenant_id: Some("tenant".into()),
        user_id: "alice".into(),
        owner: ("default".into(), "local-owner".into()),
        owner_role: "owner".into(),
        owner_permissions: Default::default(),
        device_token_key_id: None,
        auth_required: false,
    });
    let server = tokio::spawn(async move {
        let mut ids = Vec::new();
        let mut sessions = Vec::new();
        for first_status in ["accepted", "completed", "awaiting_user", "lost"] {
            let mut request = Vec::new();
            let (mut first, _) = listener.accept().await.unwrap();
            while !request.ends_with(b"}") {
                assert!(first.read_buf(&mut request).await.unwrap() > 0);
            }
            let text = std::str::from_utf8(&request).unwrap();
            let sid = text
                .strip_prefix("POST /api/v1/p/agistack.agent-runtime/sessions/")
                .unwrap()
                .split_once("/messages ")
                .unwrap()
                .0
                .to_owned();
            let body: Value = serde_json::from_str(text.split_once("\r\n\r\n").unwrap().1).unwrap();
            let op = body["operation_id"].as_str().unwrap();
            ids.push(op.to_owned());
            sessions.push(sid.clone());
            // A 307 may replay the write at a different endpoint unless
            // redirect handling is explicitly disabled.
            if first_status == "completed" {
                first
                    .write_all(
                        b"HTTP/1.1 307 Temporary Redirect
Location: /second-write
Content-Length: 0
Connection: close

",
                    )
                    .await
                    .unwrap();
            }
            drop(first);
            let child = format!("resume-{}", "a".repeat(64));
            let mut stages = vec![(op, first_status)];
            if first_status == "awaiting_user" {
                stages.extend([(op, "linked"), (child.as_str(), "completed")]);
            } else {
                stages.push((op, "completed"));
            }
            for (i, (op, status)) in stages.into_iter().enumerate() {
                let (mut second, _) = listener.accept().await.unwrap();
                request.clear();
                while !request.ends_with(b"\r\n\r\n") {
                    assert!(second.read_buf(&mut request).await.unwrap() > 0);
                }
                let text = std::str::from_utf8(&request).unwrap();
                let output = if i > 0 && first_status != "accepted" {
                    "&include_final_text=true"
                } else {
                    ""
                };
                assert!(text.starts_with(&format!(
                    "GET /api/v1/p/agistack.agent-runtime/operations/{op}?session_id={sid}{output} "
                )));
                if status == "lost" {
                    continue;
                }
                let reply=match status {
                    "awaiting_user"=>json!({"session_id":sid,"operation_id":op,"status":status,"failure":{"code":"SUPERVISOR_UNAVAILABLE"}}),
                    "linked"=>json!({"session_id":sid,"operation_id":op,"status":"awaiting_user","successor_id":child}),
                    _=>json!({"session_id":sid,"operation_id":op,"status":status,"final_text":"exact answer"})
                }.to_string();
                second.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",reply.len(),reply).as_bytes()).await.unwrap();
            }
        }
        assert!(sessions.iter().all(|sid| sid == &sessions[0]));
        assert_ne!(ids[0], ids[1]);
    });
    for (op, reason) in [
        ("a", "accepted"),
        ("b", "completed"),
        ("c", "supervisor_unavailable"),
        ("d", "unknown"),
    ] {
        client.paired_cloud_sessions.write().unwrap().clear();
        let answer = tokio::time::timeout(
            Duration::from_secs(5),
            client.proxy_turn_to_cloud(
                &PrincipalContext::local_desktop(),
                "local",
                &ExecutionTarget::Cloud,
                RemoteTurn::Dispatch {
                    message: "same",
                    preset_id: None,
                    operation_id: Some(op),
                },
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(answer["reason"], reason);
        assert_eq!(answer["operation_id"], op);
        assert_eq!(answer["session_id"], "local");
        assert!(answer["final_text"].is_null());
        client.paired_cloud_sessions.write().unwrap().clear();
        let query = RemoteTurn::Query {
            operation_id: op,
            task_id: answer["task"]["task_id"].as_str().unwrap(),
            include_final_text: op != "a",
        };
        client.binding.write().unwrap().as_mut().unwrap().scope = "different".into();
        assert!(client
            .proxy_turn_to_cloud(
                &PrincipalContext::local_desktop(),
                "local",
                &ExecutionTarget::Cloud,
                query
            )
            .await
            .is_err());
        client.binding.write().unwrap().as_mut().unwrap().scope = "test".into();
        let confirmed = tokio::time::timeout(
            Duration::from_secs(5),
            client.proxy_turn_to_cloud(
                &PrincipalContext::local_desktop(),
                "local",
                &ExecutionTarget::Cloud,
                query,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(confirmed["reason"], "completed");
        assert_eq!(confirmed["task"], answer["task"]);
        assert_eq!(
            confirmed["final_text"].as_str(),
            (op != "a").then_some("exact answer")
        );
        assert!(client.paired_cloud_sessions.read().unwrap().is_empty());
    }
    server.await.unwrap();
    kernel.dispose().await;
}

#[tokio::test]
async fn agent_resume_on_original_device_is_reconciled_without_a_second_dispatch() {
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(Capture::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap();
    let key = device_receipts::key("owner", "task-1");
    let sid = format!(
        "cloud-task-{}",
        Uuid::new_v5(&Uuid::NAMESPACE_OID, key.as_bytes())
    );
    let paused = DeviceTunnelFrame::TaskPaused {
        task_id: "task-1".into(),
        remote_session_id: sid.clone(),
        code: "LOOP_PAUSED".into(),
    };
    host.storage_set("default", &key, json!(paused))
        .await
        .unwrap();
    let effects = agistack_runtime::EffectStack::new();
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = count.clone();
    kernel.events().handle("agistack.agent-runtime",TOPIC_AGENT_CMD_SEND,Arc::new(move|env|{
        assert_eq!(env.payload["session_id"],sid);
        assert_eq!(env.payload["operation_id"],format!("device-{sid}"));
        assert_eq!(env.payload["query_only"],true);
        assert!(env.payload.get("message").is_none());
        calls.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move{Ok(json!({"session_id":env.payload["session_id"],"operation_id":env.payload["operation_id"],
            "status":"completed","final_text":"finished"}))})
    }),&effects).unwrap();
    let client = CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap();
    client.set_allow_remote_dispatch(false);
    assert!(matches!(
        client.saved_receipt(&key, "task-1").await.unwrap(),
        Some(DeviceTunnelFrame::TaskPaused { .. })
    ));
    client.set_allow_remote_dispatch(true);
    for _ in 0..2 {
        assert!(matches!(
            client.saved_receipt(&key, "task-1").await.unwrap(),
            Some(DeviceTunnelFrame::TaskCompleted { .. })
        ));
    }
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    effects.dispose_sync();
    kernel.dispose().await;
}

#[tokio::test]
async fn cancellation_after_reconnect_checks_the_exact_live_operation_and_confirms_terminal_state()
{
    use std::sync::atomic::{AtomicUsize, Ordering};
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(Capture::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap();
    let effects = agistack_runtime::EffectStack::new();
    let key = device_receipts::key("owner", "task");
    let sid = format!(
        "cloud-task-{}",
        Uuid::new_v5(&Uuid::NAMESPACE_OID, key.as_bytes())
    );
    let ack = DeviceTunnelFrame::TaskAck {
        task_id: "task".into(),
        remote_session_id: sid.clone(),
    };
    host.storage_set("default", &key, json!(ack)).await.unwrap();
    let cancels = Arc::new(AtomicUsize::new(0));
    let count = cancels.clone();
    kernel.events().handle("agistack.agent-runtime",TOPIC_AGENT_CMD_SEND,Arc::new(move|env|{
        assert_eq!(env.payload["query_only"],true);
        assert!(env.payload["message"].is_null());
        let status=if count.load(Ordering::SeqCst)==0 {"running"}else{"cancelled"};
        Box::pin(async move{Ok(json!({"session_id":env.payload["session_id"],"operation_id":env.payload["operation_id"],"status":status}))})
    }),&effects).unwrap();
    let count = cancels.clone();
    kernel
        .events()
        .handle(
            "agistack.agent-runtime",
            TOPIC_AGENT_CMD_CANCEL,
            Arc::new(move |env| {
                assert_eq!(env.payload["session_id"], sid);
                assert_eq!(env.payload["bypass_execution_router"], true);
                count.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { Ok(json!({"cancelled":true})) })
            }),
            &effects,
        )
        .unwrap();
    let client = Arc::new(CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap());
    let (tx, mut rx) = mpsc::channel(4);
    let cancel = DeviceTunnelFrame::TaskCancel {
        task_id: "task".into(),
    };
    client
        .handle_incoming_tunnel_frame(cancel.clone(), tx.clone(), "other")
        .await;
    assert_eq!(cancels.load(Ordering::SeqCst), 0);
    client
        .handle_incoming_tunnel_frame(cancel.clone(), tx.clone(), "owner")
        .await;
    assert_eq!(cancels.load(Ordering::SeqCst), 1);
    client
        .handle_incoming_tunnel_frame(
            DeviceTunnelFrame::TaskReceiptQuery {
                task_id: "task".into(),
            },
            tx.clone(),
            "owner",
        )
        .await;
    assert!(
        matches!(rx.try_recv(),Ok(DeviceTunnelFrame::TaskFailed{error,..}) if error=="AGENT_ABORTED")
    );
    client
        .handle_incoming_tunnel_frame(cancel, tx, "owner")
        .await;
    assert_eq!(cancels.load(Ordering::SeqCst), 1);
    effects.dispose_sync();
    kernel.dispose().await;
}

#[tokio::test]
async fn disabled_dispatch_records_rejection_before_a_lost_reply() {
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(Capture::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap();
    let client = Arc::new(CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap());
    let (tx, rx) = mpsc::channel(2);
    drop(rx);
    client.set_allow_remote_dispatch(false);
    client
        .start_device_task("owner", "blocked".into(), "do not run".into(), None, tx)
        .await;
    client.set_allow_remote_dispatch(true);
    let key = device_receipts::key("owner", "blocked");
    assert!(
        matches!(client.saved_receipt(&key,"blocked").await.unwrap(),Some(DeviceTunnelFrame::TaskFailed{error,..}) if error.contains("disabled"))
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn early_cancel_waits_for_the_running_turn_and_never_synthesizes_a_terminal_frame() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(Capture::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap();
    let effects = agistack_runtime::EffectStack::new();
    let queries = Arc::new(AtomicUsize::new(0));
    let seen = queries.clone();
    let finish = Arc::new(tokio::sync::Notify::new());
    let wait = finish.clone();
    kernel.events().handle("agistack.agent-runtime",TOPIC_AGENT_CMD_SEND,Arc::new(move|env|{
        let seen=seen.clone();
        let wait=wait.clone();
        Box::pin(async move{
            let status=if env.payload["query_only"]==true {
                match seen.fetch_add(1,Ordering::SeqCst) {
                    0 => "not_found",
                    1 => "accepted",
                    _ => "running",
                }
            } else {
                wait.notified().await;
                "cancelled"
            };
            Ok(json!({"session_id":env.payload["session_id"],"operation_id":env.payload["operation_id"],"status":status}))
        })
    }),&effects).unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    kernel
        .events()
        .handle(
            "agistack.agent-runtime",
            TOPIC_AGENT_CMD_CANCEL,
            Arc::new(move |_| {
                assert!(queries.load(Ordering::SeqCst) >= 3);
                calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { Ok(json!({"cancelled":true})) })
            }),
            &effects,
        )
        .unwrap();
    let client = Arc::new(CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap());
    let (tx, mut rx) = mpsc::channel(4);
    client
        .start_device_task(
            "owner",
            "early".into(),
            "single operation".into(),
            None,
            tx.clone(),
        )
        .await;
    assert!(matches!(
        rx.try_recv(),
        Ok(DeviceTunnelFrame::TaskAck { .. })
    ));
    client
        .handle_incoming_tunnel_frame(
            DeviceTunnelFrame::TaskCancel {
                task_id: "early".into(),
            },
            tx,
            "owner",
        )
        .await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    while let Ok(frame) = rx.try_recv() {
        assert!(matches!(frame, DeviceTunnelFrame::TaskAck { .. }));
    }
    finish.notify_one();
    let answer = tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .unwrap();
    assert!(
        matches!(answer,Some(DeviceTunnelFrame::TaskFailed{error,..}) if error=="AGENT_ABORTED")
    );
    effects.dispose_sync();
    kernel.dispose().await;
}

#[path = "connection_tests.rs"]
mod connection;
