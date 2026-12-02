//! `code` command (M11): the statements of the code that may have written a log message, or
//! the lines holding a literal, as references and one-line excerpts through the shared
//! renderer. Roots are the directories given (default: the current directory); nothing above
//! them is read.

use std::path::{Path, PathBuf};

use clap::Args;
use logscope_core::code::locate::{LogLine, locate};
use logscope_core::code::{CodeQuery, search, view};
use logscope_core::render::{Page, Redactions, bounded_warnings, json_page, text_page};
use logscope_model::{CancelToken, Error, Result};
use serde_json::{Map, Value, json};

use crate::analysis::{OUTPUT_SCHEMA_VERSION, OutputArgs, parse_severity};

#[derive(Debug, Args)]
pub struct CodeArgs {
    /// Log message to locate (its first line).
    #[arg(required_unless_present = "literal", conflicts_with = "literal")]
    pub message: Option<String>,
    /// Tag (component) of the message.
    #[arg(long)]
    pub tag: Option<String>,
    /// Level of the message: trace, debug, info, warn, error, fatal.
    #[arg(long)]
    pub level: Option<String>,
    /// Search this text as is instead of locating a message.
    #[arg(long)]
    pub literal: Option<String>,
    /// Directory to search (repeatable; default: the current directory).
    #[arg(long = "root", value_name = "DIR")]
    pub roots: Vec<PathBuf>,
    /// Commit id or prefix of the binary that wrote the log; roots at another commit are
    /// reported.
    #[arg(long)]
    pub revision: Option<String>,
    /// Most results (1 to 100).
    #[arg(long, default_value_t = 30)]
    pub limit: usize,
    #[command(flatten)]
    pub output: OutputArgs,
}

/// A root named without its full path: relative to the current directory when inside it,
/// its own name otherwise.
fn label(cwd: &Path, root: &Path) -> String {
    match root.strip_prefix(cwd) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_owned(),
        Ok(rel) => rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

pub fn run_code(args: &CodeArgs, cancel: &CancelToken) -> Result<Page> {
    let expected = args
        .revision
        .as_deref()
        .map(view::parse_revision)
        .transpose()?;
    let severity = args.level.as_deref().map(parse_severity).transpose()?;
    let cwd = std::env::current_dir().map_err(|e| Error::io("<current directory>", e))?;
    let cwd = std::fs::canonicalize(&cwd).map_err(|e| Error::io("<current directory>", e))?;
    let given = if args.roots.is_empty() {
        vec![cwd.clone()]
    } else {
        args.roots.clone()
    };
    let mut roots = Vec::new();
    for root in &given {
        let shown = root.to_string_lossy();
        let dir = std::fs::canonicalize(root).map_err(|e| Error::io(&*shown, e))?;
        if !dir.is_dir() {
            return Err(Error::InvalidQuery(format!("`{shown}` is not a directory")));
        }
        roots.push(dir);
    }
    let limit = args.limit.clamp(1, 100);
    let mut query = CodeQuery::new(args.literal.clone().unwrap_or_default());
    query.max_matches = limit;
    let mut redactions = Redactions::default();
    let mut e = Map::new();
    e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
    e.insert("kind".into(), json!("code"));
    let (fields, found_roots, mut warnings, items) = if args.literal.is_some() {
        let found = search(&roots, &query, cancel)?;
        let (fields, warnings) = view::search_fields(&found);
        let items: Vec<Value> = found
            .files
            .iter()
            .map(|f| view::file_item(f, &mut redactions))
            .collect();
        (fields, found.roots, warnings, items)
    } else {
        let line = LogLine {
            message: view::first_line(args.message.as_deref().unwrap_or_default()),
            tag: args.tag.as_deref(),
            severity,
        };
        let found = locate(&roots, &line, &query, cancel)?;
        let (fields, warnings) = view::located_fields(&found, &mut redactions);
        let items: Vec<Value> = found
            .candidates
            .iter()
            .take(limit)
            .map(|c| view::candidate_item(c, &mut redactions))
            .collect();
        (fields, found.roots, warnings, items)
    };
    let (root_items, version) = view::roots(
        &found_roots,
        expected.as_deref(),
        &|p| label(&cwd, p),
        &mut redactions,
    );
    warnings.splice(0..0, version);
    let mode = if args.literal.is_some() {
        "literal"
    } else {
        "locate"
    };
    let limits = args.output.limits();
    let warnings = bounded_warnings(&warnings, &mut redactions);
    if args.output.json {
        e.insert("mode".into(), json!(mode));
        e.insert("roots".into(), json!(root_items));
        e.extend(fields.clone());
        e.insert("redactions".into(), json!(redactions.0));
        e.insert("warnings".into(), json!(warnings));
        return Ok(json_page(e, items, &limits));
    }
    let mut header = Vec::new();
    for r in &root_items {
        let mut line = format!("root {}", text(&r["root"]));
        if let Some(branch) = r["branch"].as_str() {
            line.push_str(&format!("  {branch}"));
        }
        match r["commit"].as_str() {
            Some(commit) => line.push_str(&format!(" @ {commit}")),
            None => line.push_str("  (no Git revision)"),
        }
        if let Some(state) = r["revision"].as_str() {
            line.push_str(&format!("  revision {state}"));
        }
        header.push(line);
    }
    let stats = &fields["stats"];
    header.push(if mode == "locate" {
        format!(
            "resolution {}  {} candidate(s)  {} file(s) read",
            text(&fields["resolution"]),
            stats["candidates"],
            stats["files_read"]
        )
    } else {
        format!(
            "{} match(es) in {} file(s)  {} file(s) read",
            stats["matches"], stats["files"], stats["files_read"]
        )
    });
    let path = |item: &Value| {
        let file = text(&item["path"]);
        match root_items.len() {
            1 => file.to_owned(),
            _ => {
                let root = item["root"].as_u64().unwrap_or(0) as usize;
                format!("{}/{file}", text(&root_items[root]["root"]))
            }
        }
    };
    let blocks: Vec<String> = items
        .iter()
        .map(|item| {
            if mode == "literal" {
                let mut block = format!("{}  [{}]", path(item), text(&item["status"]));
                for l in item["lines"].as_array().into_iter().flatten() {
                    block.push_str(&format!("\n  {}:{}  {}", l[0], l[1], text(&l[2])));
                }
                return block;
            }
            let mut block = format!(
                "{:<6} {}:{}:{}",
                text(&item["confidence"]),
                path(item),
                item["line"],
                item["column"]
            );
            for key in ["call", "level"] {
                if let Some(v) = item[key].as_str() {
                    block.push_str(&format!("  {v}"));
                }
            }
            if let Some(tag) = item["tag"].as_str() {
                block.push_str(&format!("  tag {tag}"));
            }
            block.push_str(&format!("  [{}]", text(&item["status"])));
            block.push_str(&format!("\n       {}", text(&item["excerpt"])));
            if let Some(w) = item.get("wrapper") {
                block.push_str(&format!(
                    "\n       via {}:{} {}",
                    text(&w["path"]),
                    w["line"],
                    text(&w["call"])
                ));
            }
            let reasons: Vec<&str> = item["reasons"]
                .as_array()
                .into_iter()
                .flatten()
                .map(text)
                .collect();
            block.push_str(&format!("\n       {}", reasons.join(" ")));
            block
        })
        .collect();
    let footer: Vec<String> = warnings
        .into_iter()
        .map(|w| format!("warning: {w}"))
        .collect();
    Ok(text_page(&header, &blocks, &footer, &limits))
}
