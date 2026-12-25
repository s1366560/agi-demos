//! CLI argument parsing for `agistack-host --profile cloud|desktop|headless|acp`.

use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostProfile {
    Cloud,
    Desktop,
    Headless,
    Acp,
}

impl HostProfile {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cloud" => Some(Self::Cloud),
            "desktop" => Some(Self::Desktop),
            "headless" => Some(Self::Headless),
            "acp" => Some(Self::Acp),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cloud => "cloud",
            Self::Desktop => "desktop",
            Self::Headless => "headless",
            Self::Acp => "acp",
        }
    }
}

#[derive(Debug, Clone)]
pub struct HostCli {
    pub profile: HostProfile,
    pub bind: Option<String>,
    pub metrics_bind: Option<String>,
    pub workspace: PathBuf,
    pub data_dir: PathBuf,
    pub data_dir_explicit: bool,
    pub web_dist: Option<PathBuf>,
    pub prompt: Option<String>,
    pub session_id: String,
    pub preset: Option<String>,
    pub plugin_packages: Vec<PathBuf>,
    pub disable_external_plugins: bool,
    pub seed_plugins_dir: Option<PathBuf>,
    pub local_market_dir: Option<PathBuf>,
    pub dev_market_fake_dns: bool,
    pub skip_default_plugins: bool,
}

impl HostCli {
    /// Check the effective listener after resolving profile defaults and any bind override.
    pub fn dev_market_fake_dns_for(&self, bind: Option<SocketAddr>) -> Result<bool, &'static str> {
        if self.dev_market_fake_dns
            && (self.profile != HostProfile::Cloud
                || !bind.is_some_and(|addr| addr.ip().is_loopback()))
        {
            return Err("--dev-market-fake-dns requires a loopback Cloud host");
        }
        Ok(self.dev_market_fake_dns)
    }

    pub fn from_env_and_args() -> Self {
        Self::parse_from_args(std::env::args().skip(1))
    }

    pub fn parse_from_args<I, S>(raw_args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::parse_from_args_with_env(raw_args, |key| std::env::var(key).ok())
    }

    pub fn parse_from_args_with_env<I, S, F>(raw_args: I, env_get: F) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
        F: Fn(&str) -> Option<String>,
    {
        let mut profile = HostProfile::Headless;
        let mut bind = None;
        let mut metrics_bind = env_get("AGISTACK_METRICS_BIND")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let mut workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let mut data_dir = workspace.join(".agistack-data");
        let mut data_dir_explicit = false;
        let mut web_dist = None;
        let mut prompt = None;
        let mut session_id = "default-session".to_string();
        let mut preset = None;
        let mut plugin_packages = Vec::new();
        let mut disable_external_plugins = false;
        let mut seed_plugins_dir = env_get("AGISTACK_SEED_PLUGINS_DIR")
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let mut skip_default_plugins = false;
        let mut dev_market_fake_dns = false;
        let mut local_market_dir = env_get("AGISTACK_LOCAL_MARKET_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);

        let mut args = raw_args.into_iter().map(Into::into);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--profile" => {
                    if let Some(v) = args.next().and_then(|s| HostProfile::parse(&s)) {
                        profile = v;
                    }
                }
                "--bind" => bind = args.next(),
                "--metrics-bind" => {
                    metrics_bind = args
                        .next()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                }
                "--workspace" => {
                    if let Some(v) = args.next() {
                        workspace = PathBuf::from(v);
                    }
                }
                "--data-dir" => {
                    if let Some(v) = args.next() {
                        data_dir = PathBuf::from(v);
                        data_dir_explicit = true;
                    }
                }
                "--web-dist" => {
                    if let Some(v) = args.next() {
                        web_dist = Some(PathBuf::from(v));
                    }
                }
                "--prompt" | "-p" => prompt = args.next(),
                "--session" => {
                    if let Some(v) = args.next() {
                        session_id = v;
                    }
                }
                "--preset" => preset = args.next(),
                "--plugin-package" => {
                    plugin_packages.push(PathBuf::from(args.next().unwrap_or_default()))
                }
                "--disable-external-plugins" => disable_external_plugins = true,
                "--dev-market-fake-dns" => dev_market_fake_dns = true,
                "--local-market-dir" => {
                    local_market_dir = Some(PathBuf::from(args.next().unwrap_or_default()));
                }
                "--seed-plugins-dir" => {
                    if let Some(v) = args.next() {
                        seed_plugins_dir = Some(PathBuf::from(v));
                    }
                }
                "--skip-default-plugins" => skip_default_plugins = true,
                _ => {}
            }
        }

        Self {
            profile,
            bind,
            metrics_bind,
            workspace,
            data_dir,
            data_dir_explicit,
            web_dist,
            prompt,
            session_id,
            preset,
            plugin_packages,
            disable_external_plugins,
            seed_plugins_dir,
            local_market_dir: if disable_external_plugins {
                None
            } else {
                local_market_dir
            },
            dev_market_fake_dns,
            skip_default_plugins,
        }
    }
}

