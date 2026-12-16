//! Portable `wasm32-unknown-unknown` guest for `agistack.skills-rules`.
//! Discovers `SKILL.md` skills and `AGENTS.md` / `.agistack/rules/*.md` project
//! rules through the read-only confined `host.fs.catalog` seam and persists
//! mounted plugin directories and skill enable/disable overrides in KV.

use std::collections::{BTreeMap, BTreeSet};

use agistack_agent_runtime_contracts::{
    tool_invoke_topic, TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG,
};
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
};
use agistack_skills_rules_contracts::{
    TOPIC_RULES_MOUNT_DIR, TOPIC_RULES_UNMOUNT_DIR, TOPIC_SKILLS_MOUNT_DIR,
    TOPIC_SKILLS_UNMOUNT_DIR,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const PLUGIN_ID: &str = "agistack.skills-rules";
const TOPIC_HOST_FS_CATALOG: &str = "host.fs.catalog";
const KEY_DISABLED_SKILLS: &str = "disabled_skills:v1";
const KEY_MOUNTED_SKILLS: &str = "mounted_skills:v1";
const KEY_MOUNTED_RULES: &str = "mounted_rules:v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiscoveredSkill {
    name: String,
    description: String,
    root: String,
    rel_path: String,
    dir_prefix: String,
    enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiscoveredRule {
    path: String,
    root: String,
    rel_path: String,
    content: String,
}

fn json_resp(status: u16, val: &Value) -> Result<PluginHttpResponse, PluginError> {
    Ok(PluginHttpResponse {
        status,
        headers: [("content-type".into(), "application/json".into())].into(),
        body: serde_json::to_vec(val).map_err(|e| PluginError::new("encoding", e.to_string()))?,
    })
}

async fn load_string_map(host: &GuestHostApi, key: &str) -> BTreeMap<String, String> {
    host.storage_get(key)
        .await
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

async fn load_disabled_set(host: &GuestHostApi) -> BTreeSet<String> {
    host.storage_get(KEY_DISABLED_SKILLS)
        .await
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

async fn active_workspace_roots(host: &GuestHostApi) -> Vec<String> {
    if let Ok(snap) = host.events_request("workspace.snapshot", json!({})).await {
        if let Some(arr) = snap.get("roots").and_then(Value::as_array) {
            let roots: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if !roots.is_empty() {
                return roots;
            }
        }
    }
    if let Ok(def) = host
        .events_request(TOPIC_HOST_FS_CATALOG, json!({ "action": "default_root" }))
        .await
    {
        if let Some(root) = def
            .get("root")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return vec![root.to_string()];
        }
    }
    Vec::new()
}

fn parse_skill_frontmatter(raw: &str, fallback_name: &str) -> (String, String) {
    let mut name = fallback_name.to_string();
    let mut description = String::new();
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix("---") {
        if let Some(end_idx) = rest.find("\n---") {
            for line in rest[..end_idx].lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let key = k.trim();
                    let val = v.trim().trim_matches('"').trim_matches('\'');
                    if key == "name" && !val.is_empty() {
                        name = val.to_string();
                    } else if key == "description" && !val.is_empty() {
                        description = val.to_string();
                    }
                }
            }
        }
    }
    (name, description)
}

async fn discover_skills(host: &GuestHostApi) -> Vec<DiscoveredSkill> {
    let mut roots = active_workspace_roots(host).await;
    for dir in load_string_map(host, KEY_MOUNTED_SKILLS)
        .await
        .into_values()
    {
        if !roots.contains(&dir) {
            roots.push(dir);
        }
    }
    if roots.is_empty() {
        return Vec::new();
    }
    let disabled = load_disabled_set(host).await;
    let Ok(listed) = host
        .events_request(
            TOPIC_HOST_FS_CATALOG,
            json!({ "action": "list_files", "roots": roots, "max_depth": 4, "extensions": ["md"] }),
        )
        .await
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in listed
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let root = item.get("root").and_then(Value::as_str).unwrap_or("");
        let rel = item.get("rel_path").and_then(Value::as_str).unwrap_or("");
        if !rel.ends_with("SKILL.md") {
            continue;
        }
        let dir_prefix = rel
            .rsplit_once('/')
            .map(|(d, _)| d.to_string())
            .unwrap_or_default();
        let fallback_name = dir_prefix
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("skill");
        let content = host
            .events_request(
                TOPIC_HOST_FS_CATALOG,
                json!({ "action": "read_file", "root": root, "rel_path": rel, "max_bytes": 4096 }),
            )
            .await
            .ok()
            .and_then(|v| v.get("content").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        let (name, description) = parse_skill_frontmatter(&content, fallback_name);
        let enabled = !disabled.contains(&name);
        out.push(DiscoveredSkill {
            name,
            description,
            root: root.to_string(),
            rel_path: rel.to_string(),
            dir_prefix,
            enabled,
        });
    }
    out
}

