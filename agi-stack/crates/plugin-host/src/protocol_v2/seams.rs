//! Unified Capability Seam contracts and typed dispatch chains for protocol_v2 (ADR-0016).
//!
//! Converges `HotPlugRegistry` and ad-hoc hook stacks onto the single
//! contract-aware `ContextV2` / `RuntimeGenerationV2` spine.

use std::sync::Arc;

use crate::registry::{HotPlugRegistry, ToolRegistry};

use super::{ContextV2, RuntimeV2Error};

pub const SEAM_SESSION: &str = "service:seam.session";
pub const SEAM_SYSTEM_PROMPT: &str = "service:seam.system_prompt";
pub const SEAM_TOOLS: &str = "service:seam.tools";
pub const SEAM_INBOX: &str = "service:seam.inbox";
pub const SEAM_AGENT_LOOP: &str = "service:seam.agent_loop";
pub const SEAM_SPILL: &str = "service:seam.spill";
pub const SEAM_COMPACTION: &str = "service:seam.compaction";
pub const SEAM_PTC: &str = "service:seam.ptc";
pub const SEAM_SUBAGENT: &str = "service:seam.subagent";
pub const SEAM_TEAM_TASK: &str = "service:seam.team_task";

pub const CANONICAL_SEAM_SERVICES: [&str; 10] = [
    SEAM_SESSION,
    SEAM_SYSTEM_PROMPT,
    SEAM_TOOLS,
    SEAM_INBOX,
    SEAM_AGENT_LOOP,
    SEAM_SPILL,
    SEAM_COMPACTION,
    SEAM_PTC,
    SEAM_SUBAGENT,
    SEAM_TEAM_TASK,
];

/// Control flow returned by a cooperative waterfall listener.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaterfallControl<T> {
    Continue(T),
    ShortCircuit(T),
}

pub type WaterfallStep<T> = Arc<dyn Fn(T) -> WaterfallControl<T> + Send + Sync>;

/// Typed around-middleware waterfall chain mirroring Cordis `ctx.waterfall`.
#[derive(Default, Clone)]
pub struct WaterfallChain<T> {
    handlers: Vec<WaterfallStep<T>>,
}

impl<T> WaterfallChain<T> {
    pub fn new() -> Self {
        Self {
            handlers: Vec::new(),
        }
    }

    pub fn push(&mut self, handler: WaterfallStep<T>) {
        self.handlers.push(handler);
    }

    pub fn prepend(&mut self, handler: WaterfallStep<T>) {
        self.handlers.insert(0, handler);
    }

    pub fn run(&self, initial: T) -> T {
        let mut current = initial;
        for handler in &self.handlers {
            match handler(current) {
                WaterfallControl::Continue(next) => current = next,
                WaterfallControl::ShortCircuit(terminal) => return terminal,
            }
        }
        current
    }
}

pub type SerialObserver<T> = Arc<dyn Fn(&T) -> Result<(), RuntimeV2Error> + Send + Sync>;

/// Ordered synchronous/fallible serial chain (listeners cannot short-circuit earlier work).
#[derive(Default, Clone)]
pub struct SerialChain<T> {
    observers: Vec<SerialObserver<T>>,
}

impl<T> SerialChain<T> {
    pub fn new() -> Self {
        Self {
            observers: Vec::new(),
        }
    }

    pub fn push(&mut self, observer: SerialObserver<T>) {
        self.observers.push(observer);
    }

    pub fn run(&self, payload: &T) -> Result<(), RuntimeV2Error> {
        for observer in &self.observers {
            observer(payload)?;
        }
        Ok(())
    }
}

/// Bridge adapting the lock-free `HotPlugRegistry` into `protocol_v2` as a
/// reversible `ContextV2` service provider (ADR-0016).
#[derive(Clone)]
pub struct ProtocolV2ToolSeam {
    registry: HotPlugRegistry,
}

impl ProtocolV2ToolSeam {
    pub fn new(registry: HotPlugRegistry) -> Self {
        Self { registry }
    }

    pub fn snapshot(&self) -> Arc<ToolRegistry> {
        self.registry.snapshot()
    }

    pub fn registry(&self) -> &HotPlugRegistry {
        &self.registry
    }

    /// Register a tool into the underlying registry and attach a reversible
    /// disposer onto `ctx` so plugin unload unwinds it automatically.
    pub fn register_scoped(
        &self,
        ctx: &ContextV2,
        tool: Arc<dyn crate::tool::Tool>,
    ) -> Result<(), RuntimeV2Error> {
        let tool_name = tool.name().to_string();
        self.registry.register_tool(tool);
        let registry = self.registry.clone();
        let name_for_dispose = tool_name.clone();
        ctx.effect(
            format!("tool:{tool_name}"),
            Box::new(move || {
                let registry = registry.clone();
                let name_for_dispose = name_for_dispose.clone();
                Box::pin(async move {
                    registry.unregister(&name_for_dispose);
                    Ok(())
                })
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waterfall_short_circuits_without_running_later_listeners() {
        let mut chain = WaterfallChain::<Vec<&'static str>>::new();
        chain.push(Arc::new(|mut v| {
            v.push("first");
            WaterfallControl::Continue(v)
        }));
        chain.push(Arc::new(|mut v| {
            v.push("policy_stop");
            WaterfallControl::ShortCircuit(v)
        }));
        chain.push(Arc::new(|mut v| {
            v.push("unreachable");
            WaterfallControl::Continue(v)
        }));
        assert_eq!(chain.run(vec![]), vec!["first", "policy_stop"]);
    }

    #[test]
    fn canonical_seams_have_unique_service_ids() {
        let unique: std::collections::BTreeSet<&str> =
            CANONICAL_SEAM_SERVICES.into_iter().collect();
        assert_eq!(unique.len(), CANONICAL_SEAM_SERVICES.len());
    }
}
