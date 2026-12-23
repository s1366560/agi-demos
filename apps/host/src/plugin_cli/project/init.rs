//! Static, self-contained starters. Creating a project never installs dependencies.
use std::fs;
use std::path::Path;

use agistack_runtime::is_valid_plugin_id;
use serde_json::json;

use super::{io, write};

const GUEST: &str = r##"use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, GuestHostApi, PluginError,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
};

#[agistack_plugin(HelloFactory)]
#[derive(Default)]
pub struct Hello;

#[async_trait(?Send)]
impl AgiStackPlugin for Hello {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&mut self, _host: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }

    async fn handle_route(
        &self,
        request: PluginHttpRequest,
        _host: &GuestHostApi,
    ) -> Result<PluginHttpResponse, PluginError> {
        if request.method != "GET" || request.relative_path != "/hello" {
            return Ok(PluginHttpResponse::not_found());
        }
        Ok(PluginHttpResponse {
            status: 200,
            headers: [("content-type".into(), "application/json".into())].into(),
            body: br#"{ "message": "Hello from Rust" }"#.to_vec(),
        })
    }
}
"##;

const JS: &str = r#"import { definePlugin } from '@agistack/plugin-sdk';

export default definePlugin({
  routes: {
    'GET /hello'() {
      return { status: 200, body: { message: 'Hello from QuickJS' } };
    },
  },
});
"#;

const VIEW: &str = r#"import { useState } from 'react';
import { usePluginSdk } from '@agistack/plugin-ui-sdk';
import { Button, Panel } from '@agistack/ui-primitives';
import './styles.css';

export default function View() {
  const sdk = usePluginSdk();
  const [message, setMessage] = useState('');
  async function greet() {
    try {
      const response = await sdk.routes.fetch<{ message: string }>('/hello');
      setMessage(response.message);
    } catch {
      setMessage('Could not load the greeting.');
    }
  }
  return <Panel>
    <h2 className="plugin-title">{sdk.pluginId}</h2>
    <Button onClick={() => void greet()}>Say hello</Button>
    <p aria-live="polite">{message}</p>
  </Panel>;
}
"#;

const UI_ONLY: &str = r#"import { useState } from 'react';
import { usePluginSdk } from '@agistack/plugin-ui-sdk';
import { Button, Panel } from '@agistack/ui-primitives';
import './styles.css';

export default function View() {
  const sdk = usePluginSdk();
  const [message, setMessage] = useState('');
  return <Panel>
    <h2 className="plugin-title">{sdk.pluginId}</h2>
    <Button onClick={() => setMessage('Hello from the UI')}>Say hello</Button>
    <p aria-live="polite">{message}</p>
  </Panel>;
}
"#;

fn ui(dir: &Path, id: &str, standalone: bool) -> Result<(), String> {
    let pkg = json!({
        "name": format!("{id}-ui"), "private":true, "type":"module",
        "scripts":{"build":"vite build"},
        "dependencies":{
            "@agistack/plugin-ui-sdk":env!("CARGO_PKG_VERSION"),
            "@agistack/ui-primitives":env!("CARGO_PKG_VERSION")
        },
        "peerDependencies":{"react":"^19", "react-dom":"^19"},
        "devDependencies":{
            "@agistack/plugin-bundler":env!("CARGO_PKG_VERSION"), "vite":"^6",
            "typescript":"^5.8", "@types/react":"^19", "@types/react-dom":"^19"
        }
    });
    write(dir, "ui/package.json", pkg.to_string())?;
    write(
        dir,
        "ui/src/index.tsx",
        if standalone { UI_ONLY } else { VIEW },
    )?;
    write(
        dir,
        "ui/src/styles.css",
        ".plugin-title { color: var(--text-primary); }\n",
    )?;
    write(dir, "ui/vite.config.ts", format!(
        "import {{ pluginPreset }} from '@agistack/plugin-bundler';\n\nexport default pluginPreset({{ pluginId: '{id}' }});\n"
    ))
}

