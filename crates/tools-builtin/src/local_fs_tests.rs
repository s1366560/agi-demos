use super::*;

#[tokio::test]
async fn resolve_normalizes_aliases_and_rejects_escapes_and_symlink_writes() {
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir_all(ws.path().join("sub")).unwrap();
    fs::write(ws.path().join("a.txt"), "hello").unwrap();
    fs::write(outside.path().join("secret.txt"), "secret").unwrap();

    let adapter = LocalFileSystemAdapter::new(ws.path());
    let t1 = adapter.resolve("./a.txt", None).await.unwrap();
    let t2 = adapter.resolve("a.txt", None).await.unwrap();
    let t3 = adapter.resolve("sub/../a.txt", None).await.unwrap();
    let t4 = adapter
        .resolve(&ws.path().join("a.txt").display().to_string(), None)
        .await
        .unwrap();
    assert_eq!(t1.target_key, t2.target_key);
    assert_eq!(t2.target_key, t3.target_key);
    assert_eq!(t3.target_key, t4.target_key);

    assert!(matches!(
        adapter.resolve("../secret.txt", None).await.unwrap_err(),
        FsError::PathEscape { .. }
    ));

    #[cfg(unix)]
    {
        let ext_link = ws.path().join("ext_link");
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), &ext_link).unwrap();
        assert!(matches!(
            adapter.resolve("ext_link", None).await.unwrap_err(),
            FsError::PathEscape { .. }
        ));

        let dangling = ws.path().join("dangling");
        std::os::unix::fs::symlink(ws.path().join("does_not_exist"), &dangling).unwrap();
        assert!(matches!(
            adapter.resolve("dangling", None).await.unwrap_err(),
            FsError::PathEscape { .. }
        ));

        let intra = ws.path().join("intra_link");
        std::os::unix::fs::symlink(ws.path().join("a.txt"), &intra).unwrap();
        let intra_target = adapter.resolve("intra_link", None).await.unwrap();
        // Reading through intra-workspace symlink canonicalizes cleanly.
        let (bytes, _) = adapter.read(&intra_target).await.unwrap();
        assert_eq!(bytes, b"hello");
        // Writing directly onto intra-workspace symlink fails closed.
        let err = adapter
            .write_atomic(&intra_target, b"hacked", FsWriteIntent::Unconditional)
            .await
            .unwrap_err();
        assert!(matches!(err, FsError::PermissionDenied { .. }));
        assert!(err.to_string().contains("SYMLINK_WRITE_DENIED"));
    }
}

