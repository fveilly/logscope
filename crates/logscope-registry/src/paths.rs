//! Répertoire d'état privé par utilisateur (spec section 10.3, ADR-0005).

use std::path::{Path, PathBuf};

use logscope_model::{Error, Result};

fn non_empty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Répertoire d'état : `LOGSCOPE_HOME`, sinon
/// - Linux/Unix : `$XDG_STATE_HOME/logscope`, défaut `~/.local/state/logscope` ;
/// - Windows : `%LOCALAPPDATA%\LogScope` (support complet en M6.2).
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

/// Crée le répertoire s'il n'existe pas. Sous Unix, impose les permissions 0700.
/// Sous Windows, les ACL privées sont traitées en M6.2 (ADR-0007).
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
