//! HTTP and WebSocket commands share one canonical input and CAS namespace.
//! Legacy requests omit operation_id and retain their original response shape.
use super::super::events;
use super::{error, Command, Operations, Status, Store};
use agistack_contracts::recovery::{FailureDomain, FailureInfo, OperationReceipt};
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
            return host.events_handle_with_journal(
                topic,
                "agistack.agent-runtime:read",
                move |env, journal| {
                    let ops = ops.clone();
                    let check = check.clone();
                    async move {
                        if env.payload["legacy_schedule_id"].is_null() {
                            return check(env).await;
                        }
                        let mut answer = check(env.clone()).await?;
                        if ops.schedule_origin(&env, &answer, journal?).await == Some(true) {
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
        host.events_handle_with_journal(
            topic,
            "agistack.agent-runtime:write",
            move |env, journal| {
                let ops = ops.clone();
                let legacy = legacy.clone();
                async move {
                    if env.payload["operation_id"].is_null() {
                        return legacy(env).await;
                    }
                    if env.source_plugin != "host.ws" {
                        return Err(error("INVALID_OPERATION"));
                    }
                    let store = Store {
                        project: ops.rt.session_project_id().to_owned(),
                        principal: env.to_principal(),
                        journal: journal?,
                    };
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

    pub(crate) fn register_query(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let ops = self.clone();
        host.routes_register_with_journal("GET", "/operations/{id}", move |req, journal| {
            let ops = ops.clone();
            async move {
                let (Some(id), Some(sid)) = (req.param("id"), req.query_param("session_id")) else {
                    return Response::error(400, "operation_id and session_id required");
                };
                let Ok(journal) = journal else {
                    return Response::error(403, "journal access denied");
                };
                let store = Store {
                    project: ops.rt.session_project_id().to_owned(),
                    principal: req.principal.clone(),
                    journal,
                };
                response(ops.query(&store, sid, id).await, Some(id))
            }
        })?;
        // Legacy signed guests retain precisely their original route grants.
        if host
            .manifest()
            .routes
            .iter()
            .any(|route| route.path == "/operations/{id}/resume")
        {
            self.listen_replacements(host)?;
            let ops = self.clone();
            host.routes_register_with_journal(
                "POST",
                "/operations/{id}/resume",
                move |req, journal| {
                    let ops = ops.clone();
                    async move {
                        let id = req.param("id").unwrap_or_default();
                        response(
                            async {
                                if req.body.len() > 4096 {
                                    return Err(error("INVALID_OPERATION"));
                                }
                                let store = Store {
                                    project: ops.rt.session_project_id().to_owned(),
                                    principal: req.principal.clone(),
                                    journal: journal?,
                                };
                                ops.resume(
                                    &store,
                                    id,
                                    req.json_body().map_err(|_| error("INVALID_OPERATION"))?,
                                )
                                .await
                            }
                            .await,
                            Some(id),
                        )
                    }
                },
            )?;
        }
        let ops = self.clone();
        host.routes_register_with_journal("POST", "/operations/{id}/review", move |req, journal| {
            let ops = ops.clone();
            async move {
                let id = req.param("id").unwrap_or_default();
                response(
                    async {
                        let store = Store {
                            project: ops.rt.session_project_id().to_owned(),
                            principal: req.principal.clone(),
                            journal: journal?,
                        };
                        if req.body.len() > 32 * 1024 {
                            return Err(error("INVALID_OPERATION"));
                        }
                        let input = req.json_body().map_err(|_| error("INVALID_OPERATION"))?;
                        ops.review(&store, id, input).await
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
        host.routes_register_with_journal("POST", path, move |req, journal| {
            let ops = ops.clone();
            let legacy = legacy.clone();
            async move {
                let Ok(mut payload) = req.json_value() else {
                    return Response::error(400, "invalid command");
                };
                if payload["operation_id"].is_null() {
                    return legacy(req).await;
                }
                let operation_id = payload["operation_id"].as_str().map(str::to_owned);
                payload["session_id"] = json!(req.param("id"));
                if let Some(call_id) = req.param("call_id") {
                    payload["call_id"] = json!(call_id);
                }
                response(
                    async {
                        let store = Store {
                            project: ops.rt.session_project_id().to_owned(),
                            principal: req.principal,
                            journal: journal?,
                        };
                        ops.submit(store, command(kind, payload)?).await
                    }
                    .await,
                    operation_id.as_deref(),
                )
            }
        })
    }
}
