//! HTTP and WebSocket commands share one canonical input and CAS namespace.
//! Legacy requests omit operation_id and retain their original response shape.
use super::super::{events, policy};
use super::{error, Command, Operations, Status, Store};
use agistack_contracts::recovery::{EffectStatus, FailureDomain, FailureInfo, OperationReceipt};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_CMD_APPROVAL, TOPIC_AGENT_CMD_CANCEL, TOPIC_AGENT_CMD_SEND, TOPIC_AGENT_CMD_STEER,
};
use agistack_plugin_sdk::native::{
    EventRequestHandler, PluginHttpResponse as Response, PluginRouteHandler, RuntimeError,
    RuntimeResult, ScopedHostApi,
};
use serde_json::{json, Value};

fn command(kind: &str, mut payload: Value) -> RuntimeResult<Command> {
    if !payload.is_object() || payload.get("principal").is_some() || payload["private"] == true {
        return Err(error("INVALID_OPERATION"));
    }
    payload["type"] = json!(kind);
    serde_json::from_value(payload).map_err(|_| error("INVALID_OPERATION"))
}

fn response(result: RuntimeResult<OperationReceipt>, operation_id: Option<&str>) -> Response {
    let resp = match result {
        Ok(r) if r.status == Status::Rejected => {
            let mut v = json!(r);
            v["error"] = json!("STALE_OPERATION");
            Response::json(409, &v)
        }
        Ok(r) => Response::ok_json(&r),
        Err(err) => {
            let (status, code, domain) = match &err {
                RuntimeError::PermissionDenied { .. } => {
                    (403, "PERMISSION_DENIED", FailureDomain::Permission)
                }
                RuntimeError::Other(s) if s == "PLUGIN_UPDATING" => {
                    (503, "PLUGIN_UPDATING", FailureDomain::Plugin)
                }
                RuntimeError::Other(s) if s == "OPERATION_CONFLICT" => {
                    (409, "OPERATION_CONFLICT", FailureDomain::Client)
                }
                RuntimeError::Other(s) if s == "INVALID_OPERATION" => {
                    (400, "INVALID_OPERATION", FailureDomain::Client)
                }
                RuntimeError::Other(s) if s == "STALE_OPERATION" => {
                    (409, "STALE_OPERATION", FailureDomain::Client)
                }
                _ => (503, "OPERATION_UNCONFIRMED", FailureDomain::Storage),
            };
            let mut failure = FailureInfo::new(domain, code);
            failure.operation_id = operation_id
                .filter(|id| super::valid_operation_id(id))
                .map(str::to_owned);
            Response::json(status, &json!({"error":code,"failure":failure}))
        }
    };
    resp.with_header("Cache-Control", "no-store")
}

fn write_response(result: RuntimeResult<OperationReceipt>, operation_id: Option<&str>) -> Response {
    if let Ok(receipt) = &result {
        if receipt.status == Status::Failed
            && receipt.failure.as_ref().is_some_and(|f| {
                f.code == "MODEL_UNAVAILABLE"
                    && f.domain == FailureDomain::Model
                    && f.effect == EffectStatus::None
            })
        {
            let mut body = json!(receipt);
            body["error"] = json!("MODEL_UNAVAILABLE");
            return Response::json(503, &body).with_header("Cache-Control", "no-store");
        }
    }
    response(result, operation_id)
}

