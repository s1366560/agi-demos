use super::*;

#[tokio::test]
async fn missing_approval_preserves_the_delegation_and_never_invents_a_call() {
    for code in [Some("LOOP_PAUSED"), Some("SUPERVISOR_UNAVAILABLE"), None] {
        let k = HostKernel::new("test");
        let effects = EffectStack::new();
        for topic in agistack_bot_agent_bridge::TOPICS {
            k.events()
                .handle(
                    "agistack.agent-runtime",
                    topic,
                    Arc::new(move |env| {
                        Box::pin(async move {
                            Ok(match env.topic.as_str() {
                                "agent.command.open_private" => json!({"opened":true}),
                                "agent.command.targets" => json!({"targets":["agent:default"]}),
                                "agent.session.events" => {
                                    json!({"events":[],"pending_approvals":[]})
                                }
                                "agent.command.send_message" => {
                                    json!({"reason":"awaiting_human","pause_code":code})
                                }
                                _ => panic!("no approval or follow-up message is valid"),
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
        k.events()
            .request(request(AGENT, "start", target))
            .await
            .unwrap();
        let paused = poll(&k, AGENT, target, "waiting_intervention").await;
        assert_eq!(paused["code"], code.unwrap_or("AWAITING_HUMAN"));
        assert!(paused["approval_id"].is_null());
        assert_eq!(paused["handling_location"], "owner_task");
        effects.dispose_sync();
        k.dispose().await;
    }
}
