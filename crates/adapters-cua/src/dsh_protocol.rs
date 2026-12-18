//! DeepSeek Harness-aligned Computer Use operation protocol, validation, and dynamic schemas.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::LazyLock;

use agistack_cua_contracts::{
    TOOL_CUA, TOOL_CUA_GET_API_REFERENCE, TOOL_CUA_RESET, TOOL_CUA_RUN_CODE,
};

pub const DEFAULT_MAX_CLICK_HOLD_MS: u64 = 5_000;

/// Canonical DSH Computer Use operation methods.
pub const DSH_CUA_METHODS: &[&str] = &[
    "getCapabilities",
    "listApps",
    "findApps",
    "getApp",
    "launchApp",
    "activate",
    "listWindows",
    "show",
    "getState",
    "screenshot",
    "listActions",
    "getActionSchema",
    "performAction",
    "invoke",
    "setValue",
    "selectText",
    "mouseMove",
    "toggleMouse",
    "click",
    "scroll",
    "drag",
    "typeText",
    "paste",
    "pressKey",
    "sendKeyEvent",
    "getHeldInputs",
    "releaseHeldInputs",
];

/// Methods that accept `useSystemInput: boolean` when system input is allowed.
pub const SYSTEM_INPUT_METHODS: &[&str] = &[
    "mouseMove",
    "toggleMouse",
    "click",
    "drag",
    "pressKey",
    "sendKeyEvent",
];

/// Methods that mutate desktop state (require elevated risk / consent).
pub fn method_is_mutating(method: &str) -> bool {
    !matches!(
        method,
        "getCapabilities"
            | "listApps"
            | "findApps"
            | "listWindows"
            | "getState"
            | "screenshot"
            | "listActions"
            | "getActionSchema"
            | "getHeldInputs"
    )
}

/// Methods that require an admitted `appHandle` (or `selector` for `getApp`).
pub fn method_requires_app_consent(method: &str) -> bool {
    !matches!(
        method,
        "getCapabilities"
            | "listApps"
            | "findApps"
            | "getActionSchema"
            | "getHeldInputs"
            | "releaseHeldInputs"
    )
}

/// Canonical DSH CUA raw operation request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DshCuaRequest {
    pub method: String,
    #[serde(default = "default_empty_object")]
    pub params: Value,
}

fn default_empty_object() -> Value {
    json!({})
}

/// Validation policy applied before consent or native dispatch.
#[derive(Debug, Clone, Copy)]
pub struct DshValidationPolicy {
    pub system_input_blocked: bool,
    pub max_click_hold_ms: u64,
}

impl Default for DshValidationPolicy {
    fn default() -> Self {
        Self {
            system_input_blocked: true,
            max_click_hold_ms: DEFAULT_MAX_CLICK_HOLD_MS,
        }
    }
}

/// Structured DSH-compatible CUA error with stable `CODE: message` formatting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DshCuaError {
    pub code: &'static str,
    pub message: String,
    /// Only the provider can attest that a requested write was never issued.
    pub(crate) rejected: bool,
}

impl DshCuaError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            rejected: false,
        }
    }

    pub(crate) fn rejected(mut self) -> Self {
        self.rejected = true;
        self
    }
}

impl std::fmt::Display for DshCuaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for DshCuaError {}

/// Sensitive system applications that are always forbidden from automation.
pub fn is_forbidden_app_target(target: &str) -> bool {
    matches!(
        target.trim().to_ascii_lowercase().as_str(),
        "com.apple.keychainaccess"
            | "com.apple.passwords"
            | "com.apple.systempreferences"
            | "keychain access"
            | "passwords"
            | "system settings"
            | "system preferences"
            | "credential manager"
            | "windows security"
    )
}

