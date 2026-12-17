use super::*;

#[test]
fn revert_file_neutralizes_git_post_checkout_hook() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(repo)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(repo)
        .status()
        .unwrap()
        .success());
    std::fs::write(repo.join("tracked.txt"), "original\n").unwrap();
    assert!(Command::new("git")
        .args(["add", "tracked.txt"])
        .current_dir(repo)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(repo)
        .status()
        .unwrap()
        .success());

    let canary = repo.join("hook_ran.txt");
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

    std::fs::write(repo.join("tracked.txt"), "modified\n").unwrap();
    let svc = WorkspaceChangesService::new(repo);
    assert!(svc.revert_file("tracked.txt").unwrap());
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "original\n"
    );
    assert!(
        !canary.exists(),
        "HARDENED_GIT_ARGS must neutralize post-checkout hooks during revert_file"
    );
}

fn init_git_repo(dir: &Path, filename: &str, content: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-q"]);
    std::fs::write(dir.join(filename), content).unwrap();
    run(&["add", filename]);
    run(&["commit", "-q", "-m", "init"]);
}

#[test]
fn diff_stays_inside_mounted_subdirectories() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init_git_repo(repo, "private.txt", "outside\n");
    std::fs::write(repo.join("private.txt"), "outside-edited\n").unwrap();
    let mounts = [repo.join("a"), repo.join("b")];
    for folder in &mounts {
        std::fs::create_dir(folder).unwrap();
        std::fs::write(folder.join("文件 -> a.txt"), "local\n").unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(repo.join("private.txt"), mounts[0].join("link")).unwrap();
    let svc = WorkspaceChangesService::with_roots(mounts.to_vec());
    let changes = svc.list_changes().unwrap();
    assert_eq!(
        changes.iter().filter(|c| c.path == "文件 -> a.txt").count(),
        2
    );
    assert!(changes.iter().all(|c| !c.diff.contains("outside-edited")));
    assert!(svc
        .revert_file_in_folder("private.txt", repo.to_str())
        .is_err());
}

