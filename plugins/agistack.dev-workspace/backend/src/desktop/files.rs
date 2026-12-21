//! Bind directory and Git operations to the chosen root before dispatch.
use super::*;
use agistack_plugin_sdk::native::PrincipalContext;

fn select_root<P: DesktopPort>(
    state: &RwLock<WorkspaceRegistryState<P>>,
    selected: Option<&str>,
    revision: Option<u32>,
    writing: bool,
) -> Result<PathBuf, PluginHttpResponse> {
    let state = state
        .read()
        .map_err(|_| PluginHttpResponse::error(500, "workspace lock poisoned"))?;
    if revision.is_some_and(|v| v != state.revision()) {
        return Err(PluginHttpResponse::error(409, "workspace revision changed"));
    }
    choose_root::<P>(&state.active_roots(), selected, writing)
}

fn git_root<P: DesktopPort>(
    state: &RwLock<WorkspaceRegistryState<P>>,
    principal: &PrincipalContext,
    workspace_id: Option<&str>,
    selected: Option<&str>,
    revision: Option<u32>,
    writing: bool,
) -> Result<PathBuf, PluginHttpResponse> {
    let Some(id) = workspace_id else {
        return select_root(state, selected, revision, writing);
    };
    if !principal.is_platform_superadmin() || principal.tenant_id != "default" {
        return Err(PluginHttpResponse::error(
            403,
            "workspace selection unavailable",
        ));
    }
    if selected.is_none() || revision.is_none() {
        return Err(PluginHttpResponse::error(
            400,
            "folder_root and revision required",
        ));
    }
    let registry = state
        .read()
        .map_err(|_| PluginHttpResponse::error(503, "workspace unavailable"))?;
    if revision != Some(registry.revision()) {
        return Err(PluginHttpResponse::error(409, "workspace revision changed"));
    }
    let roots = registry
        .profile_roots(id)
        .ok_or_else(|| PluginHttpResponse::error(403, "workspace is not available"))?;
    choose_root::<P>(roots, selected, writing)
}

fn choose_root<P: DesktopPort>(
    roots: &[PathBuf],
    selected: Option<&str>,
    writing: bool,
) -> Result<PathBuf, PluginHttpResponse> {
    let root = match selected {
        Some(folder) => roots
            .iter()
            .find(|root| root.as_path() == std::path::Path::new(folder))
            .ok_or_else(|| PluginHttpResponse::error(403, "folder not mounted"))?,
        None if writing && roots.len() != 1 => {
            return Err(PluginHttpResponse::error(400, "folder_root required"))
        }
        None => roots
            .first()
            .ok_or_else(|| PluginHttpResponse::error(503, "workspace unavailable"))?,
    };
    P::mounted(root).map_err(|msg| PluginHttpResponse::error(403, msg))?;
    Ok(root.clone())
}

fn within(root: &std::path::Path, relative: &str) -> Result<String, PluginHttpResponse> {
    let canon = root
        .join(relative)
        .canonicalize()
        .map_err(|_| PluginHttpResponse::error(400, "directory unavailable"))?;
    if !canon.starts_with(root) {
        return Err(PluginHttpResponse::error(
            403,
            "directory outside selected root",
        ));
    }
    Ok(canon.to_string_lossy().into_owned())
}