/// Validate a DSH CUA operation request before consent or provider dispatch.
pub fn validate_dsh_request(
    req: &DshCuaRequest,
    policy: DshValidationPolicy,
) -> Result<(), DshCuaError> {
    if !DSH_CUA_METHODS.contains(&req.method.as_str()) {
        return Err(DshCuaError::new(
            "INVALID_METHOD",
            format!("unknown computer-use method '{}'", req.method),
        ));
    }
    let Some(params) = req.params.as_object() else {
        return Err(DshCuaError::new(
            "INVALID_PARAMS",
            format!("{} params must be a JSON object", req.method),
        ));
    };

    // Both QuickJS and raw callers must meet the public parameter contract.
    // Input policy and the configurable click hold limit are enforced separately.
    static PARAMS: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
        jsonschema::draft202012::new(&parameter_schema(false, u64::MAX))
            .expect("valid built-in Computer Use parameter schema")
    });
    if !PARAMS.is_valid(&req.params) {
        return Err(DshCuaError::new(
            "INVALID_PARAMS",
            format!("{} params violate the Computer Use schema", req.method),
        ));
    }
    validate_method_parameters(req)?;

    if let Some(use_sys) = params.get("useSystemInput") {
        let Some(flag) = use_sys.as_bool() else {
            return Err(DshCuaError::new(
                "INVALID_PARAMS",
                format!("{} useSystemInput must be a boolean", req.method),
            ));
        };
        if !SYSTEM_INPUT_METHODS.contains(&req.method.as_str()) {
            return Err(DshCuaError::new(
                "INVALID_PARAMS",
                format!("{} does not accept useSystemInput", req.method),
            ));
        }
        if flag && policy.system_input_blocked {
            return Err(DshCuaError::new(
                "SYSTEM_INPUT_BLOCKED",
                "system mouse and keyboard input is disabled by policy",
            ));
        }
    }

    if req.method == "getApp" {
        let selector = params
            .get("selector")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if selector.is_empty() {
            return Err(DshCuaError::new(
                "INVALID_PARAMS",
                "getApp requires a non-empty selector string",
            ));
        }
        if is_forbidden_app_target(selector) {
            return Err(DshCuaError::new(
                "APP_TARGET_FORBIDDEN",
                format!("target '{selector}' is forbidden for computer use"),
            ));
        }
    }

    if let Some(hold) = params.get("holdMs") {
        if req.method != "click" {
            return Err(DshCuaError::new(
                "INVALID_PARAMS",
                "holdMs is only accepted on click",
            ));
        }
        let Some(ms) = hold.as_u64() else {
            return Err(DshCuaError::new(
                "INVALID_PARAMS",
                "click holdMs must be a nonnegative integer",
            ));
        };
        if ms > policy.max_click_hold_ms {
            return Err(DshCuaError::new(
                "INVALID_PARAMS",
                format!(
                    "click holdMs ({ms}) exceeds maximum allowed ({} ms)",
                    policy.max_click_hold_ms
                ),
            ));
        }
    }

    let relative = params
        .get("relative")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    for key in ["x", "y", "fromX", "fromY", "toX", "toY"] {
        if let Some(v) = params.get(key) {
            let Some(n) = v.as_f64().filter(|n| n.is_finite()) else {
                return Err(DshCuaError::new(
                    "INVALID_PARAMS",
                    format!("{} {key} must be a finite number", req.method),
                ));
            };
            if relative {
                if n.fract() != 0.0 || !(0.0..=999.0).contains(&n) {
                    return Err(DshCuaError::new(
                        "INVALID_PARAMS",
                        format!(
                            "{} {key} must be an integer in 0..=999 when relative is true",
                            req.method
                        ),
                    ));
                }
            } else if n.abs() > 1_000_000.0 {
                return Err(DshCuaError::new(
                    "INVALID_PARAMS",
                    format!("{} {key} is out of bounds", req.method),
                ));
            }
        }
    }

    if req.method == "scroll" {
        let dx = params
            .get("deltaLinesX")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let dy = params
            .get("deltaLinesY")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if dx == 0.0 && dy == 0.0 {
            return Err(DshCuaError::new(
                "INVALID_PARAMS",
                "scroll requires at least one nonzero deltaLinesX or deltaLinesY",
            ));
        }
    }

    if req.method == "click" {
        let button = params
            .get("mouseButton")
            .and_then(Value::as_str)
            .unwrap_or("left");
        let count = params
            .get("clickCount")
            .and_then(Value::as_u64)
            .unwrap_or(1);
        if button != "left" && count != 1 {
            return Err(DshCuaError::new(
                "INVALID_PARAMS",
                "only left double-click is supported",
            ));
        }
    }

    Ok(())
}

