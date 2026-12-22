//! Unit tests for `agistack-host` cloud auth policy, bootstrap admin config,
//! and Cloud PostgreSQL vs SQLite storage bundle projection-checkpoint wiring.

use super::*;

#[test]
fn cloud_auth_policy_enforces_unconditional_auth_and_strong_secret() {
    assert!(resolve_cloud_auth_policy(None, None).is_err());
    assert!(resolve_cloud_auth_policy(None, Some("short-secret")).is_err());
    assert!(
        resolve_cloud_auth_policy(None, Some("agistack-dev-signing-secret-change-me")).is_err()
    );
    // Whitespace-only 32-space secret, internal-whitespace-padded secret, and
    // whitespace-padded default dev secret MUST fail closed.
    assert!(resolve_cloud_auth_policy(None, Some(&" ".repeat(32))).is_err());
    let internal_spaces = format!("a{}b", " ".repeat(30));
    assert!(resolve_cloud_auth_policy(None, Some(&internal_spaces)).is_err());
    assert!(!is_strong_jwt_secret(&internal_spaces));
    assert!(
        resolve_cloud_auth_policy(None, Some(" agistack-dev-signing-secret-change-me ")).is_err()
    );
    assert!(resolve_cloud_auth_policy(Some("0"), None).is_err());
    assert!(resolve_cloud_auth_policy(Some("false"), None).is_err());

    let strong = "0123456789abcdef0123456789abcdef";
    let policy = resolve_cloud_auth_policy(None, Some(&format!("  {strong}  "))).unwrap();
    assert!(policy.require_auth);
    assert_eq!(policy.jwt_secret.as_deref(), Some(strong.as_bytes()));

    let insecure_one = resolve_cloud_auth_policy(Some("1"), None).unwrap();
    assert!(!insecure_one.require_auth);
    assert_eq!(insecure_one.jwt_secret, None);

    let insecure_spaces = resolve_cloud_auth_policy(Some("1"), Some(&" ".repeat(40))).unwrap();
    assert!(!insecure_spaces.require_auth);
    assert_eq!(insecure_spaces.jwt_secret, None);

    let insecure_internal = resolve_cloud_auth_policy(Some("1"), Some(&internal_spaces)).unwrap();
    assert!(!insecure_internal.require_auth);
    assert_eq!(insecure_internal.jwt_secret, None);

    let insecure_true = resolve_cloud_auth_policy(Some("TRUE"), Some(strong)).unwrap();
    assert!(!insecure_true.require_auth);
    assert_eq!(insecure_true.jwt_secret.as_deref(), Some(strong.as_bytes()));
}

#[test]
fn bootstrap_admin_config_validates_role_and_password_fail_closed() {
    // Invalid role fails closed EVEN when email and password are empty/absent.
    assert!(resolve_bootstrap_admin_config(None, None, Some("bogus_role"), None).is_err());
    assert!(
        resolve_bootstrap_admin_config(Some("root@cloud.test"), Some(""), Some("bogus"), None)
            .is_err()
    );
    // Email set with missing, empty, or pure-whitespace password fails closed.
    assert!(resolve_bootstrap_admin_config(Some("root@cloud.test"), None, None, None).is_err());
    assert!(resolve_bootstrap_admin_config(Some("root@cloud.test"), Some(""), None, None).is_err());
    assert!(
        resolve_bootstrap_admin_config(Some("root@cloud.test"), Some("    "), None, None).is_err()
    );
    assert!(
        resolve_bootstrap_admin_config(Some("root@cloud.test"), Some("  ab  "), None, None)
            .is_err()
    );
    // Neither email nor invalid role -> None.
    assert_eq!(
        resolve_bootstrap_admin_config(None, None, None, None).unwrap(),
        None
    );
    // Valid default role is Superadmin.
    let cfg = resolve_bootstrap_admin_config(
        Some("  root@cloud.test "),
        Some("Str0ngPass!"),
        None,
        Some("  acme "),
    )
    .unwrap()
    .unwrap();
    assert_eq!(cfg.email, "root@cloud.test");
    assert_eq!(cfg.tenant_id, "acme");
    assert_eq!(cfg.role, TenantRole::Superadmin);
}

#[test]
fn desktop_ipc_secret_enforces_fail_closed_when_required() {
    let err_none = resolve_desktop_ipc_secret(true, None).unwrap_err();
    assert!(err_none.contains("AGISTACK_IPC_SECRET"));
    let err_empty = resolve_desktop_ipc_secret(true, Some("")).unwrap_err();
    assert!(err_empty.contains("AGISTACK_IPC_SECRET"));
    let err_ws = resolve_desktop_ipc_secret(true, Some("   \t ")).unwrap_err();
    assert!(err_ws.contains("AGISTACK_IPC_SECRET"));

    assert_eq!(
        resolve_desktop_ipc_secret(true, Some("  my-secret-123  ")).unwrap(),
        Some("my-secret-123".to_string())
    );
    assert_eq!(resolve_desktop_ipc_secret(false, None).unwrap(), None);
}