#[tokio::test]
async fn cas_write_edit_patch_detect_same_length_external_mutations_and_serialize_writes() {
    let ws = tempfile::tempdir().unwrap();
    let adapter = LocalFileSystemAdapter::new(ws.path());
    let target = adapter.resolve("note.txt", None).await.unwrap();

    let created = adapter
        .write_atomic(&target, b"aaaa\n", FsWriteIntent::CreateIfAbsent)
        .await
        .unwrap();
    assert!(created.created);

    // CreateIfAbsent must reject an already-existing file.
    assert!(matches!(
        adapter
            .write_atomic(&target, b"xxxx\n", FsWriteIntent::CreateIfAbsent)
            .await
            .unwrap_err(),
        FsError::AlreadyExists { .. }
    ));

    // Same-millisecond, same-byte-length external disk change ("aaaa" -> "bbbb").
    fs::write(ws.path().join("note.txt"), b"bbbb\n").unwrap();

    // ReplaceIfVersion with stale version must reject without clobbering disk!
    let stale_write = adapter
        .write_atomic(
            &target,
            b"cccc\n",
            FsWriteIntent::ReplaceIfVersion {
                version: created.version.clone(),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(stale_write, FsError::StaleVersion { .. }));
    assert_eq!(
        fs::read_to_string(ws.path().join("note.txt")).unwrap(),
        "bbbb\n"
    );

    // Stale edit must also reject.
    let stale_edit = adapter
        .edit(
            &target,
            &FsEditRequest {
                old_text: "bbbb".into(),
                new_text: "dddd".into(),
                replace_all: false,
            },
            Some(&created.version),
        )
        .await
        .unwrap_err();
    assert!(matches!(stale_edit, FsError::StaleVersion { .. }));

    // Fresh read -> edit -> patch chain advances FsVersion cleanly.
    let (_bytes, fresh_v) = adapter.read(&target).await.unwrap();
    let edited = adapter
        .edit(
            &target,
            &FsEditRequest {
                old_text: "bbbb".into(),
                new_text: "line1".into(),
                replace_all: false,
            },
            Some(&fresh_v),
        )
        .await
        .unwrap();
    let stat_after_edit = adapter.stat(&target).await.unwrap().unwrap();
    assert_eq!(edited.version, stat_after_edit.version);

    let patched = adapter
        .patch(
            &target,
            "@@ -1,1 +1,1 @@\n-line1\n+line2\n",
            Some(&edited.version),
        )
        .await
        .unwrap();
    let (final_bytes, final_v) = adapter.read(&target).await.unwrap();
    assert_eq!(final_bytes, b"line2\n");
    assert_eq!(patched.version, final_v);

    // Concurrent atomic writes on the same target never fail or corrupt.
    let mut tasks = Vec::new();
    for i in 0..8 {
        let a = adapter.clone();
        let t = target.clone();
        tasks.push(tokio::spawn(async move {
            a.write_atomic(
                &t,
                format!("val-{i}\n").as_bytes(),
                FsWriteIntent::Unconditional,
            )
            .await
        }));
    }
    for handle in tasks {
        handle.await.unwrap().unwrap();
    }
    let final_str = fs::read_to_string(ws.path().join("note.txt")).unwrap();
    assert!(final_str.starts_with("val-"));
}

#[cfg(unix)]
#[tokio::test]
async fn intermediate_symlink_swap_after_resolve_is_blocked_across_all_ops() {
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir_all(ws.path().join("sub")).unwrap();
    fs::write(ws.path().join("sub/secret.txt"), "INSIDE").unwrap();
    fs::write(outside.path().join("secret.txt"), "OUTSIDE_SECRET").unwrap();

    let adapter = LocalFileSystemAdapter::new(ws.path());
    let t_file = adapter.resolve("sub/secret.txt", None).await.unwrap();
    let t_missing = adapter.resolve("sub/missing.txt", None).await.unwrap();
    let t_dir = adapter.resolve("sub", None).await.unwrap();
    let t_new = adapter.resolve("sub/nested/pwn.txt", None).await.unwrap();

    // Swap ws/sub -> external symlink after resolve().
    fs::remove_dir_all(ws.path().join("sub")).unwrap();
    std::os::unix::fs::symlink(outside.path(), ws.path().join("sub")).unwrap();

    let read_err = adapter.read(&t_file).await.unwrap_err();
    assert!(matches!(read_err, FsError::PathEscape { .. }));
    assert!(read_err.to_string().contains("SYMLINK_ESCAPE_DENIED"));

    // Both existing and missing targets fail identically with PathEscape (zero existence oracle).
    assert!(matches!(
        adapter.stat(&t_file).await.unwrap_err(),
        FsError::PathEscape { .. }
    ));
    assert!(matches!(
        adapter.stat(&t_missing).await.unwrap_err(),
        FsError::PathEscape { .. }
    ));
    assert!(matches!(
        adapter.list(&t_dir, 2).await.unwrap_err(),
        FsError::PathEscape { .. }
    ));
    assert!(matches!(
        adapter.grep("OUTSIDE", &t_dir, 10).await.unwrap_err(),
        FsError::PathEscape { .. }
    ));
    assert!(matches!(
        adapter
            .write_atomic(&t_new, b"pwn", FsWriteIntent::Unconditional)
            .await
            .unwrap_err(),
        FsError::PathEscape { .. }
    ));
    assert!(!outside.path().join("nested").exists());

    // In-place swap to intra-workspace symlink refuses write, edit, and patch.
    fs::write(ws.path().join("direct.txt"), "line1\n").unwrap();
    fs::write(ws.path().join("victim.txt"), "SAFE\n").unwrap();
    let t_direct = adapter.resolve("direct.txt", None).await.unwrap();
    fs::remove_file(ws.path().join("direct.txt")).unwrap();
    std::os::unix::fs::symlink(ws.path().join("victim.txt"), ws.path().join("direct.txt")).unwrap();

    let w_err = adapter
        .write_atomic(&t_direct, b"pwn", FsWriteIntent::Unconditional)
        .await
        .unwrap_err();
    assert!(matches!(w_err, FsError::PermissionDenied { .. }));
    assert!(w_err.to_string().contains("SYMLINK_WRITE_DENIED"));

    let e_err = adapter
        .edit(
            &t_direct,
            &FsEditRequest {
                old_text: "SAFE".into(),
                new_text: "PWN".into(),
                replace_all: false,
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(e_err, FsError::PermissionDenied { .. }));
    assert!(e_err.to_string().contains("SYMLINK_WRITE_DENIED"));

    let p_err = adapter
        .patch(&t_direct, "@@ -1,1 +1,1 @@\n-SAFE\n+PWN\n", None)
        .await
        .unwrap_err();
    assert!(matches!(p_err, FsError::PermissionDenied { .. }));
    assert!(p_err.to_string().contains("SYMLINK_WRITE_DENIED"));
    assert_eq!(
        fs::read_to_string(ws.path().join("victim.txt")).unwrap(),
        "SAFE\n"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cwd_scoped_intra_workspace_symlink_refuses_write_edit_and_patch() {
    let ws = tempfile::tempdir().unwrap();
    fs::write(ws.path().join("a.txt"), "line1\n").unwrap();
    fs::create_dir_all(ws.path().join("sub")).unwrap();
    std::os::unix::fs::symlink(ws.path().join("a.txt"), ws.path().join("sub/link")).unwrap();

    let adapter = LocalFileSystemAdapter::new(ws.path());
    let target = adapter.resolve("link", Some("sub")).await.unwrap();
    assert_eq!(target.display_path, "sub/link");

    let (bytes, _) = adapter.read(&target).await.unwrap();
    assert_eq!(bytes, b"line1\n");

    let w_err = adapter
        .write_atomic(&target, b"overwrite\n", FsWriteIntent::Unconditional)
        .await
        .unwrap_err();
    assert!(matches!(w_err, FsError::PermissionDenied { .. }));
    assert!(w_err.to_string().contains("SYMLINK_WRITE_DENIED"));

    let e_err = adapter
        .edit(
            &target,
            &FsEditRequest {
                old_text: "line1".into(),
                new_text: "pwned".into(),
                replace_all: false,
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(e_err, FsError::PermissionDenied { .. }));
    assert!(e_err.to_string().contains("SYMLINK_WRITE_DENIED"));

    let p_err = adapter
        .patch(&target, "@@ -1,1 +1,1 @@\n-line1\n+pwned\n", None)
        .await
        .unwrap_err();
    assert!(matches!(p_err, FsError::PermissionDenied { .. }));
    assert!(p_err.to_string().contains("SYMLINK_WRITE_DENIED"));

    assert_eq!(
        fs::read_to_string(ws.path().join("a.txt")).unwrap(),
        "line1\n"
    );
}

#[tokio::test]
async fn read_single_fd_streams_and_enforces_hard_size_cap() {
    let ws = tempfile::tempdir().unwrap();
    let payload = vec![b'x'; 88_800];
    fs::write(ws.path().join("probe1d.bin"), &payload).unwrap();

    let adapter = LocalFileSystemAdapter::new(ws.path());
    let target = adapter.resolve("probe1d.bin", None).await.unwrap();
    let (bytes, read_ver) = adapter.read(&target).await.unwrap();
    assert_eq!(bytes.len(), 88_800);
    let stat_info = adapter.stat(&target).await.unwrap().unwrap();
    assert_eq!(read_ver, stat_info.version);

    let small_over = ws.path().join("big.bin");
    fs::write(&small_over, vec![b'z'; 2048]).unwrap();
    let cap_err = read_single_fd_with_limit(&small_over, "big.bin", 1024).unwrap_err();
    assert!(matches!(cap_err, FsError::Io { .. }));
    assert!(cap_err.to_string().contains("FS_FILE_TOO_LARGE"));

    // Sparse file exceeding MAX_IN_MEMORY_FILE_BYTES is rejected immediately without OOM.
    let sparse_path = ws.path().join("sparse.bin");
    let f = File::create(&sparse_path).unwrap();
    f.set_len(MAX_IN_MEMORY_FILE_BYTES as u64 + 1).unwrap();
    drop(f);
    let sparse_target = adapter.resolve("sparse.bin", None).await.unwrap();

    let r_err = adapter.read(&sparse_target).await.unwrap_err();
    assert!(matches!(r_err, FsError::Io { .. }));
    assert!(r_err.to_string().contains("FS_FILE_TOO_LARGE"));

    let e_err = adapter
        .edit(
            &sparse_target,
            &FsEditRequest {
                old_text: "a".into(),
                new_text: "b".into(),
                replace_all: false,
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(e_err, FsError::Io { .. }));
    assert!(e_err.to_string().contains("FS_FILE_TOO_LARGE"));

    let p_err = adapter
        .patch(&sparse_target, "@@ -1,1 +1,1 @@\n-a\n+b\n", None)
        .await
        .unwrap_err();
    assert!(matches!(p_err, FsError::Io { .. }));
    assert!(p_err.to_string().contains("FS_FILE_TOO_LARGE"));
}

#[tokio::test]
async fn one_shot_write_guard_is_rechecked_at_rename_and_failures_leave_no_temp() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let ws = tempfile::tempdir().unwrap();
    let source = ws.path().join("a");
    fs::write(&source, b"original").unwrap();
    let calls = AtomicUsize::new(0);
    let guarded = FsLockStripes::new()
        .with_write_check(Arc::new(move || calls.fetch_add(1, Ordering::SeqCst) == 0));
    let adapter = LocalFileSystemAdapter::with_locks(ws.path(), guarded);
    let target = adapter.resolve("a", None).await.unwrap();
    let (_, version) = adapter.read(&target).await.unwrap();
    let denied = adapter
        .write_atomic(
            &target,
            b"attempt",
            FsWriteIntent::ReplaceIfVersion { version },
        )
        .await
        .unwrap_err();
    assert!(matches!(denied, FsError::PermissionDenied { .. }));
    assert_eq!(fs::read(&source).unwrap(), b"original");
    assert_eq!(fs::read_dir(ws.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn retired_and_current_adapters_share_file_revision_but_keep_original_root() {
    let ws = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    fs::write(ws.path().join("a"), b"v0").unwrap();
    fs::write(other.path().join("a"), b"untouched").unwrap();
    let locks = FsLockStripes::new();
    let old = crate::BuiltinToolsHost::new(ws.path(), "default").with_file_locks(locks.clone());
    let new = crate::BuiltinToolsHost::new(ws.path(), "default").with_file_locks(locks);
    let v2 = new.fs_adapter_for(ws.path());
    let target = v2.resolve("a", None).await.unwrap();
    let (_, version) = v2.read(&target).await.unwrap();
    let intent = FsWriteIntent::ReplaceIfVersion { version };
    let (arrived, waiting) = tokio::sync::oneshot::channel();
    let (resume, paused) = std::sync::mpsc::channel();
    let barrier = Mutex::new(Some((arrived, paused)));
    let v1 = old.clone().with_write_check(Arc::new(move || {
        let Some((arrived, paused)) = barrier.lock().unwrap().take() else {
            return true;
        };
        arrived.send(()).is_ok()
            && paused
                .recv_timeout(std::time::Duration::from_secs(10))
                .is_ok()
    }));
    let original = v1.workspace_roots();
    let observed = intent.clone();
    let pending = tokio::spawn(async move {
        v1.call_with_roots(
            "write",
            r#"{"path":"a","content":"v1"}"#,
            &original,
            crate::BuiltinToolCallOptions {
                fs_intent: Some(observed),
                ..Default::default()
            },
        )
        .await
    });
    waiting.await.unwrap();
    old.set_workspace_root(other.path());
    new.set_workspace_root(other.path());
    resume.send(()).unwrap();
    let (a, b) = tokio::join!(pending, v2.write_atomic(&target, b"v2", intent));
    a.unwrap().unwrap();
    assert!(matches!(b, Err(FsError::StaleVersion { .. })));
    assert_eq!(fs::read(ws.path().join("a")).unwrap(), b"v1");
    assert_eq!(fs::read(other.path().join("a")).unwrap(), b"untouched");
}