fn validate_method_parameters(req: &DshCuaRequest) -> Result<(), DshCuaError> {
    let has = |key: &str| req.params.get(key).is_some();
    let invalid =
        |reason: &str| DshCuaError::new("INVALID_PARAMS", format!("{} {reason}", req.method));
    for key in [
        "appHandle",
        "windowId",
        "snapshotId",
        "elementId",
        "action",
        "key",
    ] {
        if req
            .params
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().is_empty())
        {
            return Err(invalid(&format!("{key} must not be blank")));
        }
    }
    let required: &[&str] = match req.method.as_str() {
        "invoke" | "listActions" => &["elementId"],
        "getActionSchema" => &["action"],
        "performAction" => &["elementId", "action"],
        "setValue" => &["elementId", "value"],
        "selectText" => &["elementId", "text"],
        "typeText" | "paste" => &["text"],
        "pressKey" => &["key"],
        "sendKeyEvent" => &["key", "direction"],
        "toggleMouse" => &["direction"],
        "drag" => &["fromX", "fromY", "toX", "toY"],
        "click" | "mouseMove" if !has("elementId") => &["x", "y"],
        "click" | "mouseMove" if has("x") || has("y") => {
            return Err(invalid("requires either coordinates or an element ID"))
        }
        "scroll" if has("x") != has("y") => {
            return Err(invalid("requires paired x and y coordinates"))
        }
        _ => &[],
    };
    for field in required {
        if !has(field) {
            return Err(invalid(&format!("requires {field}")));
        }
    }
    Ok(())
}

fn parameter_schema(system_input_blocked: bool, max_click_hold_ms: u64) -> Value {
    let mut param_props = json!({
        "selector": { "type": "string", "description": "Only for getApp. Use the exact authorized application ID (macOS bundle ID)." },
        "query": { "type": ["string", "null"] },
        "appHandle": { "type": "string", "description": "Opaque appHandle returned by getApp in this session. Never pass a bundle ID here." },
        "windowId": { "type": "string", "description": "Exact windowId from listWindows for this appHandle. Required for screenshot, coordinate clicks and ALL element operations from a window getState." },
        "snapshotId": { "type": "string", "description": "Copy snapshotId from the latest getState for this appHandle and windowId when using elementId." },
        "elementId": { "type": "string", "description": "Copy the ID inside brackets from the latest getState tree, with its appHandle, windowId and snapshotId." },
        "x": { "type": "number" },
        "y": { "type": "number" },
        "fromX": { "type": "number" },
        "fromY": { "type": "number" },
        "toX": { "type": "number" },
        "toY": { "type": "number" },
        "relative": { "type": "boolean" },
        "mouseButton": { "type": "string", "enum": ["left", "right", "middle"] },
        "clickCount": { "type": "integer", "minimum": 1, "maximum": 3 },
        "holdMs": { "type": "integer", "minimum": 0, "maximum": max_click_hold_ms },
        "deltaLinesX": { "type": "number" },
        "deltaLinesY": { "type": "number" },
        "text": { "type": "string" },
        "value": { "type": "string" },
        "format": { "type": "string", "enum": ["text", "md", "html"] },
        "key": { "type": "string" },
        "modifiers": { "type": "array", "items": { "type": "string" } },
        "direction": { "type": "string", "enum": ["down", "up"] },
        "action": { "type": "string", "description": "On macOS performAction supports AXSelect only, for Finder list items with canSelect=true." },
        "argument": {},
        "maxElements": { "type": "integer", "minimum": 1 },
        "maxDepth": { "type": "integer", "minimum": 1 },
        "includeMenus": { "type": "boolean" },
        "details": { "type": "boolean" },
        "showDiff": { "type": "boolean" },
        "prefix": { "type": "string" },
        "suffix": { "type": "string" },
        "selectionType": { "type": "string", "enum": ["select", "before", "after"] }
    });
    if !system_input_blocked {
        param_props["useSystemInput"] = json!({
            "type": "boolean",
            "description": "Request system mouse/keyboard input (Level 1) when background/app input is insufficient."
        });
    }
    json!({"type":"object", "properties":param_props, "additionalProperties": true})
}

/// Build the JSON Schema for the unified `cua` raw operation tool.
pub fn cua_raw_tool_schema(system_input_blocked: bool) -> Value {
    raw_tool_schema(DshValidationPolicy {
        system_input_blocked,
        ..Default::default()
    })
}

