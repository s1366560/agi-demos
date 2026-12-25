//! Write commands are correlated to the originating session and operation.
//! Never return event provider error text or unvalidated IDs to a client.
use super::*;

impl WsConnCtx {
    pub(super) async fn dispatch_authorized_write(&self, cmd: ClientWireCommand) {
        let (topic, create) = match &cmd {
            ClientWireCommand::SendMessage { .. } => ("agent.command.send_message", true),
            ClientWireCommand::Steer { .. } => ("agent.command.steer", false),
            ClientWireCommand::Cancel { .. } => ("agent.command.cancel", false),
            ClientWireCommand::ResolveApproval { .. } => ("agent.command.resolve_approval", false),
            ClientWireCommand::Subscribe { .. } => return,
        };
        let sid = cmd.session_id();
        let operation_id = cmd.operation_id();
        let tx = self.out_tx.clone();
        let op = operation_id
            .filter(|id| agistack_contracts::wire::valid_operation_id(id))
            .map(str::to_owned);
        let session = validate_ws_session_id(sid).is_ok().then(|| sid.to_owned());
        let reject = move |domain, code: &str, message: &str| {
            let mut failure = if domain == FailureDomain::Model && code == "MODEL_UNAVAILABLE" {
                FailureInfo::model_unavailable()
            } else {
                FailureInfo::new(domain, code)
            };
            failure.operation_id = op.clone();
            let _ = tx.try_send(OutboundWsMsg::Frame(ServerWireFrame::Error {
                operation_id: op,
                session_id: session,
                failure: Some(failure),
                message: message.into(),
            }));
        };
        if let Err(msg) = validate_ws_session_id(sid) {
            return reject(FailureDomain::Client, "INVALID_SESSION", msg);
        }
        if operation_id.is_some_and(|id| !agistack_contracts::wire::valid_operation_id(id)) {
            return reject(
                FailureDomain::Client,
                "INVALID_OPERATION",
                "Invalid operation_id",
            );
        }
        if !self.principal.is_platform_superadmin()
            && self
                .state
                .kernel
                .permissions()
                .check_principal_permission(&self.principal, AGENT_WRITE_PERM)
                .is_err()
        {
            return reject(
                FailureDomain::Permission,
                "PERMISSION_DENIED",
                "permission denied (agistack.agent-runtime:write)",
            );
        }
        if self.state.require_auth
            && self.principal.auth_method != "none"
            && !self.principal.is_platform_superadmin()
        {
            if let Some(ref guard) = self.state.governance_guard {
                if let Err(denial) = guard.ensure_tenant_active(&self.principal.tenant_id).await {
                    let (domain, code, msg) = match denial {
                        crate::governance::GovernanceDenial::TenantSuspended(m) => {
                            (FailureDomain::Permission, "TENANT_SUSPENDED", m)
                        }
                        crate::governance::GovernanceDenial::QuotaExceeded(m) => {
                            (FailureDomain::Permission, "QUOTA_EXCEEDED", m)
                        }
                        crate::governance::GovernanceDenial::Unavailable(m) => {
                            (FailureDomain::Coordination, "GOVERNANCE_UNAVAILABLE", m)
                        }
                    };
                    return reject(domain, code, &msg);
                }
            }
        }
        let events = self.state.kernel.events().clone();
        let Ok(binding) = events.bind_execution(self.state.kernel.scope(), &self.principal) else {
            return reject(
                FailureDomain::Permission,
                "SESSION_UNAVAILABLE",
                "session binding unavailable",
            );
        };
        if binding
            .run(events.request(EventEnvelope::new(
                "agent.command.authorize",
                "host.ws",
                &self.principal,
                json!({ "session_id": sid, "create_if_missing": create }),
            )))
            .await
            .is_err()
        {
            return reject(
                FailureDomain::Permission,
                "SESSION_UNAVAILABLE",
                "session unavailable or permission denied",
            );
        }
        self.subscribed
            .lock()
            .await
            .entry(sid.to_owned())
            .or_insert(SubState::Live(None));
        let p = self.principal.clone();
        tokio::spawn(async move {
            // Serialize the validated enum. Never forward raw JSON or caller-supplied identity.
            let payload = json!(cmd);
            let result = binding
                .run(events.request(EventEnvelope::new(topic, "host.ws", &p, payload)))
                .await;
            if let Ok(value) = &result {
                if value["status"] == "failed"
                    && value["failure"]["code"] == "MODEL_UNAVAILABLE"
                    && value["failure"]["domain"] == "model"
                    && value["failure"]["effect"] == "none"
                {
                    reject(
                        FailureDomain::Model,
                        "MODEL_UNAVAILABLE",
                        "No model provider available",
                    );
                    return;
                }
                if cmd.operation_id().is_some() && value["status"] == "unknown" {
                    reject(
                        FailureDomain::Coordination,
                        "OPERATION_UNCONFIRMED",
                        "Agent operation could not be confirmed",
                    );
                }
                return;
            }
            if let Err(err) = result {
                use agistack_runtime::RuntimeError;
                let (domain, code, msg) = match &err {
                    RuntimeError::Other(m) if m == "MODEL_UNAVAILABLE" => (
                        FailureDomain::Model,
                        "MODEL_UNAVAILABLE",
                        "No model provider available",
                    ),
                    RuntimeError::Other(m) if m.contains("QUOTA_EXCEEDED") => (
                        FailureDomain::Permission,
                        "QUOTA_EXCEEDED",
                        "Tenant concurrent turn quota exceeded",
                    ),
                    RuntimeError::Other(m) if m.contains("TENANT_SUSPENDED") => (
                        FailureDomain::Permission,
                        "TENANT_SUSPENDED",
                        "Tenant is suspended or unavailable",
                    ),
                    RuntimeError::Other(m) if m.contains("GOVERNANCE_UNAVAILABLE") => (
                        FailureDomain::Coordination,
                        "GOVERNANCE_UNAVAILABLE",
                        "Governance service temporarily unavailable",
                    ),
                    RuntimeError::PermissionDenied { .. } => (
                        FailureDomain::Permission,
                        "PERMISSION_DENIED",
                        "permission denied",
                    ),
                    RuntimeError::Other(m) if m == "PLUGIN_UPDATING" => (
                        FailureDomain::Plugin,
                        "PLUGIN_UPDATING",
                        "Agent update in progress. Please retry shortly.",
                    ),
                    RuntimeError::Other(m) if m == "OPERATION_CONFLICT" => (
                        FailureDomain::Client,
                        "OPERATION_CONFLICT",
                        "operation_id already used with different content",
                    ),
                    RuntimeError::Other(m) if m == "STALE_OPERATION" => (
                        FailureDomain::Client,
                        "STALE_OPERATION",
                        "operation no longer matches the session",
                    ),
                    _ => (
                        FailureDomain::Coordination,
                        "OPERATION_UNCONFIRMED",
                        "Agent operation could not be confirmed",
                    ),
                };
                reject(domain, code, msg);
            }
        });
    }
}
