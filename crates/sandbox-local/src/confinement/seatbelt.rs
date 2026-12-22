use super::{overlaps, SandboxPolicy};
use std::path::{Path, PathBuf};

// Seatbelt matches resolved paths. A protected directory may not exist yet,
// so resolve its closest existing ancestor and keep the missing suffix.
fn physical_path(path: &Path) -> Option<PathBuf> {
    path.ancestors().find_map(|ancestor| {
        let resolved = ancestor.canonicalize().ok()?;
        let suffix = path.strip_prefix(ancestor).ok()?;
        Some(if suffix.as_os_str().is_empty() {
            resolved
        } else {
            resolved.join(suffix)
        })
    })
}

pub(super) fn denied_read_paths(policy: &SandboxPolicy) -> Vec<PathBuf> {
    // Apply the same workspace and mount exemptions to both spellings.
    let allowed: Vec<_> = std::iter::once(&policy.workspace_root)
        .chain(&policy.writable_paths)
        .map(|root| physical_path(root).unwrap_or_else(|| root.clone()))
        .collect();
    let mut denied = Vec::new();
    for candidate in policy.effective_denied_read_paths() {
        let resolved = physical_path(&candidate);
        let target = resolved.as_deref().unwrap_or(&candidate);
        if allowed.iter().any(|root| overlaps(root, target)) {
            continue;
        }
        // Retain the configured spelling even if resolution fails.
        for path in std::iter::once(candidate).chain(resolved) {
            if !denied.contains(&path) {
                denied.push(path);
            }
        }
    }
    denied
}

#[cfg(all(test, unix))]
mod tests {
    use crate::confinement::{build_macos_seatbelt_profile, SandboxPolicy};
    use std::os::unix::fs::symlink;

    #[test]
    fn resolved_denials_respect_workspace_and_mount_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let alias = root.join("alias");
        let workspace = root.join("workspace");
        let mount = root.join("mount");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir_all(mount.join("nested")).unwrap();
        symlink(&root, &alias).unwrap();

        let mut policy = SandboxPolicy::for_workspace(&workspace);
        policy.writable_paths.push(alias.join("mount/nested"));
        policy.denied_read_paths.extend([
            alias.join("workspace"),
            alias.join("workspace/future"),
            mount.clone(),
            alias.join("workspace-private"),
        ]);

        let denied = super::denied_read_paths(&policy);
        for allowed in [workspace.clone(), workspace.join("future"), mount] {
            assert!(
                !denied.contains(&allowed),
                "unexpected denial of {allowed:?}"
            );
        }
        assert!(denied.contains(&alias.join("workspace-private")));
        assert!(denied.contains(&root.join("workspace-private")));
    }

    #[test]
    fn seatbelt_denies_alias_and_physical_path_even_for_a_future_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let alias = root.join("alias");
        let storage = root.join("storage");
        std::fs::create_dir_all(storage.join("existing")).unwrap();
        symlink(&storage, &alias).unwrap();

        let mut policy = SandboxPolicy::for_workspace(root.join("workspace"));
        for relative in ["existing", "future/nested"] {
            policy.denied_read_paths.push(alias.join(relative));
        }
        let profile = build_macos_seatbelt_profile(&policy);
        for base in [&alias, &storage] {
            for relative in ["existing", "future/nested"] {
                let path = base.join(relative);
                let rule = format!(r#"(deny file-read* (subpath "{}"))"#, path.display());
                assert!(profile.contains(&rule), "missing deny rule for {relative}");
            }
        }
    }
}
