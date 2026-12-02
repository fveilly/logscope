//! `logscope formats`: the formats available, and the trust of project mapping files
//! (ADR-0037). Only the user decides which project mapping files are read: trusting one
//! records its digest in the private state directory, and a changed file is ignored until it
//! is trusted again. The MCP server has no way to trust a file.

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use logscope_core::formats::FormatRegistry;
use logscope_core::formats::mapping::{
    MappingFile, MappingStatus, PROJECT_FORMATS_DIR, TRUST_FILE, TrustStore, read_mapping,
    registry_with_mappings,
};
use logscope_mcp::state::project_root_from_env;
use logscope_model::{Error, Result};
use logscope_registry::{default_state_dir, ensure_private_dir};
use serde_json::json;

#[derive(Debug, Args)]
pub struct FormatsArgs {
    #[command(subcommand)]
    pub action: Option<FormatsAction>,
    /// JSON output.
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum FormatsAction {
    /// Lists the built-in formats and the mapping files with their status (the default).
    List,
    /// Trusts a project mapping file with its current content (its digest is recorded).
    Trust { file: PathBuf },
    /// Withdraws the trust of a mapping file.
    Untrust { file: PathBuf },
}

fn project_root() -> Option<PathBuf> {
    project_root_from_env().ok().map(|r| r.canonical)
}

fn trust_path() -> Result<PathBuf> {
    Ok(default_state_dir()?.join(TRUST_FILE))
}

/// Built-in formats, user mapping files and the project's trusted ones.
pub fn format_registry() -> FormatRegistry {
    let trust = trust_path().ok();
    registry_with_mappings(project_root().as_deref(), trust.as_deref()).0
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn status_word(status: MappingStatus) -> &'static str {
    match status {
        MappingStatus::Loaded => "loaded",
        MappingStatus::Untrusted => "untrusted",
        MappingStatus::Changed => "changed",
        MappingStatus::Invalid => "invalid",
        MappingStatus::Duplicate => "duplicate",
    }
}

fn list(json_output: bool) -> Result<String> {
    let trust = trust_path()?;
    let (_, files, store_error) = registry_with_mappings(project_root().as_deref(), Some(&trust));
    let builtin = FormatRegistry::with_builtin().ids();
    if json_output {
        let body = json!({
            "kind": "formats",
            "builtin": builtin,
            "mappings": files,
            "trust_store_error": store_error,
        });
        return Ok(body.to_string());
    }
    let mut out = format!("built-in: {}\n", builtin.join(" "));
    if files.is_empty() {
        out.push_str(&format!(
            "mapping files: none (user directory, or {PROJECT_FORMATS_DIR} in the project)\n"
        ));
    }
    for f in &files {
        out.push_str(&line(f));
    }
    if files
        .iter()
        .any(|f| matches!(f.status, MappingStatus::Untrusted | MappingStatus::Changed))
    {
        out.push_str(
            "untrusted or changed project files are not read; review one, then run \
             `logscope formats trust <file>`\n",
        );
    }
    if let Some(e) = store_error {
        out.push_str(&format!(
            "warning: trust store unreadable, nothing trusted: {e}\n"
        ));
    }
    Ok(out)
}

/// A path as people write it: without the verbatim prefix of a canonical Windows path.
fn shown(path: &Path) -> String {
    let s = path.display().to_string();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => rest.to_owned(),
        None => s,
    }
}

fn line(f: &MappingFile) -> String {
    let mut s = format!(
        "{:<10} {:<8} {:<16} {}",
        status_word(f.status),
        format!("{:?}", f.origin).to_lowercase(),
        f.id.as_deref().unwrap_or("-"),
        shown(&f.path)
    );
    if let Some(e) = &f.error {
        s.push_str(&format!(" ({e})"));
    }
    s.push('\n');
    s
}

fn trust(file: &Path, json_output: bool) -> Result<String> {
    let (canonical, digest, backend) = read_mapping(file)?;
    let in_project =
        project_root().is_some_and(|r| canonical.starts_with(r.join(PROJECT_FORMATS_DIR)));
    let state_dir = default_state_dir()?;
    ensure_private_dir(&state_dir)?;
    let path = state_dir.join(TRUST_FILE);
    let mut store = TrustStore::load(&path)?;
    store.trust(canonical.clone(), digest.clone(), now_unix_ms());
    store.save(&path)?;
    use logscope_core::formats::FormatBackend as _;
    if json_output {
        return Ok(json!({
            "kind": "formats_trust",
            "trusted": true,
            "id": backend.id(),
            "path": canonical,
            "digest": digest,
            "in_project_formats_dir": in_project,
        })
        .to_string());
    }
    let mut out = format!(
        "trusted `{}` ({}) with digest {}\n",
        backend.id(),
        shown(&canonical),
        &digest[..16]
    );
    if !in_project {
        out.push_str(&format!(
            "note: only files in {PROJECT_FORMATS_DIR} of the current project are read\n"
        ));
    }
    Ok(out)
}

fn untrust(file: &Path, json_output: bool) -> Result<String> {
    let canonical = std::fs::canonicalize(file)
        .or_else(|_| std::path::absolute(file))
        .map_err(|e| Error::io(file, e))?;
    let path = trust_path()?;
    let mut store = TrustStore::load(&path)?;
    let removed = store.untrust(&canonical);
    if removed {
        store.save(&path)?;
    }
    if json_output {
        return Ok(json!({
            "kind": "formats_untrust",
            "path": canonical,
            "removed": removed,
        })
        .to_string());
    }
    Ok(if removed {
        format!("no longer trusted: {}\n", shown(&canonical))
    } else {
        format!("was not trusted: {}\n", shown(&canonical))
    })
}

/// Runs `logscope formats`.
pub fn run_formats(args: &FormatsArgs) -> Result<String> {
    match &args.action {
        None | Some(FormatsAction::List) => list(args.json),
        Some(FormatsAction::Trust { file }) => trust(file, args.json),
        Some(FormatsAction::Untrust { file }) => untrust(file, args.json),
    }
}
