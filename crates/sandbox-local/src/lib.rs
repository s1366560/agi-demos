//! `agistack-sandbox-local`: OS-confined local command execution with strict
//! environment allowlisting and process-tree cleanup.

pub mod confinement;
pub mod env;
pub mod runner;

pub use agistack_core::{SandboxDenialClass, SandboxMode};
pub use confinement::{
    build_bwrap_args, build_macos_seatbelt_profile, classify_denial, detect_best_backend,
    os_confinement_available, register_default_denied_read_path, ConfinementBackend, SandboxPolicy,
};
pub use env::{build_scrubbed_env, DEFAULT_ALLOWED_ENV_KEYS};
pub use runner::{LocalSandboxRunner, LocalSubprocessAdapter, SandboxError, SandboxExecOutput};
