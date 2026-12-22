//! `agistack-operator`: Kubernetes operator, CRD generator, and backup/restore runner.

use std::fs;
use std::path::{Path, PathBuf};

use agistack_operator::backup_exec::{
    run_backup_exec, run_restore_exec, BackupExecEnv, RestoreExecEnv,
};
use agistack_operator::crd::{render_crd_files, render_crds_yaml};

const USAGE: &str = "\
Usage: agistack-operator <subcommand> [options]

Subcommands:
  crds [--out-dir <dir>]         Emit deterministic agistack.io/v1alpha1 CRD YAML to stdout or files
  run                            Run Kubernetes controllers, leader election, and metrics server
  backup-exec                    Run inside backup Job Pods to dump PostgreSQL and sync S3 artifacts
  restore-exec [--validate-only] Run inside restore Job Pods to validate and restore PostgreSQL and S3
";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Crds { out_dir: Option<PathBuf> },
    Run,
    BackupExec,
    RestoreExec { validate_only: bool },
    Help,
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    let Some((sub, rest)) = args.split_first() else {
        return Err(format!("missing subcommand\n\n{USAGE}"));
    };
    match sub.as_str() {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "crds" => parse_crds_args(rest),
        "run" => Ok(Command::Run),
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
    match parse_args(args)? {
        Command::Help => Ok(Some(USAGE.to_string())),
        Command::Crds { out_dir: None } => Ok(Some(render_crds_yaml()?)),
        Command::Crds {
            out_dir: Some(ref dir),
        } => {
            let count = write_crds_to_dir(dir)?;
            tracing::info!(dir = %dir.display(), count, "wrote CRD YAML files");
            Ok(None)
        }
        Command::Run => Err("`agistack-operator run` is not yet wired".into()),
        Command::BackupExec => {
            let env = BackupExecEnv::from_env()?;
            let summary = run_backup_exec(env).await?;
            Ok(Some(format!("{}\n", summary.to_compact_json()?)))
        }
        Command::RestoreExec { validate_only } => {
            let env = RestoreExecEnv::from_env(validate_only)?;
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
    use super::*;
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
    async fn cli_parses_backup_restore_and_placeholder_subcommands_cleanly() {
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

        let err = dispatch(&["run".into()])
            .await
            .expect_err("placeholder run subcommand should return Err");
        assert!(
            err.contains("not yet wired"),
            "unexpected error for run: {err}"
        );

        assert!(dispatch(&["--help".into()]).await.expect("help").is_some());
        assert!(dispatch(&["crds".into(), "--unknown".into()])
            .await
            .is_err());
    }
}
