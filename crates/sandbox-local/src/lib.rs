//! `memstack-sandbox-local`: OS-confined local command execution with strict
//! environment allowlisting and process-tree cleanup.

pub mod confinement;
pub mod env;
pub mod runner;

pub use confinement::{
    build_bwrap_args, build_macos_seatbelt_profile, detect_best_backend, ConfinementBackend,
    SandboxPolicy,
};
pub use env::{build_scrubbed_env, DEFAULT_ALLOWED_ENV_KEYS};
pub use runner::{LocalSandboxRunner, SandboxError, SandboxExecOutput};
