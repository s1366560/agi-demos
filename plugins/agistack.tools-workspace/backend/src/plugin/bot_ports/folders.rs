//! Directory selection and execution share the same scoped grant. Absolute
//! paths are a local desktop capability, never a fallback for a managed grant.
use super::error;
use agistack_bot_protocol::BotFolder;
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeResult};
use agistack_workspace_policy::dev_workspace_fs::{
    resolve_home_dir, validate_mounted_root, validate_workspace_root_allowed,
};
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};

#[derive(Deserialize)]
struct Grant {
    tenant_id: String,
    user_id: String,
    root: PathBuf,
}

pub(super) struct Roots {
    startup: Option<PathBuf>,
    grants: Option<Vec<Grant>>,
    desktop: bool,
}

impl Roots {
    pub(super) fn new(startup: PathBuf, profile: &str) -> Self {
        let grants = match std::env::var("AGISTACK_BOT_WORKSPACES") {
            Ok(raw) => serde_json::from_str(&raw).ok(),
            Err(std::env::VarError::NotPresent) => Some(vec![]),
            Err(_) => None,
        };
        Self {
            startup: (!profile.eq_ignore_ascii_case("cloud")).then_some(startup),
            grants,
            desktop: profile.eq_ignore_ascii_case("desktop"),
        }
    }

    fn assigned(&self, actor: &PrincipalContext) -> RuntimeResult<Option<&Path>> {
        let grants = self
            .grants
            .as_ref()
            .ok_or_else(|| error("Invalid Bot workspace grants"))?;
        Ok(grants
            .iter()
            .find(|grant| grant.tenant_id == actor.tenant_id && grant.user_id == actor.user_id)
            .map(|grant| grant.root.as_path()))
    }

    pub(super) fn system_folders(&self, actor: &PrincipalContext) -> bool {
        let local = PrincipalContext::local_desktop();
        self.desktop
            && actor.auth_method == local.auth_method
            && actor.tenant_id == local.tenant_id
            && actor.user_id == local.user_id
            && actor.role == local.role
            && matches!(self.assigned(actor), Ok(None))
    }

    fn resolve(&self, actor: &PrincipalContext) -> RuntimeResult<&Path> {
        let root = self
            .assigned(actor)?
            .or_else(|| {
                self.startup.as_deref().filter(|_| {
                    actor.tenant_id == "default" && matches!(actor.role.as_str(), "admin" | "owner")
                })
            })
            .ok_or_else(|| error("No workspace configured for this user"))?;
        validate_mounted_root(root).map_err(|_| error("Bot workspace unavailable or denied"))?;
        Ok(root)
    }

    // Never canonicalize a stored path into a different grant after selection.
    pub(super) fn workspace(
        &self,
        actor: &PrincipalContext,
        folder: &str,
    ) -> RuntimeResult<PathBuf> {
        let path = Path::new(folder);
        if path.is_absolute() {
            if !self.system_folders(actor) {
                return Err(error("System folders unavailable"));
            }
            validate_mounted_root(path)
                .map_err(|_| error("Bot workspace unavailable or denied"))?;
            return Ok(path.to_owned());
        }
        relative_folder(self.resolve(actor)?, path)
    }

    pub(super) fn browse(
        &self,
        actor: &PrincipalContext,
        folder: &str,
        system: bool,
        resolve_only: bool,
    ) -> RuntimeResult<BotFolder> {
        if system && !self.system_folders(actor) {
            return Err(error("System folders unavailable"));
        }
        let requested = Path::new(folder);
        // Resolve OS aliases (including macOS /tmp) once, before showing
        // the canonical path to the user. Save and dispatch require that path.
        let (root, path) = if system && (requested.is_absolute() || requested.starts_with("~")) {
            if requested.components().any(|c| c == Component::ParentDir) {
                return Err(error("Invalid folder path"));
            }
            let candidate = if let Ok(rest) = requested.strip_prefix("~") {
                resolve_home_dir()
                    .ok_or_else(|| error("Home unavailable"))?
                    .join(rest)
            } else {
                requested.to_owned()
            };
            let path = candidate
                .canonicalize()
                .map_err(|_| error("Folder unavailable"))?;
            validate_mounted_root(&path).map_err(|_| error("Folder unavailable or denied"))?;
            (None, path)
        } else {
            let root = self.resolve(actor)?;
            (Some(root), relative_folder(root, requested)?)
        };
        let name = |path: &Path| {
            let name = root
                .and_then(|root| path.strip_prefix(root).ok())
                .unwrap_or(path);
            if name.as_os_str().is_empty() {
                Some(".".to_owned())
            } else {
                name.to_str().map(str::to_owned)
            }
        };
        let parent = path
            .parent()
            .filter(|p| system || root.is_some_and(|r| p.starts_with(r)))
            .filter(|p| validate_workspace_root_allowed(p).is_ok())
            .and_then(name);
        let mut directories = Vec::new();
        if !resolve_only {
            let entries = path
                .read_dir()
                .map_err(|_| error("Cannot list this workspace directory"))?;
            for entry in entries.flatten() {
                if entry.file_name().as_encoded_bytes().starts_with(b".")
                    || !entry.file_type().is_ok_and(|kind| kind.is_dir())
                {
                    continue;
                }
                if let Some(child) = name(&entry.path()) {
                    directories.push(child);
                }
            }
            directories.sort();
        }
        Ok(BotFolder {
            path: name(&path).ok_or_else(|| error("Invalid folder name"))?,
            parent,
            directories,
        })
    }
}

