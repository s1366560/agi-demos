use super::*;
use agistack_runtime::{
    PluginFactory, PluginManifestV2, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use std::{collections::BTreeMap, sync::Mutex};

#[derive(Default)]
struct PrivateAgent {
    approvals: Arc<Mutex<BTreeMap<String, Arc<tokio::sync::Notify>>>>,
    sessions: Arc<Mutex<BTreeMap<String, String>>>,
}

#[async_trait::async_trait]
impl ZeroPrivilegePlugin for PrivateAgent {
    fn manifest(&self) -> PluginManifestV2 {
        agistack_agent_runtime::manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        for topic in agistack_bot_agent_bridge::TOPICS {
            let sessions = self.sessions.clone();
            let approvals = self.approvals.clone();
            host.events_handle(topic,Arc::new(move |env|{
                let sessions=sessions.clone();
                let approvals=approvals.clone();
                Box::pin(async move {
                    assert_eq!(env.source_plugin,AGENT_PLUGIN);
                    if topic=="agent.command.targets" {return Ok(json!({"targets":["agent:default"]}));}
                    let id=env.payload["session_id"].as_str().unwrap();
                    assert!(id.starts_with("delegated-v1-"));
                    if topic=="agent.command.open_private" {return Ok(json!({"opened":true}));}
                    assert_eq!(env.payload["private"],true);
                    Ok(match topic {
                        "agent.session.events"=>{
                            let sessions=sessions.lock().unwrap();
                            if let Some(message)=sessions.get(id) {
                                assert_eq!(env.payload["after_seq"],u64::MAX);
                                json!({"events":[],"pending_approvals":[{
                                    "kind":"ask_user","tool_name":"ask_user","call_id":id,"reason":message
                                }]})
                            } else {
                                json!({"events":[],"pending_approvals":[]})
                            }
                        }
                        "agent.command.send_message"=>{
                            let message=env.payload["message"].as_str().unwrap();
                            let gate=Arc::new(tokio::sync::Notify::new());
                            approvals.lock().unwrap().insert(id.to_owned(),gate.clone());
                            assert!(sessions.lock().unwrap().insert(id.to_owned(),message.to_owned()).is_none());
                            // A live ApprovalBroker resumes the original turn. The
                            // resolution is only an acknowledgement, never its answer.
                            gate.notified().await;
                            json!({"reason":"completed","final_text":message})
                        }
                        "agent.command.resolve_approval"=>{
                            assert_eq!(env.payload["call_id"],id);
                            assert_eq!(env.payload["decision"],"answer");
                            assert_eq!(env.payload["text"],sessions.lock().unwrap()[id]);
                            approvals.lock().unwrap().remove(id).unwrap().notify_one();
                            json!({"reason":"completed","turn":0,"final_text":null})
                        }
                        "agent.command.cancel"=>json!({"cancelled":true}),
                        _=>unreachable!(),
                    })
                })
            }))?;
        }
        Ok(())
    }
}

fn command(task: &str, action: &str) -> EventEnvelope {
    let mut env = request(AGENT, action, "agent:default");
    env.payload["task_id"] = json!(task);
    env.payload["message"] = json!(task);
    env
}

async fn pending(kernel: &HostKernel, task: &str) -> Value {
    for _ in 0..100 {
        let status = kernel
            .events()
            .request(command(task, "poll"))
            .await
            .unwrap();
        if status["status"] == "waiting_approval" {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("approval did not arrive");
}

async fn replace(kernel: &HostKernel, factory: &impl PluginFactory) {
    let change = kernel.defer_lifecycle([AGENT_PLUGIN].into_iter()).unwrap();
    change.preserve_executions(AGENT_PLUGIN).unwrap();
    change
        .view()
        .run(async {
            kernel.unload_plugin(AGENT_PLUGIN, false).await.unwrap();
            kernel
                .mount_plugin(factory.build(), None, None)
                .await
                .unwrap();
        })
        .await;
    change.commit().await;
}

#[tokio::test]
async fn old_turn_isolated_through_republication_and_tenant_changes() {
    let kernel = HostKernel::new("test");
    let provider = Arc::new(PrivateAgent::default());
    let factory = agistack_bot_agent_bridge::shared_factory();
    kernel
        .mount_plugin(provider.clone(), None, None)
        .await
        .unwrap();
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();
    kernel
        .events()
        .request(command("one", "start"))
        .await
        .unwrap();
    let first = pending(&kernel, "one").await;
    replace(&kernel, &factory).await;
    assert!(kernel.has_retired_executions(AGENT_PLUGIN));
    kernel
        .events()
        .request(command("two", "start"))
        .await
        .unwrap();
    let second = pending(&kernel, "two").await;
    assert_ne!(first["approval_id"], second["approval_id"]);
    let mut other = command("one", "poll");
    other.tenant_id = "another".into();
    assert_ne!(
        kernel.events().request(other).await.unwrap()["approval_id"],
        first["approval_id"]
    );
    let mut cross = command("one", "approve");
    cross.payload["approval_id"] = second["approval_id"].clone();
    cross.payload["approved"] = json!(true);
    cross.payload["answer"] = json!("one");
    assert!(kernel.events().request(cross).await.is_err());
    for (task, approval) in [("one", &first), ("two", &second)] {
        let mut vote = command(task, "approve");
        vote.payload["approval_id"] = approval["approval_id"].clone();
        vote.payload["approved"] = json!(true);
        vote.payload["answer"] = json!(task);
        kernel.events().request(vote.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let state = kernel
                    .events()
                    .request(command(task, "poll"))
                    .await
                    .unwrap();
                if state["status"] != "running" {
                    assert_eq!(state["text"], task);
                    assert_eq!(kernel.events().request(vote.clone()).await.unwrap(), state);
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        if task == "one" {
            assert_eq!(pending(&kernel, "two").await, second);
            replace(&kernel, &factory).await;
        }
    }
    assert_eq!(provider.sessions.lock().unwrap().len(), 2);
    kernel.dispose().await;
}
