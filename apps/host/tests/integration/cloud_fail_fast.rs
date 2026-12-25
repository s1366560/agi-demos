//! Real subprocess fail-fast tests for `agistack-host --profile cloud`.
//!
//! Verifies:
//! 1. Auth policy runs BEFORE storage validation (`T2-SEC-01` cites `SECRET_KEY`).
//! 2. Default `0.0.0.0:8000` Cloud bind fails fast when `DATABASE_URL` is absent (ZERO `.agistack-data/` created).
//! 3. Unreachable `DATABASE_URL` + S3 fails fast in `< 10s` with zero `.agistack-data/` and zero password leakage.
//! 4. Partial PG-only config (missing S3 bucket) fails fast with zero disk writes.
//! 5. Unrecognized `AGISTACK_STORAGE_BACKEND` and unreachable `NEO4J_URI` fail fast.
//! 6. `NEO4J_URI` with embedded credentials fails fast in `<= 10s` with ZERO password leakage and ZERO `.agistack-data/`.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const STRONG_SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

const SCRUB_ENVS: &[&str] = &[
    "SECRET_KEY",
    "AGISTACK_ALLOW_INSECURE_NO_AUTH",
    "DATABASE_URL",
    "AGISTACK_PG_PROJECT_ID",
    "AGISTACK_STORAGE_BACKEND",
    "AGISTACK_S3_BUCKET",
    "S3_BUCKET",
    "AGISTACK_S3_ENDPOINT",
    "S3_ENDPOINT",
    "AGISTACK_S3_ACCESS_KEY",
    "S3_ACCESS_KEY",
    "AGISTACK_S3_SECRET_KEY",
    "S3_SECRET_KEY",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "NEO4J_URI",
    "NEO4J_USER",
    "NEO4J_PASSWORD",
    "AGISTACK_REQUIRE_DOCKER_ON_BOOT",
];

fn host_cmd(cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agistack-host"));
    cmd.current_dir(cwd);
    for key in SCRUB_ENVS {
        cmd.env_remove(key);
    }
    cmd.env("AGISTACK_MODELS_DEV_OFFLINE", "1");
    cmd
}

