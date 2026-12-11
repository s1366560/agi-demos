//! Per-request workspace view. Dispatches to the same CAS-enabled local adapter
//! for every root. Never union the roots into a wider filesystem grant.
use std::path::PathBuf;

use agistack_core::fs_port::{
    FileSystemPort, FsDirEntry, FsEditOutcome, FsEditRequest, FsGrepHit, FsInfo, FsPatchOutcome,
    FsResult, FsTarget, FsVersion, FsWriteIntent, FsWriteOutcome,
};
use async_trait::async_trait;

use crate::fs_tools::MAX_SEARCH_HITS;
use crate::workspace_roots::route;
use crate::{FsLockStripes, LocalFileSystemAdapter};

pub(crate) struct WorkspaceFs {
    roots: Vec<(String, PathBuf)>,
    locks: FsLockStripes,
}

impl WorkspaceFs {
    pub(crate) fn new(roots: Vec<(String, PathBuf)>, locks: FsLockStripes) -> Self {
        Self { roots, locks }
    }

    fn adapter(&self, idx: usize) -> LocalFileSystemAdapter {
        LocalFileSystemAdapter::with_locks(&self.roots[idx].1, self.locks.clone())
    }

    fn for_target(&self, target: &FsTarget) -> FsResult<LocalFileSystemAdapter> {
        let (idx, _) = route(&self.roots, &target.target_key)?;
        Ok(self.adapter(idx))
    }

    fn display(&self, idx: usize, path: String) -> String {
        if idx > 0
            || self
                .roots
                .iter()
                .any(|(label, _)| std::path::Path::new(&path).starts_with(label))
        {
            format!("{}/{path}", self.roots[idx].0)
        } else {
            path
        }
    }

    async fn search_targets(&self, target: &FsTarget) -> FsResult<Vec<(usize, FsTarget)>> {
        if target.display_path == "." && target.target_key == self.roots[0].1.to_string_lossy() {
            let mut search = Vec::new();
            for idx in 0..self.roots.len() {
                search.push((idx, self.adapter(idx).resolve(".", None).await?));
            }
            Ok(search)
        } else {
            let (idx, _) = route(&self.roots, &target.target_key)?;
            Ok(vec![(idx, target.clone())])
        }
    }
}

#[async_trait]
impl FileSystemPort for WorkspaceFs {
    async fn resolve(&self, path: &str, cwd: Option<&str>) -> FsResult<FsTarget> {
        let (idx, raw, dir) = if let Some(folder) = cwd {
            let (idx, dir) = route(&self.roots, folder)?;
            (idx, path, Some(dir))
        } else {
            let (idx, raw) = route(&self.roots, path)?;
            (idx, raw, None)
        };
        let mut resolved = self.adapter(idx).resolve(raw, dir).await?;
        // Preserve the raw path's root for the write-time symlink check even
        // when a more specific mount also contains the canonical target.
        if resolved.display_path != "." {
            resolved.display_path = self.roots[idx]
                .1
                .join(&resolved.display_path)
                .to_string_lossy()
                .into_owned();
        }
        Ok(resolved)
    }

    async fn stat(&self, target: &FsTarget) -> FsResult<Option<FsInfo>> {
        self.for_target(target)?.stat(target).await
    }

    async fn read(&self, target: &FsTarget) -> FsResult<(Vec<u8>, FsVersion)> {
        self.for_target(target)?.read(target).await
    }

    async fn write_atomic(
        &self,
        target: &FsTarget,
        bytes: &[u8],
        intent: FsWriteIntent,
    ) -> FsResult<FsWriteOutcome> {
        self.for_target(target)?
            .write_atomic(target, bytes, intent)
            .await
    }

    async fn edit(
        &self,
        target: &FsTarget,
        req: &FsEditRequest,
        expected_version: Option<&FsVersion>,
    ) -> FsResult<FsEditOutcome> {
        self.for_target(target)?
            .edit(target, req, expected_version)
            .await
    }

    async fn patch(
        &self,
        target: &FsTarget,
        diff: &str,
        expected_version: Option<&FsVersion>,
    ) -> FsResult<FsPatchOutcome> {
        self.for_target(target)?
            .patch(target, diff, expected_version)
            .await
    }

    async fn list(&self, target: &FsTarget, max_depth: usize) -> FsResult<Vec<FsDirEntry>> {
        let mut entries = Vec::new();
        for (idx, sub) in self.search_targets(target).await? {
            for mut entry in self.adapter(idx).list(&sub, max_depth).await? {
                entry.path = self.display(idx, entry.path);
                entries.push(entry);
                if entries.len() >= MAX_SEARCH_HITS {
                    return Ok(entries);
                }
            }
        }
        Ok(entries)
    }

    async fn glob(&self, pattern: &str, cwd: Option<&str>) -> FsResult<Vec<String>> {
        let mut hits = Vec::new();
        let (selected, search, scope) = if let Some(folder) = cwd {
            let (idx, dir) = route(&self.roots, folder)?;
            (Some(idx), pattern, Some(dir))
        } else {
            let (idx, rel) = route(&self.roots, pattern)?;
            ((rel != pattern).then_some(idx), rel, None)
        };
        for idx in 0..self.roots.len() {
            if selected.is_some_and(|i| i != idx) {
                continue;
            }
            for path in self.adapter(idx).glob(search, scope).await? {
                hits.push(self.display(idx, path));
                if hits.len() >= MAX_SEARCH_HITS {
                    break;
                }
            }
            if hits.len() >= MAX_SEARCH_HITS {
                break;
            }
        }
        hits.sort();
        Ok(hits)
    }

    async fn grep(
        &self,
        pattern: &str,
        target: &FsTarget,
        max_matches: usize,
    ) -> FsResult<Vec<FsGrepHit>> {
        let mut hits = Vec::new();
        let cap = max_matches.clamp(1, MAX_SEARCH_HITS);
        for (idx, sub) in self.search_targets(target).await? {
            for mut hit in self
                .adapter(idx)
                .grep(pattern, &sub, cap - hits.len())
                .await?
            {
                hit.path = self.display(idx, hit.path);
                hits.push(hit);
            }
            if hits.len() >= cap {
                break;
            }
        }
        Ok(hits)
    }
}