impl Operations {
    pub(crate) fn register_event(
        &self,
        host: &ScopedHostApi,
        topic: &str,
        next: EventRequestHandler,
    ) -> RuntimeResult<()> {
        if topic == agistack_harness::event_contracts::TOPIC_AGENT_CMD_AUTHORIZE {
            let ops = self.clone();
            let check = events::checked(host, next);
            let provider = host.clone();
            return host.events_handle_with_journal(
                topic,
                "agistack.agent-runtime:read",
                move |env, journal| {
                    let ops = ops.clone();
                    let check = check.clone();
                    let provider = provider.clone();
                    async move {
                        if env.payload["legacy_schedule_id"].is_null() {
                            return check(env).await;
                        }
                        let mut answer = check(env.clone()).await?;
                        if ops
                            .schedule_origin(&provider, &env, &answer, journal?)
                            .await
                            == Some(true)
                        {
                            answer["legacy_schedule_owned"] = json!(true);
                        }
                        Ok(answer)
                    }
                },
            );
        }
        let kind = match topic {
            TOPIC_AGENT_CMD_SEND => "send_message",
            TOPIC_AGENT_CMD_STEER => "steer",
            TOPIC_AGENT_CMD_CANCEL => "cancel",
            TOPIC_AGENT_CMD_APPROVAL => "resolve_approval",
            _ => return events::register(host, topic, next),
        };
        let ops = self.clone();
        let legacy = events::checked(host, next);
        let provider = host.clone();
        let desktop = host.runtime_profile() == "desktop";
        host.events_handle_with_service_journal(
            topic,
            "agistack.agent-runtime:write",
            move |env| {
                super::schedule::trusted(env) || (desktop && super::remote::device_sender(env))
            },
            move |mut env, journal| {
                let ops = ops.clone();
                let legacy = legacy.clone();
                let provider = provider.clone();
                async move {
                    if env.payload["operation_id"].is_null() {
                        policy::command(&provider, &env.to_principal(), kind, &mut env.payload)
                            .await?;
                        return legacy(env).await;
                    }
                    let store = Store {
                        host: provider.clone(),
                        project: ops.rt.session_project_id().to_owned(),
                        principal: env.to_principal(),
                        journal: journal?,
                    };
                    if super::schedule::trusted(&env) {
                        return ops.schedule_message(&env, store).await;
                    }
                    if env.source_plugin != "host.ws" {
                        if kind != "send_message" {
                            return Err(error("INVALID_OPERATION"));
                        }
                        if matches!(
                            env.source_plugin.as_str(),
                            "agistack.workflows" | "agistack.orchestration"
                        ) {
                            return ops.automation_message(&env, store).await;
                        }
                        if env.source_plugin == "agistack.cloud-edge" {
                            return ops.device_command(&env, store).await;
                        }
                        return ops.session_message(&provider, &env, store).await;
                    }
                    let input = command(kind, env.payload)?;
                    let receipt = ops.submit(store, input).await?;
                    if receipt.status == Status::Rejected {
                        return Err(error("STALE_OPERATION"));
                    }
                    serde_json::to_value(receipt).map_err(|_| error("OPERATION_STORAGE"))
                }
            },
        )
    }

    // Read only the authenticated execution's answer. Do not put transcript
    // content in the journal, default receipt, or an intermediate ancestor.
    async fn completed_answer(
        &self,
        store: &Store,
        sid: &str,
        receipt: &OperationReceipt,
    ) -> RuntimeResult<Value> {
        let stale = || error("STALE_OPERATION");
        let record = store
            .lookup(&receipt.operation_id)
            .await?
            .ok_or_else(stale)?;
        if record.receipt.revision != receipt.revision {
            return Err(stale());
        }
        let text = self
            .verified_final_text(store, sid, &record, Default::default())
            .await?;
        let mut value = json!(receipt);
        value["final_text"] = json!(text);
        Ok(value)
    }