async fn discover_rules(host: &GuestHostApi) -> Vec<DiscoveredRule> {
    let mut roots = active_workspace_roots(host).await;
    let mounted = load_string_map(host, KEY_MOUNTED_RULES).await;
    for dir in mounted.values() {
        if !roots.contains(dir) {
            roots.push(dir.clone());
        }
    }
    if roots.is_empty() {
        return Vec::new();
    }
    let Ok(listed) = host
        .events_request(
            TOPIC_HOST_FS_CATALOG,
            json!({ "action": "list_files", "roots": roots, "max_depth": 3, "extensions": ["md"] }),
        )
        .await
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in listed
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let root = item.get("root").and_then(Value::as_str).unwrap_or("");
        let rel = item.get("rel_path").and_then(Value::as_str).unwrap_or("");
        let is_rule = rel == "AGENTS.md"
            || rel.starts_with(".agistack/rules/")
            || mounted.values().any(|d| d == root);
        if !is_rule {
            continue;
        }
        if let Ok(read) = host
            .events_request(
                TOPIC_HOST_FS_CATALOG,
                json!({ "action": "read_file", "root": root, "rel_path": rel, "max_bytes": 65536 }),
            )
            .await
        {
            if let Some(content) = read.get("content").and_then(Value::as_str) {
                out.push(DiscoveredRule {
                    path: format!("{root}/{rel}"),
                    root: root.to_string(),
                    rel_path: rel.to_string(),
                    content: content.to_string(),
                });
            }
        }
    }
    out
}

fn tool_definitions_json() -> Vec<Value> {
    vec![
        json!({
            "plugin_id": PLUGIN_ID,
            "name": "load_skill",
            "description": "Load the full SKILL.md instructions for a discovered skill by name.",
            "input_schema": {
                "type": "object",
                "required": ["name"],
                "properties": { "name": { "type": "string", "minLength": 1 } }
            },
            "read_only": true,
            "mutating": false,
            "elevated": false
        }),
        json!({
            "plugin_id": PLUGIN_ID,
            "name": "read_skill_resource",
            "description": "Read a supporting resource file inside a discovered skill directory.",
            "input_schema": {
                "type": "object",
                "required": ["name", "path"],
                "properties": {
                    "name": { "type": "string", "minLength": 1 },
                    "path": { "type": "string", "minLength": 1 }
                }
            },
            "read_only": true,
            "mutating": false,
            "elevated": false
        }),
    ]
}

#[agistack_plugin(SkillsRulesGuestFactory)]
#[derive(Default)]
pub struct SkillsRulesGuest;

