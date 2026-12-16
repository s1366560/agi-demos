use serde_json::{json, Value};

use crate::actions::{
    TOOL_CLAIM_TAB, TOOL_CLICK, TOOL_MARK_TAB, TOOL_NAVIGATE, TOOL_NEW_TAB, TOOL_SCROLL, TOOL_TYPE,
};

use super::tools::{DEFAULT_CONSOLE_LIMIT, DEFAULT_MAX_CHARS};
use super::{TOOL_CDP_RAW, TOOL_CONSOLE_LOGS, TOOL_LIST_TABS, TOOL_SCREENSHOT, TOOL_SNAPSHOT};

/// MCP-shaped metadata (`{name, description, inputSchema}`) for the browser
/// tools, for surfaces that advertise tool schemas. `_run_id` (injected into
/// the input JSON by the run wrapper for lease bookkeeping) is deliberately
/// never advertised, and the mutation-tool schemas tolerate extra properties
/// so the injection does not trip schema validation.
pub fn list_tool_metadata() -> Vec<Value> {
    // Optional on every tool: which browser backend to drive.
    let backend_prop = || {
        json!({
            "type": "string",
            "default": "chrome",
            "description": "Exact browser instance id from the inventory. Family selectors \
                chrome, edge, iab and cdp are accepted only when exactly one instance is connected.",
        })
    };
    let mut tools = vec![
        json!({
            "name": TOOL_LIST_TABS,
            "description": "List open browser tabs (read-only). With no backend, \
                aggregates connected browser instances; each entry is annotated with \
                its \"backend\". Returns {tabs: [{tabId, windowId, title, url, active, backend}]}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "backend": backend_prop(),
                },
                "additionalProperties": false,
            },
        }),
        json!({
            "name": TOOL_SNAPSHOT,
            "description": "Capture a text accessibility snapshot of a tab \
                (read-only; no navigation or interaction). Returns \
                {snapshot, truncated}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tabId": { "type": "integer", "description": "Target tab id from browser_list_tabs" },
                    "backend": backend_prop(),
                    "maxChars": {
                        "type": "integer",
                        "description": "Snapshot character budget",
                        "default": DEFAULT_MAX_CHARS,
                    },
                },
                "required": ["tabId"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": TOOL_SCREENSHOT,
            "description": "Capture a JPEG screenshot of a tab (read-only). \
                Returns {mimeType: \"image/jpeg\", dataBase64, width, height}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tabId": { "type": "integer", "description": "Target tab id from browser_list_tabs" },
                    "backend": backend_prop(),
                    "fullPage": {
                        "type": "boolean",
                        "description": "Capture the full scrollable page instead of the viewport",
                        "default": false,
                    },
                },
                "required": ["tabId"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": TOOL_CONSOLE_LOGS,
            "description": "Read recent console messages of a tab (read-only; \
                collected from Runtime.consoleAPICalled and Log.entryAdded \
                events). Returns {entries: [{level, text, timestamp}]}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tabId": { "type": "integer", "description": "Target tab id from browser_list_tabs" },
                    "backend": backend_prop(),
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of recent entries to return",
                        "default": DEFAULT_CONSOLE_LIMIT,
                    },
                },
                "required": ["tabId"],
                "additionalProperties": false,
            },
        }),
    ];
    // M2 mutation tools. Schemas omit `additionalProperties: false` on
    // purpose: the run wrapper injects `_run_id` into the input JSON.
    tools.extend([
        json!({
            "name": TOOL_NAVIGATE,
            "description": "Navigate a tab to a URL (mutating; http/https/about:blank \
                only, origin consent enforced by the run wrapper). Waits for the load \
                event (15s cap). Returns {url, title}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tabId": { "type": "integer", "description": "Target tab id from browser_list_tabs" },
                    "backend": backend_prop(),
                    "url": { "type": "string", "description": "http(s):// URL or about:blank" },
                },
                "required": ["tabId", "url"],
            },
        }),
        json!({
            "name": TOOL_CLICK,
            "description": "Click an element from a browser_snapshot ref (mutating). \
                Scrolls it into view, moves the virtual cursor, then dispatches a real \
                click. Returns {clicked, x, y}, or {error: \"stale_ref\"} when the ref \
                no longer resolves (call browser_snapshot again).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tabId": { "type": "integer", "description": "Target tab id from browser_list_tabs" },
                    "backend": backend_prop(),
                    "ref": { "type": "string", "description": "Element ref from browser_snapshot (e.g. \"e12\")" },
                },
                "required": ["tabId", "ref"],
            },
        }),
        json!({
            "name": TOOL_TYPE,
            "description": "Type text into an element from a browser_snapshot ref \
                (mutating). Focuses the element, optionally clears it first, inserts \
                the text, optionally presses Enter. mode \"insert\" (default) uses \
                Input.insertText — fast, full Unicode; mode \"keys\" dispatches \
                per-key rawKeyDown/keyUp events (US-layout ASCII only) — prefer it \
                for apps listening to keydown/keyup, keyboard shortcuts, or fields \
                that ignore synthetic text insertion. Returns {typed: <chars>}, or \
                {error: \"stale_ref\"} when the ref no longer resolves.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tabId": { "type": "integer", "description": "Target tab id from browser_list_tabs" },
                    "backend": backend_prop(),
                    "ref": { "type": "string", "description": "Element ref from browser_snapshot (e.g. \"e12\")" },
                    "text": { "type": "string", "description": "Text to insert" },
                    "mode": {
                        "type": "string",
                        "enum": ["insert", "keys"],
                        "default": "insert",
                        "description": "\"insert\" inserts the whole string (any Unicode); \
                            \"keys\" dispatches per-character key events (printable ASCII, \
                            Enter, Tab, Escape, Backspace, Delete) for apps that listen to \
                            keydown/keyup or shortcuts",
                    },
                    "clear": { "type": "boolean", "description": "Clear the field before typing", "default": false },
                    "pressEnter": { "type": "boolean", "description": "Send Enter after typing", "default": false },
                },
                "required": ["tabId", "ref", "text"],
            },
        }),
        json!({
            "name": TOOL_SCROLL,
            "description": "Scroll vertically (mutating) at an element ref's center, \
                or at the viewport center when no ref is given. Returns \
                {scrolled: deltaY}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tabId": { "type": "integer", "description": "Target tab id from browser_list_tabs" },
                    "backend": backend_prop(),
                    "ref": { "type": "string", "description": "Optional element ref from browser_snapshot" },
                    "deltaY": { "type": "number", "description": "Vertical scroll delta in CSS px (positive = down)" },
                },
                "required": ["tabId", "deltaY"],
            },
        }),
        json!({
            "name": TOOL_NEW_TAB,
            "description": "Open a new background tab in the run's \"AGI Stack Agent\" \
                tab group (mutating) and record an agent lease on it. Returns \
                {tabId, groupId}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "backend": backend_prop(),
                    "url": { "type": "string", "description": "Optional http(s):// URL or about:blank" },
                    "activate": { "type": "boolean", "description": "Focus the new tab", "default": false },
                },
            },
        }),
        json!({
            "name": TOOL_CLAIM_TAB,
            "description": "Adopt an existing user tab into the run as a user-origin \
                lease (mutating lease, tab is NOT grouped). Browser-internal tabs \
                (chrome:// etc.) are refused. Returns {tabId}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tabId": { "type": "integer", "description": "Tab id from browser_list_tabs" },
                    "backend": backend_prop(),
                },
                "required": ["tabId"],
            },
        }),
        json!({
            "name": TOOL_MARK_TAB,
            "description": "Mark a leased tab for end-of-turn handling (mutating \
                lease): \"handoff\" keeps it across turns, \"deliverable\" keeps it \
                ungrouped. Returns {tabId, mark}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tabId": { "type": "integer", "description": "Leased tab id" },
                    "backend": backend_prop(),
                    "mark": { "type": "string", "enum": ["handoff", "deliverable"] },
                },
                "required": ["tabId", "mark"],
            },
        }),
        json!({
            "name": TOOL_CDP_RAW,
            "description": "Execute a raw Chrome DevTools Protocol method on a tab \
                (mutating escape hatch for advanced use). Requires the desktop's \
                full-CDP enablement and per-origin approval (enforced by the \
                sidecar); even in full-access mode a hard policy denylist still \
                applies (e.g. the Storage / CacheStorage / Database / Target / \
                WebAuthn / Browser domains, Page.setBypassCSP, \
                Network.clearBrowserCookies). Returns {result}; serialized output \
                is capped at 4000 chars and oversized results are truncated with a \
                marker — truncating base64 payloads is acceptable because \
                browser_screenshot is the supported path for screenshots.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tabId": { "type": "integer", "description": "Target tab id from browser_list_tabs" },
                    "backend": backend_prop(),
                    "method": { "type": "string", "description": "CDP method, e.g. \"Runtime.evaluate\"" },
                    "params": { "type": "object", "description": "Optional CDP params object" },
                },
                "required": ["tabId", "method"],
            },
        }),
    ]);
    for name in [
        crate::facade::TOOL_READ,
        crate::facade::TOOL_WRITE,
        crate::facade::TOOL_CDP,
    ] {
        tools.push(json!({"name":name,"description":"Execute a structured browser facade operation with validated authority effects.","inputSchema":{"type":"object","properties":{"browserId":{"type":"string"},"tabId":{"oneOf":[{"type":"string"},{"type":"integer"}]},"operation":{"type":"string"},"args":{"type":"array"}},"required":["operation","args"]}}));
    }
    tools
}
