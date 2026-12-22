//! `agistack-operator`: Kubernetes operator, CRD generator, and backup/restore runner.

use std::fs;
use std::path::{Path, PathBuf};

use agistack_operator::backup_exec::{
    load_backup_env_from_lookup, load_restore_env_from_lookup, run_backup_exec, run_restore_exec,
};
use agistack_operator::crd::{render_crd_files, render_crds_yaml};
use agistack_operator::runtime::{
    parse_run_args_with_lookup, run_operator, OperatorRunConfig, RunParseOutcome,
};

const USAGE: &str = "\
Usage: agistack-operator <subcommand> [options]

Subcommands:
  crds [--out-dir <dir>]         Emit deterministic agistack.io/v1alpha1 CRD YAML to stdout or files
  run [options]                  Run Kubernetes controllers, leader election, and health/metrics server
    --watch-namespace <ns>       Watch a single namespace (env: AGISTACK_OPERATOR_WATCH_NAMESPACE)
    --metrics-bind <addr>        Health/metrics bind address (default: 0.0.0.0:8081)
    --leader-election[=bool]     Enable Lease leader election (env: AGISTACK_OPERATOR_LEADER_ELECTION)
    --lease-name <name>          Leader Lease name (default: agistack-operator-leader)
    --lease-namespace <ns>       Leader Lease namespace (env: POD_NAMESPACE, default: default)
    --holder-id <id>             Leader Lease holder identity (env: POD_NAME, default: random UUID)
    --default-backup-tools-image <img:tag>
                                 Default backup/restore runner image (env: AGISTACK_OPERATOR_BACKUP_TOOLS_IMAGE)
  backup-exec                    Run inside backup Job Pods to dump PostgreSQL and sync S3 artifacts
  restore-exec [--validate-only] Run inside restore Job Pods to validate and restore PostgreSQL and S3
";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Crds { out_dir: Option<PathBuf> },
    Run(Box<OperatorRunConfig>),
    BackupExec,
    RestoreExec { validate_only: bool },
    Help,
}

#[cfg(test)]
fn parse_args(args: &[String]) -> Result<Command, String> {
    parse_args_with_lookup(args, &|k| std::env::var(k).ok())
}

fn parse_args_with_lookup<F>(args: &[String], lookup: &F) -> Result<Command, String>
where
    F: Fn(&str) -> Option<String>,
{
    let Some((sub, rest)) = args.split_first() else {
        return Err(format!("missing subcommand\n\n{USAGE}"));
    };
    match sub.as_str() {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "crds" => parse_crds_args(rest),
        "run" => match parse_run_args_with_lookup(rest, lookup)? {
            RunParseOutcome::Run(cfg) => Ok(Command::Run(Box::new(cfg))),
            RunParseOutcome::Help => Ok(Command::Help),
        },
        "backup-exec" => parse_backup_exec_args(rest),
        "restore-exec" => parse_restore_exec_args(rest),
        other => Err(format!("unknown subcommand '{other}'\n\n{USAGE}")),
    }
}

fn parse_crds_args(args: &[String]) -> Result<Command, String> {
    let mut out_dir: Option<PathBuf> = None;
    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if matches!(arg, "-h" | "--help") {
            return Ok(Command::Help);
        } else if arg == "--out-dir" {
            idx += 1;
            let val = args
                .get(idx)
                .ok_or_else(|| "missing value for --out-dir".to_string())?;
            if val.trim().is_empty() {
                return Err("--out-dir path must be non-empty".into());
            }
            out_dir = Some(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--out-dir=") {
            if val.trim().is_empty() {
                return Err("--out-dir path must be non-empty".into());
            }
            out_dir = Some(PathBuf::from(val));
        } else {
            return Err(format!("unknown flag '{arg}' for `crds` subcommand"));
        }
        idx += 1;
    }
    Ok(Command::Crds { out_dir })
}

fn parse_backup_exec_args(args: &[String]) -> Result<Command, String> {
    if let Some(arg) = args.first() {
        return match arg.as_str() {
            "-h" | "--help" => Ok(Command::Help),
            other => Err(format!(
                "unknown flag '{other}' for `backup-exec` subcommand"
            )),
        };
    }
    Ok(Command::BackupExec)
}

