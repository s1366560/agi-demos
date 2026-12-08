//! Strict environment variable allowlist scrubbing for sandboxed subprocesses.
//!
//! Subprocesses start from `env_clear()` and receive ONLY explicitly allowlisted
//! non-secret variables plus caller-provided overrides. Host credentials such as
//! `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `AWS_SECRET_ACCESS_KEY`, `DATABASE_URL`,
//! and `MEMSTACK_*` are never inherited.

use std::collections::{BTreeMap, BTreeSet};

pub const DEFAULT_ALLOWED_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TZ",
    "TMPDIR",
    "TEMP",
    "TMP",
    "NO_COLOR",
    "COLORTERM",
    "RUST_BACKTRACE",
    "CARGO_HOME",
    "RUSTUP_HOME",
];

/// Build a clean environment map from `host_env` using strict allowlist filtering.
pub fn build_scrubbed_env<I, K, V>(
    host_env: I,
    allowlist: &[String],
    extra_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Into<String>,
{
    let allowed: BTreeSet<&str> = if allowlist.is_empty() {
        DEFAULT_ALLOWED_ENV_KEYS.iter().copied().collect()
    } else {
        allowlist.iter().map(String::as_str).collect()
    };

    let mut clean = BTreeMap::new();
    for (k, v) in host_env {
        let key = k.into();
        if allowed.contains(key.as_str()) {
            clean.insert(key, v.into());
        }
    }
    for (k, v) in extra_env {
        clean.insert(k.clone(), v.clone());
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_secrets_and_retains_allowlisted_vars() {
        let host = vec![
            ("PATH", "/usr/bin:/bin"),
            ("HOME", "/home/test"),
            ("OPENAI_API_KEY", "sk-live-secret"),
            ("ANTHROPIC_API_KEY", "sk-ant-secret"),
            ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
            ("DATABASE_URL", "postgres://user:pass@host/db"),
            ("MEMSTACK_SECRET_KEY", "top-secret"),
        ];
        let scrubbed = build_scrubbed_env(host, &[], &BTreeMap::new());
        assert_eq!(
            scrubbed.get("PATH").map(String::as_str),
            Some("/usr/bin:/bin")
        );
        assert_eq!(scrubbed.get("HOME").map(String::as_str), Some("/home/test"));
        assert!(!scrubbed.contains_key("OPENAI_API_KEY"));
        assert!(!scrubbed.contains_key("ANTHROPIC_API_KEY"));
        assert!(!scrubbed.contains_key("AWS_SECRET_ACCESS_KEY"));
        assert!(!scrubbed.contains_key("DATABASE_URL"));
        assert!(!scrubbed.contains_key("MEMSTACK_SECRET_KEY"));
    }
}
