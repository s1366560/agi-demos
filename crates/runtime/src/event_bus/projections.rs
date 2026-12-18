//! A pure fold is registered in the same transactional view as event handlers.
//! The harness owns the log and supplies only selected, authorized events.

use super::*;
use crate::{PluginProjectionSpec, ScopedHostApi};

type Fold = dyn Fn(Value, &Value) -> RuntimeResult<Value> + Send + Sync;

pub struct RegisteredProjection {
    pub key: String,
    pub owner: String,
    pub spec: PluginProjectionSpec,
    pub state_version: u32,
    active: Box<dyn Fn() -> bool + Send + Sync>,
    can_request: Box<dyn Fn(&str) -> bool + Send + Sync>,
    fold: Box<Fold>,
}

impl RegisteredProjection {
    pub fn accepts(&self, request: &EventEnvelope, event_type: &str) -> bool {
        request.request_scope.as_ref() == Some(&ScopePath::Global)
            && self.owner == request.source_plugin
            && self
                .spec
                .event_types
                .iter()
                .any(|t| t == event_type || t == "plugin_custom")
            && (self.active)()
            && (self.can_request)(&request.topic)
    }

    pub fn fold(&self, state: Value, event: &Value) -> Value {
        if !(self.active)() {
            return state;
        }
        // A faulty extension cannot break the builtin projection or another unit.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (self.fold)(state.clone(), event)
        }))
        .ok()
        .and_then(Result::ok)
        .unwrap_or(state)
    }
}

impl HostEventBus {
    pub fn session_projections(&self) -> Vec<Arc<RegisteredProjection>> {
        let projections: Vec<_> = self
            .inner
            .read()
            .map(|g| {
                self.execution_view(&g)
                    .projections
                    .values()
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        projections
            .into_iter()
            .filter(|unit| (unit.active)())
            .collect()
    }
}

impl ScopedHostApi {
    /// Register a pure session fold. The shared harness has no authority to
    /// widen a tenant, workspace or session mount to every session.
    pub fn register_projection(
        &self,
        id: &str,
        fold: impl Fn(Value, &Value) -> RuntimeResult<Value> + Send + Sync + 'static,
    ) -> RuntimeResult<()> {
        let capability = format!("projection:register:{id}");
        self.require_capability(self.mount_tenant(), &capability)?;
        if self.scope() != &ScopePath::Global {
            return Err(RuntimeError::Other(
                "scoped projection requires a matching session layer".into(),
            ));
        }
        let spec = self
            .manifest()
            .projections
            .iter()
            .find(|spec| spec.id == id)
            .cloned()
            .ok_or_else(|| RuntimeError::Other(format!("undeclared projection '{id}'")))?;
        let owner = self.plugin_id().to_string();
        let key = format!("{owner}:{id}");
        // Stable checkpoint version across processes. A changed package,
        // release or projection definition forces full replay.
        let version = serde_json::to_vec(&(self.package_id(), &self.manifest().version, &spec))
            .map_err(|err| RuntimeError::Other(err.to_string()))?;
        let state_version = version.iter().fold(2166136261u32, |hash, b| {
            (hash ^ u32::from(*b)).wrapping_mul(16777619)
        });
        let api = self.clone();
        let active = Box::new(move || {
            api.require_capability(api.mount_tenant(), &capability)
                .is_ok()
        });
        let caller = self.clone();
        let unit = Arc::new(RegisteredProjection {
            can_request: Box::new(move |topic| {
                caller
                    .require_capability(caller.mount_tenant(), &format!("event:request:{topic}"))
                    .is_ok()
            }),
            key: key.clone(),
            owner,
            spec,
            state_version,
            active,
            fold: Box::new(fold),
        });
        let inner = self.kernel.events().inner.clone();
        {
            let mut guard = inner.write().map_err(bus_poisoned)?;
            if guard.projections.contains_key(&key) {
                return Err(RuntimeError::Other(format!("duplicate projection '{key}'")));
            }
            guard.projections.insert(key.clone(), unit.clone());
        }
        self.effects().push_registration(move || {
            inner.edit(|g| {
                if g.projections
                    .get(&key)
                    .is_some_and(|current| Arc::ptr_eq(current, &unit))
                {
                    g.projections.remove(&key);
                }
            });
        });
        Ok(())
    }
}
