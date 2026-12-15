use super::*;
use std::path::PathBuf;

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("agistack-{prefix}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn read_workspace_file_rejects_traversal_and_reads_valid_file() {
    let dir = TempTestDir::new("ws-read");
    let file = dir.path().join("hello.rs");
    fs::write(&file, "fn main() {}\n").unwrap();

    let roots = vec![dir.path().canonicalize().unwrap()];
    let ok = read_workspace_file_content_in_roots(&roots, "hello.rs", None, None).unwrap();
    assert_eq!(ok.language, "rust");
    assert_eq!(ok.line_count, 1);
    assert!(!ok.is_binary);

    let err =
        read_workspace_file_content_in_roots(&roots, "../etc/passwd", None, None).unwrap_err();
    assert!(err.contains("traversal") || err.contains("escapes"));
}

#[test]
fn list_directory_filters_hidden_and_creates_safe_subdir() {
    let dir = TempTestDir::new("ws-list");
    fs::create_dir(dir.path().join(".secret")).unwrap();
    fs::create_dir(dir.path().join("visible")).unwrap();
    fs::write(dir.path().join("Cargo.toml"), "[package]\nname='x'\n").unwrap();

    let no_hidden = list_directory(Some(dir.path().to_str().unwrap()), dir.path(), false).unwrap();
    assert!(no_hidden.entries.iter().all(|e| !e.is_hidden));
    assert!(no_hidden
        .metadata
        .detected_languages
        .contains(&"Rust".to_string()));

    let with_hidden = list_directory(Some(dir.path().to_str().unwrap()), dir.path(), true).unwrap();
    assert!(with_hidden.entries.iter().any(|e| e.name == ".secret"));

    assert!(create_directory(dir.path().to_str().unwrap(), "../escape").is_err());
    let created = create_directory(dir.path().to_str().unwrap(), "sub").unwrap();
    assert!(Path::new(&created).is_dir());
}

#[test]
fn validate_workspace_root_blocks_system_roots_and_fail_closed_allowlist() {
    for blocked in ["/", "/etc", "/etc/ssh", "/proc", "/run", "/var/run"] {
        assert!(
            validate_workspace_root_with_env(Path::new(blocked), None).is_err(),
            "expected blocked root {blocked}"
        );
    }

    let parent = TempTestDir::new("ws-allowlist");
    let dir_a = parent.path().join("alpha");
    let dir_a_sub = dir_a.join("sub");
    let dir_a_evil = parent.path().join("alpha_evil");
    let dir_b = parent.path().join("beta");
    fs::create_dir_all(&dir_a_sub).unwrap();
    fs::create_dir_all(&dir_a_evil).unwrap();
    fs::create_dir_all(&dir_b).unwrap();

    let dir_a_canon = dir_a.canonicalize().unwrap();
    let dir_a_sub_canon = dir_a_sub.canonicalize().unwrap();
    let dir_a_evil_canon = dir_a_evil.canonicalize().unwrap();
    let dir_b_canon = dir_b.canonicalize().unwrap();

    // Fail-closed: non-empty env pointing only to nonexistent directories must reject!
    assert!(validate_workspace_root_with_env(
        &dir_a_canon,
        Some("/nonexistent/agistack/allowlist/root")
    )
    .is_err());

    let allow = dir_a_canon.to_string_lossy().into_owned();
    assert!(validate_workspace_root_with_env(&dir_a_canon, Some(&allow)).is_ok());
    assert!(validate_workspace_root_with_env(&dir_a_sub_canon, Some(&allow)).is_ok());
    assert!(validate_workspace_root_with_env(&dir_a_evil_canon, Some(&allow)).is_err());
    assert!(validate_workspace_root_with_env(&dir_b_canon, Some(&allow)).is_err());

    // Fail-closed: colon-only, whitespace-only, or nonexistent allowlist values MUST reject.
    assert!(validate_workspace_root_with_env(&dir_a_canon, Some(":::")).is_err());
    assert!(validate_workspace_root_with_env(&dir_a_canon, Some(" : : ")).is_err());
    assert!(validate_workspace_root_with_env(&dir_a_canon, Some("   ")).is_err());
    assert!(validate_workspace_root_with_env(&dir_a_canon, Some("\t\n")).is_err());

    // Unset (None) or empty string ("") falls back to blocklist only.
    assert!(validate_workspace_root_with_env(&dir_b_canon, None).is_ok());
    assert!(validate_workspace_root_with_env(&dir_b_canon, Some("")).is_ok());
}

