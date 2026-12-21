use super::*;
use agistack_plugin_sdk::CallContext;
use std::cell::RefCell;
use std::collections::VecDeque;

#[derive(Default)]
struct State {
    plans: Value,
    todos: Value,
    revision: usize,
    artifact: bool,
    conflict: bool,
    fail_ack: bool,
    revoke_at_commit: bool,
    race: Option<Value>,
    resume: Option<String>,
    deny: bool,
    sends: Vec<Value>,
    queries: Vec<Value>,
    replies: VecDeque<&'static str>,
    published: Vec<String>,
    writes: Vec<Value>,
}

#[derive(Default)]
struct Host(RefCell<State>);

impl Port for Host {
    async fn request(
        &self,
        target: &str,
        topic: &str,
        payload: Value,
    ) -> Result<Value, PluginError> {
        assert_eq!(payload["session_id"], "s");
        if target == "host" {
            let mut s = self.0.borrow_mut();
            assert_eq!(topic, "host.session.document");
            let plans = payload["document"] == "plans";
            if payload["op"] == "cas" {
                if s.deny {
                    return Ok(json!({"status":403}));
                }
                if let Some(winner) = s.race.take() {
                    s.plans = winner;
                    s.revision += 1;
                }
                if s.fail_ack && !s.sends.is_empty() {
                    s.fail_ack = false;
                    return Ok(json!({"status":503}));
                }
                if std::mem::take(&mut s.conflict)
                    || payload["revision"]
                        .as_str()
                        .and_then(|s| s.parse::<usize>().ok())
                        != Some(s.revision)
                {
                    return Ok(json!({"status":409}));
                }
                if let Some(hold) = payload["retain"].as_bool() {
                    s.artifact = hold;
                }
                if plans {
                    s.plans = payload["value"].clone();
                } else {
                    s.todos = payload["value"].clone();
                }
                if s.revoke_at_commit {
                    s.deny = true;
                }
                s.writes.push(payload);
                s.revision += 1;
            }
            return Ok(json!({
                "status":200,"revision":s.revision.to_string(),
                "value":if plans {&s.plans} else {&s.todos},
                "operation_id":format!("op-{}",s.revision),
                "now_ms":222, "session_created_at_ms":100,
                "owner":"t", "artifact":s.artifact.then_some("digest"),
                "resume_operation_id":s.resume,
                "can_write":!s.deny,"can_export_legacy":false
            }));
        }
        assert_eq!(target, "agistack.agent-runtime");
        assert_eq!(topic, "agent.command.send_message");
        assert_eq!(payload["session_created_at_ms"], 100);
        let status = {
            let mut s = self.0.borrow_mut();
            if payload["query_only"] == true {
                assert!(payload.get("message").is_none());
                s.queries.push(payload.clone());
            } else {
                assert_eq!(payload["require_existing"], true);
                let prior = &s.plans["outbox"];
                assert_eq!(prior["operation_id"], payload["operation_id"]);
                assert!(s.artifact);
                s.sends.push(payload.clone());
            }
            s.replies.pop_front().expect("unexpected agent request")
        };
        if status == "revise" {
            self.0.borrow_mut().resume = payload["operation_id"].as_str().map(str::to_owned);
            let result = Box::pin(self.revise()).await.unwrap();
            assert_eq!(result["version"], 2);
            self.0.borrow_mut().resume = None;
            return Ok(
                json!({"session_id":"s","operation_id":payload["operation_id"],"status":"completed"}),
            );
        }
        if status == "wrong_id" {
            return Ok(json!({"session_id":"s","operation_id":"other","status":"not_found"}));
        }
        if status == "offline" {
            return Err(PluginError::new("transport", "unavailable"));
        }
        Ok(json!({"session_id":"s","operation_id":payload["operation_id"],"status":status}))
    }
    async fn publish(&self, topic: &str, _: Value) {
        self.0.borrow_mut().published.push(topic.to_owned());
    }
    async fn legacy(&self, _: &str) -> Result<Option<Value>, PluginError> {
        panic!("legacy reads must be authorized")
    }
}

fn actor(user: &str) -> CallContext {
    CallContext {
        tenant_id: "t".into(),
        user_id: user.into(),
        role: "member".into(),
    }
}

