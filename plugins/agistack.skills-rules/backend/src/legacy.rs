//! The first parallel guest uses a two-tool policy. Keep its interpreter and
//! workspace view separate from the single-tool guest and its dynamic providers.

use super::*;
use crate::catalog::{read_text, MAX_SKILL_BYTES};
use agistack_agent_runtime_contracts::tool_invoke_topic;
use std::path::{Component, Path};

pub(super) fn supports(version: &str) -> bool {
    matches!(version, "0.3.0" | "0.3.1" | "0.3.2" | "0.3.3")
}

const LOAD: &str = "load_skill";
const RESOURCE: &str = "read_skill_resource";

/// The kernel compares the package to this contract before binding the service.
/// Reconstruct the old tool grants and event declarations together, in wire order.
pub(super) fn contract(version: &str) -> Option<PluginManifestV2> {
    if !supports(version) && version != "0.3.4" {
        return None;
    }
    let mut old = crate::manifest();
    old.version = version.into();
    // These historical packages predate host notifications and isolation.
    old.ui.notifications = None;
    old.ui.isolation = None;
    old.permissions.optional.retain(|p| p != "ui:notify");
    // The original single-tool release predates the standalone settings
    // view and the client-visible skill change notifications.
    old.permissions.required.retain(|grant| grant != "ui:view");
    old.ui.settings_view = None;
    old.settings = Default::default();
    if version == "0.3.4" {
        old.events
            .publishes
            .iter_mut()
            .find(|e| e.topic == "skills.changed")?
            .client_visible = false;
        return Some(old);
    }
    old.provides.retain(|p| !p.starts_with("tool:"));
    old.provides
        .extend([LOAD, RESOURCE].map(|name| format!("tool:{name}")));
    old.routes.retain(|r| {
        matches!(
            (r.method.as_str(), r.path.as_str()),
            ("GET", "/skills" | "/rules") | ("PUT", "/skills/{name}") | ("POST", "/reload")
        )
    });
    old.permissions.declares.first_mut()?.description = "Enable or disable workspace skills".into();
    old.events.publishes.clear();
    old.events.subscribes.retain(|s| {
        matches!(
            s.topic.as_str(),
            "workspace.switched"
                | "workspace.reload"
                | "host.plugin.activated"
                | "host.plugin.deactivated"
        )
    });
    old.events
        .intercepts
        .retain(|i| matches!(i.topic.as_str(), "prompt.assemble" | "tools.catalog"));
    for intercept in &mut old.events.intercepts {
        if intercept.topic == "tools.catalog" {
            intercept.priority = 25;
            intercept.description = "Advertise load_skill and read_skill_resource tools".into();
        } else {
            intercept.description = "Provide turn-scoped project rules and skills".into();
        }
    }
    old.events.handles.retain(|h| {
        matches!(
            h.topic.as_str(),
            "skills.mount_dir" | "skills.unmount_dir" | "rules.mount_dir" | "rules.unmount_dir"
        )
    });
    let handler = old.events.handles.first()?.clone();
    old.events.handles.splice(
        0..0,
        [LOAD, RESOURCE].map(|name| {
            let mut h = handler.clone();
            h.topic = tool_invoke_topic(name);
            h
        }),
    );
    old.permissions.required.retain(|p| {
        !p.starts_with("event:handle:")
            && !p.starts_with("event:publish:")
            && !matches!(
                p.as_str(),
                "event:intercept:agent.pre_step"
                    | "event:subscribe:skills.provider.invalidate"
                    | "event:subscribe:workspace.file_mutated"
            )
    });
    let pos = old
        .permissions
        .required
        .iter()
        .position(|p| p == "event:subscribe:workspace.switched")?;
    old.permissions.required.splice(
        pos..pos,
        old.events
            .handles
            .iter()
            .map(|h| format!("event:handle:{}", h.topic)),
    );
    Some(old)
}

pub(super) fn enabled(manifest: &PluginManifestV2) -> RuntimeResult<bool> {
    if !manifest.provides.iter().any(|p| p == "tool:load_skill") && !supports(&manifest.version) {
        return Ok(false);
    }
    // A serial or relabelled guest must not run the two-tool stream adapter.
    if manifest.runtime.parallel
        && contract(&manifest.version).is_some_and(|old| {
            manifest.permissions == old.permissions
                && manifest.provides == old.provides
                && manifest.events == old.events
                && manifest.routes == old.routes
        })
    {
        Ok(true)
    } else {
        Err(RuntimeError::Other("invalid legacy skills contract".into()))
    }
}