#[test]
fn resolve_and_validate_terminal_cwd_enforces_containment_symlinks_and_dirs() {
    let parent = TempTestDir::new("term-cwd");
    let ws = parent.path().join("workspace");
    let sub = ws.join("sub");
    let outside = parent.path().join("outside");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(ws.join("file.txt"), "hello").unwrap();

    let ws_canon = ws.canonicalize().unwrap();
    let sub_canon = sub.canonicalize().unwrap();

    assert_eq!(
        resolve_and_validate_terminal_cwd_with_env(&ws, None, None).unwrap(),
        ws_canon
    );
    assert_eq!(
        resolve_and_validate_terminal_cwd_with_env(&ws, Some("   "), None).unwrap(),
        ws_canon
    );
    assert_eq!(
        resolve_and_validate_terminal_cwd_with_env(&ws, Some("sub"), None).unwrap(),
        sub_canon
    );

    let err_traversal =
        resolve_and_validate_terminal_cwd_with_env(&ws, Some("../outside"), None).unwrap_err();
    assert_eq!(err_traversal.0, 403);

    for sys in ["/etc", "/"] {
        let err_sys = resolve_and_validate_terminal_cwd_with_env(&ws, Some(sys), None).unwrap_err();
        assert_eq!(err_sys.0, 403, "expected 403 for {sys}");
    }

    // File inside a blocked system root returns 403 (not 400) when present.
    if Path::new("/etc/passwd").exists() {
        let err_etc_file =
            resolve_and_validate_terminal_cwd_with_env(&ws, Some("/etc/passwd"), None).unwrap_err();
        assert_eq!(err_etc_file.0, 403);
    }

    // Colon-only and whitespace-only allowlists fail closed with 403 even for default cwd.
    let err_colons =
        resolve_and_validate_terminal_cwd_with_env(&ws, None, Some(":::")).unwrap_err();
    assert_eq!(err_colons.0, 403);
    let err_spaces =
        resolve_and_validate_terminal_cwd_with_env(&ws, None, Some("   ")).unwrap_err();
    assert_eq!(err_spaces.0, 403);

    let err_missing =
        resolve_and_validate_terminal_cwd_with_env(&ws, Some("does-not-exist"), None).unwrap_err();
    assert_eq!(err_missing.0, 400);

    let err_file =
        resolve_and_validate_terminal_cwd_with_env(&ws, Some("file.txt"), None).unwrap_err();
    assert_eq!(err_file.0, 400);

    if resolve_home_dir().is_some() {
        let err_home =
            resolve_and_validate_terminal_cwd_with_env(&ws, Some("~"), None).unwrap_err();
        assert_eq!(err_home.0, 403);
    }

    // Workspace root itself outside configured allowlist -> 403 even for cwd: None.
    let outside_allow = outside
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let err_allow =
        resolve_and_validate_terminal_cwd_with_env(&ws, None, Some(&outside_allow)).unwrap_err();
    assert_eq!(err_allow.0, 403);

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link_etc = ws.join("link_etc");
        symlink("/etc", &link_etc).unwrap();
        let err_etc =
            resolve_and_validate_terminal_cwd_with_env(&ws, Some("link_etc"), None).unwrap_err();
        assert_eq!(err_etc.0, 403);

        let link_out = ws.join("link_out");
        symlink(&outside, &link_out).unwrap();
        let err_out =
            resolve_and_validate_terminal_cwd_with_env(&ws, Some("link_out"), None).unwrap_err();
        assert_eq!(err_out.0, 403);

        let link_in = ws.join("link_sub");
        symlink(&sub, &link_in).unwrap();
        assert_eq!(
            resolve_and_validate_terminal_cwd_with_env(&ws, Some("link_sub"), None).unwrap(),
            sub_canon
        );
    }
}