#[test]
fn cloud_boot_validates_secret_key_before_storage() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let out = host_cmd(tmp.path())
        .args([
            "--profile",
            "cloud",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--workspace",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("spawn agistack-host");

    assert!(
        !out.status.success(),
        "cloud boot without SECRET_KEY must fail"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("SECRET_KEY"),
        "expected stderr to cite SECRET_KEY before storage checks, got:\n{stderr}"
    );
    assert!(!data_dir.exists());
    assert!(!tmp.path().join(".agistack-data").exists());
}

#[test]
fn cloud_default_bind_without_database_url_fails_fast_without_sqlite_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let out = host_cmd(tmp.path())
        .env("SECRET_KEY", STRONG_SECRET)
        .args([
            "--profile",
            "cloud",
            "--workspace",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("spawn agistack-host");

    assert!(
        !out.status.success(),
        "default 0.0.0.0 cloud boot without DATABASE_URL must fail fast"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("DATABASE_URL"),
        "expected stderr to cite DATABASE_URL, got:\n{stderr}"
    );
    assert!(
        !tmp.path().join(".agistack-data").exists(),
        "cloud fail-fast must not create .agistack-data before validating storage plan"
    );
}

#[test]
fn cloud_partial_pg_config_without_s3_bucket_fails_fast() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let out = host_cmd(tmp.path())
        .env("SECRET_KEY", STRONG_SECRET)
        .env(
            "DATABASE_URL",
            "postgres://user:pass@127.0.0.1:1/nonexistent",
        )
        .args([
            "--profile",
            "cloud",
            "--bind",
            "127.0.0.1:0",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--workspace",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("spawn agistack-host");

    assert!(!out.status.success(), "PG without S3 bucket must fail fast");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("S3_BUCKET"),
        "expected stderr to cite S3_BUCKET, got:\n{stderr}"
    );
    assert!(!data_dir.exists());
    assert!(!tmp.path().join(".agistack-data").exists());
}

#[test]
fn cloud_unreachable_postgres_fails_fast_under_10s_with_zero_disk_or_secret_leak() {
    let tmp = tempfile::tempdir().unwrap();
    let pg_pass = "super-secret-pg-pass";
    let started = Instant::now();
    let out = host_cmd(tmp.path())
        .env("SECRET_KEY", STRONG_SECRET)
        .env(
            "DATABASE_URL",
            format!("postgres://pguser:{pg_pass}@127.0.0.1:1/bad"),
        )
        .env("AGISTACK_S3_BUCKET", "agistack-spills")
        .env("AGISTACK_S3_ENDPOINT", "http://127.0.0.1:1")
        .env("AGISTACK_S3_ACCESS_KEY", "minioadmin")
        .env("AGISTACK_S3_SECRET_KEY", "super-secret-s3-pass")
        .args([
            "--profile",
            "cloud",
            "--bind",
            "127.0.0.1:0",
            "--workspace",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("spawn agistack-host");
    let elapsed = started.elapsed();

    assert!(
        !out.status.success(),
        "unreachable PostgreSQL must fail fast"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "unreachable PostgreSQL must exit in <10s, took {elapsed:?}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("PostgreSQL") || stderr.contains("postgres"),
        "expected stderr to report PostgreSQL connection failure, got:\n{stderr}"
    );
    assert!(
        !stderr.contains(pg_pass) && !stdout.contains(pg_pass),
        "PostgreSQL password must never appear in stdout/stderr"
    );
    assert!(
        !stderr.contains("super-secret-s3-pass") && !stdout.contains("super-secret-s3-pass"),
        "S3 secret key must never appear in stdout/stderr"
    );
    assert!(
        !tmp.path().join(".agistack-data").exists(),
        "unreachable PostgreSQL fail-fast must create zero .agistack-data/"
    );
}

#[test]
fn cloud_invalid_storage_backend_env_and_unreachable_neo4j_fail_fast() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");

    let bad_backend = host_cmd(tmp.path())
        .env("SECRET_KEY", STRONG_SECRET)
        .env("AGISTACK_STORAGE_BACKEND", "invalid_backend")
        .args([
            "--profile",
            "cloud",
            "--bind",
            "127.0.0.1:0",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--workspace",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("spawn agistack-host");
    assert!(!bad_backend.status.success());
    let stderr_bad = String::from_utf8_lossy(&bad_backend.stderr);
    assert!(
        stderr_bad.contains("AGISTACK_STORAGE_BACKEND"),
        "expected stderr to cite AGISTACK_STORAGE_BACKEND, got:\n{stderr_bad}"
    );
    assert!(!data_dir.exists());

    let bad_neo4j = host_cmd(tmp.path())
        .env("SECRET_KEY", STRONG_SECRET)
        .env("NEO4J_URI", "bolt://127.0.0.1:1")
        .args([
            "--profile",
            "cloud",
            "--bind",
            "127.0.0.1:0",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--workspace",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("spawn agistack-host");
    assert!(!bad_neo4j.status.success());
    let stderr_neo = String::from_utf8_lossy(&bad_neo4j.stderr);
    assert!(
        stderr_neo.contains("Neo4j"),
        "expected stderr to report Neo4j failure, got:\n{stderr_neo}"
    );
    assert!(!data_dir.exists());
    assert!(!tmp.path().join(".agistack-data").exists());
}

#[test]
fn cloud_neo4j_uri_embedded_password_fails_fast_without_secret_or_disk_leak() {
    let tmp = tempfile::tempdir().unwrap();
    let neo_pass = "super-secret-neo4j-pass";
    let started = Instant::now();
    let out = host_cmd(tmp.path())
        .env("SECRET_KEY", STRONG_SECRET)
        .env("NEO4J_URI", format!("bolt://neo4j:{neo_pass}@127.0.0.1:1"))
        .args([
            "--profile",
            "cloud",
            "--bind",
            "127.0.0.1:0",
            "--data-dir",
            tmp.path().join("data").to_str().unwrap(),
            "--workspace",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("spawn agistack-host");
    let elapsed = started.elapsed();

    assert!(
        !out.status.success(),
        "NEO4J_URI with credentials must fail"
    );
    assert!(
        elapsed <= Duration::from_secs(10),
        "NEO4J_URI embedded credentials check must fail fast (<=10s), took {elapsed:?}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("NEO4J_URI"),
        "expected stderr to cite NEO4J_URI, got:\n{stderr}"
    );
    assert!(
        !stderr.contains(neo_pass) && !stdout.contains(neo_pass),
        "NEO4J_URI embedded password must NEVER leak in stdout/stderr:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(!tmp.path().join("data").exists());
    assert!(!tmp.path().join(".agistack-data").exists());
}

#[test]
fn cloud_neo4j_uri_delimiter_bypass_and_malformed_authority_never_leak_secrets() {
    let cases = [
        (
            "bolt://neo4j:TOPSECRET_SLASH/part2@127.0.0.1:1",
            "TOPSECRET_SLASH",
        ),
        (
            "bolt://neo4j:TOPSECRET_QMARK?a=1@127.0.0.1:1",
            "TOPSECRET_QMARK",
        ),
        (
            "bolt://neo4j:TOPSECRET_HASH#frag@127.0.0.1:1",
            "TOPSECRET_HASH",
        ),
        ("bolt://neo4j:TOPSECRET_NOAT", "TOPSECRET_NOAT"),
    ];

    for (uri, secret_needle) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let started = Instant::now();
        let out = host_cmd(tmp.path())
            .env("SECRET_KEY", STRONG_SECRET)
            .env("NEO4J_URI", uri)
            .args([
                "--profile",
                "cloud",
                "--bind",
                "127.0.0.1:0",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--workspace",
                tmp.path().to_str().unwrap(),
            ])
            .output()
            .expect("spawn agistack-host");
        let elapsed = started.elapsed();

        assert!(
            !out.status.success(),
            "malformed/credentialed NEO4J_URI '{uri}' must fail non-zero"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "NEO4J_URI validation for '{uri}' must fail fast (<5s), took {elapsed:?}"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("NEO4J_URI"),
            "expected stderr to cite NEO4J_URI for '{uri}', got:\n{stderr}"
        );
        for forbidden in [
            secret_needle,
            "TOPSECRET_SLASH",
            "TOPSECRET_QMARK",
            "TOPSECRET_HASH",
            "TOPSECRET_NOAT",
        ] {
            assert!(
                !stdout.contains(forbidden) && !stderr.contains(forbidden),
                "NEO4J_URI secret '{forbidden}' leaked for '{uri}':\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
            );
        }
        assert!(
            !data_dir.exists(),
            "fail-fast must not create data_dir for '{uri}'"
        );
        assert!(
            !tmp.path().join(".agistack-data").exists(),
            "fail-fast must not create .agistack-data for '{uri}'"
        );
    }
}

#[test]
fn cloud_tls_neo4j_uris_fail_cleanly_without_rustls_crypto_provider_panic() {
    let cases = [
        ("bolt+s://127.0.0.1:1", "bolt+s://127.0.0.1:1"),
        ("bolt+ssc://127.0.0.1:1", "bolt+ssc://127.0.0.1:1"),
        ("neo4j+s://127.0.0.1:1", "neo4j+s://127.0.0.1:1"),
        ("neo4j+ssc://127.0.0.1:1", "neo4j+ssc://127.0.0.1:1"),
        (
            "neo4j+s://127.0.0.1:1/db?token=TOPSECRET_TLS_Q#TOPSECRET_TLS_F",
            "neo4j+s://127.0.0.1:1",
        ),
    ];

    std::thread::scope(|scope| {
        let handles: Vec<_> = cases
            .into_iter()
            .map(|(uri, expected_sanitized)| {
                scope.spawn(move || {
                    let tmp = tempfile::tempdir().unwrap();
                    let data_dir = tmp.path().join("data");
                    let started = Instant::now();
                    let out = host_cmd(tmp.path())
                        .env("SECRET_KEY", STRONG_SECRET)
                        .env("NEO4J_URI", uri)
                        .env("NEO4J_PASSWORD", "TOPSECRET_TLS_PW")
                        .args([
                            "--profile",
                            "cloud",
                            "--bind",
                            "127.0.0.1:0",
                            "--data-dir",
                            data_dir.to_str().unwrap(),
                            "--workspace",
                            tmp.path().to_str().unwrap(),
                        ])
                        .output()
                        .expect("spawn agistack-host");
                    let elapsed = started.elapsed();

                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    assert_eq!(
                        out.status.code(),
                        Some(1),
                        "TLS Neo4j URI '{uri}' must exit cleanly with code 1 (not panic 101):\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
                    );
                    assert!(
                        elapsed < Duration::from_secs(10),
                        "TLS Neo4j URI '{uri}' must fail within 10s, took {elapsed:?}"
                    );
                    assert!(
                        !stderr.contains("panicked") && !stderr.contains("CryptoProvider"),
                        "TLS Neo4j URI '{uri}' must not panic or mention CryptoProvider:\n{stderr}"
                    );
                    assert!(
                        stderr.contains("Neo4j"),
                        "TLS Neo4j URI '{uri}' stderr must cite Neo4j:\n{stderr}"
                    );
                    assert!(
                        stderr.contains(expected_sanitized),
                        "TLS Neo4j URI '{uri}' stderr must include sanitized authority '{expected_sanitized}':\n{stderr}"
                    );
                    for forbidden in ["TOPSECRET_TLS_Q", "TOPSECRET_TLS_F", "TOPSECRET_TLS_PW"] {
                        assert!(
                            !stdout.contains(forbidden) && !stderr.contains(forbidden),
                            "TLS Neo4j URI '{uri}' leaked secret '{forbidden}':\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
                        );
                    }
                    assert!(
                        !data_dir.exists(),
                        "TLS Neo4j URI '{uri}' fail-fast must not create data_dir"
                    );
                    assert!(
                        !tmp.path().join(".agistack-data").exists(),
                        "TLS Neo4j URI '{uri}' fail-fast must not create .agistack-data"
                    );
                })
            })
            .collect();

        for handle in handles {
            handle
                .join()
                .expect("TLS Neo4j subprocess assertion panicked");
        }
    });
}
