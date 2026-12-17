//! Git worktree management for session workspaces.
use agistack_core::ports::{CoreError, CoreResult};
pub use agistack_dev_workspace_contracts::WorktreeDto as WorktreeInfo;
use agistack_dev_workspace_contracts::{GitOptionsDto, WorktreeMode};
use agistack_workspace_policy::dev_workspace_fs::{
    validate_mounted_root, validate_workspace_root_allowed,
};
use agistack_workspace_policy::{git, validate_safe_token};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum WorktreeError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    Unavailable(String),
}

fn listed(root: &Path) -> Result<Vec<WorktreeInfo>, WorktreeError> {
    Ok(git::worktrees(root)
        .map_err(WorktreeError::Unavailable)?
        .into_iter()
        .map(|tree| WorktreeInfo {
            path: tree.path.to_string_lossy().into_owned(),
            head: tree.checkout.head.unwrap_or_default(),
            branch: tree.checkout.branch,
            bare: false,
        })
        .collect())
}

fn options(root: &Path) -> Result<GitOptionsDto, WorktreeError> {
    let worktrees = listed(root)?;
    if worktrees.is_empty() {
        return Ok(GitOptionsDto::default());
    }
    let output = git::command(root)
        .args([
            "for-each-ref",
            "--format=%(refname)%00%(symref)%00%(upstream)",
            "refs/heads/",
            "refs/remotes/",
        ])
        .output()
        .map_err(|e| WorktreeError::Unavailable(format!("cannot list Git refs: {e}")))?;
    if !output.status.success() {
        return Err(WorktreeError::Unavailable("cannot list Git refs".into()));
    }
    let refs = std::str::from_utf8(&output.stdout)
        .map_err(|_| WorktreeError::Unavailable("invalid Git ref encoding".into()))?;
    let mut result = GitOptionsDto {
        worktrees,
        ..Default::default()
    };
    for line in refs.lines() {
        let Some((reference, upstream)) = line.split_once("\0\0") else {
            continue;
        };
        if let Some(local) = reference.strip_prefix("refs/heads/") {
            if upstream.starts_with("refs/remotes/") {
                result
                    .upstreams
                    .insert(local.to_owned(), upstream.to_owned());
            }
            result.branches.push(local.to_owned());
        } else if let Some(remote) = reference.strip_prefix("refs/remotes/") {
            result.remotes.push(remote.to_owned());
        }
    }
    Ok(result)
}

fn target_directory(root: &Path, name: &str) -> Result<PathBuf, WorktreeError> {
    let generated = format!("wt-{}", uuid::Uuid::new_v4().simple());
    let name = if name.is_empty() { &generated } else { name };
    validate_safe_token("dir_name", name).map_err(|e| WorktreeError::Invalid(e.to_string()))?;
    if name.trim() != name
        || name.contains(['/', '\\', ':'])
        || name == "."
        || name.contains("..")
        || name.chars().any(char::is_control)
    {
        return Err(WorktreeError::Invalid(
            "worktree dir_name must be a single directory segment".into(),
        ));
    }
    let parent = root
        .parent()
        .ok_or_else(|| WorktreeError::Invalid("no parent folder".into()))?
        .join(".agistack-worktrees");
    validate_workspace_root_allowed(&parent).map_err(WorktreeError::Forbidden)?;
    match std::fs::create_dir(&parent) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            return Err(WorktreeError::Unavailable(format!(
                "cannot create worktrees directory: {e}"
            )))
        }
    }
    validate_mounted_root(&parent).map_err(WorktreeError::Forbidden)?;
    let target = parent.join(name);
    validate_workspace_root_allowed(&target).map_err(WorktreeError::Forbidden)?;
    match target.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(target),
        _ => Err(WorktreeError::Conflict(
            "worktree directory already exists or is unavailable".into(),
        )),
    }
}

