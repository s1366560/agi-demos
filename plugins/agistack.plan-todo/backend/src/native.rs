use std::sync::Arc;

use agistack_core::ports::session_document::SessionDocumentPort;
use agistack_plugin_sdk::native::{
    PluginFactory, PluginManifestV2, RuntimeError, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;

use crate::{PlanPersistencePort, PlanService, TodoService};

pub const PLUGIN_ID: &str = "agistack.plan-todo";

pub struct PlanTodoPlugin {
    persistence: Option<Arc<dyn PlanPersistencePort>>,
    pub(crate) plans: PlanService,
    pub(crate) todos: TodoService,
}

impl PlanTodoPlugin {
    pub fn new(persistence: Option<Arc<dyn PlanPersistencePort>>) -> Self {
        Self {
            persistence,
            plans: PlanService::new(),
            todos: TodoService::new(),
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        // Preserve the authorization contract of signed 0.2.x guests.
        // The standalone guest no longer has a continuation on this service.
        agistack_plugin_sdk::decode_manifest(include_str!("legacy_service_v02.json"))
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for PlanTodoPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        if let Some(store) = &self.persistence {
            // A partial restore must never expose a volatile substitute for
            // a durable profile or silently disable its ownership checks.
            self.plans
                .attach_persistence(Arc::clone(store))
                .and_then(|()| self.todos.attach_persistence(Arc::clone(store)))
                .map_err(|_| RuntimeError::Other("plan and todo restore failed".into()))?;
        }
        self.register_tools(host)?;
        self.register_interceptors(host)?;
        self.register_routes(host)?;
        crate::events::register_plan_event_handlers(host, &self.plans)
    }
}

#[derive(Clone)]
struct Documents {
    plans: Arc<dyn SessionDocumentPort>,
    todos: Arc<dyn SessionDocumentPort>,
}

pub struct PlanTodoFactory {
    documents: Option<Documents>,
    persistence: Option<Arc<dyn PlanPersistencePort>>,
}

impl PlanTodoFactory {
    pub fn new(persistence: Option<Arc<dyn PlanPersistencePort>>) -> Self {
        Self {
            persistence,
            documents: None,
        }
    }

    pub fn with_documents(
        plans: Arc<dyn SessionDocumentPort>,
        todos: Arc<dyn SessionDocumentPort>,
    ) -> Self {
        Self {
            persistence: None,
            documents: Some(Documents { plans, todos }),
        }
    }
}

impl PluginFactory for PlanTodoFactory {
    fn manifest(&self) -> PluginManifestV2 {
        PlanTodoPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let mut plugin = PlanTodoPlugin::new(self.persistence.clone());
        if let Some(docs) = &self.documents {
            plugin.plans.documents = Some(docs.plans.clone());
            plugin.todos.documents = Some(docs.todos.clone());
        }
        Arc::new(plugin)
    }
}
