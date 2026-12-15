//! Shared lexical workspace routing for the observation ledger and execution
//! adapters. Roots are supplied in grant order, with the primary folder first.

use std::path::{Component, Path, PathBuf};

use super::{FsError, FsResult};

/// Normalize a path lexically without hitting the filesystem (resolves `.` and `..`).
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

/// Assign deterministic unique display labels to workspace roots (basename, or
/// `name (parent)` when multiple roots share a basename).
pub fn workspace_root_labels(roots: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut base_counts = std::collections::HashMap::<String, usize>::new();
    let bases: Vec<String> = roots
        .iter()
        .map(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("workspace")
                .to_string()
        })
        .collect();
    for b in &bases {
        *base_counts.entry(b.clone()).or_insert(0) += 1;
    }

    let mut used = std::collections::HashSet::<String>::new();
    let mut out = Vec::with_capacity(roots.len());
    for (idx, (root, base)) in roots.iter().zip(bases).enumerate() {
        let mut label = if base_counts.get(&base).copied().unwrap_or(0) > 1 {
            if let Some(parent_name) = root
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
            {
                format!("{base} ({parent_name})")
            } else {
                format!("{base}-{}", idx + 1)
            }
        } else {
            base.clone()
        };
        if !used.insert(label.clone()) {
            let mut n = 2usize;
            while !used.insert(format!("{label}-{n}")) {
                n += 1;
            }
            label = format!("{label}-{n}");
        }
        out.push((label, root.clone()));
    }
    out
}

/// Select a root and strip its explicit label. This performs no I/O or
/// authorization. The adapter still enforces containment under that grant.
pub fn route<'a>(roots: &[(String, PathBuf)], raw: &'a str) -> FsResult<(usize, &'a str)> {
    let error = || FsError::PathEscape {
        path: raw.to_string(),
        message: format!("PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"),
    };
    if roots.is_empty() {
        return Err(error());
    }
    let input = Path::new(raw);
    if input.is_absolute() {
        let path = lexical_normalize(input);
        return roots
            .iter()
            .enumerate()
            .filter(|(_, (_, root))| path.starts_with(root))
            .max_by_key(|(_, (_, root))| root.as_os_str().len())
            .map(|(index, _)| (index, raw))
            .ok_or_else(error);
    }
    if roots.len() > 1 {
        let trimmed = raw.trim_start_matches("./");
        for (i, (label, _)) in roots.iter().enumerate() {
            if trimmed == label {
                return Ok((i, "."));
            }
            if let Some(rest) = trimmed
                .strip_prefix(label)
                .and_then(|s| s.strip_prefix('/').or_else(|| s.strip_prefix('\\')))
            {
                if Path::new(rest).is_absolute() {
                    return Err(error());
                }
                return Ok((i, if rest.is_empty() { "." } else { rest }));
            }
        }
    }
    Ok((0, raw))
}
