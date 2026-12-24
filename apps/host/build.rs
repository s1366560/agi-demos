//! Build script for `agistack-host`.
//!
//! Tracks `AGISTACK_RELEASE_VERSION` so desktop release builds can stamp the
//! packaged Host release version (`0.3.0-beta.1` -> `0.3.0`) without bumping
//! root `Cargo.toml` (`[workspace.package] version = "0.2.0"`), mutating
//! `Cargo.lock`, or breaking `host_api = "^0.2.0"` plugin compatibility.

fn is_numeric_ident(part: &str) -> bool {
    !part.is_empty()
        && part.bytes().all(|b| b.is_ascii_digit())
        && (part.len() == 1 || !part.starts_with('0'))
}

fn is_valid_strict_semver(raw: &str) -> bool {
    let (without_build, build) = match raw.split_once('+') {
        Some((head, meta)) => (head, Some(meta)),
        None => (raw, None),
    };
    if let Some(meta) = build {
        if meta.is_empty()
            || meta.split('.').any(|seg| {
                seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return false;
        }
    }

    let (core, pre) = match without_build.split_once('-') {
        Some((head, suffix)) => (head, Some(suffix)),
        None => (without_build, None),
    };
    let core_parts: Vec<&str> = core.split('.').collect();
    if core_parts.len() != 3 || !core_parts.iter().all(|part| is_numeric_ident(part)) {
        return false;
    }

    if let Some(suffix) = pre {
        if suffix.is_empty() {
            return false;
        }
        for seg in suffix.split('.') {
            if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return false;
            }
            if seg.bytes().all(|b| b.is_ascii_digit()) && !is_numeric_ident(seg) {
                return false;
            }
        }
    }
    true
}

fn main() {
    println!("cargo:rerun-if-env-changed=AGISTACK_RELEASE_VERSION");
    if let Ok(raw) = std::env::var("AGISTACK_RELEASE_VERSION") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !is_valid_strict_semver(trimmed) {
            panic!(
                "invalid AGISTACK_RELEASE_VERSION '{trimmed}': expected strict SemVer (e.g. 0.3.0-beta.1 or 0.3.0)"
            );
        }
    }
}
