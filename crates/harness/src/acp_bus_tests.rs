use std::sync::Arc;

use agistack_runtime::{
    HostKernel, PluginManifestV2, PluginRuntimeKind, PrincipalContext, RuntimeResult,
    ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::acp_bus::{ensure_agent_runtime_active, run_acp_io_via_kernel};
use crate::event_contracts::{
    TOPIC_AGENT_CMD_APPROVAL, TOPIC_AGENT_CMD_APPROVALS_LIST, TOPIC_AGENT_CMD_AUTHORIZE,
    TOPIC_AGENT_CMD_CANCEL, TOPIC_AGENT_CMD_SEND, TOPIC_AGENT_CMD_SNAPSHOT,
    TOPIC_AGENT_SESSION_EVENTS, TOPIC_PLAN_MODE_GET, TOPIC_PLAN_MODE_SET, TOPIC_WIRE_PROJECTION,
    TOPIC_WIRE_SESSION_EVENT, TOPIC_WIRE_STREAM_FRAME,
};

fn declare_agent_topics(manifest: &mut PluginManifestV2) {
    for grant in &manifest.permissions.required {
        if let Some(topic) = grant.strip_prefix("event:handle:") {
            manifest
                .events
                .handles
                .push(agistack_runtime::EventHandleSpec {
                    topic: topic.into(),
                    description: String::new(),
                    input_schema: None,
                    output_schema: None,
                });
        }
    }
}

struct MockAgentRuntimePlugin(bool);

#[async_trait]
impl ZeroPrivilegePlugin for MockAgentRuntimePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            if self.0 {
                "test.alternate-agent"
            } else {
                "agistack.agent-runtime"
            },
            "Mock Agent Runtime",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        if self.0 {
            m.provides.push("capability:agent-runtime".into());
        }
        m.permissions.required = vec![
            format!("event:handle:{TOPIC_AGENT_CMD_AUTHORIZE}"),
            format!("event:handle:{TOPIC_AGENT_CMD_SEND}"),
            format!("event:handle:{TOPIC_AGENT_CMD_CANCEL}"),
            format!("event:handle:{TOPIC_AGENT_CMD_APPROVAL}"),
            format!("event:handle:{TOPIC_AGENT_CMD_APPROVALS_LIST}"),
            format!("event:handle:{TOPIC_AGENT_SESSION_EVENTS}"),
            format!("event:handle:{TOPIC_PLAN_MODE_SET}"),
            format!("event:handle:{TOPIC_PLAN_MODE_GET}"),
            "event:publish:wire.*".into(),
        ];
        declare_agent_topics(&mut m);
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_handle(
            TOPIC_AGENT_CMD_AUTHORIZE,
            Arc::new(|env| {
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("s");
                    Ok(json!({ "session_id": sid, "tenant_id": "default" }))
                })
            }),
        )?;
        host.events_handle(
            TOPIC_PLAN_MODE_SET,
            Arc::new(|env| {
                Box::pin(async move {
                    let mode = env.payload["mode"].as_str().unwrap_or("execute");
                    Ok(json!({ "mode": mode }))
                })
            }),
        )?;
        host.events_handle(
            TOPIC_PLAN_MODE_GET,
            Arc::new(|_| Box::pin(async move { Ok(json!({ "mode": "plan" })) })),
        )?;
        host.events_handle(
            TOPIC_AGENT_CMD_CANCEL,
            Arc::new(|_| Box::pin(async move { Ok(json!({ "cancelled": true })) })),
        )?;
        host.events_handle(
            TOPIC_AGENT_CMD_APPROVAL,
            Arc::new(|_| {
                Box::pin(async move {
                    Ok(json!({
                        "turn": 1,
                        "reason": "completed",
                        "final_text": "approved-done"
                    }))
                })
            }),
        )?;
        host.events_handle(
            TOPIC_AGENT_CMD_APPROVALS_LIST,
            Arc::new(|env| {
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    Ok(json!({
                        "session_id": sid,
                        "approvals": [{
                            "call_id": "call-hitl-1",
                            "tool_name": "bash",
                            "kind": "approval",
                            "reason": "confirm shell",
                            "options": ["approve_once", "deny"]
                        }]
                    }))
                })
            }),
        )?;
        host.events_handle(
            TOPIC_AGENT_SESSION_EVENTS,
            Arc::new(|env| {
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    Ok(json!({ "session_id": sid, "events": [] }))
                })
            }),
        )?;
        let h_send = host.clone();
        host.events_handle(
            TOPIC_AGENT_CMD_SEND,
            Arc::new(move |env| {
                let host_pub = h_send.clone();
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("").to_string();
                    let p = PrincipalContext::system();
                    let _ = host_pub
                        .events_publish(
                            &p,
                            TOPIC_WIRE_STREAM_FRAME,
                            json!({
                                "type": "stream_frame",
                                "session_id": sid,
                                "frame": { "frame": "text_delta", "turn": 1, "step": 1, "text": "hello-stream" }
                            }),
                        )
                        .await;
                    let _ = host_pub
                        .events_publish(
                            &p,
                            TOPIC_WIRE_PROJECTION,
                            json!({
                                "type": "projection",
                                "session_id": sid,
                                "snapshot": { "pending_hitl_calls": ["call-hitl-1"] }
                            }),
                        )
                        .await;
                    Ok(json!({
                        "session_id": sid,
                        "turn": 1,
                        "steps_executed": 1,
                        "reason": "completed",
                        "final_text": "hello-stream"
                    }))
                })
            }),
        )?;
        Ok(())
    }
}