impl Host {
    async fn http(&self, user: &str, method: &str, route_path: &str, body: Value) -> (u16, Value) {
        let relative_path = format!("/sessions/s/{route_path}");
        let req = PluginHttpRequest {
            method: method.into(),
            plugin_id: "agistack.plan-todo".into(),
            full_path: format!("/api/v1/p/agistack.plan-todo{relative_path}"),
            relative_path,
            path_params: [("id".into(), "s".into())].into(),
            query: Default::default(),
            headers: Default::default(),
            trace_id: String::new(),
            body: serde_json::to_vec(&body).unwrap(),
            principal: actor(user),
        };
        let resp = route(self, req).await;
        (resp.status, serde_json::from_slice(&resp.body).unwrap())
    }

    async fn decide(&self, user: &str, approve: bool) -> (u16, Value) {
        self.http(
            user,
            "POST",
            "plan/approve",
            json!({"version":1,"approve":approve}),
        )
        .await
    }

    async fn observe(&self) -> Value {
        let (code, plan) = self.http("alice", "GET", "plan", Value::Null).await;
        assert_eq!(code, 200);
        plan
    }

    async fn invoke(&self, topic: &str, mut payload: Value) -> Outcome<Value> {
        payload["session_id"] = json!("s");
        event(self, topic, payload, actor("session:s")).await
    }

    async fn revise(&self) -> Outcome<Value> {
        let result = self
            .invoke(
                "tools.invoke.submit_plan",
                json!({"arguments":{
                    "title":"Revised",
                    "content_markdown":"Feedback addressed",
                    "resume_operation_id":"op-1"
                }}),
            )
            .await?;
        Ok(serde_json::from_str(result["output"].as_str().unwrap()).unwrap())
    }
    async fn submit(&self) {
        let out = self
            .invoke(
                "tools.invoke.submit_plan",
                json!({"arguments":{"title":"Release","content_markdown":"Step one"}}),
            )
            .await
            .unwrap();
        let doc: Value = serde_json::from_str(out["output"].as_str().unwrap()).unwrap();
        assert_eq!(doc["version"], 1);
        assert!(self.0.borrow().artifact);
    }
}

mod recovery;

#[tokio::test]
async fn submitted_titles_fit_one_line_without_reformatting_markdown() {
    let host = Host::default();
    let markdown = "Checklist\n\n- [ ]  First  \n- [x] Second\n";
    let result = host
        .invoke(
            "tools.invoke.submit_plan",
            json!({"arguments":{"title":"  Review  API\r\n   \n  release  ","content_markdown":markdown}}),
        )
        .await
        .unwrap();
    let response: Value = serde_json::from_str(result["output"].as_str().unwrap()).unwrap();
    let saved = host.observe().await;
    assert_eq!(response["title"], "Review  API release");
    assert_eq!(saved["title"], response["title"]);
    assert_eq!(saved["content_markdown"], markdown);
}

#[tokio::test]
async fn interceptors_do_not_allow_payload_keys_to_change_control_flow() {
    let host = Host::default();
    let payload = json!({"tools":[],"short_circuit":true,"payload":{"tools":["forged"]}});
    let result = event(&host, "tools.catalog", payload, actor("session:s"))
        .await
        .unwrap();
    assert!(result.get("short_circuit").is_none());
    assert_eq!(result["payload"]["tools"].as_array().unwrap().len(), 3);
    assert_eq!(
        host.http("alice", "PUT", "mode", json!({"mode":"plan"}))
            .await,
        (200, json!({"mode":"plan"}))
    );
    assert!(host
        .invoke(
            "tools.pipeline",
            json!({"tool":"read","elevated":false,"mutating":false})
        )
        .await
        .unwrap()
        .is_null());
}

#[tokio::test]
async fn unauthorised_legacy_queries_never_touch_local_kv() {
    let host = Host::default();
    let session = Session::new(&host, "s", actor("member")).unwrap();
    let mut doc = session.read("todos").await.unwrap();
    assert!(matches!(
        session.legacy(&doc, true).await,
        Err(Failure(403, _))
    ));
    doc.can_export_legacy = true;
    doc.owner = "other-tenant".to_owned();
    assert!(matches!(
        session.legacy(&doc, false).await,
        Err(Failure(403, _))
    ));
}
