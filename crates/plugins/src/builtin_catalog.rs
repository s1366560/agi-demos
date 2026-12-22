//! Official curated plugin catalog bundled for offline marketplace installs and CI verification.
//!
//! Every package conforms strictly to **Plugin Schema v2** (`schema_version: "2.0"`)
//! with zero privileges -- `agistack-plugin-json-tools` showcases the full end-to-end
//! zero-privilege loop: QuickJS-NG WASM tools + dynamic HTTP routes + event bus
//! subscriptions + settings schema + self-contained sandboxed iframe UI!

use std::path::Path;

use agistack_runtime::PluginRuntimeKind;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::manifest::AGISTACK_PLUGIN_API_VERSION;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CuratedPluginEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub category: String,
    pub kind: PluginRuntimeKind,
    pub keywords: Vec<String>,
    pub engine_range: String,
    pub platforms: Vec<String>,
    pub stars: u64,
    pub forks: u64,
    pub updated_at: String,
    pub readme_markdown: String,
    pub manifest_json: Value,
    /// Relative files `(relative_path, content)` materialized on install.
    pub files: Vec<(String, String)>,
}

pub fn official_curated_plugins() -> Vec<CuratedPluginEntry> {
    vec![
        json_tools_plugin(),
        text_metrics_plugin(),
        release_pack_plugin(),
        compat_demo_plugin(),
    ]
}

pub fn find_curated_plugin(id: &str) -> Option<CuratedPluginEntry> {
    let needle = id.trim();
    official_curated_plugins()
        .into_iter()
        .find(|p| p.id == needle || p.name == needle)
}

pub fn materialize_curated_plugin(
    entry: &CuratedPluginEntry,
    dest_dir: &Path,
) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("create curated plugin dir '{}': {e}", dest_dir.display()))?;

    let manifest_raw = serde_json::to_string_pretty(&entry.manifest_json)
        .map_err(|e| format!("serialize manifest: {e}"))?;
    std::fs::write(dest_dir.join("agistack-plugin.json"), manifest_raw)
        .map_err(|e| format!("write agistack-plugin.json: {e}"))?;
    std::fs::write(dest_dir.join("README.md"), &entry.readme_markdown)
        .map_err(|e| format!("write README.md: {e}"))?;

    for (rel, body) in &entry.files {
        let target = dest_dir.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create parent dir '{}': {e}", parent.display()))?;
        }
        std::fs::write(&target, body).map_err(|e| format!("write '{}': {e}", target.display()))?;
    }
    Ok(())
}

