//! Runtime `computer-use` skill registered dynamically with `agistack.skills-rules`
//! when desktop Computer Use activates.

use agistack_plugin_sdk::native::{PrincipalContext, ScopedHostApi};
use agistack_skills_rules_contracts::TOPIC_SKILLS_REGISTER_RUNTIME;
use serde_json::json;

pub(crate) const COMPUTER_USE_SKILL_NAME: &str = "computer-use";

const COMPUTER_USE_SKILL_BODY: &str = r#"# Desktop Computer Use Guide

Use the `cua_run_code` object API to inspect and control desktop applications safely with per-application user consent.

## Workflow
1. Start by discovering available windows/applications via `await cua.listApps()`.
2. Prefer structured accessibility inspection (`snapshot` / `find`) before falling back to pixel coordinates.
3. Keep actions minimal, deterministic, and reversible; verify state with a follow-up snapshot or screenshot after mutating UI state.
4. Respect per-app consent denials immediately; never attempt to work around a denied application.
5. Call `cua_reset` if you need to release held modifier keys or clear retained window handles.
"#;

/// Best-effort registration of the `computer-use` runtime skill.
/// Succeeds silently if `agistack.skills-rules` is not active yet.
pub(crate) async fn register_computer_use_skill(host: &ScopedHostApi) {
    let activation = host.execution_activation(host.plugin_id());
    let payload = json!({
        "name": COMPUTER_USE_SKILL_NAME,
        "description": "Operate desktop applications safely via cua_run_code with accessibility-first observation and per-app consent.",
        "when_to_use": "Use before controlling native desktop windows, menus, or GUI applications.",
        "body": COMPUTER_USE_SKILL_BODY,
        "allowed_tools": ["cua_run_code", "cua", "cua_reset", "cua_get_api_reference"],
        "activation_id": activation,
    });
    let _ = host
        .events_request(
            &PrincipalContext::system(),
            TOPIC_SKILLS_REGISTER_RUNTIME,
            payload,
        )
        .await;
}