#[test]
fn cors_origins_env_overrides_profile_and_trims_empty_duplicates() {
    let profile = vec!["http://localhost:3000".to_string()];
    assert_eq!(resolve_cors_origins(&profile, None), profile);
    assert_eq!(resolve_cors_origins(&profile, Some("  ,  ")), profile);
    assert_eq!(
        resolve_cors_origins(
            &profile,
            Some(" https://a.example/ , , https://b.example, https://a.example ")
        ),
        vec![
            "https://a.example".to_string(),
            "https://b.example".to_string()
        ]
    );
    assert_eq!(
        resolve_cors_origins(&profile, Some("*")),
        vec!["*".to_string()]
    );
    assert_eq!(
        resolve_cors_origins(
            &profile,
            Some("https://bad\r\n.example, https://good.example/")
        ),
        vec!["https://good.example".to_string()]
    );
}

#[test]
fn open_credential_vault_returns_none_without_panicking_when_vault_path_is_blocked() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("credential-vault"), b"not-a-directory").unwrap();
    assert!(open_credential_vault(tmp.path()).is_none());
}

#[test]
fn cli_parses_metrics_bind_flag_and_env() {
    let from_flag = HostCli::parse_from_args_with_env(
        ["--profile", "cloud", "--metrics-bind", "0.0.0.0:9090"],
        |_| None,
    );
    assert_eq!(from_flag.metrics_bind.as_deref(), Some("0.0.0.0:9090"));

    let from_env = HostCli::parse_from_args_with_env(["--profile", "cloud"], |k| {
        (k == "AGISTACK_METRICS_BIND").then(|| "127.0.0.1:9191".to_string())
    });
    assert_eq!(from_env.metrics_bind.as_deref(), Some("127.0.0.1:9191"));

    let flag_overrides_env = HostCli::parse_from_args_with_env(
        ["--profile", "cloud", "--metrics-bind", "0.0.0.0:9090"],
        |k| (k == "AGISTACK_METRICS_BIND").then(|| "127.0.0.1:9191".to_string()),
    );
    assert_eq!(
        flag_overrides_env.metrics_bind.as_deref(),
        Some("0.0.0.0:9090")
    );
}