    pub(crate) fn register_query(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let ops = self.clone();
        let provider = host.clone();
        host.routes_register_with_journal("GET", "/operations/{id}", move |req, journal| {
            let ops = ops.clone();
            let provider = provider.clone();
            async move {
                let Some(id) = req.param("id") else {
                    return Response::error(400, "operation_id and session_id required");
                };
                let Ok(journal) = journal else {
                    return Response::error(403, "journal access denied");
                };
                let store = Store {
                    host: provider,
                    project: ops.rt.session_project_id().to_owned(),
                    principal: req.principal.clone(),
                    journal,
                };
                match (id, req.query_param("view"), req.query_param("session_id")) {
                    ("pending", Some("tool-reviews"), None) | ("pending-notices", None, None) => {
                        match ops
                            .pending(&store, req.query_param("cursor"), req.query_param("limit"))
                            .await
                        {
                            Ok(page) if id == "pending-notices" => {
                                Response::ok_json(&super::pending::notices(page))
                                    .with_header("Cache-Control", "no-store")
                            }
                            Ok(page) => {
                                Response::ok_json(&page).with_header("Cache-Control", "no-store")
                            }
                            Err(err) => response(Err(err), None),
                        }
                    }
                    (_, Some("pending-notice"), Some(sid)) => {
                        response(ops.pending_record(&store, sid, id).await, Some(id))
                    }
                    (_, None, Some(sid)) => match ops.query(&store, sid, id).await {
                        Ok(receipt)
                            if req.query_param("include_final_text") == Some("true")
                                && receipt.status == Status::Completed
                                && receipt.successor_id.is_none() =>
                        {
                            match ops.completed_answer(&store, sid, &receipt).await {
                                Ok(value) => Response::ok_json(&value)
                                    .with_header("Cache-Control", "no-store"),
                                Err(err) => response(Err(err), Some(id)),
                            }
                        }
                        result => response(result, Some(id)),
                    },
                    _ => response(Err(error("INVALID_OPERATION")), None),
                }
            }
        })?;
        // Reuse the existing authenticated operation write grant. Adding a
        // required route would strand signed installations during cutover.
        self.listen_replacements(host)?;
        let ops = self.clone();
        let provider = host.clone();
        host.routes_register_with_journal("POST", "/operations/{id}/review", move |req, journal| {
            let ops = ops.clone();
            let provider = provider.clone();
            async move {
                let id = req.param("id").unwrap_or_default();
                response(
                    async {
                        let store = Store {
                            host: provider,
                            project: ops.rt.session_project_id().to_owned(),
                            principal: req.principal.clone(),
                            journal: journal?,
                        };
                        if req.body.len() > 32 * 1024 {
                            return Err(error("INVALID_OPERATION"));
                        }
                        match req.query_param("action") {
                            Some("supervision_retry") => {
                                let input =
                                    req.json_body().map_err(|_| error("INVALID_OPERATION"))?;
                                Box::pin(ops.retry_supervision(&store, id, input)).await
                            }
                            Some("supervision") => {
                                let input =
                                    req.json_body().map_err(|_| error("INVALID_OPERATION"))?;
                                ops.supervise(&store, id, input).await
                            }
                            Some("resume") if req.body.len() <= 4096 => {
                                let input =
                                    req.json_body().map_err(|_| error("INVALID_OPERATION"))?;
                                ops.resume(&store, id, input).await
                            }
                            None => {
                                let input =
                                    req.json_body().map_err(|_| error("INVALID_OPERATION"))?;
                                ops.review(&store, id, input).await
                            }
                            Some(_) => Err(error("INVALID_OPERATION")),
                        }
                    }
                    .await,
                    Some(id),
                )
            }
        })
    }

    pub(crate) fn register_write(
        &self,
        host: &ScopedHostApi,
        kind: &'static str,
        path: &str,
        legacy: PluginRouteHandler,
    ) -> RuntimeResult<()> {
        let ops = self.clone();
        let provider = host.clone();
        host.routes_register_with_journal("POST", path, move |mut req, journal| {
            let ops = ops.clone();
            let provider = provider.clone();
            let legacy = legacy.clone();
            async move {
                let Ok(mut payload) = req.json_value() else {
                    return Response::error(400, "invalid command");
                };
                if payload["operation_id"].is_null() {
                    if kind == "cancel" && payload.is_null() {
                        payload = json!({});
                    }
                    if let Err(error) =
                        policy::command(&provider, &req.principal, kind, &mut payload).await
                    {
                        return response(Err(error), None);
                    }
                    req.body = serde_json::to_vec(&payload).expect("JSON value");
                    return legacy(req).await;
                }
                let operation_id = payload["operation_id"].as_str().map(str::to_owned);
                payload["session_id"] = json!(req.param("id"));
                if let Some(call_id) = req.param("call_id") {
                    payload["call_id"] = json!(call_id);
                }
                write_response(
                    async {
                        let store = Store {
                            host: provider,
                            project: ops.rt.session_project_id().to_owned(),
                            principal: req.principal,
                            journal: journal?,
                        };
                        let cmd = command(kind, payload)?;
                        let spawn_durable = matches!(&cmd, Command::SendMessage { .. })
                            || matches!(
                                &cmd,
                                Command::ResolveApproval { decision, .. }
                                    if decision.eq_ignore_ascii_case("answer")
                            );
                        if !spawn_durable {
                            return ops.submit(store, cmd).await;
                        }
                        // An HTTP disconnect is not a stop request. Like host.ws,
                        // keep the original admission through durable settlement.
                        let binding = store.host.bind_execution(&store.principal)?;
                        tokio::spawn(async move { binding.run(ops.submit(store, cmd)).await })
                            .await
                            .map_err(|_| error("OPERATION_UNCONFIRMED"))?
                    }
                    .await,
                    operation_id.as_deref(),
                )
            }
        })
    }
}
