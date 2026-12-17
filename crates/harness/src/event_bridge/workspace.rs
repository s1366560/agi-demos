//! Keep the ordered grant off the event bus. Only the digest and legacy
//! primary path travel through mutable middleware. A task-local scope lasts
//! exactly as long as the request future, including cancellation and errors.
use super::{Arc, EventEnvelope, SessionWorkspaceBinding};
use agistack_runtime::{RuntimeError, RuntimeResult};
use std::future::Future;
use std::path::PathBuf;

#[derive(Clone)]
struct Grant {
    session_id: String,
    binding: Arc<SessionWorkspaceBinding>,
}

tokio::task_local! {
    static WORKSPACE: Option<Grant>;
}

pub(super) async fn with_binding<T>(
    session_id: &str,
    binding: Option<&Arc<SessionWorkspaceBinding>>,
    request: impl Future<Output = T>,
) -> T {
    let grant = binding.map(|binding| Grant {
        session_id: session_id.into(),
        binding: binding.clone(),
    });
    WORKSPACE.scope(grant, request).await
}

pub fn resolve_call_roots(
    env: &EventEnvelope,
    available: Vec<PathBuf>,
    is_cloud: bool,
) -> RuntimeResult<Vec<PathBuf>> {
    let grant = WORKSPACE.try_with(Clone::clone).ok().flatten();
    agistack_workspace_policy::resolve_scoped_call_roots(
        env,
        available,
        is_cloud,
        grant
            .as_ref()
            .map(|g| (g.session_id.as_str(), g.binding.as_ref())),
    )
}

/// Tokio blocking workers do not inherit task locals. Capture only this
/// invocation's immutable grant, never a process-wide fallback.
pub(super) async fn blocking<T: Send + 'static>(
    inspect: impl FnOnce() -> RuntimeResult<T> + Send + 'static,
) -> RuntimeResult<T> {
    let grant = WORKSPACE.try_with(Clone::clone).ok().flatten();
    tokio::task::spawn_blocking(move || WORKSPACE.sync_scope(grant, inspect))
        .await
        .map_err(|err| RuntimeError::Other(err.to_string()))?
}

pub async fn resolve_tool_roots(
    env: EventEnvelope,
    available: Vec<PathBuf>,
    is_cloud: bool,
) -> RuntimeResult<(EventEnvelope, Vec<PathBuf>)> {
    blocking(move || {
        let roots = resolve_call_roots(&env, available, is_cloud)?;
        Ok((env, roots))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::agent::session::SessionWorkspaceFolder;
    use agistack_runtime::PrincipalContext;
    use serde_json::json;

    #[tokio::test]
    async fn workspace_grants_remain_local_to_each_request_and_expire_after_dispatch() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let run = |id: &'static str, path: PathBuf| async move {
            let binding = Arc::new(SessionWorkspaceBinding {
                workspace_id: id.to_owned(),
                revision: 2,
                folders: vec![SessionWorkspaceFolder {
                    source_root: path.display().to_string(),
                    path: path.display().to_string(),
                    branch: None,
                    head: None,
                }],
            });
            let live = vec![path];
            let digest = agistack_workspace_policy::workspace_snapshot_digest(&live).unwrap();
            let env = EventEnvelope::new(
                "tools.invoke.read",
                "agistack.agent-runtime",
                &PrincipalContext {
                    user_id: format!("session:{id}"),
                    auth_method: "session_tool".into(),
                    ..PrincipalContext::anonymous("default")
                },
                json!({"session_id": id, "workspace_root": live[0], "workspace_snapshot": format!("bound:{digest}")}),
            );
            with_binding(id, Some(&binding), async {
                tokio::task::yield_now().await;
                let (_, roots) = resolve_tool_roots(env.clone(), live.clone(), false)
                    .await
                    .unwrap();
                assert_eq!(roots, live);
                with_binding("unbound", None, async {
                    assert!(resolve_call_roots(&env, live.clone(), false).is_err());
                })
                .await;
                assert_eq!(resolve_call_roots(&env, live.clone(), false).unwrap(), live);
            })
            .await;
            assert!(resolve_call_roots(&env, live, false).is_err());
        };
        tokio::join!(
            run("one", first.path().canonicalize().unwrap()),
            run("two", second.path().canonicalize().unwrap()),
        );
    }
}
