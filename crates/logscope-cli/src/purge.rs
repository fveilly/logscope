//! `logscope purge`: removes what LogScope stored for the user, before an uninstall (M13,
//! ADR-0058). Without `--yes` it only lists what would go. Only the entries LogScope creates in
//! its state directory are removed; the configuration and project files are left to the user.

use std::path::Path;

use clap::Args;
use logscope_core::formats::mapping::TRUST_FILE;
use logscope_model::{Error, Result};
use logscope_process::live;
use logscope_registry::{REGISTRY_FILE, SALT_FILE, default_state_dir};
use serde_json::json;

use crate::analysis::OUTPUT_SCHEMA_VERSION;

#[derive(Debug, Args)]
pub struct PurgeArgs {
    /// Removes the listed entries; without it nothing is removed.
    #[arg(long)]
    pub yes: bool,
    #[arg(long)]
    pub json: bool,
}

/// What LogScope creates in its state directory; anything else there is kept.
fn owned(name: &str) -> bool {
    let registry = name
        .strip_prefix(REGISTRY_FILE)
        .is_some_and(|rest| ["", "-wal", "-shm", "-journal"].contains(&rest));
    registry || [SALT_FILE, TRUST_FILE, "captures", "index", "live"].contains(&name)
}

/// Bytes under a path, without following links.
fn size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| size(&e.path()))
        .sum()
}

pub fn run_purge(args: &PurgeArgs) -> Result<String> {
    let state = default_state_dir()?;
    let config = logscope_core::config::config_path()
        .map_or_else(|| "none".to_owned(), |p| p.display().to_string());
    let mut owned_entries = Vec::new();
    let mut kept = Vec::new();
    match std::fs::read_dir(&state) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|e| Error::io(&state, e))?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if owned(&name) {
                    owned_entries.push((name, size(&entry.path())));
                } else {
                    kept.push(name);
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::io(&state, e)),
    }
    owned_entries.sort();
    kept.sort();

    // A running session keeps writing its spool: it is stopped first, by the user.
    let running: Vec<String> = std::fs::read_dir(state.join("live"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| live::is_session_id(&e.file_name().to_string_lossy()))
        .filter(|e| {
            live::read_journal(&e.path()).is_ok_and(|(journal, interrupted)| {
                logscope_mcp::live::is_running(&journal, interrupted)
            })
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    if !running.is_empty() {
        return Err(Error::Conflict(format!(
            "live session(s) running: {}; stop them first (`logscope live stop ID`)",
            running.join(", ")
        )));
    }

    let mut removed_dir = false;
    if args.yes {
        let mut failed = None;
        for (name, _) in &owned_entries {
            let path = state.join(name);
            let is_dir = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
            let result = if is_dir {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if let Err(e) = result {
                failed.get_or_insert(Error::io(&path, e));
            }
        }
        if let Some(e) = failed {
            return Err(Error::Conflict(format!(
                "{e}; quit Claude Code and any other logscope process, then run again"
            )));
        }
        removed_dir = kept.is_empty() && std::fs::remove_dir(&state).is_ok();
    }

    let bytes: u64 = owned_entries.iter().map(|(_, b)| b).sum();
    if args.json {
        let entries: Vec<_> = owned_entries
            .iter()
            .map(|(name, bytes)| json!({"name": name, "bytes": bytes}))
            .collect();
        return Ok(json!({
            "schema_version": OUTPUT_SCHEMA_VERSION,
            "kind": "purge",
            "state_dir": state.display().to_string(),
            "removed": args.yes,
            "entries": entries,
            "bytes": bytes,
            "kept": kept,
            "state_dir_removed": removed_dir,
            "config": config,
        })
        .to_string());
    }
    let list = if owned_entries.is_empty() {
        "nothing".to_owned()
    } else {
        owned_entries
            .iter()
            .map(|(name, bytes)| format!("{name} ({bytes} bytes)"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut lines = vec![format!("state directory: {}", state.display())];
    lines.push(if args.yes {
        format!("removed: {list}; {bytes} bytes freed")
    } else {
        format!("would remove: {list}; {bytes} bytes")
    });
    if !kept.is_empty() {
        lines.push(format!(
            "kept (not created by logscope): {}",
            kept.join(", ")
        ));
    }
    if removed_dir {
        lines.push("state directory removed".into());
    }
    lines.push(format!(
        "not touched: the configuration ({config}, with formats/ and profiles/ next to it) and \
         project .logscope/ directories"
    ));
    if !args.yes && !owned_entries.is_empty() {
        lines.push("run `logscope purge --yes` to remove them".into());
    }
    Ok(lines.join("\n"))
}
