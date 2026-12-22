//! Unit tests for `storage_wiring`: Rule A/B/C decision engine, early `pg_project_id` validation,
//! `NEO4J_URI` credential rejection & log sanitization, redacted `Debug`, and tenant memory resolver.

use std::net::SocketAddr;
use std::path::PathBuf;

use agistack_storage_pg::PgStore;

use super::*;
use crate::cli::{HostCli, HostProfile};
use crate::wiring::load_runtime_profile;

fn cloud_cli(bind: Option<&str>, data_dir_explicit: bool) -> HostCli {
    HostCli {
        profile: HostProfile::Cloud,
        bind: bind.map(str::to_string),
        metrics_bind: None,
        workspace: PathBuf::from("/tmp/ws"),
        data_dir: PathBuf::from("/tmp/data"),
        data_dir_explicit,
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
    }
}

fn full_pg_s3_env() -> CloudStorageEnvSnapshot {
    CloudStorageEnvSnapshot {
        database_url: Some("postgres://u:super-secret-pg@127.0.0.1:5432/agistack".into()),
        s3_bucket: Some("agistack-spills".into()),
        s3_endpoint: Some("http://127.0.0.1:9000".into()),
        s3_region: Some("us-east-1".into()),
        s3_access_key: Some("AKIASECRETKEY".into()),
        s3_secret_key: Some("S3SUPERSECRET".into()),
        s3_session_token: Some("S3SESSIONSECRET".into()),
        ..CloudStorageEnvSnapshot::default()
    }
}

#[test]
fn local_market_only_accepts_the_loopback_sqlite_plan() {
    let cfg = load_runtime_profile(HostProfile::Cloud).unwrap();
    let mut cli = cloud_cli(Some("127.0.0.1:0"), true);
    cli.local_market_dir = Some(PathBuf::from("archives"));
    let addr = "127.0.0.1:0".parse().unwrap();
    assert!(resolve_cloud_storage_plan(&cli, &cfg, addr, &Default::default()).is_ok());
    assert!(
        resolve_cloud_storage_plan(&cli, &cfg, addr, &full_pg_s3_env())
            .unwrap_err()
            .contains("local market")
    );
}