pub(super) async fn view(
    api: &ScopedHostApi,
    skills: &SkillCatalog,
    mounts: &Mounts,
    p: &PrincipalContext,
    roots: &[PathBuf],
) -> (SkillCatalog, u64) {
    let settings = skills.overrides.load_for_tenant(api, &p.tenant_id).await;
    let catalog = skills.legacy_view(
        roots,
        mounts.skill_dirs(api),
        &settings.toggles,
        api.runtime_profile().eq_ignore_ascii_case("cloud"),
    );
    (catalog, settings.revision)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    name: String,
    path: Option<String>,
}

fn invalid() -> RuntimeError {
    RuntimeError::Other("invalid skill or bundled resource".into())
}

pub(super) fn resource(root: &Path, path: &str) -> RuntimeResult<String> {
    let rel = Path::new(path);
    if !rel.components().all(|c| matches!(c, Component::Normal(_)))
        || root.canonicalize().ok().as_deref() != Some(root)
    {
        return Err(invalid());
    }
    let target = root.join(rel);
    if target.canonicalize().ok().as_deref() != Some(target.as_path()) {
        return Err(invalid());
    }
    read_text(&target, MAX_SKILL_BYTES, false)
        .map(|(s, _)| s)
        .map_err(|_| invalid())
}

pub(super) async fn prompt_skills(
    api: &ScopedHostApi,
    skills: &SkillCatalog,
    mounts: &Mounts,
    p: &PrincipalContext,
    roots: &[PathBuf],
) -> Vec<Value> {
    view(api, skills, mounts, p, roots)
        .await
        .0
        .list()
        .into_iter()
        .filter(|s| s.enabled && s.invocation.model_invocable)
        .map(|s| json!({"name":s.name, "description":s.description}))
        .collect()
}

async fn invoke(
    api: &ScopedHostApi,
    principal: &PrincipalContext,
    catalog: SkillCatalog,
    tool: &str,
    args: Args,
) -> RuntimeResult<Value> {
    let def = catalog
        .load_fresh_definition(&args.name, true, false)
        .map_err(|_| invalid())?;
    let output = match (tool, args.path) {
        (LOAD, None) => {
            let instructions =
                provider::policy(api, principal, "skills.instructions", json!(def.content)).await?;
            let instructions = instructions.as_str().ok_or_else(invalid)?;
            let detail = catalog.load_detail(&args.name, 0).ok_or_else(invalid)?;
            json!({
                "name": args.name,
                "description": def.summary.description,
                "allowed_tools": def.summary.allowed_tools,
                "resources": detail.summary.resources,
                "instructions": instructions,
            })
            .to_string()
        }
        (RESOURCE, Some(path)) => {
            let record = catalog.get_record(&args.name).ok_or_else(invalid)?;
            let SkillOrigin::LocalFile {
                root_dir: Some(root),
                ..
            } = record.origin
            else {
                return Err(invalid());
            };
            resource(&root, &path)?
        }
        _ => return Err(invalid()),
    };
    Ok(json!({"output":output}))
}

impl SkillsRulesPlugin {
    pub(super) fn register_legacy_tools(
        &self,
        host: &ScopedHostApi,
        cloud: bool,
    ) -> RuntimeResult<()> {
        provider::register_catalog(host, 25, &[LOAD, RESOURCE])?;
        for tool in [LOAD, RESOURCE] {
            let api = host.clone();
            let skills = self.skills.clone();
            let rules = self.rules.clone();
            let mounts = self.mounts.clone();
            host.events_handle(
                tool_invoke_topic(tool),
                Arc::new(move |env| {
                    let api = api.clone();
                    let skills = skills.clone();
                    let rules = rules.clone();
                    let mounts = mounts.clone();
                    Box::pin(async move {
                        let (env, roots) = agistack_harness::event_bridge::resolve_tool_roots(
                            env,
                            rules.workspace_roots(),
                            cloud,
                        )
                        .await?;
                        let principal = env.to_principal();
                        let input = env.payload.get("arguments").unwrap_or(&env.payload);
                        let args = serde_json::from_value(input.clone()).map_err(|_| invalid())?;
                        let (catalog, _) = view(&api, &skills, &mounts, &principal, &roots).await;
                        invoke(&api, &principal, catalog, tool, args).await
                    })
                }),
            )?;
        }
        Ok(())
    }
}