#[async_trait(?Send)]
impl AgiStackPlugin for SkillsRulesGuest {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&mut self, _host: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }

    async fn handle_route(
        &self,
        req: PluginHttpRequest,
        host: &GuestHostApi,
    ) -> Result<PluginHttpResponse, PluginError> {
        let path = req.relative_path.as_str();
        match (req.method.as_str(), path) {
            ("GET", "/skills") => {
                let skills = discover_skills(host).await;
                json_resp(200, &json!(skills))
            }
            ("PUT", p) if p.starts_with("/skills/") => {
                let name = p.trim_start_matches("/skills/");
                let body: Value = serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
                let enabled = body.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                let mut disabled = load_disabled_set(host).await;
                if enabled {
                    disabled.remove(name);
                } else {
                    disabled.insert(name.to_string());
                }
                host.storage_set(KEY_DISABLED_SKILLS, json!(disabled))
                    .await?;
                json_resp(200, &json!({ "name": name, "enabled": enabled }))
            }
            ("GET", "/rules") => {
                let rules = discover_rules(host).await;
                json_resp(200, &json!(rules))
            }
            ("POST", "/reload") => {
                let skills = discover_skills(host).await;
                let rules = discover_rules(host).await;
                json_resp(
                    200,
                    &json!({ "skills": skills.len(), "rules": rules.len(), "reloaded": true }),
                )
            }
            _ => Ok(PluginHttpResponse::not_found()),
        }
    }

    async fn handle_event(
        &self,
        mut env: EventEnvelope,
        host: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        if env.topic == TOPIC_TOOLS_CATALOG {
            let mut tools = env
                .payload
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for def in tool_definitions_json() {
                let name = def.get("name").and_then(Value::as_str).unwrap_or_default();
                if !tools
                    .iter()
                    .any(|t| t.get("name").and_then(Value::as_str) == Some(name))
                {
                    tools.push(def);
                }
            }
            env.payload["tools"] = Value::Array(tools);
            return Ok(env.payload);
        }

        if env.topic == TOPIC_PROMPT_ASSEMBLE {
            if env.payload.get("phase").and_then(Value::as_str) == Some("system_prompt") {
                let mut sections = env
                    .payload
                    .get("sections")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for rule in discover_rules(host).await {
                    sections.push(Value::String(format!(
                        "# Project Rule ({})\n{}",
                        rule.rel_path, rule.content
                    )));
                }
                let skills: Vec<String> = discover_skills(host)
                    .await
                    .into_iter()
                    .filter(|s| s.enabled)
                    .map(|s| format!("- {}: {}", s.name, s.description))
                    .collect();
                if !skills.is_empty() {
                    sections.push(Value::String(format!(
                        "# Available Skills (call load_skill)\n{}",
                        skills.join("\n")
                    )));
                }
                env.payload["sections"] = Value::Array(sections);
            }
            return Ok(env.payload);
        }

        if env.topic == TOPIC_SKILLS_MOUNT_DIR {
            let pid = env
                .payload
                .get("plugin_id")
                .and_then(Value::as_str)
                .unwrap_or(&env.source_plugin)
                .to_string();
            let dir = env
                .payload
                .get("dir")
                .and_then(Value::as_str)
                .ok_or_else(|| PluginError::new("bad_request", "missing dir"))?
                .to_string();
            let mut map = load_string_map(host, KEY_MOUNTED_SKILLS).await;
            map.insert(pid, dir);
            host.storage_set(KEY_MOUNTED_SKILLS, json!(map)).await?;
            return Ok(json!({ "mounted": true }));
        }
        if env.topic == TOPIC_SKILLS_UNMOUNT_DIR {
            let pid = env
                .payload
                .get("plugin_id")
                .and_then(Value::as_str)
                .unwrap_or(&env.source_plugin);
            let mut map = load_string_map(host, KEY_MOUNTED_SKILLS).await;
            map.remove(pid);
            host.storage_set(KEY_MOUNTED_SKILLS, json!(map)).await?;
            return Ok(json!({ "unmounted": true }));
        }
        if env.topic == TOPIC_RULES_MOUNT_DIR {
            let pid = env
                .payload
                .get("plugin_id")
                .and_then(Value::as_str)
                .unwrap_or(&env.source_plugin)
                .to_string();
            let dir = env
                .payload
                .get("dir")
                .and_then(Value::as_str)
                .ok_or_else(|| PluginError::new("bad_request", "missing dir"))?
                .to_string();
            let mut map = load_string_map(host, KEY_MOUNTED_RULES).await;
            map.insert(pid, dir);
            host.storage_set(KEY_MOUNTED_RULES, json!(map)).await?;
            return Ok(json!({ "mounted": true }));
        }
        if env.topic == TOPIC_RULES_UNMOUNT_DIR {
            let pid = env
                .payload
                .get("plugin_id")
                .and_then(Value::as_str)
                .unwrap_or(&env.source_plugin);
            let mut map = load_string_map(host, KEY_MOUNTED_RULES).await;
            map.remove(pid);
            host.storage_set(KEY_MOUNTED_RULES, json!(map)).await?;
            return Ok(json!({ "unmounted": true }));
        }

        let args = env
            .payload
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));

        if env.topic == tool_invoke_topic("load_skill") {
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| PluginError::new("bad_request", "missing skill name"))?;
            let skill = discover_skills(host)
                .await
                .into_iter()
                .find(|s| s.name == name && s.enabled)
                .ok_or_else(|| {
                    PluginError::new("not_found", format!("skill '{name}' not found"))
                })?;
            let read = host
                .events_request(
                    TOPIC_HOST_FS_CATALOG,
                    json!({ "action": "read_file", "root": skill.root, "rel_path": skill.rel_path }),
                )
                .await?;
            let content = read
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return Ok(json!({ "output": content }));
        }

        if env.topic == tool_invoke_topic("read_skill_resource") {
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| PluginError::new("bad_request", "missing skill name"))?;
            let resource = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| PluginError::new("bad_request", "missing resource path"))?;
            let skill = discover_skills(host)
                .await
                .into_iter()
                .find(|s| s.name == name && s.enabled)
                .ok_or_else(|| {
                    PluginError::new("not_found", format!("skill '{name}' not found"))
                })?;
            let rel_path = if skill.dir_prefix.is_empty() {
                resource.to_string()
            } else {
                format!("{}/{}", skill.dir_prefix, resource.trim_start_matches('/'))
            };
            let read = host
                .events_request(
                    TOPIC_HOST_FS_CATALOG,
                    json!({ "action": "read_file", "root": skill.root, "rel_path": rel_path }),
                )
                .await?;
            let content = read
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return Ok(json!({ "output": content }));
        }

        Ok(Value::Null)
    }
}