#[tokio::test]
async fn provider_identity_cannot_be_forged_by_agent_name() {
    let kernel = HostKernel::new("acp");
    kernel
        .mount_plugin(Arc::new(MockAgentRuntimePlugin(false)), None, None)
        .await
        .unwrap();
    assert!(ensure_agent_runtime_active(&kernel).is_err());
}

#[tokio::test]
async fn acp_via_kernel_fails_cleanly_when_agent_runtime_plugin_is_inactive() {
    let kernel = HostKernel::new("acp");
    assert!(ensure_agent_runtime_active(&kernel).is_err());

    let input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n";
    let err = run_acp_io_via_kernel(&kernel, &input[..], Vec::<u8>::new())
        .await
        .expect_err("ACP must reject inactive agent-runtime");
    assert!(err.to_string().contains("capability:agent-runtime"));
}

#[tokio::test]
async fn acp_via_kernel_routes_all_seven_methods_and_wire_updates_over_event_bus() {
    let kernel = HostKernel::new("acp");
    kernel
        .mount_plugin(Arc::new(MockAgentRuntimePlugin(true)), None, None)
        .await
        .unwrap();
    assert!(ensure_agent_runtime_active(&kernel).is_ok());

    let (client_tx, server_rx) = tokio::io::duplex(8192);
    let (server_tx, client_rx) = tokio::io::duplex(8192);

    let kernel_clone = kernel.clone();
    let server = tokio::spawn(async move {
        let reader = tokio::io::BufReader::new(server_rx);
        run_acp_io_via_kernel(&kernel_clone, reader, server_tx).await
    });

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut writer = client_tx;
    let mut reader = tokio::io::BufReader::new(client_rx);

    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
        json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"sessionId":"s-bus","mode":"plan"}}),
        json!({"jsonrpc":"2.0","id":3,"method":"session/set_mode","params":{"sessionId":"s-bus","mode":"execute"}}),
        json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{"sessionId":"s-bus","prompt":"hi"}}),
        json!({"jsonrpc":"2.0","id":5,"method":"session/resolve_approval","params":{"sessionId":"s-bus","callId":"call-hitl-1","decision":"approve_once"}}),
        json!({"jsonrpc":"2.0","id":6,"method":"session/cancel","params":{"sessionId":"s-bus"}}),
        json!({"jsonrpc":"2.0","id":7,"method":"session/load","params":{"sessionId":"s-bus"}}),
    ];
    for req in &requests {
        writer
            .write_all(format!("{}\n", req).as_bytes())
            .await
            .unwrap();
    }
    writer.flush().await.unwrap();
    drop(writer);

    let mut lines = Vec::new();
    let mut buf = String::new();
    while reader.read_line(&mut buf).await.unwrap() > 0 {
        if let Ok(val) = serde_json::from_str::<Value>(buf.trim()) {
            lines.push(val);
        }
        buf.clear();
    }
    server.await.unwrap().unwrap();

    // All 7 request IDs must receive valid JSON-RPC results.
    for expected_id in 1..=7 {
        let msg = lines
            .iter()
            .find(|v| v.get("id") == Some(&json!(expected_id)))
            .unwrap_or_else(|| panic!("missing response for id {expected_id}: {lines:?}"));
        assert!(
            msg.get("result").is_some(),
            "expected result for id {expected_id}: {msg}"
        );
    }
    // Streaming chunk and HITL approval updates must be delivered via wire.* topics.
    assert!(lines.iter().any(|v| {
        v.get("method") == Some(&json!("session/update"))
            && v["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
            && v["params"]["update"]["content"]["text"] == "hello-stream"
    }));
    assert!(lines.iter().any(|v| {
        v.get("method") == Some(&json!("session/update"))
            && v["params"]["update"]["sessionUpdate"] == "approval_required"
            && v["params"]["update"]["callId"] == "call-hitl-1"
    }));
}

