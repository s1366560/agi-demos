//! `agistack-runtime`: wasm32-clean Cordis-inspired microkernel for AGI Stack.
//!
//! Provides:
//! - [`Context`], [`Fiber`], [`Plugin`], and scoped capability inheritance.
//! - [`EffectStack`] reversible LIFO disposal for zero-leak hot unmount.
//! - [`Waterfall`] async `next()` middleware pipeline and [`SerialEvent`] bus.
//! - [`Volatile`] lock-free live configuration cells and [`SettingsRegistry`].
//! - 12 canonical typed [`SeamKey`] capability seams.

pub mod context;
pub mod effect;
pub mod seams;
pub mod volatile;
pub mod waterfall;

pub use context::{Context, Fiber, Plugin, RuntimeError, RuntimeResult, SeamKey};
pub use effect::EffectStack;
pub use seams::{
    ApprovalSeam, CompactionSeam, MemoryGraphPort, MemoryGraphSeam, ModelSeam, PtcSeam,
    SandboxSeam, SchedulePort, ScheduleSeam, ScheduledTriggerInfo, SeamDescriptor, SessionSeam,
    SpillSeam, SubagentTeamSeam, SupervisorSeam, SystemPromptPort, SystemPromptSeam, ToolsSeam,
    CANONICAL_SEAMS,
};
pub use volatile::{SettingsNamespaceSpec, SettingsRegistry, Volatile};
pub use waterfall::{
    Next, SerialEvent, SerialListener, Waterfall, WaterfallMiddleware, WaterfallTerminal,
};