fn relative_folder(root: &Path, path: &Path) -> RuntimeResult<PathBuf> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(error(
            "Workspace must be a relative path within the granted root",
        ));
    }
    let mut candidate = root.to_owned();
    candidate.extend(path.components().filter(|c| *c != Component::CurDir));
    validate_mounted_root(&candidate).map_err(|_| error("Directory not authorized for Bot"))?;
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tenant_and_user_grants_are_exact() {
        let root = std::env::current_dir().unwrap().canonicalize().unwrap();
        let mut actor = PrincipalContext::local_desktop();
        let roots = Roots {
            startup: Some(root.clone()),
            desktop: false,
            grants: Some(vec![Grant {
                tenant_id: "other".into(),
                user_id: "test".into(),
                root: root.clone(),
            }]),
        };
        assert_eq!(roots.resolve(&actor).unwrap(), root);
        let roots = Roots {
            startup: None,
            ..roots
        };
        assert!(roots.resolve(&actor).is_err());
        actor.tenant_id = "other".into();
        assert!(roots.resolve(&actor).is_err());
        actor.user_id = "test".into();
        assert!(roots.resolve(&actor).is_ok());
    }

    #[test]
    fn system_selection_is_scoped_and_does_not_expand_relative_access() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let start = base.join("start");
        let sibling = base.join("another project");
        std::fs::create_dir_all(start.join("nested")).unwrap();
        std::fs::create_dir(&sibling).unwrap();
        let other = sibling.to_str().unwrap();
        let local = PrincipalContext::local_desktop();
        let mut roots = Roots {
            startup: Some(start.clone()),
            grants: Some(vec![]),
            desktop: true,
        };
        let info = roots.browse(&local, ".", true, false).unwrap();
        assert_eq!(info.path, ".");
        assert_eq!(info.parent.as_deref(), base.to_str());
        assert_eq!(info.directories, ["nested"]);
        assert_eq!(
            roots
                .browse(&local, "nested", true, false)
                .unwrap()
                .parent
                .as_deref(),
            Some(".")
        );
        assert_eq!(roots.browse(&local, other, true, true).unwrap().path, other);
        assert_eq!(roots.workspace(&local, other).unwrap(), sibling);
        assert!(roots.browse(&local, other, false, false).is_err());
        assert!(roots.workspace(&local, "../another project").is_err());
        assert!(roots.workspace(&local, "/").is_err());
        assert!(roots.browse(&local, "/", true, true).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&sibling, start.join("link")).unwrap();
            assert!(roots.workspace(&local, "link").is_err());
            assert!(roots
                .workspace(&local, start.join("link").to_str().unwrap())
                .is_err());
        }
        let mut remote = local.clone();
        remote.auth_method = "jwt".into();
        assert!(!roots.system_folders(&remote));
        remote = local.clone();
        remote.user_id = "other".into();
        assert!(!roots.system_folders(&remote));
        remote = local.clone();
        remote.tenant_id = "other".into();
        assert!(!roots.system_folders(&remote));
        remote = local.clone();
        remote.role = "member".into();
        assert!(!roots.system_folders(&remote));
        roots.desktop = false;
        assert!(roots.workspace(&local, other).is_err());
        roots.desktop = true;
        roots.grants = Some(vec![Grant {
            tenant_id: local.tenant_id.clone(),
            user_id: local.user_id.clone(),
            root: start.clone(),
        }]);
        assert!(roots.browse(&local, other, true, true).is_err());
        assert!(roots.workspace(&local, other).is_err());
        assert_eq!(roots.workspace(&local, ".").unwrap(), start);
        roots.grants = None;
        assert!(roots.workspace(&local, other).is_err());
    }
}
