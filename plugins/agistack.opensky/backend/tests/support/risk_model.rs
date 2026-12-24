#![cfg(feature = "in-host")]
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, StopReason, ToolCallSpec,
};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_llm_router_contracts::BoundModelHandle;
use agistack_opensky_plugin::guard::risk_reviewer::RISK_VERDICT_TOOL_NAME;
use agistack_runtime::{
    HostKernel, PluginManifestV2, PluginRuntimeKind, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

pub type RiskModelStepFn = Arc<dyn Fn(&str) -> CoreResult<ModelStepOutput> + Send + Sync>;

pub struct ScriptedRiskModel {
    pub recorded_prompts: Arc<Mutex<Vec<String>>>,
    step_fn: RiskModelStepFn,
}

impl ScriptedRiskModel {
    pub fn new(step_fn: RiskModelStepFn) -> Self {
        Self {
            recorded_prompts: Arc::new(Mutex::new(Vec::new())),
            step_fn,
        }
    }

    fn run_messages(&self, messages: &[DerivedModelMessage]) -> CoreResult<ModelStepOutput> {
        let user_text = messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n---\n");
        self.recorded_prompts
            .lock()
            .unwrap()
            .push(user_text.clone());
        (self.step_fn)(&user_text)
    }
}

pub fn verdict_output(
    cost: &str,
    needs_hand: bool,
    rationale: &str,
) -> CoreResult<ModelStepOutput> {
    Ok(ModelStepOutput {
        content: Vec::new(),
        tool_calls: vec![ToolCallSpec {
            call_id: format!("risk-call-{}", uuid::Uuid::new_v4()),
            name: RISK_VERDICT_TOOL_NAME.into(),
            raw_arguments: json!({
                "cost": cost,
                "needs_hand": needs_hand,
                "rationale": rationale,
            })
            .to_string(),
        }],
        stream: Vec::new(),
        usage: None,
        stop_reason: Some(StopReason::ToolUse),
        resolved_route: None,
    })
}

pub fn raw_tool_output(
    name: &str,
    raw_arguments: String,
    stop_reason: Option<StopReason>,
) -> CoreResult<ModelStepOutput> {
    Ok(ModelStepOutput {
        content: Vec::new(),
        tool_calls: vec![ToolCallSpec {
            call_id: "risk-call-raw".into(),
            name: name.into(),
            raw_arguments,
        }],
        stream: Vec::new(),
        usage: None,
        stop_reason,
        resolved_route: None,
    })
}

pub fn text_only_output(
    text: &str,
    stop_reason: Option<StopReason>,
) -> CoreResult<ModelStepOutput> {
    Ok(ModelStepOutput {
        content: vec![ContentBlock::Text {
            text: text.to_string(),
        }],
        tool_calls: Vec::new(),
        stream: Vec::new(),
        usage: None,
        stop_reason,
        resolved_route: None,
    })
}

#[async_trait]
impl SurfaceModelPort for ScriptedRiskModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        self.run_messages(messages)
    }

    async fn stream_step(
        &self,
        req: &ModelStepRequest<'_>,
        _on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        _cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        self.run_messages(req.messages)
    }
}

struct MockRiskModelBinderPlugin {
    plugin_id: String,
    provider: String,
    model: String,
    port: Arc<dyn SurfaceModelPort>,
}

#[async_trait]
impl ZeroPrivilegePlugin for MockRiskModelBinderPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            &self.plugin_id,
            "Mock Risk Model Binder",
            "0.1.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec!["llm:bind".into()];
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.model_bind(
            &self.provider,
            &self.model,
            true,
            Some(128_000),
            Arc::new(BoundModelHandle(Arc::clone(&self.port))),
        )?;
        Ok(())
    }
}

pub async fn bind_scripted_risk_model(
    kernel: &HostKernel,
    provider: &str,
    model_name: &str,
    step_fn: RiskModelStepFn,
) -> Arc<ScriptedRiskModel> {
    let model = Arc::new(ScriptedRiskModel::new(step_fn));
    let binder = Arc::new(MockRiskModelBinderPlugin {
        plugin_id: format!(
            "test.risk-model-binder.{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ),
        provider: provider.into(),
        model: model_name.into(),
        port: Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
    });
    let grants = binder.manifest().permissions.required.clone();
    kernel
        .mount_plugin(binder, None, Some(grants))
        .await
        .expect("mount mock risk model binder");
    model
}

pub fn parse_review_payload(prompt: &str) -> Option<Value> {
    let (_, json_part) = prompt.split_once("Evaluate this desktop action:\n")?;
    serde_json::from_str(json_part.trim()).ok()
}

pub fn model_error(msg: &str) -> CoreResult<ModelStepOutput> {
    Err(CoreError::Llm(msg.into()))
}
