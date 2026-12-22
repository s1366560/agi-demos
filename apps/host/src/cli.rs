//! CLI argument parsing for `agistack-host --profile cloud|desktop|headless|acp`.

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
    pub skip_default_plugins: bool,
}

impl HostCli {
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
            skip_default_plugins,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