/// Standard top-level CLI metadata commands handled before loading profiles or storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaCommand {
    Help,
    Version,
}

const HOST_HELP: &str = "\
Usage:
  agistack-host [OPTIONS]
  agistack-host <COMMAND> [ARGS...]

Commands:
  plugin <command>        Offline plugin developer and market CLI (run 'plugin --help')
  migrate                 Run Cloud PostgreSQL migrations (run 'migrate --help')
  export-contracts        Export compiled Host capabilities and binary digests (run 'export-contracts --help')

Options:
  --profile <PROFILE>     Runtime profile: cloud | desktop | headless | acp (default: headless)
  --bind <ADDR>           HTTP listen address override (cloud/desktop profiles)
  --metrics-bind <ADDR>   Isolated Prometheus /metrics listen address (env: AGISTACK_METRICS_BIND)
  --workspace <DIR>       Workspace root directory (default: current directory)
  --data-dir <DIR>        Data directory path (default: <workspace>/.agistack-data)
  --web-dist <DIR>        Static web SPA distribution directory
  -p, --prompt <TEXT>     Single-turn prompt for headless profile
  --session <ID>          Session identifier (default: default-session)
  --preset <NAME>         Agent preset override
  --plugin-package <PATH> Additional .agipkg package to provision (repeatable)
  --disable-external-plugins
                          Safe mode: disable external disk-installed plugins
  --seed-plugins-dir <DIR>
                          Offline seed plugins directory (env: AGISTACK_SEED_PLUGINS_DIR)
  --local-market-dir <DIR>
                          Local loopback market directory (env: AGISTACK_LOCAL_MARKET_DIR)
  --dev-market-fake-dns   Enable development fake DNS on loopback Cloud host
  --skip-default-plugins  Skip first-boot default plugin provisioning
  -h, --help              Print help information and exit
  -V, --version           Print host release and plugin API version and exit";

fn takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "--profile"
            | "--bind"
            | "--metrics-bind"
            | "--workspace"
            | "--data-dir"
            | "--web-dist"
            | "--prompt"
            | "-p"
            | "--session"
            | "--preset"
            | "--plugin-package"
            | "--local-market-dir"
            | "--seed-plugins-dir"
    )
}

/// Detect standard top-level `--help`/`-h`/`--version`/`-V` flags while skipping values
/// attached to ordinary value-taking options (for example `--prompt --help`).
pub fn detect_meta_command<I, S>(raw_args: I) -> Option<MetaCommand>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = raw_args
        .into_iter()
        .map(|s| s.as_ref().to_owned())
        .collect();
    if matches!(
        args.first().map(String::as_str),
        Some("plugin" | "migrate" | "export-contracts")
    ) {
        return None;
    }
    if args.len() == 1 && args[0] == "help" {
        return Some(MetaCommand::Help);
    }
    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if arg == "--" {
            break;
        }
        if takes_value(arg) {
            idx += 2;
            continue;
        }
        match arg {
            "-h" | "--help" => return Some(MetaCommand::Help),
            "-V" | "--version" => return Some(MetaCommand::Version),
            _ => idx += 1,
        }
    }
    None
}

pub fn help_text() -> &'static str {
    HOST_HELP
}

pub fn format_version_line(host_version: &str, host_api: &str) -> String {
    format!("agistack-host {host_version} (host_api {host_api})")
}

pub fn resolve_meta_output(raw_args: &[String]) -> Result<Option<String>, String> {
    match detect_meta_command(raw_args) {
        Some(MetaCommand::Help) => Ok(Some(help_text().to_owned())),
        Some(MetaCommand::Version) => {
            let version = crate::host_contracts_cli::host_release_version()?;
            Ok(Some(format_version_line(
                &version,
                agistack_plugins::AGISTACK_PLUGIN_API_VERSION,
            )))
        }
        None => Ok(None),
    }
}