#[test]
fn cloud_storage_plan_enforces_rules_a_b_c_strictly() {
    let cfg = load_runtime_profile(HostProfile::Cloud).unwrap();
    let loopback: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let public_bind: SocketAddr = "0.0.0.0:8000".parse().unwrap();

    // Rule A: unrecognized backend override fails fast.
    let bad_env = CloudStorageEnvSnapshot {
        storage_backend_override: Some("cassandra".into()),
        ..Default::default()
    };
    assert!(resolve_cloud_storage_plan(
        &cloud_cli(Some("127.0.0.1:0"), true),
        &cfg,
        loopback,
        &bad_env
    )
    .is_err());

    // Rule B: default 0.0.0.0:8000 bind with no DATABASE_URL fails fast!
    assert!(resolve_cloud_storage_plan(
        &cloud_cli(None, false),
        &cfg,
        public_bind,
        &CloudStorageEnvSnapshot::default()
    )
    .is_err());
    // Rule B: non-loopback rejects AGISTACK_STORAGE_BACKEND=sqlite!
    let sqlite_env = CloudStorageEnvSnapshot {
        storage_backend_override: Some("sqlite".into()),
        ..Default::default()
    };
    assert!(resolve_cloud_storage_plan(
        &cloud_cli(Some("0.0.0.0:8000"), true),
        &cfg,
        public_bind,
        &sqlite_env
    )
    .is_err());
    // Rule B: loopback WITHOUT explicit --data-dir fails fast!
    assert!(resolve_cloud_storage_plan(
        &cloud_cli(Some("127.0.0.1:0"), false),
        &cfg,
        loopback,
        &CloudStorageEnvSnapshot::default()
    )
    .is_err());
    // Rule B: DATABASE_URL without S3 bucket fails fast!
    let pg_only = CloudStorageEnvSnapshot {
        database_url: Some("postgres://u:p@h/db".into()),
        ..Default::default()
    };
    assert!(resolve_cloud_storage_plan(
        &cloud_cli(Some("127.0.0.1:0"), true),
        &cfg,
        loopback,
        &pg_only
    )
    .is_err());
    // Rule B: S3_BUCKET without DATABASE_URL fails fast!
    let mut s3_only = full_pg_s3_env();
    s3_only.database_url = None;
    assert!(resolve_cloud_storage_plan(
        &cloud_cli(Some("127.0.0.1:0"), true),
        &cfg,
        loopback,
        &s3_only
    )
    .is_err());
    // Rule B: explicit AGISTACK_STORAGE_BACKEND=postgres on loopback fails fast if missing creds!
    let force_pg = CloudStorageEnvSnapshot {
        storage_backend_override: Some("postgres".into()),
        ..Default::default()
    };
    assert!(resolve_cloud_storage_plan(
        &cloud_cli(Some("127.0.0.1:0"), true),
        &cfg,
        loopback,
        &force_pg
    )
    .is_err());
    // Rule B: complete PG + S3 config succeeds with PostgresAndS3 plan!
    let plan = resolve_cloud_storage_plan(
        &cloud_cli(Some("0.0.0.0:8000"), false),
        &cfg,
        public_bind,
        &full_pg_s3_env(),
    )
    .unwrap();
    assert!(matches!(plan, CloudStoragePlan::PostgresAndS3 { .. }));

    // Rule C: explicit loopback + --data-dir with NO PG/S3 vars (even with ambient AWS_*) succeeds!
    let ambient_aws = CloudStorageEnvSnapshot {
        s3_region: Some("us-west-2".into()),
        s3_access_key: Some("AKIAAMBIENT".into()),
        s3_secret_key: Some("SECRETAMBIENT".into()),
        ..Default::default()
    };
    let local_plan = resolve_cloud_storage_plan(
        &cloud_cli(Some("127.0.0.1:0"), true),
        &cfg,
        loopback,
        &ambient_aws,
    )
    .unwrap();
    assert_eq!(
        local_plan,
        CloudStoragePlan::ExplicitLocalLoopbackSqlite {
            graph_plan: GraphStoragePlan::Sqlite
        }
    );

    // Rule C + NEO4J_URI set: requires Neo4j connection (fails fast if unreachable).
    let with_neo4j = CloudStorageEnvSnapshot {
        neo4j_uri: Some("bolt://127.0.0.1:7687".into()),
        ..Default::default()
    };
    let neo_plan = resolve_cloud_storage_plan(
        &cloud_cli(Some("127.0.0.1:0"), true),
        &cfg,
        loopback,
        &with_neo4j,
    )
    .unwrap();
    assert!(matches!(
        neo_plan,
        CloudStoragePlan::ExplicitLocalLoopbackSqlite {
            graph_plan: GraphStoragePlan::Neo4j { .. }
        }
    ));
}

