//! Select the guest using the authoritative session document. Do not share a
//! linear-memory instance across calls: a resume may synchronously invoke the
//! same plugin's prompt and policy interceptors from the agent.
use super::*;
use agistack_runtime::{SessionInvocation, SessionModule};

impl WasmModuleHost {
    pub(crate) fn session_pair(
        current: SessionModule,
        previous: Option<SessionModule>,
    ) -> Result<Self> {
        fn compile(input: SessionModule) -> Result<WasmModuleHost> {
            let mut module = WasmModuleHost::compile(&input.bytes, input.manifest)?;
            module.artifact = Some(input.artifact);
            Ok(module)
        }
        let mut code = compile(current)?;
        code.previous = previous.map(compile).transpose()?.map(Arc::new);
        Ok(code)
    }
}

impl Mount {
    pub(super) async fn session_call<T: Serialize + Sync, R: DeserializeOwned>(
        &self,
        principal: PrincipalContext,
        sid: &str,
        kind: u32,
        input: &T,
    ) -> RuntimeResult<R> {
        let (incarnation, pinned) = self.host.session_binding(&principal, sid).await?;
        // A second window may submit the same decision after the first one
        // releases its durable pin. Honor the still-live, server-validated UI
        // lease for this request only. A new pin always takes precedence.
        let expected = (kind == 2)
            .then(agistack_runtime::current_session_invocation)
            .flatten();
        let selected = pinned
            .as_deref()
            .or_else(|| expected.as_ref().map(|s| s.artifact.as_str()));
        let code = match selected {
            None => &self.code,
            Some(digest) if self.code.artifact.as_deref() == Some(digest) => &self.code,
            Some(digest) => self
                .code
                .previous
                .as_deref()
                .filter(|prev| prev.artifact.as_deref() == Some(digest))
                .ok_or_else(|| RuntimeError::Other("bound session module unavailable".into()))?,
        };
        let selection = SessionInvocation {
            plugin: self.host.plugin_id().into(),
            session_id: sid.into(),
            incarnation,
            artifact: code
                .artifact
                .clone()
                .ok_or_else(|| RuntimeError::Other("session artifact unavailable".into()))?,
        };
        if expected.is_some_and(|target| target != selection) {
            return Err(RuntimeError::Other("session binding changed".into()));
        }
        if self.host.effects().state() != EffectState::Active {
            return Err(RuntimeError::Other("inactive session artifact".into()));
        }
        // Keep memory bounded. Waiting here can deadlock if all outstanding
        // calls are waiting on their own nested policy interceptors.
        let _permit = self
            .session_slots
            .try_acquire()
            .map_err(|_| RuntimeError::Other("session guest busy".into()))?;
        let invoke = async {
            let mut guest = code.start(code.guest_config(&self.host)).await?;
            let value = guest.invoke(&self.host, principal, kind, input).await?;
            guest.dispose().await;
            Result::<R>::Ok(value)
        };
        tokio::time::timeout(code.limits.wall(), selection.run(Box::pin(invoke)))
            .await
            .map_err(|_| RuntimeError::Other("session guest timed out".into()))?
            .map_err(|_| RuntimeError::Other("session guest failed".into()))
    }
    pub(super) async fn session_route(
        &self,
        principal: PrincipalContext,
        request: &abi::PluginHttpRequest,
    ) -> PluginHttpResponse {
        let Some(sid) = request
            .path_params
            .get("id")
            .or_else(|| request.path_params.get("session_id"))
            .or_else(|| request.query.get("session_id"))
        else {
            return PluginHttpResponse::error(400, "session required");
        };
        match self
            .session_call::<_, abi::PluginHttpResponse>(principal, sid, 2, request)
            .await
        {
            Ok(response) => response.into(),
            Err(RuntimeError::PermissionDenied { .. }) => {
                PluginHttpResponse::error(403, "forbidden")
            }
            Err(RuntimeError::PluginNotFound { .. }) => {
                PluginHttpResponse::error(404, "session not found")
            }
            Err(RuntimeError::Other(message)) if message == "session binding changed" => {
                PluginHttpResponse::error(409, "session binding changed")
            }
            Err(_) => PluginHttpResponse::error(503, "session guest unavailable"),
        }
    }
}
