//! Freeze metadata, protocol, supervision and compaction together before
//! persisting input. A missing plugin cannot fall through to an echo model.
use super::*;

type Stream = (
    agistack_runtime::HostModelMetadata,
    Arc<dyn SurfaceModelPort>,
);
pub(super) type Resolver = dyn Fn() -> Option<Stream> + Send + Sync;
pub(crate) struct TurnModel {
    pub port: Arc<dyn SurfaceModelPort>,
    pub provider: String,
    pub name: String,
    pub supervisor: Option<Arc<dyn SupervisorPort>>,
    pub intelligent: bool,
    pub limit: Option<u64>,
    pub compaction: CompactionPolicy,
}

impl HarnessRuntime {
    pub fn with_model_stream(
        mut self,
        resolve: impl Fn() -> Option<Stream> + Send + Sync + 'static,
    ) -> Self {
        self.stream_resolver = Some(Arc::new(resolve));
        self
    }
    pub(crate) fn turn_model(&self) -> CoreResult<TurnModel> {
        let Some(resolve) = &self.stream_resolver else {
            let (provider, name) = self.current_provider_model();
            return Ok(TurnModel {
                provider,
                name,
                port: self.active_model(),
                supervisor: self.supervisor.get().as_ref().clone(),
                intelligent: *self.use_llm_compaction.get(),
                limit: self.model_context_window(),
                compaction: self.compaction_policy(),
            });
        };
        let (meta, port) = resolve().ok_or_else(|| {
            CoreError::Tool("MODEL_UNAVAILABLE: no authorized model provider".into())
        })?;
        let limit = meta.context_limit.map(|n| n as u64).filter(|n| *n > 0);
        let supervisor = meta.llm_intelligence.then(|| {
            self.model_supervisor(meta.provider.clone(), meta.model.clone(), port.clone())
        });
        Ok(TurnModel {
            provider: meta.provider,
            name: meta.model,
            port,
            supervisor,
            intelligent: meta.llm_intelligence,
            limit,
            compaction: limit
                .map(|n| self.base_compaction.with_context_limit(n))
                .unwrap_or_else(|| self.base_compaction.clone()),
        })
    }

    pub fn rebind_model(
        &self,
        provider: impl Into<String>,
        model_name: impl Into<String>,
        model: Arc<dyn SurfaceModelPort>,
        enable_llm_intelligence: bool,
    ) {
        self.rebind_model_with_context_limit(
            provider,
            model_name,
            model,
            enable_llm_intelligence,
            None,
        );
    }

    pub fn rebind_model_with_context_limit(
        &self,
        provider: impl Into<String>,
        model_name: impl Into<String>,
        model: Arc<dyn SurfaceModelPort>,
        enable_llm_intelligence: bool,
        context_limit: Option<u64>,
    ) {
        let provider = provider.into();
        let model_name = model_name.into();
        self.model.set(Arc::clone(&model));
        self.provider_model
            .set((provider.clone(), model_name.clone()));
        self.use_llm_compaction.set(enable_llm_intelligence);
        let sanitized_limit = context_limit.filter(|&n| n > 0);
        self.model_context_window.set(sanitized_limit);
        let next_policy = match sanitized_limit {
            Some(limit) => self.base_compaction.with_context_limit(limit),
            None => self.base_compaction.clone(),
        };
        self.compaction_policy.set(next_policy);

        self.supervisor.set(
            enable_llm_intelligence.then(|| self.model_supervisor(provider, model_name, model)),
        );
    }
    fn model_supervisor(
        &self,
        provider: String,
        model_name: String,
        model: Arc<dyn SurfaceModelPort>,
    ) -> Arc<dyn SupervisorPort> {
        let header = EpochHeader {
            provider,
            model: model_name,
            reasoning_effort: None,
            // Start at 512 and expand only after observed truncation.
            max_tokens: Some(4096),
            tool_names: vec!["submit_supervisor_verdict".into()],
        };
        let audit = self.audit.clone();
        let supervisor = LlmSupervisor::new("runtime-supervisor", model, header).with_audit_hook(
            Arc::new(move |rec| {
                audit.record(AuditRecordInput {
                    kind: "supervisor_verdict".into(),
                    session_id: None,
                    agent_id: rec.agent_id.clone(),
                    tool_name: "submit_supervisor_verdict".into(),
                    verdict: format!("{:?}:{:?}", rec.health, rec.next),
                    rationale: rec.rationale.clone(),
                    latency_ms: rec.latency_ms,
                    payload: serde_json::json!({
                        "trigger": rec.trigger_reason,
                        "round": rec.round,
                    }),
                });
            }),
        );
        Arc::new(supervisor)
    }

    pub fn current_provider_model(&self) -> (String, String) {
        self.provider_model.get().as_ref().clone()
    }

    pub fn compaction_policy(&self) -> CompactionPolicy {
        self.compaction_policy.get().as_ref().clone()
    }

    pub fn model_context_window(&self) -> Option<u64> {
        *self.model_context_window.get()
    }
}