impl<P: DesktopPort> DevWorkspacePlugin<P> {
    pub(super) fn register_files(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        {
            let st = Arc::clone(&self.state);
            let api = host.clone();
            host.routes_register(
                "GET",
                "/fs/list",
                route_handler(move |req| {
                    let s = Arc::clone(&st);
                    let api = api.clone();
                    async move {
                        let path = req.query_param("path");
                        let (_, show_hidden) = match crate::adapter::query(&api, &req).await {
                            Ok(value) => value,
                            Err(error) => return error,
                        };
                        let selected = req.query_param("folder_root");
                        let restricted = req.query_param("session_id").is_some()
                            || req.query_param("selection").is_some();
                        let result = if restricted {
                            scoped_roots::<P>(&s, &api, &req)
                                .await
                                .and_then(|roots| choose_root::<P>(&roots, selected, false))
                        } else {
                            select_root(&s, selected, None, false)
                        };
                        let root = match result {
                            Ok(root) => root,
                            Err(resp) => return resp,
                        };
                        let directory = if restricted
                            || selected.is_some()
                            || !req.principal.is_platform_superadmin()
                        {
                            match within(&root, path.unwrap_or(".")) {
                                Ok(path) => Some(path),
                                Err(resp) => return resp,
                            }
                        } else {
                            path.map(String::from)
                        };
                        match list_directory(directory.as_deref(), &root, show_hidden) {
                            Ok(mut resp) => {
                                if selected.is_some() {
                                    for entry in &mut resp.entries {
                                        let Ok(relative) =
                                            std::path::Path::new(&entry.path).strip_prefix(&root)
                                        else {
                                            return PluginHttpResponse::error(
                                                403,
                                                "directory outside selected root",
                                            );
                                        };
                                        entry.path = relative.to_string_lossy().replace('\\', "/");
                                        entry.folder_root =
                                            Some(root.to_string_lossy().into_owned());
                                    }
                                }
                                PluginHttpResponse::ok_json(&resp)
                            }
                            Err(msg) => PluginHttpResponse::error(400, msg),
                        }
                    }
                }),
            )?;
        }
        {
            let state = self.state.clone();
            let serial = self.mutations.clone();
            let api = host.clone();
            host.routes_register(
                "POST",
                "/fs/mkdir",
                route_handler(move |req| {
                    let state = state.clone();
                    let serial = serial.clone();
                    let api = api.clone();
                    async move {
                        let _lock = serial.write().await;
                        if !api.is_current() {
                            return PluginHttpResponse::error(409, "workspace replaced");
                        }
                        let body: CreateDirectoryRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let parent = if body.picker == Some(true) {
                            if !req.principal.is_platform_superadmin()
                                || req.principal.tenant_id != "default"
                                || body.folder_root.is_some()
                                || body.revision.is_none()
                            {
                                return PluginHttpResponse::error(
                                    403,
                                    "desktop picker unavailable",
                                );
                            }
                            if let Err(resp) = select_root(&state, None, body.revision, false) {
                                return resp;
                            }
                            let path = std::path::Path::new(&body.parent);
                            if !path.is_absolute()
                                || path.canonicalize().as_deref().ok() != Some(path)
                            {
                                return PluginHttpResponse::error(400, "invalid picker directory");
                            }
                            let mounts = match checked_roots(&state) {
                                Ok(roots) => roots,
                                Err(resp) => return resp,
                            };
                            if mounts.iter().any(|root| path.starts_with(root)) {
                                return PluginHttpResponse::error(400, "folder_root required");
                            }
                            body.parent
                        } else {
                            let root = match select_root(
                                &state,
                                body.folder_root.as_deref(),
                                body.revision,
                                true,
                            ) {
                                Ok(root) => root,
                                Err(resp) => return resp,
                            };
                            match within(&root, &body.parent) {
                                Ok(path) => path,
                                Err(resp) => return resp,
                            }
                        };
                        match create_directory(&parent, &body.name) {
                            Ok(path) => PluginHttpResponse::ok_json(&json!({ "path": path })),
                            Err(msg) => PluginHttpResponse::error(400, msg),
                        }
                    }
                }),
            )?;
        }
        {
            let state = self.state.clone();
            let serial = self.mutations.clone();
            host.routes_register(
                "GET",
                "/worktrees",
                route_handler(move |req| {
                    let state = state.clone();
                    let serial = serial.clone();
                    async move {
                        let _lock = serial.read().await;
                        let options = req.query_param("view") == Some("options");
                        let revision = req.query_param("revision").map(|v| v.parse().unwrap_or(0));
                        let root = match git_root(
                            &state,
                            &req.principal,
                            req.query_param("workspace_id"),
                            req.query_param("folder_root"),
                            revision,
                            false,
                        ) {
                            Ok(path) => path,
                            Err(resp) => return resp,
                        };
                        if options {
                            return match tokio::task::spawn_blocking(move || P::git_options(root))
                                .await
                            {
                                Ok(Ok(value)) => PluginHttpResponse::ok_json(&value),
                                Ok(Err((status, msg))) => PluginHttpResponse::error(status, msg),
                                Err(e) => PluginHttpResponse::error(
                                    500,
                                    format!("Git options unavailable: {e}"),
                                ),
                            };
                        }
                        match tokio::task::spawn_blocking(move || P::list_worktrees(root)).await {
                            Ok(Ok(list)) => PluginHttpResponse::ok_json(&list),
                            Ok(Err(e)) => PluginHttpResponse::error(500, e.to_string()),
                            Err(e) => {
                                PluginHttpResponse::error(500, format!("worktree task failed: {e}"))
                            }
                        }
                    }
                }),
            )?;
        }
        {
            let state = self.state.clone();
            let serial = self.mutations.clone();
            let api = host.clone();
            host.routes_register(
                "POST",
                "/worktrees",
                route_handler(move |req| {
                    let state = state.clone();
                    let serial = serial.clone();
                    let api = api.clone();
                    async move {
                        let body: CreateWorktreeRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let _lock = serial.write().await;
                        if !api.is_current() {
                            return PluginHttpResponse::error(409, "workspace replaced");
                        }
                        if body.mode.is_some()
                            && (body.folder_root.is_none() || body.revision.is_none())
                        {
                            return PluginHttpResponse::error(
                                400,
                                "folder_root and revision required",
                            );
                        }
                        let root = match git_root(
                            &state,
                            &req.principal,
                            body.workspace_id.as_deref(),
                            body.folder_root.as_deref(),
                            body.revision,
                            true,
                        ) {
                            Ok(path) => path,
                            Err(resp) => return resp,
                        };
                        match tokio::task::spawn_blocking(move || P::create_worktree(root, body))
                            .await
                        {
                            Ok(Ok(info)) => PluginHttpResponse::ok_json(&info),
                            Ok(Err((status, msg))) => PluginHttpResponse::error(status, msg),
                            Err(e) => {
                                PluginHttpResponse::error(500, format!("worktree task failed: {e}"))
                            }
                        }
                    }
                }),
            )?;
        }
        {
            let state = self.state.clone();
            let serial = self.mutations.clone();
            let api = host.clone();
            host.routes_register(
                "DELETE",
                "/worktrees",
                route_handler(move |req| {
                    let state = state.clone();
                    let serial = serial.clone();
                    let api = api.clone();
                    async move {
                        let path = req.query_param("path").unwrap_or("").trim().to_string();
                        if path.is_empty() {
                            return PluginHttpResponse::error(400, "missing path query param");
                        }
                        let _lock = serial.write().await;
                        if !api.is_current() {
                            return PluginHttpResponse::error(409, "workspace replaced");
                        }
                        let revision = req.query_param("revision").map(|r| r.parse().unwrap_or(0));
                        let root = match select_root(
                            &state,
                            req.query_param("folder_root"),
                            revision,
                            true,
                        ) {
                            Ok(path) => path,
                            Err(resp) => return resp,
                        };
                        let path_for_task = path.clone();
                        match tokio::task::spawn_blocking(move || {
                            P::remove_worktree(root, &path_for_task)
                        })
                        .await
                        {
                            Ok(Ok(())) => PluginHttpResponse::ok_json(&json!({ "removed": path })),
                            Ok(Err(e)) => PluginHttpResponse::error(400, e.to_string()),
                            Err(e) => {
                                PluginHttpResponse::error(500, format!("worktree task failed: {e}"))
                            }
                        }
                    }
                }),
            )?;
        }
        Ok(())
    }
}
