//! Regression tests for per-tenant `SpillStorePort` scoping inside `HarnessRuntime::run_ptc_script`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::ptc::{PtcOutcome, PtcRequest, PtcRuntimePort, PtcToolInvoker};
use agistack_core::agent::session::{DerivedModelMessage, EpochHeader, SessionPersistencePort};
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::ports::{CoreResult, ToolHost};
use async_trait::async_trait;

use crate::runtime::HarnessRuntime;
use crate::runtime_types::HarnessConfig;
use agistack_workflows_contracts::WorkflowExecutorPort;

type SpillBlobMap = HashMap<(String, String, String), String>;

struct TenantTrackingSpillStore {
    tenant_id: String,
    scoped_calls: Arc<Mutex<Vec<String>>>,
    blobs: Arc<Mutex<SpillBlobMap>>,
}

impl TenantTrackingSpillStore {
    fn new(tenant_id: &str) -> Self {
        Self {
            tenant_id: tenant_id.to_string(),
            scoped_calls: Arc::new(Mutex::new(Vec::new())),
            blobs: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

#[async_trait]
impl SpillStorePort for TenantTrackingSpillStore {
    async fn save(&self, session_id: &str, spill_id: &str, content: &str) -> CoreResult<()> {
        self.blobs.lock().unwrap().insert(
            (
                self.tenant_id.clone(),
                session_id.to_string(),
                spill_id.to_string(),
            ),
            content.to_string(),
        );
        Ok(())
    }

    async fn load(&self, session_id: &str, spill_id: &str) -> CoreResult<Option<Arc<str>>> {
        Ok(self
            .blobs
            .lock()
            .unwrap()
            .get(&(
                self.tenant_id.clone(),
                session_id.to_string(),
                spill_id.to_string(),
            ))
            .map(|s| Arc::<str>::from(s.as_str())))
    }

    fn scoped_for_tenant(&self, tenant_id: &str) -> CoreResult<Option<Arc<dyn SpillStorePort>>> {
        self.scoped_calls
            .lock()
            .unwrap()
            .push(tenant_id.to_string());
        Ok(Some(Arc::new(Self {
            tenant_id: tenant_id.to_string(),
            scoped_calls: Arc::clone(&self.scoped_calls),
            blobs: Arc::clone(&self.blobs),
        })))
    }
}

struct DummyModel;

#[async_trait]
impl SurfaceModelPort for DummyModel {
    async fn generate_step(
        &self,
        _h: &EpochHeader,
        _m: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        unreachable!("not used by run_ptc_script")
    }
}

struct HugeOutputTool;

#[async_trait]
impl ToolHost for HugeOutputTool {
    fn list_tools(&self) -> Vec<String> {
        vec!["huge_tool".into()]
    }

    async fn call(&self, _tool: &str, _input_json: &str) -> CoreResult<String> {
        Ok("x".repeat(48 * 1024))
    }
}

struct InvokingPtcRuntime;

#[async_trait]
impl PtcRuntimePort for InvokingPtcRuntime {
    fn runtime_name(&self) -> &'static str {
        "test-ptc"
    }

    async fn execute(
        &self,
        _req: &PtcRequest,
        invoker: &dyn PtcToolInvoker,
    ) -> CoreResult<PtcOutcome> {
        let rec = invoker
            .invoke_tool("c-1", "huge_tool", serde_json::json!({}))
            .await?;
        let spill_id = rec
            .output
            .get("spill_id")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Ok(PtcOutcome {
            output: rec.output.clone(),
            output_truncated: false,
            tool_calls_used: 1,
            fuel_used: 10,
            tool_records: vec![rec],
            spill_id,
        })
    }
}

#[tokio::test]
async fn run_ptc_script_scopes_spill_store_to_session_tenant_not_default() {
    let sessions = Arc::new(InMemorySessionPersistence::new());
    let spill = Arc::new(TenantTrackingSpillStore::new("default"));
    let scoped_calls = Arc::clone(&spill.scoped_calls);
    let blobs = Arc::clone(&spill.blobs);

    let rt = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::clone(&sessions) as Arc<dyn SessionPersistencePort>,
        Arc::new(DummyModel),
    )
    .with_spill(spill)
    .with_ptc(Arc::new(InvokingPtcRuntime))
    .with_tool_provider(Arc::new(HugeOutputTool))
    .into_arc();

    rt.create_session_header_for_tenant("sess-ptc-a", "tenant-a", None, None, None)
        .await
        .unwrap();

    let output = rt
        .run_ptc_script("sess-ptc-a", "prog-1", "huge_tool()", &["huge_tool".into()])
        .await
        .expect("ptc script execution");
    assert!(
        output.contains("spill_id"),
        "expected huge_tool output to spill, got {output}"
    );

    let calls = scoped_calls.lock().unwrap().clone();
    assert_eq!(calls, vec!["tenant-a".to_string()]);

    let stored = blobs.lock().unwrap();
    assert!(
        stored
            .keys()
            .any(|(t, s, _)| t == "tenant-a" && s == "sess-ptc-a"),
        "spill must be persisted under tenant-a"
    );
    assert!(
        !stored.keys().any(|(t, _, _)| t == "default"),
        "PTC spill must NEVER leak into 'default' tenant namespace"
    );
}