fn json_tools_plugin() -> CuratedPluginEntry {
    // The homepage is part of the signed 2.0.0 and 2.0.1 payloads. Keep the
    // historical URL here. The live catalog links are maintained in market.rs.
    let manifest_json = json!({
        "schema_version": "2.0",
        "id": "agistack-plugin-json-tools",
        "name": "JSON Tools & Playground",
        "version": "2.0.0",
        "description": "Zero-privilege QuickJS-NG WASM plugin shipping Agent tools (json_query, json_diff), isolated HTTP routes (/format, /diff), event subscriptions, settings schema, and a self-contained sandboxed UI playground.",
        "author": "AGI Stack Official",
        "homepage": "https://github.com/s1366560/agi-demos",
        "license": "MIT",
        "category": "developer-tools",
        "keywords": ["json", "diff", "query", "wasm", "playground", "schema-v2"],
        "listed_by_default": true,
        "compatibility": {
            "host_api": format!("^{AGISTACK_PLUGIN_API_VERSION}"),
            "platforms": ["*"]
        },
        "runtime": {
            "kind": "wasm_js",
            "entry": "index.js",
            "allowed_host_tools": [],
            "limits": { "max_fuel": 50000000, "max_wall_ms": 5000 },
            "tools": [
                {
                    "name": "json_query",
                    "description": "Query a JSON payload by dot path, list keys, or flatten nested objects.",
                    "read_only": true,
                    "input_schema": {
                        "type": "object",
                        "required": ["data"],
                        "properties": {
                            "data": {},
                            "path": { "type": "string" },
                            "mode": { "type": "string", "enum": ["get", "keys", "flatten"] }
                        }
                    }
                },
                {
                    "name": "json_diff",
                    "description": "Compute a structured added/removed/changed diff between two JSON objects.",
                    "read_only": true,
                    "input_schema": {
                        "type": "object",
                        "required": ["left", "right"],
                        "properties": {
                            "left": { "type": "object" },
                            "right": { "type": "object" }
                        }
                    }
                }
            ]
        },
        "dependencies": [],
        "provides": ["tool:json_query", "tool:json_diff", "capability:json-tools"],
        "permissions": {
            "required": [
                "event:intercept:tools.catalog",
                "event:handle:tools.invoke.json_query",
                "event:handle:tools.invoke.json_diff",
                "event:subscribe:json.inspect",
                "route:register:/format",
                "route:register:/diff",
                "ui:view",
                "ui:slot:composer.toolbar"
            ],
            "optional": [],
            "declares": [
                {
                    "id": "agistack-plugin-json-tools:use",
                    "description": "Invoke JSON Tools HTTP routes and playground",
                    "default_roles": ["owner", "admin", "member", "viewer"]
                }
            ]
        },
        "events": {
            "publishes": [],
            "subscribes": [{ "topic": "json.inspect", "description": "Inspect incoming JSON event payloads" }],
            "handles": [
                { "topic": "tools.invoke.json_query", "description": "Execute json_query tool" },
                { "topic": "tools.invoke.json_diff", "description": "Execute json_diff tool" }
            ],
            "intercepts": [
                { "topic": "tools.catalog", "priority": 50, "description": "Advertise json_query and json_diff tools" }
            ]
        },
        "routes": [
            {
                "method": "POST",
                "path": "/format",
                "auth": "required",
                "permission": "agistack-plugin-json-tools:use",
                "description": "Format or flatten JSON using plugin settings"
            },
            {
                "method": "POST",
                "path": "/diff",
                "auth": "required",
                "permission": "agistack-plugin-json-tools:use",
                "description": "Compute structured diff between left and right JSON objects"
            }
        ],
        "settings": {
            "scope": "tenant",
            "schema": {
                "type": "object",
                "properties": {
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": 32, "title": "Max Flatten Depth" },
                    "sort_keys": { "type": "boolean", "title": "Sort Object Keys" },
                    "indent": { "type": "integer", "minimum": 0, "maximum": 8, "title": "JSON Indent Spaces" }
                }
            },
            "defaults": {
                "max_depth": 12,
                "sort_keys": true,
                "indent": 2
            },
            "secret_fields": [],
            "ui_schema": {
                "max_depth": { "label": "Max Flatten Depth", "help": "Recursion depth limit for flatten mode." },
                "sort_keys": { "label": "Sort Keys", "widget": "toggle" },
                "indent": { "label": "Pretty Indent Spaces" }
            }
        },
        "ui": {
            "views": [
                {
                    "id": "json-playground",
                    "title": "JSON Tools",
                    "description": "Self-contained sandboxed JSON formatter and object differ",
                    "icon": "braces",
                    "nav_group": "plugins",
                    "order": 85,
                    "renderer": "sandbox_iframe",
                    "entry": "ui/index.html"
                }
            ],
            "slots": [
                {
                    "slot": "composer.toolbar",
                    "id": "json-tools-badge",
                    "title": "JSON Tools",
                    "description": "Open self-contained JSON Playground",
                    "order": 20,
                    "badge": "WASM",
                    "renderer": "declarative",
                    "action_view": "agistack-plugin-json-tools:json-playground"
                }
            ],
            "commands": [
                {
                    "id": "open-json-playground",
                    "title": "Open JSON Tools Playground",
                    "keywords": ["json", "diff", "format", "wasm"],
                    "view_id": "agistack-plugin-json-tools:json-playground"
                }
            ]
        },
        "assets": {
            "ui_dir": "ui"
        }
    });

    let js_code = r#"// AGI Stack Zero-Privilege Schema v2 WASM Plugin: JSON Tools
function resolvePath(data, path) {
  if (!path || path.trim() === "" || path === "$") return data;
  const parts = path.replace(/^\$\.?/, "").split(".").filter(Boolean);
  let cur = data;
  for (const part of parts) {
    if (cur === null || cur === undefined) return undefined;
    cur = cur[part];
  }
  return cur;
}

function sortKeysDeep(val) {
  if (Array.isArray(val)) return val.map(sortKeysDeep);
  if (val && typeof val === "object") {
    const out = {};
    for (const k of Object.keys(val).sort()) {
      out[k] = sortKeysDeep(val[k]);
    }
    return out;
  }
  return val;
}

function flattenObject(obj, prefix, maxDepth, depth, out) {
  if (depth >= maxDepth || obj === null || typeof obj !== "object") {
    out[prefix || "$"] = obj;
    return;
  }
  const entries = Array.isArray(obj)
    ? obj.map((v, i) => [String(i), v])
    : Object.entries(obj);
  if (entries.length === 0) {
    out[prefix || "$"] = obj;
    return;
  }
  for (const [k, v] of entries) {
    const nextKey = prefix ? `${prefix}.${k}` : k;
    flattenObject(v, nextKey, maxDepth, depth + 1, out);
  }
}

function diffObjects(left, right) {
  const added = {};
  const removed = {};
  const changed = {};
  const keys = new Set([...Object.keys(left || {}), ...Object.keys(right || {})]);
  for (const k of Array.from(keys).sort()) {
    const inL = Object.prototype.hasOwnProperty.call(left || {}, k);
    const inR = Object.prototype.hasOwnProperty.call(right || {}, k);
    if (!inL && inR) {
      added[k] = right[k];
    } else if (inL && !inR) {
      removed[k] = left[k];
    } else if (JSON.stringify(left[k]) !== JSON.stringify(right[k])) {
      changed[k] = { before: left[k], after: right[k] };
    }
  }
  return {
    equal: Object.keys(added).length === 0 && Object.keys(removed).length === 0 && Object.keys(changed).length === 0,
    added,
    removed,
    changed
  };
}

async function handleTool(tool, args, config) {
  const maxDepth = Number(config.max_depth || 12);
  if (tool === "json_query") {
    const mode = args.mode || "get";
    const target = resolvePath(args.data, args.path || "");
    if (mode === "keys") {
      const keys = target && typeof target === "object" ? Object.keys(target) : [];
      if (config.sort_keys !== false) keys.sort();
      return { path: args.path || "$", count: keys.length, keys };
    }
    if (mode === "flatten") {
      const flat = {};
      flattenObject(target, "", maxDepth, 0, flat);
      return { path: args.path || "$", entries: flat };
    }
    return { path: args.path || "$", found: target !== undefined, value: target ?? null };
  }
  if (tool === "json_diff") {
    return diffObjects(args.left || {}, args.right || {});
  }
  throw new Error(`Unsupported json-tools operation: ${tool}`);
}

async function handleRoute(req, config) {
  const body = req.body || {};
  if (req.path === "/format") {
    const target = config.sort_keys !== false ? sortKeysDeep(body.data ?? body) : (body.data ?? body);
    const indent = Number(config.indent ?? 2);
    return {
      status: 200,
      body: {
        formatted: JSON.stringify(target, null, indent),
        sort_keys: config.sort_keys !== false,
        indent
      }
    };
  }
  if (req.path === "/diff") {
    return {
      status: 200,
      body: diffObjects(body.left || {}, body.right || {})
    };
  }
  return { status: 404, body: { error: `unknown route ${req.path}` } };
}

async function handleEvent(env, config) {
  return { inspected_topic: env.topic, keys: Object.keys(env.payload || {}), max_depth: config.max_depth };
}
"#;

    let ui_html = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>JSON Tools Playground</title>
  <style>
    body { font-family: system-ui, sans-serif; margin: 0; padding: 16px; background: #0f1419; color: #e6edf3; }
    h2 { margin: 0 0 8px 0; font-size: 16px; }
    p { margin: 0 0 12px 0; font-size: 12px; color: #8b949e; }
    textarea { width: 100%; min-height: 110px; background: #161b22; color: #e6edf3; border: 1px solid #30363d; border-radius: 6px; padding: 10px; font-family: monospace; box-sizing: border-box; }
    .row { display: flex; gap: 8px; margin: 10px 0; }
    button { background: #238636; color: #fff; border: 0; border-radius: 6px; padding: 8px 14px; cursor: pointer; font-weight: 600; }
    pre { background: #161b22; border: 1px solid #30363d; border-radius: 6px; padding: 12px; overflow: auto; font-size: 12px; }
  </style>
</head>
<body>
  <h2>JSON Tools Playground (Self-Contained Sandboxed Plugin UI)</h2>
  <p>Communicates exclusively through Host postMessage PluginUiSdk -> /api/v1/p/agistack-plugin-json-tools/format</p>
  <textarea id="input">{"z": 1, "a": {"nested": true, "items": [3, 2, 1]}}</textarea>
  <div class="row">
    <button id="formatBtn" type="button">Format via Plugin Route</button>
  </div>
  <pre id="output">Ready.</pre>
  <script>
    let seq = 0;
    const pending = new Map();
    window.addEventListener('message', (ev) => {
      const msg = ev.data || {};
      if (msg.type === 'agistack:sdk:response' && pending.has(msg.id)) {
        const { resolve, reject } = pending.get(msg.id);
        pending.delete(msg.id);
        if (msg.error) reject(new Error(msg.error));
        else resolve(msg.result);
      }
    });
    function sdkCall(method, params) {
      return new Promise((resolve, reject) => {
        const id = ++seq;
        pending.set(id, { resolve, reject });
        window.parent.postMessage({ type: 'agistack:sdk:request', id, method, params }, '*');
      });
    }
    document.getElementById('formatBtn').addEventListener('click', async () => {
      const out = document.getElementById('output');
      try {
        const parsed = JSON.parse(document.getElementById('input').value);
        const res = await sdkCall('routes.fetch', { method: 'POST', path: '/format', body: { data: parsed } });
        out.textContent = res.formatted || JSON.stringify(res, null, 2);
      } catch (e) {
        out.textContent = 'Error: ' + e.message;
      }
    });
  </script>
</body>
</html>
"#;

    CuratedPluginEntry {
        id: "agistack-plugin-json-tools".into(),
        name: "JSON Tools & Playground".into(),
        version: "2.0.0".into(),
        description: "Zero-privilege QuickJS-NG WASM plugin with Agent tools, isolated HTTP routes, event subscription, settings schema, and self-contained sandboxed UI.".into(),
        author: "AGI Stack Official".into(),
        category: "developer-tools".into(),
        kind: PluginRuntimeKind::WasmJs,
        keywords: vec!["json".into(), "diff".into(), "format".into(), "wasm".into(), "playground".into()],
        engine_range: format!("^{AGISTACK_PLUGIN_API_VERSION}"),
        platforms: vec!["*".into()],
        stars: 420,
        forks: 38,
        updated_at: "2026-04-01T00:00:00Z".into(),
        readme_markdown: "# JSON Tools & Playground (Schema v2)\n\nFull zero-privilege external plugin demonstrating tools, isolated routes (`/api/v1/p/agistack-plugin-json-tools/format`), events, settings schema, and sandboxed iframe UI.\n".into(),
        manifest_json,
        files: vec![
            ("index.js".into(), js_code.into()),
            ("ui/index.html".into(), ui_html.into()),
        ],
    }
}

fn text_metrics_plugin() -> CuratedPluginEntry {
    let ui_json = json!({
        "views": [
            {
                "id": "text-metrics-view",
                "title": "Text Metrics",
                "description": "Declarative zero-code plugin view invoking POST /analyze",
                "icon": "file-text",
                "nav_group": "plugins",
                "order": 86,
                "renderer": "declarative",
                "declarative_spec": {
                    "title": "Text Metrics Analyzer",
                    "subtitle": "Rendered declaratively by the Host from Plugin Schema v2",
                    "action": {
                        "label": "Analyze Text",
                        "method": "POST",
                        "path": "/analyze",
                        "fields": [
                            { "name": "text", "label": "Input Text", "type": "textarea", "placeholder": "Paste text to estimate tokens..." }
                        ]
                    }
                }
            }
        ]
    });
    let manifest_json = json!({
        "schema_version": "2.0",
        "id": "agistack-plugin-text-metrics",
        "name": "Text Metrics & Token Estimator",
        "version": "2.0.0",
        "description": "QuickJS-NG WASM text readability, CJK/Latin word counting, and approximate token estimator with declarative UI view.",
        "author": "AGI Stack Official",
        "license": "MIT",
        "category": "productivity",
        "keywords": ["text", "tokens", "cjk", "metrics", "wasm"],
        "listed_by_default": true,
        "compatibility": {
            "host_api": format!("^{AGISTACK_PLUGIN_API_VERSION}"),
            "platforms": ["*"]
        },
        "runtime": {
            "kind": "wasm_js",
            "entry": "index.js",
            "allowed_host_tools": [],
            "limits": { "max_fuel": 30000000, "max_wall_ms": 3000 },
            "tools": [
                {
                    "name": "text_metrics",
                    "description": "Compute line count, word count, CJK char count, and estimated token budget.",
                    "read_only": true,
                    "input_schema": {
                        "type": "object",
                        "required": ["text"],
                        "properties": { "text": { "type": "string" } }
                    }
                }
            ]
        },
        "provides": ["tool:text_metrics"],
        "permissions": {
            "required": [
                "event:intercept:tools.catalog",
                "event:handle:tools.invoke.text_metrics",
                "route:register:/analyze",
                "ui:view"
            ]
        },
        "events": {
            "handles": [{ "topic": "tools.invoke.text_metrics", "description": "Analyze text metrics" }],
            "intercepts": [{ "topic": "tools.catalog", "priority": 50 }]
        },
        "routes": [
            {
                "method": "POST",
                "path": "/analyze",
                "auth": "required",
                "description": "Analyze text metrics over HTTP"
            }
        ],
        "settings": {
            "scope": "tenant",
            "schema": {
                "type": "object",
                "properties": {
                    "chars_per_token": { "type": "number", "minimum": 1, "maximum": 8, "title": "Chars per Token" }
                }
            },
            "defaults": { "chars_per_token": 3.5 }
        },
        "ui": ui_json
    });

    let js_code = r#"function analyzeText(text, config) {
  const cpt = Number(config.chars_per_token || 3.5);
  const lines = text.length === 0 ? 0 : text.split(/\r?\n/).length;
  const cjk = (text.match(/[\u4e00-\u9fff\u3040-\u30ff\uac00-\ud7af]/g) || []).length;
  const latinWords = (text.replace(/[\u4e00-\u9fff]/g, " ").trim().split(/\s+/).filter(Boolean)).length;
  const chars = text.length;
  const estimated_tokens = Math.ceil(cjk * 1.4 + (chars - cjk) / cpt);
  return { chars, lines, cjk_chars: cjk, latin_words: latinWords, estimated_tokens };
}
async function handleTool(tool, args, config) {
  if (tool !== "text_metrics") throw new Error("unknown tool: " + tool);
  return analyzeText(String(args.text || ""), config);
}
async function handleRoute(req, config) {
  return { status: 200, body: analyzeText(String((req.body && req.body.text) || ""), config) };
}
"#;

    CuratedPluginEntry {
        id: "agistack-plugin-text-metrics".into(),
        name: "Text Metrics & Token Estimator".into(),
        version: "2.0.0".into(),
        description: "QuickJS-NG WASM text readability, CJK/Latin word counting, and token estimator with declarative UI.".into(),
        author: "AGI Stack Official".into(),
        category: "productivity".into(),
        kind: PluginRuntimeKind::WasmJs,
        keywords: vec!["text".into(), "tokens".into(), "cjk".into(), "metrics".into(), "wasm".into()],
        engine_range: format!("^{AGISTACK_PLUGIN_API_VERSION}"),
        platforms: vec!["*".into()],
        stars: 285,
        forks: 22,
        updated_at: "2026-04-01T00:00:00Z".into(),
        readme_markdown: "# Text Metrics Plugin (Schema v2)\n\nComputes line/word/CJK counts and estimated tokens inside QuickJS-NG WASM with a declarative zero-code UI view.\n".into(),
        manifest_json,
        files: vec![("index.js".into(), js_code.into())],
    }
}

fn release_pack_plugin() -> CuratedPluginEntry {
    let manifest_json = json!({
        "schema_version": "2.0",
        "id": "agistack-plugin-release-pack",
        "name": "Release Engineering Pack",
        "version": "2.0.0",
        "description": "Declarative bundle shipping release-audit Skill, Conventional Commit Rule, and release-check Workflow.",
        "author": "AGI Stack Official",
        "license": "MIT",
        "category": "workflows",
        "keywords": ["release", "audit", "skills", "rules", "workflows"],
        "listed_by_default": true,
        "compatibility": {
            "host_api": format!("^{AGISTACK_PLUGIN_API_VERSION}"),
            "platforms": ["*"]
        },
        "runtime": { "kind": "declarative" },
        "provides": ["skill:release-audit", "rule:release-safety", "workflow:release-preflight"],
        "permissions": {
            "required": [
                "event:request:skills.*",
                "event:request:workflows.*",
                "event:request:rules.*",
                "ui:slot:settings.section"
            ]
        },
        "ui": {
            "slots": [
                {
                    "slot": "settings.section",
                    "id": "release-pack-status",
                    "title": "Release Engineering Pack Active",
                    "description": "Provides release-audit skill, release-safety rule, and release-preflight workflow.",
                    "order": 30,
                    "badge": "Bundle",
                    "renderer": "declarative"
                }
            ]
        },
        "assets": {
            "skills_dir": "skills",
            "workflows_dir": "workflows",
            "rules_dir": "rules"
        }
    });

    let skill_md = "---\nname: release-audit\ndescription: Structured pre-release security, test, and changelog checklist.\n---\n# Release Audit Skill\n1. Verify CI lint, wasm32 check, unit/snapshot tests, and benchmarks pass.\n2. Inspect git diff for accidentally committed credentials or debug artifacts.\n3. Confirm Conventional Commit subjects and semantic version bump.\n";
    let rule_md = "# Release Safety Rule\n- Never tag or publish a release with failing clippy or unverified tests.\n- Never commit secrets, bearer tokens, or private keys.\n";
    let workflow_yaml = "id: release-preflight\nname: Release Preflight\ndescription: Audit repository readiness prior to tagging a release.\nsteps:\n  - kind: agent_prompt\n    id: verify\n    prompt: Inspect repository health, run lint and tests, and summarize release readiness.\n";

    CuratedPluginEntry {
        id: "agistack-plugin-release-pack".into(),
        name: "Release Engineering Pack".into(),
        version: "2.0.0".into(),
        description: "Declarative bundle shipping release-audit Skill, release-safety Rule, and release-preflight Workflow.".into(),
        author: "AGI Stack Official".into(),
        category: "workflows".into(),
        kind: PluginRuntimeKind::Declarative,
        keywords: vec!["release".into(), "skills".into(), "rules".into(), "workflows".into()],
        engine_range: format!("^{AGISTACK_PLUGIN_API_VERSION}"),
        platforms: vec!["*".into()],
        stars: 190,
        forks: 14,
        updated_at: "2026-04-01T00:00:00Z".into(),
        readme_markdown: "# Release Engineering Pack\n\nDeclarative Schema v2 plugin registering Skills, Project Rules, and Workflows via Host Event Bus.\n".into(),
        manifest_json,
        files: vec![
            ("skills/release-audit/SKILL.md".into(), skill_md.into()),
            ("rules/release-safety.md".into(), rule_md.into()),
            ("workflows/release-preflight.yaml".into(), workflow_yaml.into()),
        ],
    }
}

fn compat_demo_plugin() -> CuratedPluginEntry {
    let manifest_json = json!({
        "schema_version": "2.0",
        "id": "agistack-plugin-nextgen-preview",
        "name": "NextGen API Preview (Compat Demo)",
        "version": "9.0.0-alpha.1",
        "description": "Preview plugin targeting future AGI Stack API >= 9.0.0 to exercise SemVer incompatibility blocking and explicit accept_risk exemption.",
        "author": "AGI Stack Labs",
        "license": "MIT",
        "category": "experimental",
        "keywords": ["preview", "experimental", "compatibility", "semver"],
        "listed_by_default": true,
        "compatibility": {
            "host_api": ">=9.0.0",
            "platforms": ["*"]
        },
        "runtime": { "kind": "declarative" },
        "provides": ["rule:nextgen-preview"]
    });

    CuratedPluginEntry {
        id: "agistack-plugin-nextgen-preview".into(),
        name: "NextGen API Preview (Compat Demo)".into(),
        version: "9.0.0-alpha.1".into(),
        description: "Preview plugin targeting future API >= 9.0.0 for SemVer compatibility guard testing.".into(),
        author: "AGI Stack Labs".into(),
        category: "experimental".into(),
        kind: PluginRuntimeKind::Declarative,
        keywords: vec!["preview".into(), "compatibility".into(), "semver".into()],
        engine_range: ">=9.0.0".into(),
        platforms: vec!["*".into()],
        stars: 42,
        forks: 5,
        updated_at: "2026-04-01T00:00:00Z".into(),
        readme_markdown: "# NextGen Preview\n\nDeclares `compatibility.host_api: \">=9.0.0\"` so operators can test SemVer incompatibility blocking and explicit risk exemptions.\n".into(),
        manifest_json,
        files: vec![],
    }
}
