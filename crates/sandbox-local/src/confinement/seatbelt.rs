use super::SandboxPolicy;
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
    // Always retain the configured spelling, even if resolution fails.
    let mut denied = policy.effective_denied_read_paths();
    for index in 0..denied.len() {
        if let Some(resolved) = physical_path(&denied[index]) {
            if !denied.contains(&resolved) {
                denied.push(resolved);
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