#[test]
fn neo4j_uri_rejects_embedded_credentials_sanitizes_logs_and_redacts_debug() {
    let cfg = load_runtime_profile(HostProfile::Cloud).unwrap();
    let loopback: SocketAddr = "127.0.0.1:0".parse().unwrap();

    // G1-FIX-5 & G2-FIX-1 (C2-G2-01): Embedded credentials, delimiter-split passwords,
    // malformed :secret authorities, whitespace, and disallowed schemes rejected without echo.
    let secret = "super-secret-neo4j-pass-unit";
    for bad_uri in [
        format!("bolt://neo4j:{secret}@127.0.0.1:7687"),
        format!("neo4j+s://admin:{secret}@graph.internal:7687"),
        format!("neo4j:{secret}@127.0.0.1:7687"),
        "bolt://neo4j:TOPSECRET_SLASH/part2@127.0.0.1:1".to_string(),
        "bolt://neo4j:TOPSECRET_QMARK?a=1@127.0.0.1:1".to_string(),
        "bolt://neo4j:TOPSECRET_HASH#frag@127.0.0.1:1".to_string(),
        "bolt://neo4j:TOPSECRET_NOAT".to_string(),
        "neo4j:TOPSECRET_SLASH/part2@127.0.0.1:1".to_string(),
        "neo4j:TOPSECRET_QMARK?a=1@127.0.0.1:1".to_string(),
        "neo4j:TOPSECRET_HASH#frag@127.0.0.1:1".to_string(),
        "neo4j:TOPSECRET_NOAT".to_string(),
        "bolt://neo4j:TOPSECRET_WS 127.0.0.1:7687".to_string(),
        "bolt://[::1%25eth0]:7687".to_string(),
        "bolt://127.0.0.1:0".to_string(),
        "bolt://127.0.0.1:+7687".to_string(),
        "http://127.0.0.1:7687".to_string(),
    ] {
        let env = CloudStorageEnvSnapshot {
            neo4j_uri: Some(bad_uri.clone()),
            ..Default::default()
        };
        let err =
            resolve_cloud_storage_plan(&cloud_cli(Some("127.0.0.1:0"), true), &cfg, loopback, &env)
                .unwrap_err();
        assert!(
            err.contains("NEO4J_URI"),
            "unexpected error for '{bad_uri}': {err}"
        );
        for needle in [
            secret,
            "TOPSECRET_SLASH",
            "TOPSECRET_QMARK",
            "TOPSECRET_HASH",
            "TOPSECRET_NOAT",
            "TOPSECRET_WS",
        ] {
            assert!(
                !err.contains(needle),
                "NEO4J_URI validation error must never echo '{needle}': {err}"
            );
        }
    }

    // Valid Neo4j URIs pass validate_neo4j_uri cleanly.
    for valid_uri in [
        "bolt://127.0.0.1:7687",
        "neo4j+s://graph.internal:7687",
        "bolt://[::1]:7687",
        "bolt://[::1]",
        "127.0.0.1:7687",
    ] {
        assert_eq!(
            crate::storage_plan::validate_neo4j_uri(valid_uri).unwrap(),
            valid_uri
        );
    }

    // parse_safe_host_port accepts strictly host[:u16] and [ipv6][:u16].
    for good_hp in [
        "127.0.0.1:7687",
        "graph.internal:7687",
        "graph.internal",
        "[::1]:7687",
        "[::1]",
    ] {
        assert_eq!(
            crate::storage_plan::parse_safe_host_port(good_hp),
            Some(good_hp),
            "expected valid host_port '{good_hp}'"
        );
    }
    for bad_hp in [
        "",
        "neo4j:TOPSECRET_NOAT",
        "127.0.0.1:0",
        "127.0.0.1:+7687",
        "127.0.0.1:07687",
        "127.0.0.1:99999",
        "127.0.0.1:",
        ":7687",
        ".example.com:7687",
        "example.com.:7687",
        "-example.com:7687",
        "example.com-:7687",
        "a..b:7687",
        "[127.0.0.1]:7687",
        "[[::1]]:7687",
        "[::1%25eth0]:7687",
        "[::1]:0",
        "[::1]:secret",
        "a:7687:extra",
    ] {
        assert_eq!(
            crate::storage_plan::parse_safe_host_port(bad_hp),
            None,
            "expected invalid host_port '{bad_hp}' to be rejected"
        );
    }

    // sanitize_uri_for_log strips userinfo, path, query, and fragment safely and fails closed
    // on delimiter-before-@ bypasses and non-numeric :secret authorities in BOTH branches.
    assert_eq!(
        sanitize_uri_for_log("bolt://neo4j:topsecret@127.0.0.1:7687/db?token=abc#frag"),
        "bolt://127.0.0.1:7687"
    );
    assert_eq!(
        sanitize_uri_for_log("bolt+s://user:p@ss@graph.internal:7687"),
        "bolt+s://graph.internal:7687"
    );
    assert_eq!(
        sanitize_uri_for_log("neo4j://[::1]:7687"),
        "neo4j://[::1]:7687"
    );
    assert_eq!(
        sanitize_uri_for_log("bolt://127.0.0.1:7687"),
        "bolt://127.0.0.1:7687"
    );
    assert_eq!(
        sanitize_uri_for_log("neo4j+s://graph.internal:7687"),
        "neo4j+s://graph.internal:7687"
    );
    assert_eq!(
        sanitize_uri_for_log("bolt://[::1]:7687"),
        "bolt://[::1]:7687"
    );
    assert_eq!(sanitize_uri_for_log("127.0.0.1:7687"), "127.0.0.1:7687");
    for redacted in [
        "bolt://neo4j:TOPSECRET_SLASH/part2@127.0.0.1:1",
        "bolt://neo4j:TOPSECRET_QMARK?a=1@127.0.0.1:1",
        "bolt://neo4j:TOPSECRET_HASH#frag@127.0.0.1:1",
        "bolt://neo4j:TOPSECRET_NOAT",
        "bolt://neo4j:1234/part2@127.0.0.1:1",
        "neo4j:TOPSECRET_SLASH/part2@127.0.0.1:1",
        "neo4j:TOPSECRET_QMARK?a=1@127.0.0.1:1",
        "neo4j:TOPSECRET_HASH#frag@127.0.0.1:1",
        "neo4j:TOPSECRET_NOAT",
        "user:secret_only",
        "TOPSECRET_BARE",
        "bolt://[::1%25eth0]:7687",
        "bolt://127.0.0.1:0",
    ] {
        let got = sanitize_uri_for_log(redacted);
        assert_eq!(
            got, "<redacted-uri>",
            "sanitize_uri_for_log must redact '{redacted}', got '{got}'"
        );
    }

    // Custom Debug implementations mask all secrets across all 3 structs.
    let mut env = full_pg_s3_env();
    env.neo4j_uri = Some("bolt://secret-host.internal:7687".into());
    env.neo4j_password = Some("NEO4JSECRET99".into());
    let env_dbg = format!("{env:?}");
    for needle in [
        "super-secret-pg",
        "AKIASECRETKEY",
        "S3SUPERSECRET",
        "S3SESSIONSECRET",
        "secret-host.internal",
        "NEO4JSECRET99",
    ] {
        assert!(
            !env_dbg.contains(needle),
            "CloudStorageEnvSnapshot Debug leaked '{needle}': {env_dbg}"
        );
    }
    assert!(env_dbg.contains("[REDACTED]"));

    let plan = resolve_cloud_storage_plan(
        &cloud_cli(Some("0.0.0.0:8000"), false),
        &cfg,
        "0.0.0.0:8000".parse().unwrap(),
        &env,
    )
    .unwrap();
    let plan_dbg = format!("{plan:?}");
    for needle in [
        "super-secret-pg",
        "AKIASECRETKEY",
        "S3SUPERSECRET",
        "S3SESSIONSECRET",
        "secret-host.internal",
        "NEO4JSECRET99",
    ] {
        assert!(
            !plan_dbg.contains(needle),
            "CloudStoragePlan/GraphStoragePlan Debug leaked '{needle}': {plan_dbg}"
        );
    }
    assert!(plan_dbg.contains("[REDACTED]"));
}