#[test]
fn read_workspace_file_in_roots_supports_explicit_folder_prefix_and_blocks_escape() {
    let root_a = TempTestDir::new("ws-multi-a");
    let root_b = TempTestDir::new("ws-multi-b");
    let outside = TempTestDir::new("ws-outside");

    fs::write(root_a.path().join("README.md"), "# Folder A\n").unwrap();
    fs::write(root_b.path().join("README.md"), "# Folder B\n").unwrap();
    fs::write(outside.path().join("secret.txt"), "nope\n").unwrap();

    let roots = vec![
        root_a.path().canonicalize().unwrap(),
        root_b.path().canonicalize().unwrap(),
    ];

    // Default relative resolves against primary (root_a)
    let a_res = read_workspace_file_content_in_roots(&roots, "README.md", None, None).unwrap();
    assert!(a_res.content.contains("Folder A"));

    // Explicit folder_root resolves same relative path in root_b
    let b_res = read_workspace_file_content_in_roots(
        &roots,
        "README.md",
        Some(root_b.path().to_str().unwrap()),
        None,
    )
    .unwrap();
    assert!(b_res.content.contains("Folder B"));
    assert_eq!(
        b_res.folder_name.as_deref(),
        root_b.path().file_name().and_then(|s| s.to_str())
    );

    // Labeled prefix `<folder_b>/README.md` resolves root_b
    let b_name = root_b.path().file_name().unwrap().to_string_lossy();
    let prefix_res =
        read_workspace_file_content_in_roots(&roots, &format!("{b_name}/README.md"), None, None)
            .unwrap();
    assert!(prefix_res.content.contains("Folder B"));

    // An explicit root keeps a same-named first path component intact.
    let nested = root_b.path().join(b_name.as_ref());
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("README.md"), "nested").unwrap();
    let nested_res = read_workspace_file_content_in_roots(
        &roots,
        &format!("{b_name}/README.md"),
        root_b.path().to_str(),
        None,
    )
    .unwrap();
    assert_eq!(nested_res.content, "nested");

    // Unmounted folder_root and outside absolute path are rejected
    assert!(read_workspace_file_content_in_roots(
        &roots,
        "secret.txt",
        Some(outside.path().to_str().unwrap()),
        None
    )
    .is_err());
    assert!(read_workspace_file_content_in_roots(
        &roots,
        outside.path().join("secret.txt").to_str().unwrap(),
        None,
        None
    )
    .is_err());
}
#[test]
fn terminal_cwd_accepts_only_mounted_folders() {
    let parent = TempTestDir::new("workspace-terminal");
    let alpha = parent.path().join("alpha");
    let beta = parent.path().join("beta");
    fs::create_dir_all(&alpha).unwrap();
    fs::create_dir_all(&beta).unwrap();
    let roots = vec![alpha.canonicalize().unwrap(), beta.canonicalize().unwrap()];
    assert_eq!(
        resolve_and_validate_terminal_cwd(&roots, None).unwrap(),
        roots[0]
    );
    assert_eq!(
        resolve_and_validate_terminal_cwd(&roots, beta.to_str()).unwrap(),
        roots[1]
    );
    assert_eq!(
        resolve_and_validate_terminal_cwd(&roots[..1], beta.to_str())
            .unwrap_err()
            .0,
        403
    );
}

#[cfg(unix)]
#[test]
fn preview_and_pty_reject_retargeted_workspace_root() {
    let temp = TempTestDir::new("retarget-workspace");
    let base = temp.path().canonicalize().unwrap();
    let authorized = base.join("authorized");
    let other = base.join("other");
    fs::create_dir(&authorized).unwrap();
    fs::create_dir(&other).unwrap();
    fs::write(other.join("hello.txt"), "outside").unwrap();
    let roots = vec![authorized.clone()];
    fs::remove_dir(&authorized).unwrap();
    std::os::unix::fs::symlink(&other, &authorized).unwrap();
    assert!(read_workspace_file_content_in_roots(&roots, "hello.txt", None, None).is_err());
    assert!(resolve_and_validate_terminal_cwd(&roots, None).is_err());
}