fn raw_tool_schema(policy: DshValidationPolicy) -> Value {
    json!({
        "type": "object",
        "properties": {
            "method": {
                "type": "string",
                "enum": DSH_CUA_METHODS,
                "description": "Computer Use operation method name."
            },
            "params": parameter_schema(policy.system_input_blocked, policy.max_click_hold_ms)
        },
        "required": ["method"],
        "additionalProperties": false
    })
}

/// Build the 4 canonical DSH tool catalog entries for `agistack.cua`.
pub fn dsh_catalog_entries(plugin_id: &str, system_input_blocked: bool) -> Vec<Value> {
    catalog_entries(
        plugin_id,
        DshValidationPolicy {
            system_input_blocked,
            ..Default::default()
        },
    )
}

pub(crate) fn catalog_entries(plugin_id: &str, policy: DshValidationPolicy) -> Vec<Value> {
    vec![
        json!({
            "plugin_id": plugin_id,
            "name": TOOL_CUA_RUN_CODE,
            "description": "Preferred desktop tool for vision and multi-step actions. Bundled macOS helper: background controls only, no activate or pressKey. Each call is fresh QuickJS without setTimeout or sleep. Example: const app = await cua.getApp(bundleId); const win = (await app.getWindows()).find(w => w.title === title); Use inspect(await win.getScreenshot()) for vision. On macOS await win.getElements() returns [{elementId, role, title?, description?, value?, canSetValue, canPress}]. Look up fresh IDs inside each JS program. Use win.setValue(elementId, value) directly for text without clicking. Use win.invoke(elementId) for pressable controls. In Finder list view use await win.selectItem(elementId) on a canSelect row, then re-read selected. Await every operation.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "description": "Async QuickJS with cua and inspect(...). No timers or setTimeout. Use const win = (await app.getWindows()).find(w => w.title === title); const fields = await win.getElements(); Use IDs from fields in this program."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 100,
                        "maximum": 120000,
                        "description": "Optional execution timeout in milliseconds."
                    }
                },
                "required": ["code"],
                "additionalProperties": false
            },
            "read_only": false,
            "mutating": true,
            "elevated": true,
        }),
        json!({
            "plugin_id": plugin_id,
            "name": TOOL_CUA,
            "description": "One low-level desktop operation. Bundled macOS helper: background controls only, no activate or pressKey. First getApp with params.selector, then listWindows with the returned appHandle. Use those exact appHandle and windowId values for screenshot or getState. Never guess IDs. Every window element operation needs appHandle, windowId, snapshotId and elementId together. For editable fields use setValue with those four IDs and value directly. For multiple operations prefer cua_run_code. Check getCapabilities for supported methods.",
            "input_schema": raw_tool_schema(policy),
            "read_only": false,
            "mutating": true,
            "elevated": true,
        }),
        json!({
            "plugin_id": plugin_id,
            "name": TOOL_CUA_RESET,
            "description": "Reset the current session's retained Computer Use handles and release any held keys or mouse buttons without revoking saved application grants.",
            "input_schema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            },
            "read_only": false,
            "mutating": false,
            "elevated": false,
        }),
        json!({
            "plugin_id": plugin_id,
            "name": TOOL_CUA_GET_API_REFERENCE,
            "description": "Read the concise Computer Use `cua` object API reference and interaction-level guidance for `cua_run_code`.",
            "input_schema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            },
            "read_only": true,
            "mutating": false,
            "elevated": false,
        }),
    ]
}