#[tokio::test]
async fn desktop_storage_bundle_wires_sqlite_checkpoints_vectors_and_durable_inbox() {
    let dir = std::env::temp_dir().join(format!("agistack-main-st-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
    let profile_cfg = load_runtime_profile(HostProfile::Desktop).unwrap();
    let cli = HostCli {
        profile: HostProfile::Desktop,
        bind: Some("127.0.0.1:0".into()),
        metrics_bind: None,
        data_dir: dir.clone(),
        data_dir_explicit: true,
        workspace: dir.clone(),
        web_dist: None,
        prompt: None,
        session_id: "s".into(),
        preset: None,
        plugin_packages: Vec::new(),
        disable_external_plugins: false,
        seed_plugins_dir: None,
        local_market_dir: None,
        dev_market_fake_dns: false,
        skip_default_plugins: true,
    };
    let preconnected =
        prepare_cloud_storage(&cli, &profile_cfg, Some("127.0.0.1:0".parse().unwrap()))
            .await
            .unwrap();
    let bundle = open_storage(&cli, preconnected, &sqlite).unwrap();
    assert!(bundle.projection_checkpoints.is_some());
    assert!(bundle.durable_inbox.is_some());
    assert!(bundle.vectors.is_some());
    assert!(bundle.session_leases.is_none());
    drop(bundle);
    drop(sqlite);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_durable_inbox_adapter_recovers_staggered_steers_across_db_reopen() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
    use agistack_core::agent::session::{
        ContentBlock, DerivedModelMessage, EpochHeader, SessionEventPayload, StopReason,
    };
    use agistack_core::ports::CoreResult;
    use agistack_harness::DURABLE_INBOX_KEY_PREFIX;
    use tokio::sync::Notify;

    struct BlockingTurnModel {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        entered_flag: Arc<AtomicBool>,
    }

    #[async_trait::async_trait]
    impl SurfaceModelPort for BlockingTurnModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            self.entered_flag.store(true, Ordering::SeqCst);
            self.entered.notify_waiters();
            let _ = tokio::time::timeout(Duration::from_secs(5), self.release.notified()).await;
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text { text: "ok".into() }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let dir = std::env::temp_dir().join(format!("agistack-wal-reopen-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("agistack.db");

    {
        let sqlite = SqliteStore::open(&db_path).unwrap();
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let entered_flag = Arc::new(AtomicBool::new(false));
        let rt1 = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                ..HarnessConfig::default()
            },
            Arc::new(sqlite.sessions()),
            Arc::new(BlockingTurnModel {
                entered: Arc::clone(&entered),
                release: Arc::clone(&release),
                entered_flag: Arc::clone(&entered_flag),
            }),
        )
        .with_projection_checkpoints(Arc::new(sqlite.projection_checkpoints()))
        .with_durable_inbox(Arc::new(crate::wiring::SqliteDurableInboxAdapter(
            sqlite.state(),
        )))
        .into_arc();

        rt1.create_session_header_if_absent_for_tenant("s-sqlite-wal", "default", None, None, None)
            .await
            .unwrap();

        let wait_entered = entered.notified();
        let rt1_bg = Arc::clone(&rt1);
        let turn_handle = tokio::spawn(async move {
            let _ = rt1_bg
                .send_message_with_attachments_for_tenant(
                    "s-sqlite-wal",
                    "default",
                    "initial-turn",
                    None,
                    &[],
                )
                .await;
        });
        if !entered_flag.load(Ordering::SeqCst) {
            tokio::time::timeout(Duration::from_secs(5), wait_entered)
                .await
                .expect("Turn 1 must enter barrier");
        }

        // Fire 8 staggered steers while Turn 1 holds slot.lock (turn_running == true).
        for i in 0..8usize {
            let start = Instant::now();
            rt1.steer_message_for_tenant("s-sqlite-wal", "default", &format!("SQL_STEER_{i}"))
                .await
                .unwrap();
            assert!(
                start.elapsed() < Duration::from_millis(300),
                "sqlite steer {i} exceeded 300ms"
            );
            tokio::time::sleep(Duration::from_millis(3)).await;
        }

        // Verify load_legacy_settings_map NEVER leaks internal `inbox-wal:` rows!
        let legacy_map = load_legacy_settings_map(&sqlite.state());
        assert!(
            !legacy_map
                .keys()
                .any(|k| k.starts_with(DURABLE_INBOX_KEY_PREFIX)),
            "load_legacy_settings_map must filter internal inbox-wal: entries"
        );
        let pending_rows = sqlite
            .state()
            .list_settings_prefix_async(DURABLE_INBOX_KEY_PREFIX.to_string())
            .await
            .unwrap();
        assert_eq!(pending_rows.len(), 8);

        // Simulate abrupt SIGKILL by aborting background turn task and closing SQLite handle.
        turn_handle.abort();
        let _ = turn_handle.await;
        drop(rt1);
        drop(sqlite);
    }

    // Reopen SQLite from disk in a brand-new HarnessRuntime and run startup recovery!
    let sqlite2 = SqliteStore::open(&db_path).unwrap();
    let rt2 = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(sqlite2.sessions()),
        Arc::new(BlockingTurnModel {
            entered: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
            entered_flag: Arc::new(AtomicBool::new(false)),
        }),
    )
    .with_projection_checkpoints(Arc::new(sqlite2.projection_checkpoints()))
    .with_durable_inbox(Arc::new(crate::wiring::SqliteDurableInboxAdapter(
        sqlite2.state(),
    )))
    .into_arc();

    let recovered = rt2.recover_durable_inbox().await.unwrap();
    assert_eq!(recovered, 8);

    let log = rt2.load_session("s-sqlite-wal").await.unwrap();
    for (idx, ev) in log.events().iter().enumerate() {
        assert_eq!(ev.seq, idx as u64, "contiguous seq after SQLite recovery");
    }
    let steer_texts: Vec<String> = log
        .iter_events()
        .filter_map(|e| match &e.payload {
            SessionEventPayload::InboxSpliced { inserted, .. } => Some(
                inserted
                    .iter()
                    .flat_map(|q| q.content.iter())
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } if text.starts_with("SQL_STEER_") => {
                            Some(text.clone())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .flatten()
        .collect();
    let expected: Vec<String> = (0..8).map(|i| format!("SQL_STEER_{i}")).collect();
    assert_eq!(steer_texts, expected);

    let snap = rt2.snapshot("s-sqlite-wal").await.unwrap();
    assert_eq!(snap.pending_inbox_next_step, 8);
    assert_eq!(snap.event_count, log.events().len());

    let remaining_wal = sqlite2
        .state()
        .list_settings_prefix_async(DURABLE_INBOX_KEY_PREFIX.to_string())
        .await
        .unwrap();
    assert!(
        remaining_wal.is_empty(),
        "0 inbox-wal: rows may remain after recovery"
    );

    drop(rt2);
    drop(sqlite2);
    let _ = std::fs::remove_dir_all(&dir);
}
