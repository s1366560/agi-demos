//! Bind platform resources to scoped, separately activated guest services.
use std::sync::Arc;

use agistack_cua_plugin::{CuaFactory, CuaImageStore};
use agistack_mcp_plugin::McpClientFactory;
use agistack_memory_graph_plugin::MemoryGraphFactory;
use agistack_plugins::PluginManager;
use agistack_ptc_wasm_plugin::PtcWasmFactory;
use agistack_skills_rules_plugin::SkillsRulesFactory;
use agistack_tools_workspace::WorkspaceToolsFactory;

use super::{workspace_sync::WorkspaceAdapter, PackagedPluginsInput};

pub(super) fn register(manager: &Arc<PluginManager>, input: &PackagedPluginsInput) {
    let kernel = manager.kernel();
    let mut memory = MemoryGraphFactory::new(
        input.memories.clone(),
        input.graph.clone(),
        input.vectors.clone(),
        input.embedder.clone(),
    );
    if let Some(resolver) = &input.memory_resolver {
        memory = memory.with_memory_resolver(resolver.clone());
    }
    kernel.register_guest_service("memory-graph", Arc::new(memory));
    kernel.register_guest_service(
        "ptc-wasm",
        Arc::new(PtcWasmFactory::new(input.ptc_runtime.clone())),
    );
    let mut cua = CuaFactory::new(
        input.data_dir.join("cua_permissions.json"),
        input.ptc_runtime.clone(),
    );
    if input.runtime_profile == "desktop" {
        if let Some(attachments) = input.harness.attachments().cloned() {
            // Only expose the write operation. The host assigns the attachment ID.
            let save: CuaImageStore = Arc::new(move |session, mime, bytes| {
                let filename = match mime {
                    "image/jpeg" => "screenshot.jpg",
                    _ => "screenshot.png",
                };
                attachments
                    .save_bytes(session, filename, mime, bytes)
                    .map(|meta| meta.id)
            });
            cua = cua.with_image_store(Some(save));
        }
    }
    kernel.register_guest_service("cua", Arc::new(cua));
    kernel.register_guest_service(
        "mcp",
        Arc::new(McpClientFactory::new(
            input.data_dir.join("mcp_servers.json"),
        )),
    );
    let root = super::dev_workspace_registry::canonicalize_or_keep(&input.workspace_root);
    kernel.register_guest_service(
        "skills-rules",
        Arc::new(SkillsRulesFactory::new(
            root.clone(),
            Arc::new(WorkspaceAdapter),
        )),
    );
    let tools = WorkspaceToolsFactory::new(
        Arc::new(WorkspaceAdapter),
        root,
        input.default_sandbox_backend.clone(),
        input.default_sandbox_mode,
        input.default_allow_network,
        input.default_timeout_ms,
        input.default_docker_image.clone(),
    )
    .with_enforce_docker(input.enforce_docker_sandbox)
    .with_docker_hardening(input.docker_hardening.clone());
    kernel.register_guest_service("tools-workspace", Arc::new(tools));
}