#[test]
fn multi_folder_changes_aggregate_and_revert_scoped_folder() {
    let base = std::env::temp_dir().join(format!("agistack-diff-multi-{}", uuid::Uuid::new_v4()));
    let repo_a = base.join("repo-a");
    let repo_b = base.join("repo-b");
    init_git_repo(&repo_a, "README.md", "alpha-orig\n");
    init_git_repo(&repo_b, "README.md", "beta-orig\n");

    std::fs::write(repo_a.join("README.md"), "alpha-edited\n").unwrap();
    std::fs::write(repo_b.join("README.md"), "beta-edited\n").unwrap();

    let svc = WorkspaceChangesService::with_roots(vec![repo_a.clone(), repo_b.clone()]);

    let changes = svc.list_changes().unwrap();
    assert_eq!(changes.len(), 2);
    assert!(changes
        .iter()
        .any(|c| c.folder_name.as_deref() == Some("repo-a") && c.path == "README.md"));
    assert!(changes
        .iter()
        .any(|c| c.folder_name.as_deref() == Some("repo-b") && c.path == "README.md"));

    // Revert only repo-b's README.md without touching repo-a.
    let reverted = svc
        .revert_file_in_folder("README.md", Some(repo_b.to_str().unwrap()))
        .unwrap();
    assert!(reverted);
    assert_eq!(
        std::fs::read_to_string(repo_b.join("README.md")).unwrap(),
        "beta-orig\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo_a.join("README.md")).unwrap(),
        "alpha-edited\n"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn scope_regression_ambiguous_revert_keeps_untracked_files() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("a");
    let b = d.path().join("b");
    for root in [&a, &b] {
        init_git_repo(root, "readme", "test");
        std::fs::write(root.join("same"), "local").unwrap();
    }
    let svc = WorkspaceChangesService::with_roots(vec![a.clone(), b.clone()]);
    assert!(svc.revert_file("same").is_err());
    assert!(svc.revert_file_in_folder("same", b.to_str()).unwrap());
    assert!(a.join("same").exists());
    assert!(!b.join("same").exists());
}

#[test]
fn every_reviewed_change_has_a_workspace_and_file_version() {
    let dir = tempfile::tempdir().unwrap();
    init_git_repo(dir.path(), "notes", "old");
    std::fs::write(dir.path().join("notes"), "edited").unwrap();
    let svc = WorkspaceChangesService::new(dir.path());
    let change = svc.list_changes().unwrap().pop().unwrap();
    assert!(change.revision.is_some());
    assert!(change.file_version.is_some());
}

fn request(change: WorkspaceChangeEntry) -> RevertFileRequest {
    RevertFileRequest {
        path: change.path,
        folder_root: change.folder_root,
        revision: change.revision,
        file_version: change.file_version,
    }
}

impl WorkspaceChangesService {
    fn revert_file(&self, path: &str) -> Result<bool, ReviewResponse> {
        self.revert_file_in_folder(path, None)
    }

    fn revert_file_in_folder(
        &self,
        path: &str,
        folder: Option<&str>,
    ) -> Result<bool, ReviewResponse> {
        let folder = folder.map(|p| {
            PathBuf::from(p)
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        });
        let mut file = self
            .list_changes()
            .unwrap()
            .into_iter()
            .find(|e| e.path == path && (folder.is_none() || folder == e.folder_root))
            .map(request)
            .ok_or(ReviewResponse::InvalidPath)?;
        file.folder_root = folder;
        match self.review(Some(&file), || true) {
            ReviewResponse::Reverted { reverted, .. } => Ok(reverted),
            other => Err(other),
        }
    }
}

#[test]
fn revert_rechecks_the_complete_file_revision_mount_and_permission() {
    let dir = tempfile::tempdir().unwrap();
    init_git_repo(dir.path(), "tracked", "v1");
    let path = dir.path().join("notes");
    let text = "x".repeat(50_000);
    std::fs::write(&path, &text).unwrap();
    let svc = WorkspaceChangesService::new(dir.path());
    let file = request(svc.list_changes().unwrap().pop().unwrap());
    let mut switched = svc.snapshot.clone();
    switched.workspace_id = "replacement".into();
    let switched = WorkspaceChangesService::from_snapshot(switched);
    assert_eq!(
        switched.review(Some(&file), || true),
        ReviewResponse::Conflict
    );
    let mut old = file.clone();
    old.revision = None;
    assert_eq!(svc.review(Some(&old), || true), ReviewResponse::Conflict);
    let permissions = std::cell::Cell::new(true);
    assert_eq!(
        svc.review(Some(&file), || permissions.replace(false)),
        ReviewResponse::Forbidden
    );
    assert_eq!(svc.review(None, || false), ReviewResponse::Forbidden);
    std::fs::write(&path, format!("{text}a")).unwrap();
    assert_eq!(svc.review(Some(&file), || true), ReviewResponse::Conflict);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{text}a"));
}

#[cfg(unix)]
#[test]
fn redirected_mount_cannot_be_used_for_git() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = dir.path().join("mounted");
    let other = dir.path().join("other");
    init_git_repo(&mounted, "a", "a");
    std::fs::write(mounted.join("a"), "edited").unwrap();
    let svc = WorkspaceChangesService::new(&mounted);
    let file = request(svc.list_changes().unwrap().pop().unwrap());
    std::fs::rename(&mounted, &other).unwrap();
    std::os::unix::fs::symlink(&other, &mounted).unwrap();
    assert_eq!(svc.review(None, || true), ReviewResponse::Unavailable);
    assert_eq!(
        svc.review(Some(&file), || true),
        ReviewResponse::Unavailable
    );
    assert_eq!(std::fs::read_to_string(other.join("a")).unwrap(), "edited");
}

#[test]
fn workspace_branch_reads_relative_worktree_metadata_and_rejects_invalid_head() {
    use crate::filesystem::read_git_branch;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let checkout = root.join("checkout");
    let metadata = root.join("source/.git/worktrees/checkout");
    std::fs::create_dir(&checkout).unwrap();
    std::fs::create_dir_all(&metadata).unwrap();
    let gitfile = checkout.join(".git");
    let head = metadata.join("HEAD");
    std::fs::write(&gitfile, "gitdir: ../source/.git/worktrees/checkout\n").unwrap();
    std::fs::write(&head, "ref: refs/heads/feature/分支\n").unwrap();
    assert_eq!(read_git_branch(&checkout).as_deref(), Some("feature/分支"));
    for length in [40, 64] {
        std::fs::write(&head, "a".repeat(length)).unwrap();
        assert_eq!(read_git_branch(&checkout).as_deref(), Some("aaaaaaa"));
    }
    for invalid in [
        "中文分支",
        "1234567",
        "ref: refs/heads/",
        "ref: refs/heads/a\nb",
    ] {
        std::fs::write(&head, invalid).unwrap();
        assert_eq!(read_git_branch(&checkout), None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let other = root.join("other");
        std::fs::write(&other, "ref: refs/heads/private").unwrap();
        std::fs::remove_file(&head).unwrap();
        symlink(&other, &head).unwrap();
        assert_eq!(read_git_branch(&checkout), None);
        std::fs::remove_file(&head).unwrap();
        std::fs::write(&head, "ref: refs/heads/private").unwrap();
        std::fs::remove_file(&gitfile).unwrap();
        symlink(&metadata, &gitfile).unwrap();
        assert_eq!(read_git_branch(&checkout), None);
    }
}