fn validate_selection(
    refs: &GitOptionsDto,
    mode: WorktreeMode,
    branch: &str,
    base: &str,
) -> Result<(), WorktreeError> {
    use WorktreeError::{Conflict, Invalid};
    if refs.worktrees.is_empty() {
        return Err(Invalid("not a Git repository".into()));
    }
    let exists = refs.branches.iter().any(|b| b == branch);
    if mode == WorktreeMode::Existing {
        if !exists
            || refs
                .worktrees
                .iter()
                .any(|wt| wt.branch.as_deref() == Some(branch))
        {
            return Err(Conflict("branch is missing or already checked out".into()));
        }
        if !base.is_empty() && base != format!("refs/heads/{branch}") {
            return Err(Invalid("unexpected base ref for existing branch".into()));
        }
        return Ok(());
    }
    if exists {
        return Err(Conflict("local branch already exists".into()));
    }
    let local = base
        .strip_prefix("refs/heads/")
        .is_some_and(|s| refs.branches.iter().any(|b| b == s));
    let remote = base
        .strip_prefix("refs/remotes/")
        .is_some_and(|s| refs.remotes.iter().any(|b| b == s));
    if !(remote || mode == WorktreeMode::New && (local || base == "HEAD")) {
        return Err(Invalid(
            "select an existing local or remote-tracking base ref".into(),
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct WorktreeService {
    workspace_root: std::sync::Arc<std::sync::RwLock<PathBuf>>,
}

impl WorktreeService {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        let root = workspace_root.into();
        Self::from_mount(root.canonicalize().unwrap_or(root))
    }

    /// An existing desktop grant is already canonical. Re-resolving it here
    /// would silently authorize a symlink installed after route admission.
    pub fn from_mount(root: PathBuf) -> Self {
        Self {
            workspace_root: std::sync::Arc::new(std::sync::RwLock::new(root)),
        }
    }

    pub fn set_workspace_root(&self, workspace_root: impl AsRef<Path>) {
        if let Ok(mut guard) = self.workspace_root.write() {
            *guard = workspace_root.as_ref().to_path_buf();
        }
    }

    pub fn workspace_root(&self) -> PathBuf {
        self.workspace_root
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| PathBuf::from("."))
    }

    pub fn list(&self) -> CoreResult<Vec<WorktreeInfo>> {
        listed(&self.workspace_root()).map_err(|e| CoreError::Tool(e.to_string()))
    }

    pub fn options(&self) -> Result<GitOptionsDto, WorktreeError> {
        options(&self.workspace_root())
    }

    pub fn create(&self, branch: &str, dir_name: &str) -> CoreResult<WorktreeInfo> {
        self.prepare(WorktreeMode::New, branch, None, dir_name)
            .map_err(|e| CoreError::Tool(e.to_string()))
    }

    pub fn prepare(
        &self,
        mode: WorktreeMode,
        branch: &str,
        base_ref: Option<&str>,
        dir_name: &str,
    ) -> Result<WorktreeInfo, WorktreeError> {
        use WorktreeError::{Conflict, Invalid, Unavailable};
        let root = self.workspace_root();
        validate_safe_token("branch", branch).map_err(|e| Invalid(e.to_string()))?;
        let refs = options(&root)?;
        let base = base_ref.unwrap_or(if mode == WorktreeMode::New {
            "HEAD"
        } else {
            ""
        });
        let check = git::command(&root)
            .args(["check-ref-format", "--branch", branch])
            .output()
            .map_err(|e| Unavailable(e.to_string()))?;
        if !check.status.success() || check.stdout != format!("{branch}\n").as_bytes() {
            return Err(Invalid("invalid Git branch name".into()));
        }
        let (mode, base) =
            if mode == WorktreeMode::Remote && refs.branches.iter().any(|b| b == branch) {
                if !base
                    .strip_prefix("refs/remotes/")
                    .is_some_and(|name| refs.remotes.iter().any(|r| r == name))
                    || refs.upstreams.get(branch).map(String::as_str) != Some(base)
                {
                    return Err(Conflict("local branch has a different upstream".into()));
                }
                if let Some(wt) = refs
                    .worktrees
                    .iter()
                    .find(|wt| wt.branch.as_deref() == Some(branch))
                {
                    return Ok(wt.clone());
                }
                (WorktreeMode::Existing, "")
            } else {
                (mode, base)
            };
        validate_selection(&refs, mode, branch, base)?;
        let target = target_directory(&root, dir_name)?;
        let mut git = git::command(&root);
        git.args(["worktree", "add"]);
        match mode {
            WorktreeMode::Existing => git.arg("--no-guess-remote"),
            WorktreeMode::Remote => git.args(["--track", "-b", branch]),
            WorktreeMode::New => git.args(["--no-track", "-b", branch]),
        };
        let start = if mode == WorktreeMode::Existing {
            branch
        } else {
            base
        };
        let out = git
            .arg("--")
            .arg(&target)
            .arg(start)
            .output()
            .map_err(|e| Unavailable(format!("git worktree add failed: {e}")))?;
        if !out.status.success() {
            return Err(Conflict(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            ));
        }
        let checkout =
            git::verify_checkout(&root, &target, Some(branch), None).map_err(Conflict)?;
        Ok(WorktreeInfo {
            path: target.to_string_lossy().into_owned(),
            head: checkout.head.unwrap_or_default(),
            branch: checkout.branch,
            bare: false,
        })
    }

    pub fn remove(&self, path: &str) -> CoreResult<()> {
        let root = self.workspace_root();
        let target = Path::new(path);
        if target == root {
            return Err(CoreError::Tool(
                "cannot remove the selected workspace".into(),
            ));
        }
        git::verify_checkout(&root, target, None, None).map_err(CoreError::Tool)?;
        let out = git::command(&root)
            .args(["worktree", "remove", "--", path])
            .output()
            .map_err(|e| CoreError::Tool(format!("git worktree remove failed: {e}")))?;
        if !out.status.success() {
            return Err(CoreError::Tool(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(root)
            .args(agistack_core::HARDENED_GIT_ARGS)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let base = tempfile::tempdir().unwrap();
        let repo = base.path().canonicalize().unwrap().join("main repo");
        std::fs::create_dir_all(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        run(&repo, &["config", "user.email", "test@example.com"]);
        run(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        run(&repo, &["add", "README.md"]);
        run(&repo, &["commit", "-q", "-m", "init"]);
        (base, repo)
    }

    #[test]
    fn selecting_local_and_tracking_branches_never_switches_the_original_checkout() {
        let (_base, repo) = fixture();
        let svc = WorktreeService::new(&repo);
        let first = run(&repo, &["rev-parse", "HEAD"]);
        run(&repo, &["branch", "test/feature"]);
        run(&repo, &["remote", "add", "origin", "./unused"]);
        run(&repo, &["update-ref", "refs/remotes/origin/dev", "HEAD"]);
        run(
            &repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/dev",
            ],
        );
        run(&repo, &["commit", "-q", "--allow-empty", "-m", "next"]);
        std::fs::write(repo.join("README.md"), "private edits").unwrap();
        let opts = svc.options().unwrap();
        assert_eq!(opts.branches, ["main", "test/feature"]);
        assert_eq!(opts.remotes, ["origin/dev"]);
        assert_eq!(opts.worktrees.len(), 1);
        let wt = svc
            .prepare(WorktreeMode::Existing, "test/feature", None, "local wt")
            .unwrap();
        assert_eq!(wt.head, first);
        assert!(svc
            .prepare(WorktreeMode::Existing, "test/feature", None, "")
            .is_err());
        let copied = svc
            .prepare(
                WorktreeMode::New,
                "topic/task",
                Some("refs/heads/test/feature"),
                "",
            )
            .unwrap();
        assert_eq!(copied.head, first);
        let remote = Some("refs/remotes/origin/dev");
        let tracked = svc
            .prepare(WorktreeMode::Remote, "dev", remote, "")
            .unwrap();
        assert_eq!(tracked.head, first);
        assert_eq!(
            svc.options().unwrap().upstreams["dev"],
            "refs/remotes/origin/dev"
        );
        assert_eq!(
            svc.prepare(WorktreeMode::Remote, "dev", remote, "")
                .unwrap(),
            tracked
        );
        assert!(svc
            .prepare(WorktreeMode::Remote, "main", remote, "")
            .is_err());
        assert!(svc
            .prepare(WorktreeMode::New, "unsafe", Some("main~1"), "")
            .is_err());
        assert!(svc.create("a..b", "valid").is_err());
        assert!(svc.create("safe", "../escape").is_err());
        assert!(svc.create("safe", "local wt").is_err());
        assert_eq!(run(&repo, &["branch", "--show-current"]), "main");
        assert_eq!(
            std::fs::read_to_string(repo.join("README.md")).unwrap(),
            "private edits"
        );
    }

    #[test]
    fn selection_rejects_foreign_worktrees_or_changed_checkout_identity() {
        let (_base, repo) = fixture();
        let (_other, foreign) = fixture();
        let svc = WorktreeService::new(&repo);
        let wt = svc.create("feat/dev", "linked").unwrap();
        let path = Path::new(&wt.path);
        assert!(git::verify_checkout(&repo, &foreign, Some("main"), None).is_err());
        assert!(git::verify_checkout(&repo, path, Some("feat/dev"), None).is_ok());
        run(path, &["checkout", "-q", "--detach"]);
        assert!(git::verify_checkout(&repo, path, Some("feat/dev"), None).is_err());
        assert!(git::verify_checkout(&repo, path, None, Some(&wt.head)).is_ok());
        run(path, &["commit", "-q", "--allow-empty", "-m", "next"]);
        assert!(git::verify_checkout(&repo, path, None, Some(&wt.head)).is_err());
        std::fs::write(path.join("dirty"), "keep").unwrap();
        assert!(svc.remove(&wt.path).is_err());
        assert!(path.join("dirty").exists());
    }

    #[cfg(unix)]
    #[test]
    fn creation_rejects_redirected_parent_before_git_writes() {
        let (base, repo) = fixture();
        let target = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(target.path(), base.path().join(".agistack-worktrees")).unwrap();
        let svc = WorktreeService::new(&repo);
        assert!(svc.create("test", "dir").is_err());
        assert!(!target.path().join("dir").exists());
        assert_eq!(svc.options().unwrap().branches, ["main"]);
    }

    #[test]
    fn rejects_a_link_redirected_to_another_registered_checkout() {
        let (_base, repo) = fixture();
        let svc = WorktreeService::new(&repo);
        let first = svc.create("first", "one").unwrap();
        let second = svc.create("second", "two").unwrap();
        let path = Path::new(&first.path);
        std::fs::copy(Path::new(&second.path).join(".git"), path.join(".git")).unwrap();
        assert!(git::verify_checkout(&repo, path, Some("first"), None).is_err());
    }

    #[test]
    fn worktree_service_create_and_remove_neutralize_git_hooks() {
        let (base, repo) = fixture();
        let canary = base.path().join("hook_canary.txt");
        let hook = repo.join(".git/hooks/post-checkout");
        std::fs::write(
            &hook,
            format!("#!/bin/sh\necho PWN > '{}'\n", canary.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let svc = WorktreeService::new(&repo);
        let wt = svc.create("feat-safe", "wt-safe").unwrap();
        assert!(
            !canary.exists(),
            "WorktreeService::create must NOT execute post-checkout hooks"
        );
        let listed = svc.list().unwrap();
        assert!(listed
            .iter()
            .any(|w| w.branch.as_deref() == Some("feat-safe")));

        svc.remove(&wt.path).unwrap();
        assert!(
            !canary.exists(),
            "WorktreeService::remove must NOT execute post-checkout hooks"
        );
    }
}
