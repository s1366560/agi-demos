//! `agistack-operator`: Kubernetes operator, CRD generator, and backup/restore runner.

use std::fs;
use std::path::{Path, PathBuf};

use agistack_operator::crd::{render_crd_files, render_crds_yaml};

const USAGE: &str = "\
Usage: agistack-operator <subcommand> [options]

Subcommands:
  crds [--out-dir <dir>]   Emit deterministic agistack.io/v1alpha1 CRD YAML to stdout or files
  run                      Run Kubernetes controllers, leader election, and metrics server
  backup-exec              Run inside backup Job Pods to dump PostgreSQL and sync S3 artifacts
  restore-exec             Run inside restore Job Pods to validate and restore PostgreSQL and S3
";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Crds { out_dir: Option<PathBuf> },
    Run,
    BackupExec,
    RestoreExec,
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
        "backup-exec" => Ok(Command::BackupExec),
        "restore-exec" => Ok(Command::RestoreExec),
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

fn dispatch(args: &[String]) -> Result<Option<String>, String> {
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
        Command::BackupExec => Err("`agistack-operator backup-exec` is not yet wired".into()),
        Command::RestoreExec => Err("`agistack-operator restore-exec` is not yet wired".into()),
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
    match dispatch(&args) {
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

    #[test]
    fn cli_crds_stdout_and_out_dir_match_render_helpers() {
        let stdout = dispatch(&["crds".into()])
            .expect("crds stdout")
            .expect("stdout string");
        assert_eq!(stdout, render_crds_yaml().expect("render_crds_yaml"));

        let tmp = tempfile::tempdir().expect("tempdir");
        let out_arg = tmp.path().to_string_lossy().to_string();
        let written =
            dispatch(&["crds".into(), "--out-dir".into(), out_arg]).expect("crds --out-dir");
        assert!(written.is_none());

        let expected = render_crd_files().expect("render_crd_files");
        for filename in [CLUSTER_CRD_FILE, BACKUP_CRD_FILE, RESTORE_CRD_FILE] {
            let content = fs::read_to_string(tmp.path().join(filename))
                .unwrap_or_else(|e| panic!("expected file {filename}: {e}"));
            assert_eq!(content, expected[filename]);
        }
    }

    #[test]
    fn cli_parses_placeholder_subcommands_cleanly() {
        for sub in ["run", "backup-exec", "restore-exec"] {
            let err =
                dispatch(&[sub.into()]).expect_err("placeholder subcommand should return Err");
            assert!(
                err.contains("not yet wired"),
                "unexpected error for {sub}: {err}"
            );
        }
        assert!(dispatch(&["--help".into()]).expect("help").is_some());
        assert!(dispatch(&["crds".into(), "--unknown".into()]).is_err());
    }
}