#[test]
fn resolve_cloud_storage_plan_validates_pg_project_id_before_io() {
    let cfg = load_runtime_profile(HostProfile::Cloud).unwrap();
    let public_bind: SocketAddr = "0.0.0.0:8000".parse().unwrap();

    for bad_id in [
        "../evil",
        "proj/slash",
        "has space",
        "a\\b",
        &"p".repeat(129),
    ] {
        let mut env = full_pg_s3_env();
        env.pg_project_id = Some(bad_id.to_string());
        let err = resolve_cloud_storage_plan(&cloud_cli(None, false), &cfg, public_bind, &env)
            .unwrap_err();
        assert!(
            err.contains("AGISTACK_PG_PROJECT_ID"),
            "expected AGISTACK_PG_PROJECT_ID validation error for '{bad_id}', got: {err}"
        );
    }

    let mut ok_env = full_pg_s3_env();
    ok_env.pg_project_id = Some("prod_project-01".into());
    assert!(
        resolve_cloud_storage_plan(&cloud_cli(None, false), &cfg, public_bind, &ok_env).is_ok()
    );
}

#[tokio::test]
async fn pg_tenant_memory_resolver_produces_isolated_tenant_scoped_stores() {
    let pg = PgStore::connect_lazy("postgres://u:p@127.0.0.1:5432/db").unwrap();
    assert_eq!(pg.memories("tenant-a").tenant_scope(), Some("tenant-a"));
    assert_eq!(pg.memories("tenant-b").tenant_scope(), Some("tenant-b"));
    assert_eq!(pg.multi_tenant_memories().tenant_scope(), None);

    let resolver = PgTenantMemoryResolver::new(pg);
    assert!(resolver.vectors_for_tenant("tenant-a").is_some());
    assert!(resolver.vectors_for_tenant("tenant-b").is_some());
}
