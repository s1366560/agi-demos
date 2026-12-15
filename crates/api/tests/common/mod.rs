use agistack_runtime::{
    JsExecOutcome, JsExecRequest, JsToolInvoker, RuntimeError, RuntimeResult, WasmJsExecutorPort,
};
use async_trait::async_trait;

pub struct NoopWasmJsExecutor;

#[async_trait]
impl WasmJsExecutorPort for NoopWasmJsExecutor {
    async fn execute(
        &self,
        _request: &JsExecRequest,
        _invoker: &dyn JsToolInvoker,
    ) -> RuntimeResult<JsExecOutcome> {
        Err(RuntimeError::Other(
            "noop wasm executor in agistack-api integration tests".into(),
        ))
    }

    fn validate_js_syntax(&self, _source: &str) -> RuntimeResult<()> {
        Ok(())
    }
}