pub(super) fn scaffold(dir: &Path, template: &str) -> Result<(), String> {
    let runtime = match template {
        "rust-wasm" => "kind = \"wasm_module\"\nentry = \"backend/plugin.wasm\"",
        "rust-process" => r#"kind = "wasm_module"
entry = "backend/plugin.wasm"
parallel = true
execution = "process"
activation = "on_request""#,
        "ts-fullstack" => "kind = \"wasm_js\"\nentry = \"backend/entry.mjs\"\nbytecode_entry = \"backend/entry.qjsc\"",
        "ui-only" | "declarative" => "kind = \"declarative\"",
        "mcp-bundle" => r#"kind = "mcp"

[[runtime.mcp_servers]]
name = "example"
enabled = false
transport = "http"
url = "https://example.org/mcp""#,
        _ => return Err(format!("unknown plugin template '{template}'")),
    };
    let id = dir
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("missing project name")?;
    if !is_valid_plugin_id(id) {
        return Err("directory name must be a valid lowercase plugin ID".into());
    }
    if let Ok(metadata) = fs::symlink_metadata(dir) {
        if !metadata.is_dir() || fs::read_dir(dir).map_err(io)?.next().is_some() {
            return Err("plugin init requires an empty directory".into());
        }
    }
    let process = template == "rust-process";
    let schema = if process { "2.2" } else { "2.1" };
    let mut manifest = format!(
        "schema_version = \"{schema}\"\nid = \"{id}\"\nname = \"{id}\"\nversion = \"0.1.0\"\n\n[runtime]\n{runtime}\n"
    );
    let backend = matches!(template, "rust-wasm" | "rust-process" | "ts-fullstack");
    match template {
        "rust-wasm" | "rust-process" => {
            let version = env!("CARGO_PKG_VERSION");
            let sdk = if process {
                format!(r#"{{ version = "{version}", default-features = false }}"#)
            } else {
                format!(r#""{version}""#)
            };
            let cargo = format!(
                r#"[package]
name = "hello-plugin"
version = "0.1.0"
edition = "2021"
rust-version = "{}"

[lib]
crate-type = ["cdylib"]

[dependencies]
agistack-plugin-sdk = {sdk}

[workspace]
"#,
                env!("CARGO_PKG_RUST_VERSION")
            );
            write(dir, "backend/Cargo.toml", cargo)?;
            write(dir, "backend/src/lib.rs", GUEST)?;
        }
        "ts-fullstack" => {
            let pkg = json!({
                "name":format!("{id}-backend"), "private":true,"type":"module",
                "dependencies":{"@agistack/plugin-sdk":env!("CARGO_PKG_VERSION")}
            });
            write(dir, "backend/package.json", pkg.to_string())?;
            write(dir, "backend/src/index.ts", JS)?;
        }
        _ => {}
    }
    if backend {
        manifest
            .push_str("\n[[routes]]\nmethod = \"GET\"\npath = \"/hello\"\nauth = \"required\"\n");
    }
    let mut permissions = Vec::new();
    if backend || template == "ui-only" {
        ui(dir, id, !backend)?;
        permissions.extend(["ui:view", "ui:client_module"]);
        if backend {
            permissions.push("route:register:/hello");
        }
        manifest.push_str(
            r#"
[assets]
ui_dir = "ui"

[ui]
isolation = "sandbox"

[[ui.views]]
id = "hello"
title = "Hello"
renderer = "client_module"
entry = "ui/client.mjs"
"#,
        );
    } else if template == "mcp-bundle" {
        permissions.extend([
            "event:request:mcp.server.connect",
            "event:request:mcp.server.disconnect",
        ]);
    } else {
        permissions.push("ui:slot:settings.section");
        manifest.push_str(
            r#"
[[ui.slots]]
slot = "settings.section"
id = "welcome"
title = "Welcome"
description = "This plugin is active."
renderer = "declarative"
"#,
        );
    }
    manifest.push_str(&format!(
        "\n[permissions]\nrequired = {}\n",
        json!(permissions)
    ));
    for (lang, desc) in [
        ("en", "An AGI Stack plugin"),
        ("zh-CN", "一个 AGI Stack 插件"),
    ] {
        let data =
            json!({"meta":{"title":id,"description":desc,"detail":"docs/DETAIL.md"},"ui":{}});
        write(dir, &format!("locale/{lang}.json"), data.to_string())?;
    }
    let mut details = format!("# {id}\n\nRun `agistack-host plugin check . --strict` and `agistack-host plugin pack . --out-dir dist` from this directory.\n");
    if template == "mcp-bundle" {
        details.push_str(
            "\nReplace the example URL with your MCP server before setting `enabled = true`.\n",
        );
    }
    if process {
        details.push_str(&format!(
            "\nKeep `agistack-plugin-host` beside `agistack-host`. The CLI builds Wasm with `--no-default-features`. Sign `dist/{id}-0.1.0.agipkg` with a trusted publisher key before installation. Open **Hello** and choose **Say hello** to start the worker with an authenticated `GET /api/v1/p/{id}/hello`.\n"
        ));
    }
    write(dir, "docs/DETAIL.md", details)?;
    write(
        dir,
        ".gitignore",
        "node_modules/\ntarget/\ndist/\n*.agipkg\n",
    )?;
    write(dir, "agistack-plugin.toml", manifest)
}