#[tokio::test]
async fn acp_via_kernel_emits_projection_resync_when_session_event_seq_gaps() {
    struct GapAgentPlugin;

    #[async_trait]
    impl ZeroPrivilegePlugin for GapAgentPlugin {
        fn manifest(&self) -> PluginManifestV2 {
            let mut m = PluginManifestV2::new(
                "agistack.agent-runtime",
                "Gap Mock Agent Runtime",
                "1.0.0",
                PluginRuntimeKind::NativeModule,
            );
            m.permissions.required = vec![
                format!("event:handle:{TOPIC_AGENT_CMD_SEND}"),
                format!("event:handle:{TOPIC_AGENT_CMD_SNAPSHOT}"),
                "event:publish:wire.*".into(),
            ];
            m.provides.push("capability:agent-runtime".into());
            declare_agent_topics(&mut m);
            m
        }

        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            host.events_handle(
                TOPIC_AGENT_CMD_SNAPSHOT,
                Arc::new(|_| {
                    Box::pin(async {
                        Ok(json!({
                            "wire": "projection",
                            "session_id": "s-gap",
                            "snapshot": {
                                "session_id": "s-gap",
                                "event_count": 6,
                                "current_turn": 1,
                                "pending_hitl_calls": [],
                                "tool_cards": []
                            }
                        }))
                    })
                }),
            )?;
            let host_send = host.clone();
            host.events_handle(
                TOPIC_AGENT_CMD_SEND,
                Arc::new(move |_| {
                    let h = host_send.clone();
                    Box::pin(async move {
                        let p = PrincipalContext::local_desktop();
                        let _ = h
                            .events_publish(
                                &p,
                                TOPIC_WIRE_SESSION_EVENT,
                                json!({
                                    "wire": "session_event",
                                    "session_id": "s-gap",
                                    "event": {
                                        "seq": 1,
                                        "event_type": "turn_start",
                                        "payload": { "type": "turn_start", "data": { "turn": 1 } }
                                    }
                                }),
                            )
                            .await;
                        // Deliberate seq gap (seqs 2, 3, 4 skipped -> jumped to seq 5).
                        let _ = h
                            .events_publish(
                                &p,
                                TOPIC_WIRE_SESSION_EVENT,
                                json!({
                                    "wire": "session_event",
                                    "session_id": "s-gap",
                                    "event": {
                                        "seq": 5,
                                        "event_type": "turn_end",
                                        "payload": { "type": "turn_end", "data": { "turn": 1, "reason": "completed" } }
                                    }
                                }),
                            )
                            .await;
                        Ok(json!({
                            "reason": "completed",
                            "turn": 1,
                            "steps_executed": 1,
                            "final_text": "done"
                        }))
                    })
                }),
            )?;
            Ok(())
        }
    }

    let kernel = HostKernel::new("desktop");
    kernel
        .mount_plugin(Arc::new(GapAgentPlugin), None, None)
        .await
        .unwrap();

    let (client_tx, server_rx) = tokio::io::duplex(4096);
    let (server_tx, client_rx) = tokio::io::duplex(4096);
    let k_clone = kernel.clone();
    let server = tokio::spawn(async move {
        run_acp_io_via_kernel(&k_clone, tokio::io::BufReader::new(server_rx), server_tx).await
    });

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut w = client_tx;
    let mut r = tokio::io::BufReader::new(client_rx);
    w.write_all(
        format!(
            "{}\n",
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session/prompt",
                "params": { "sessionId": "s-gap", "prompt": "go" }
            })
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    w.flush().await.unwrap();
    drop(w);

    let mut lines = Vec::new();
    let mut buf = String::new();
    while r.read_line(&mut buf).await.unwrap() > 0 {
        if let Ok(val) = serde_json::from_str::<Value>(buf.trim()) {
            lines.push(val);
        }
        buf.clear();
    }
    server.await.unwrap().unwrap();

    assert!(
        lines.iter().any(|v| {
            v.get("method") == Some(&json!("session/update"))
                && v["params"]["update"]["sessionUpdate"] == "projection_resync"
                && v["params"]["update"]["skipped"] == 3
                && v["params"]["update"]["eventCount"] == 6
        }),
        "expected projection_resync update with skipped=3, got: {lines:?}"
    );
}