/// Dispatch offline subcommands (`plugin`, `migrate`, `export-contracts`) and standard
/// `--help`/`-h`/`--version`/`-V` flags before loading profiles or opening storage.
pub async fn dispatch_early_cli() -> Result<bool, Box<dyn std::error::Error>> {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    match raw_args.first().map(String::as_str) {
        Some("plugin") => {
            crate::plugin_cli::run(&raw_args[1..])
                .await
                .map_err(std::io::Error::other)?;
            Ok(true)
        }
        Some("migrate") => {
            crate::cloud_bootstrap::run_migrate_cli(&raw_args[1..]).await?;
            Ok(true)
        }
        Some("export-contracts") => {
            crate::host_contracts_cli::run(&raw_args[1..]).map_err(std::io::Error::other)?;
            Ok(true)
        }
        _ => {
            if let Some(output) = resolve_meta_output(&raw_args)? {
                println!("{output}");
                return Ok(true);
            }
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_meta_command_handles_help_and_version_without_hijacking_values() {
        assert_eq!(detect_meta_command(["--help"]), Some(MetaCommand::Help));
        assert_eq!(detect_meta_command(["-h"]), Some(MetaCommand::Help));
        assert_eq!(detect_meta_command(["help"]), Some(MetaCommand::Help));
        assert_eq!(
            detect_meta_command(["--version"]),
            Some(MetaCommand::Version)
        );
        assert_eq!(detect_meta_command(["-V"]), Some(MetaCommand::Version));
        assert_eq!(
            detect_meta_command(["--profile", "cloud", "--help"]),
            Some(MetaCommand::Help)
        );
        assert_eq!(
            detect_meta_command(["--profile", "desktop", "-V"]),
            Some(MetaCommand::Version)
        );

        // Ordinary value-taking flags must never trigger help/version when their value matches.
        assert_eq!(
            detect_meta_command(["--profile", "headless", "--prompt", "--help"]),
            None
        );
        assert_eq!(detect_meta_command(["-p", "--version"]), None);
        assert_eq!(detect_meta_command(["--session", "-h"]), None);
        assert_eq!(detect_meta_command(["--", "--help"]), None);
        assert_eq!(detect_meta_command(["plugin", "--help"]), None);
        assert_eq!(detect_meta_command(["migrate", "--help"]), None);
        assert_eq!(detect_meta_command(["export-contracts", "--help"]), None);
        assert_eq!(detect_meta_command(Vec::<&str>::new()), None);
    }

    #[test]
    fn help_and_version_format_include_documented_commands_and_versions() {
        let help = help_text();
        for token in [
            "agistack-host",
            "plugin",
            "migrate",
            "export-contracts",
            "--profile",
            "--bind",
            "--metrics-bind",
            "--data-dir",
            "--help",
            "--version",
        ] {
            assert!(help.contains(token), "help output missing '{token}'");
        }
        assert_eq!(
            format_version_line("0.3.0", "0.2.0"),
            "agistack-host 0.3.0 (host_api 0.2.0)"
        );
    }

    #[test]
    fn dev_market_fake_dns_requires_opt_in_and_a_loopback_cloud_listener() {
        let disabled = HostCli::parse_from_args(["--profile", "cloud"]);
        let public = Some("0.0.0.0:8000".parse().unwrap());
        assert_eq!(disabled.dev_market_fake_dns_for(public), Ok(false));
        let enabled =
            |profile| HostCli::parse_from_args(["--profile", profile, "--dev-market-fake-dns"]);
        let cloud = enabled("cloud");
        for address in ["127.0.0.1:8000", "127.0.0.2:0", "[::1]:0"] {
            let addr = Some(address.parse().unwrap());
            assert_eq!(cloud.dev_market_fake_dns_for(addr), Ok(true));
            for profile in ["desktop", "headless", "acp"] {
                assert!(enabled(profile).dev_market_fake_dns_for(addr).is_err());
            }
        }
        for addr in [None, public, Some("[::]:0".parse().unwrap())] {
            assert!(cloud.dev_market_fake_dns_for(addr).is_err());
        }
    }

    #[test]
    fn local_market_uses_explicit_directory_and_respects_safe_mode() {
        let args = [
            "--profile",
            "desktop",
            "--local-market-dir",
            "/tmp/local packages",
        ];
        let cli = HostCli::parse_from_args(args);
        assert_eq!(
            cli.local_market_dir,
            Some(PathBuf::from("/tmp/local packages"))
        );
        let safe = HostCli::parse_from_args(args.into_iter().chain(["--disable-external-plugins"]));
        assert!(safe.local_market_dir.is_none());
    }

    #[test]
    fn parse_from_args_defaults_safe_mode_off() {
        let cli = HostCli::parse_from_args(["--profile", "desktop", "--bind", "127.0.0.1:0"]);
        assert_eq!(cli.profile, HostProfile::Desktop);
        assert_eq!(cli.bind.as_deref(), Some("127.0.0.1:0"));
        assert!(!cli.data_dir_explicit);
        assert!(!cli.disable_external_plugins);
    }

    #[test]
    fn parse_from_args_enables_disable_external_plugins() {
        let cli = HostCli::parse_from_args([
            "--disable-external-plugins",
            "--profile",
            "desktop",
            "--bind",
            "127.0.0.1:0",
            "--workspace",
            "/tmp/ws",
            "--data-dir",
            "/tmp/data",
        ]);
        assert_eq!(cli.profile, HostProfile::Desktop);
        assert_eq!(cli.bind.as_deref(), Some("127.0.0.1:0"));
        assert_eq!(cli.workspace, PathBuf::from("/tmp/ws"));
        assert_eq!(cli.data_dir, PathBuf::from("/tmp/data"));
        assert!(cli.data_dir_explicit);
        assert!(cli.disable_external_plugins);
    }
}