/// Generate the DSH-aligned API reference documentation shown to the model.
pub fn api_reference_markdown(system_input_blocked: bool, max_click_hold_ms: u64) -> String {
    let level1_line = if system_input_blocked {
        "- Level 1 (System mouse/keyboard input): **DISABLED** by current policy (`useSystemInput` is not available)."
    } else {
        "- Level 1 (System mouse/keyboard input): If `caps.systemInput` is true, request it via `{ useSystemInput: true }` on `mouseMove`, `toggleMouse`, `click`, `drag`, `pressKey`, and `sendKeyEvent`."
    };

    format!(
        r#"# Computer Use (`cua`) Object API Reference

Use `cua_run_code` with top-level `await` and `inspect(...values)` to display selected text or screenshots. QuickJS has no timers or setTimeout. Observe again directly or in another call.

```js
const app = await cua.getApp(bundleId);
const win = (await app.getWindows()).find(w => w.title === title);
inspect(await win.getScreenshot());
```

First read `const caps = await cua.getCapabilities()`. Check `caps.methods` before calling a method. The available subset depends on the provider and OS permissions. The bundled macOS helper accepts only the exact bundle ID of a single running app and supports background accessibility operations only (no activate or pressKey). Secure fields are protected. System mouse and keyboard events are unavailable on this helper.

On macOS, `await win.getElements()` returns structured controls with elementId, role, optional title, description and value, canSetValue and canPress. Long fields are limited to 256 characters. If valueTruncated, titleTruncated or descriptionTruncated is true, the field is only a prefix. It refreshes the snapshot. Resolve the current ID in the same program before acting. Use `await win.setValue(elementId, text)` on writable fields without clicking them. `getAccessibilityTree()` returns a string.

For Finder in list view, `await win.getElements({{maxElements:500,maxDepth:30}})` identifies file names by value, canSelect and selected. Use `await win.selectItem(elementId)` on one canSelect entry. This replaces the selection without opening or renaming the item. Refresh to confirm selected. Finder text changes are disabled.

On macOS, `click` performs a single unmodified left AXPress. Pass an element ID from the current tree, or get a fresh screenshot of the same window and click a point that matches exactly one pressable control.
For a click in a later call, use `inspect(await win.getScreenshot()); return {{ appHandle: app.appHandle, windowId: win.windowId }}`. In the same session, reuse those exact values with `await tools.cua({{method:"click", params:{{appHandle, windowId, x, y}}}})`. A new `getApp` creates a different handle. The macOS screenshot mapping is single-use and expires after 30 seconds.

## Least-Disruptive Interaction Levels
- Level 4 (Background): Start here. Observe with `getAccessibilityTree()` and prefer `invoke(elementId)` or `setValue(elementId, value)` without activating the app.
- Level 3 (Background restore): Restore a minimized window with `await win.show()`.
- Level 2 (Foreground): Bring the target app forward with `await app.activate()`.
{level1_line}

## Global `cua` Entry Point
- `await cua.getCapabilities()` -> platform, supported methods, keyboard scopes, `systemInput` boolean
- `await cua.listApps()` -> running applications with `id`, `displayName`, `pid?`
- `await cua.findApps(query)` -> search available apps (`""` or `null` lists all, running apps only on macOS)
- `await cua.getState()` -> `{{ apps, browsers: [] }}`
- `const app = await cua.getApp(selector)` -> select an application by its exact authorized ID from `listApps()` (`CuaApp`)

## `CuaApp` (extends `CuaSurface`)
- `app.appHandle` -> opaque handle
- `await app.launch()` -> launch a new instance
- `await app.activate()` -> bring application to foreground
- `await app.getWindows()` or `await app.listWindows()` -> window objects with methods and metadata (`[{{ windowId, title, bounds, ... }}]`). Only metadata is serialized.
- `const win = await app.getWindow(windowId)` -> obtain a `CuaWindow`

## `CuaWindow` (extends `CuaSurface`)
- `win.windowId` -> provider window ID
- `const img = await win.getScreenshot()` -> capture a window screenshot. The macOS helper returns `{{ width, height, mimeType, dataUrl }}`. Use `inspect(img)` to emit the image in standalone MCP.
- `await win.click(elementId | [x, y], {{ mouseButton?, clickCount?, modifiers?, holdMs?, relative? }})` (max `holdMs`: {max_click_hold_ms}ms)
- `await win.mouseMove(elementId | [x, y], {{ relative? }})`
- `await win.toggleMouse('left' | 'right' | 'middle', 'down' | 'up')`
- `await win.scroll({{ x, y, deltaLinesX, deltaLinesY, relative? }})`
- `await win.drag([fromX, fromY], [toX, toY], {{ mouseButton?, modifiers?, relative? }})`

## Shared `CuaSurface` Methods (`app` and `win`)
- `await surface.show()` -> restore minimized window in background
- `await surface.getAccessibilityTree({{ maxElements?, maxDepth?, includeMenus?, details?, showDiff? }})` -> refreshes snapshot ID
- `await surface.invoke(elementId)` -> invoke control's default action
- `await surface.listActions(elementId)` / `await surface.performAction(elementId, name, arg?)`
- `await surface.setValue(elementId, value)`
- `await surface.selectText(elementId, text, {{ prefix?, suffix?, selectionType? }})`
- `await surface.typeText(text)` / `await surface.paste(text, {{ format?: 'text' | 'md' | 'html' }})`
- `await surface.pressKey(key, modifiers?)` / `await surface.sendKeyEvent(key, 'down' | 'up')`

## Coordinates & Snapshots
- Read `getElements()` or `getAccessibilityTree()` before using `elementId`; each read invalidates the previous snapshot for that `appHandle`. Use element IDs only on the exact app or window surface that produced the snapshot.
- Absolute coordinates default to pixels in the latest screenshot; `relative: true` accepts integers `0..=999` scaled to window dimensions.
- Call `cua_reset` to clear session handles and session-only consent, and release held keys or mouse buttons. Saved grants are preserved.
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_background_limits_are_visible_before_an_agent_attempts_input() {
        let tools = dsh_catalog_entries("agistack.cua", true);
        let js = tools
            .iter()
            .find(|t| t["name"] == TOOL_CUA_RUN_CODE)
            .unwrap();
        let raw = tools.iter().find(|t| t["name"] == TOOL_CUA).unwrap();
        assert!(raw["description"]
            .as_str()
            .unwrap()
            .contains("no activate or pressKey"));
        let help = api_reference_markdown(true, 1000);
        for doc in [js["description"].as_str().unwrap(), help.as_str()] {
            assert!(doc.contains("macOS"));
            assert!(doc.contains("no activate or pressKey"));
            assert!(doc.contains("setValue") && doc.contains("selectItem"));
        }
    }

    #[test]
    fn blocks_system_input_when_policy_disables_it() {
        let req = DshCuaRequest {
            method: "click".into(),
            params: json!({ "appHandle": "h1", "windowId": "w1", "x": 10, "y": 20, "useSystemInput": true }),
        };
        let err = validate_dsh_request(&req, DshValidationPolicy::default()).unwrap_err();
        assert_eq!(err.code, "SYSTEM_INPUT_BLOCKED");

        let allowed = DshValidationPolicy {
            system_input_blocked: false,
            ..Default::default()
        };
        assert!(validate_dsh_request(&req, allowed).is_ok());
    }

    #[test]
    fn rejects_forbidden_targets_and_relative_out_of_range() {
        let forbidden = DshCuaRequest {
            method: "getApp".into(),
            params: json!({ "selector": "Keychain Access" }),
        };
        assert_eq!(
            validate_dsh_request(&forbidden, DshValidationPolicy::default())
                .unwrap_err()
                .code,
            "APP_TARGET_FORBIDDEN"
        );

        let bad_rel = DshCuaRequest {
            method: "click".into(),
            params: json!({ "x": 1000, "y": 50, "relative": true }),
        };
        assert_eq!(
            validate_dsh_request(&bad_rel, DshValidationPolicy::default())
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );

        let bad_hold = DshCuaRequest {
            method: "click".into(),
            params: json!({ "x": 10, "y": 20, "holdMs": 9_999 }),
        };
        assert_eq!(
            validate_dsh_request(&bad_hold, DshValidationPolicy::default())
                .unwrap_err()
                .code,
            "INVALID_PARAMS"
        );
    }

    #[test]
    fn raw_schema_explains_the_origin_of_opaque_references() {
        let schema = cua_raw_tool_schema(true);
        let params = &schema["properties"]["params"]["properties"];
        for (field, source) in [
            ("appHandle", "getApp"),
            ("windowId", "listWindows"),
            ("snapshotId", "getState"),
            ("elementId", "getState"),
        ] {
            assert!(
                params[field]["description"]
                    .as_str()
                    .is_some_and(|s| s.contains(source)),
                "{field} should identify its source method {source}"
            );
        }
    }

    #[test]
    fn schema_hides_system_input_when_blocked() {
        let blocked = cua_raw_tool_schema(true);
        assert!(blocked["properties"]["params"]["properties"]
            .get("useSystemInput")
            .is_none());
        let allowed = cua_raw_tool_schema(false);
        assert!(allowed["properties"]["params"]["properties"]
            .get("useSystemInput")
            .is_some());
    }
}