#[tokio::test]
async fn acp_commands_and_frames_stay_bound_to_the_same_authorized_session() {
    let kernel = HostKernel::new("acp");
    let fiber = kernel
        .mount_plugin(Arc::new(MockAgentRuntimePlugin(true)), None, None)
        .await
        .unwrap();
    let principal = PrincipalContext::local_desktop();
    let agent = super::provider::Agent::bind(kernel.events(), &principal, "s").unwrap();
    let mut frame = agistack_runtime::EventEnvelope::new(
        TOPIC_WIRE_STREAM_FRAME,
        "test.alternate-agent",
        &principal,
        json!({"session_id":"s"}),
    );
    assert!(agent.accepts(&frame));
    frame.source_plugin = "agistack.agent-runtime".into();
    assert!(!agent.accepts(&frame));
    frame.source_plugin = "test.alternate-agent".into();
    frame.tenant_id = "foreign".into();
    assert!(!agent.accepts(&frame));
    frame.tenant_id = principal.tenant_id;
    frame.payload["session_id"] = json!("other");
    assert!(!agent.accepts(&frame));
    assert!(agent
        .request(TOPIC_AGENT_CMD_CANCEL, frame.payload.clone())
        .await
        .is_err());
    frame.payload["session_id"] = json!("s");
    assert!(agent
        .request(TOPIC_AGENT_CMD_CANCEL, frame.payload.clone())
        .await
        .is_ok());
    kernel
        .permissions()
        .revoke_plugin_grants("test.alternate-agent");
    assert!(!agent.accepts(&frame));
    assert!(agent
        .request(TOPIC_AGENT_CMD_CANCEL, frame.payload)
        .await
        .is_err());
    assert!(ensure_agent_runtime_active(&kernel).is_err());
    fiber.dispose().await;
}