fn parse_restore_exec_args(args: &[String]) -> Result<Command, String> {
    let mut validate_only = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "--validate-only" => validate_only = true,
            other => {
                return Err(format!(
                    "unknown flag '{other}' for `restore-exec` subcommand"
                ));
            }
        }
    }
    Ok(Command::RestoreExec { validate_only })
}

fn write_crds_to_dir(dir: &Path) -> Result<usize, String> {
    fs::create_dir_all(dir).map_err(|err| {
        format!(
            "failed to create CRD output directory '{}': {err}",
            dir.display()
        )
    })?;
    let files = render_crd_files()?;
    for (filename, content) in &files {
        let target = dir.join(filename);
        fs::write(&target, content)
            .map_err(|err| format!("failed to write '{}': {err}", target.display()))?;
    }
    Ok(files.len())
}

async fn dispatch(args: &[String]) -> Result<Option<String>, String> {
    dispatch_with_lookup(args, |k| std::env::var(k).ok()).await
}

async fn dispatch_with_lookup<F>(args: &[String], lookup: F) -> Result<Option<String>, String>
where
    F: Fn(&str) -> Option<String>,
{
    match parse_args_with_lookup(args, &lookup)? {
        Command::Help => Ok(Some(USAGE.to_string())),
        Command::Crds { out_dir: None } => Ok(Some(render_crds_yaml()?)),
        Command::Crds {
            out_dir: Some(ref dir),
        } => {
            let count = write_crds_to_dir(dir)?;
            tracing::info!(dir = %dir.display(), count, "wrote CRD YAML files");
            Ok(None)
        }
        Command::Run(cfg) => {
            run_operator(*cfg).await?;
            Ok(None)
        }
        Command::BackupExec => {
            let env = load_backup_env_from_lookup(lookup)?;
            let summary = run_backup_exec(env).await?;
            Ok(Some(format!("{}\n", summary.to_compact_json()?)))
        }
        Command::RestoreExec { validate_only } => {
            let env = load_restore_env_from_lookup(lookup, validate_only)?;
            let summary = run_restore_exec(env).await?;
            Ok(Some(format!("{}\n", summary.to_compact_json()?)))
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Install the ring CryptoProvider process-wide before any TLS client initializes,
    // matching `apps/host/src/main.rs` because linking both `agistack-storage-s3` (aws-lc-rs)
    // and `ring` disables rustls's automatic single-provider selection.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "agistack_operator=info,warn".to_string()),
        )
        .with_writer(std::io::stderr)
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    match dispatch(&args).await {
        Ok(Some(output)) => {
            use std::io::Write;
            let mut stdout = std::io::stdout().lock();
            if let Err(err) = stdout.write_all(output.as_bytes()) {
                if err.kind() != std::io::ErrorKind::BrokenPipe {
                    return Err(err.into());
                }
            }
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(err) => Err(std::io::Error::other(err).into()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use agistack_operator::backup_exec::{TerminationSummary, MAX_TERMINATION_SUMMARY_BYTES};
    use agistack_operator::crd::{BACKUP_CRD_FILE, CLUSTER_CRD_FILE, RESTORE_CRD_FILE};

    #[tokio::test]
    async fn cli_crds_stdout_and_out_dir_match_render_helpers() {
        let stdout = dispatch(&["crds".into()])
            .await
            .expect("crds stdout")
            .expect("stdout string");
        assert_eq!(stdout, render_crds_yaml().expect("render_crds_yaml"));

        let tmp = tempfile::tempdir().expect("tempdir");
        let out_arg = tmp.path().to_string_lossy().to_string();
        let written = dispatch(&["crds".into(), "--out-dir".into(), out_arg])
            .await
            .expect("crds --out-dir");
        assert!(written.is_none());

        let expected = render_crd_files().expect("render_crd_files");
        for filename in [CLUSTER_CRD_FILE, BACKUP_CRD_FILE, RESTORE_CRD_FILE] {
            let content = fs::read_to_string(tmp.path().join(filename))
                .unwrap_or_else(|e| panic!("expected file {filename}: {e}"));
            assert_eq!(content, expected[filename]);
        }
    }

    #[tokio::test]
    async fn cli_parses_run_backup_restore_and_help_subcommands_cleanly() {
        assert_eq!(
            parse_args(&["backup-exec".into()]).expect("parse backup-exec"),
            Command::BackupExec
        );
        assert_eq!(
            parse_args(&["restore-exec".into()]).expect("parse restore-exec"),
            Command::RestoreExec {
                validate_only: false
            }
        );
        assert_eq!(
            parse_args(&["restore-exec".into(), "--validate-only".into()])
                .expect("parse restore-exec --validate-only"),
            Command::RestoreExec {
                validate_only: true
            }
        );
        assert!(parse_args(&["backup-exec".into(), "--unknown".into()]).is_err());
        assert!(parse_args(&["restore-exec".into(), "--unknown".into()]).is_err());

        let run_env = BTreeMap::from([
            ("POD_NAMESPACE", "op-ns".to_string()),
            ("POD_NAME", "op-pod-0".to_string()),
        ]);
        let parsed_run = parse_args_with_lookup(
            &[
                "run".into(),
                "--watch-namespace".into(),
                "tenant-a".into(),
                "--leader-election".into(),
                "--metrics-bind=127.0.0.1:8081".into(),
            ],
            &|k| run_env.get(k).cloned(),
        )
        .expect("parse run subcommand");
        match parsed_run {
            Command::Run(cfg) => {
                assert_eq!(cfg.watch_namespace.as_deref(), Some("tenant-a"));
                assert!(cfg.leader_election);
                assert_eq!(cfg.lease_namespace, "op-ns");
                assert_eq!(cfg.holder_id, "op-pod-0");
            }
            other => panic!("expected Command::Run, got {other:?}"),
        }
        assert!(dispatch(&["run".into(), "--help".into()])
            .await
            .expect("run --help")
            .is_some());
        assert!(dispatch(&["run".into(), "--unknown".into()]).await.is_err());

        assert!(dispatch(&["--help".into()]).await.expect("help").is_some());
        assert!(dispatch(&["crds".into(), "--unknown".into()])
            .await
            .is_err());
    }

    #[tokio::test]
    async fn cli_backup_and_restore_env_failures_write_redacted_termination_summary() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bk_term = tmp.path().join("bk-term.json");
        let bk_env = BTreeMap::from([
            ("AGISTACK_BACKUP_ID", "bk-cli-fail".to_string()),
            ("DATABASE_URL", "postgres://agi:topsecret@pg/db".to_string()),
            (
                "AGISTACK_TERMINATION_LOG_PATH",
                bk_term.to_string_lossy().to_string(),
            ),
        ]);
        let bk_err = dispatch_with_lookup(&["backup-exec".into()], |k| bk_env.get(k).cloned())
            .await
            .expect_err("missing backup env vars must fail");
        assert!(!bk_err.contains("topsecret"));
        let bk_raw = fs::read_to_string(&bk_term).expect("backup termination log written");
        assert!(bk_raw.len() <= MAX_TERMINATION_SUMMARY_BYTES);
        assert!(!bk_raw.contains("topsecret"));
        let bk_summary: TerminationSummary =
            serde_json::from_str(&bk_raw).expect("valid backup TerminationSummary JSON");
        assert!(!bk_summary.ok);
        assert_eq!(bk_summary.operation, "backup");
        assert_eq!(bk_summary.backup_id.as_deref(), Some("bk-cli-fail"));

        let rs_term = tmp.path().join("rs-term.json");
        let rs_env = BTreeMap::from([
            (
                "AGISTACK_RESTORE_MANIFEST_KEY",
                "nightly/b1/manifest.json".to_string(),
            ),
            (
                "AGISTACK_TERMINATION_LOG_PATH",
                rs_term.to_string_lossy().to_string(),
            ),
        ]);
        let rs_err =
            dispatch_with_lookup(&["restore-exec".into(), "--validate-only".into()], |k| {
                rs_env.get(k).cloned()
            })
            .await
            .expect_err("missing restore env vars must fail");
        assert!(rs_err.contains("AGISTACK_RESTORE_NAME"));
        let rs_raw = fs::read_to_string(&rs_term).expect("restore termination log written");
        assert!(rs_raw.len() <= MAX_TERMINATION_SUMMARY_BYTES);
        let rs_summary: TerminationSummary =
            serde_json::from_str(&rs_raw).expect("valid restore TerminationSummary JSON");
        assert!(!rs_summary.ok);
        assert_eq!(rs_summary.operation, "restore-validate");
        assert_eq!(rs_summary.validate_only, Some(true));
        assert_eq!(
            rs_summary.manifest_key.as_deref(),
            Some("nightly/b1/manifest.json")
        );
    }
}
