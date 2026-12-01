//! Private per-user state directory (spec section 10.3, ADR-0005).

use std::path::{Path, PathBuf};

use logscope_model::{Error, Result};

fn non_empty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// State directory: `LOGSCOPE_HOME`, otherwise
/// - Linux/Unix: `$XDG_STATE_HOME/logscope`, by default `~/.local/state/logscope`;
/// - Windows: `%LOCALAPPDATA%\LogScope`.
pub fn default_state_dir() -> Result<PathBuf> {
    if let Some(home) = non_empty_env("LOGSCOPE_HOME") {
        return Ok(home);
    }
    #[cfg(windows)]
    {
        non_empty_env("LOCALAPPDATA")
            .map(|p| p.join("LogScope"))
            .ok_or_else(|| Error::Internal("LOCALAPPDATA is not set; set LOGSCOPE_HOME".into()))
    }
    #[cfg(not(windows))]
    {
        if let Some(state) = non_empty_env("XDG_STATE_HOME") {
            return Ok(state.join("logscope"));
        }
        non_empty_env("HOME")
            .map(|h| h.join(".local").join("state").join("logscope"))
            .ok_or_else(|| Error::Internal("HOME is not set; set LOGSCOPE_HOME".into()))
    }
}

/// Creates the directory if needed. On Unix, enforces permissions 0700. On Windows the
/// directory inherits the ACL of its parent (private under `%LOCALAPPDATA%`); a
/// `LOGSCOPE_HOME` elsewhere is not checked (ADR-0017).
pub fn ensure_private_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).map_err(|e| Error::io(path, e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| Error::io(path, e))?;
    }
    Ok(())
}
