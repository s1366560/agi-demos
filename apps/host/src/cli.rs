//! CLI argument parsing for `memstack-host --profile cloud|desktop|headless|acp`.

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
    pub workspace: PathBuf,
    pub data_dir: PathBuf,
    pub web_dist: Option<PathBuf>,
    pub prompt: Option<String>,
    pub session_id: String,
    pub preset: Option<String>,
}

impl HostCli {
    pub fn from_env_and_args() -> Self {
        let mut profile = HostProfile::Headless;
        let mut bind = None;
        let mut workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let mut data_dir = workspace.join(".memstack-data");
        let mut web_dist = None;
        let mut prompt = None;
        let mut session_id = "default-session".to_string();
        let mut preset = None;

        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--profile" => {
                    if let Some(v) = args.next().and_then(|s| HostProfile::parse(&s)) {
                        profile = v;
                    }
                }
                "--bind" => bind = args.next(),
                "--workspace" => {
                    if let Some(v) = args.next() {
                        workspace = PathBuf::from(v);
                    }
                }
                "--data-dir" => {
                    if let Some(v) = args.next() {
                        data_dir = PathBuf::from(v);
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
                _ => {}
            }
        }

        Self {
            profile,
            bind,
            workspace,
            data_dir,
            web_dist,
            prompt,
            session_id,
            preset,
        }
    }
}
