//! Automatic workspace language & LSP server discovery (`rust-analyzer`,
//! `typescript-language-server`, `pyright-langserver`, `gopls`) checking
//! project manifest files and executable availability on `PATH`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedLspSpec {
    pub language_id: String,
    pub command: String,
    pub args: Vec<String>,
    pub marker_file: String,
    pub available_in_path: bool,
}

/// Inspect `workspace` for known language project markers and check whether
/// their standard stdio LSP server binaries are installed on `PATH`.
pub fn detect_workspace_lsps(workspace: &Path) -> Vec<DetectedLspSpec> {
    let candidates: &[(&str, &str, &[&str], &[&str])] = &[
        ("rust", "rust-analyzer", &[], &["Cargo.toml"]),
        (
            "typescript",
            "typescript-language-server",
            &["--stdio"],
            &["tsconfig.json", "package.json"],
        ),
        (
            "python",
            "pyright-langserver",
            &["--stdio"],
            &["pyproject.toml", "pyrightconfig.json", "requirements.txt"],
        ),
        ("go", "gopls", &[], &["go.mod"]),
    ];

    let mut out = Vec::new();
    for (lang, cmd, args, markers) in candidates {
        if let Some(marker) = markers.iter().find(|m| workspace.join(m).exists()) {
            out.push(DetectedLspSpec {
                language_id: (*lang).to_string(),
                command: (*cmd).to_string(),
                args: args.iter().map(|s| (*s).to_string()).collect(),
                marker_file: (*marker).to_string(),
                available_in_path: find_executable_in_path(cmd).is_some(),
            });
        }
    }
    out
}

/// Locate an executable binary by name on `PATH` (or absolute path).
pub fn find_executable_in_path(cmd: &str) -> Option<PathBuf> {
    let p = Path::new(cmd);
    if p.is_absolute() || cmd.contains(std::path::MAIN_SEPARATOR) {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(cmd);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{cmd}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_rust_typescript_and_python_workspace_markers() {
        let dir = std::env::temp_dir().join(format!("agistack-lsp-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname=\"demo\"\n").unwrap();
        std::fs::write(dir.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(dir.join("pyproject.toml"), "[project]\n").unwrap();

        let detected = detect_workspace_lsps(&dir);
        let langs: Vec<&str> = detected.iter().map(|d| d.language_id.as_str()).collect();
        assert_eq!(langs, vec!["rust", "typescript", "python"]);
        assert_eq!(detected[0].command, "rust-analyzer");
        assert_eq!(detected[1].args, vec!["--stdio"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
