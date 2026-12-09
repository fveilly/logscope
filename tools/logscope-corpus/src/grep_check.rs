//! ADR-0082's hardness gate: runs each hard incident's obvious searches (its naive queries
//! and a generic error query) with `grep -n -i -E` on every log of the incident, and records
//! where the first essential line comes among the matches.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::bench_mcp;

/// Generic query run on every incident, besides its naive queries.
const GENERIC: &str = "error|fail|warn|timeout";
/// An essential line among the first `EARLY` matches counts as reached.
const EARLY: usize = 50;
/// Claude Code cuts a tool output at 30,000 characters and keeps the rest in a file
/// (ADR-0062): past that, the model does not see the matches in its context.
const CUT_BYTES: usize = 30_000;

#[derive(Debug, Serialize)]
pub struct Row {
    pub incident: String,
    pub file: String,
    pub query: String,
    pub matches: usize,
    pub bytes: usize,
    /// Rank (from 1) of the first essential line among the matches.
    pub first_essential_rank: Option<usize>,
    /// No essential line, or the first one after `EARLY` matches, or more than `CUT_BYTES`.
    pub hard: bool,
}

fn is_hard(rank: Option<usize>, bytes: usize) -> bool {
    rank.is_none_or(|r| r > EARLY) || bytes > CUT_BYTES
}

pub fn run(corpus: &Path, grep: &Path) -> Result<Vec<Row>> {
    let mut rows = Vec::new();
    for ann in bench_mcp::annotations(corpus)? {
        let mut files = vec![(ann.log_file.clone(), None)];
        if let Some(c) = &ann.companion_file {
            files.push((c.clone(), Some(c.clone())));
        }
        for (file, marker) in files {
            let essential: BTreeSet<u64> = ann
                .evidence
                .iter()
                .filter(|e| e.role == "essential" && e.file == marker)
                .map(|e| e.line)
                .collect();
            let queries = ann
                .naive_queries
                .iter()
                .map(String::as_str)
                .chain([GENERIC]);
            for query in queries {
                let path = corpus.join(&file);
                let output = Command::new(grep)
                    .args(["-n", "-i", "-E", query])
                    .arg(&path)
                    .output()
                    .with_context(|| format!("run {}", grep.display()))?;
                if output.status.code() == Some(2) {
                    bail!("grep failed on {}", path.display());
                }
                let text = String::from_utf8_lossy(&output.stdout);
                let rank = text.lines().position(|l| {
                    l.split(':')
                        .next()
                        .and_then(|n| n.parse().ok())
                        .is_some_and(|n| essential.contains(&n))
                });
                let rank = rank.map(|r| r + 1);
                rows.push(Row {
                    incident: ann.id.clone(),
                    file: file.trim_start_matches("logs/").to_owned(),
                    query: query.to_owned(),
                    matches: text.lines().count(),
                    bytes: output.stdout.len(),
                    first_essential_rank: rank,
                    hard: is_hard(rank, output.stdout.len()),
                });
            }
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_essential_lines_in_a_short_output_are_easy() {
        assert!(is_hard(None, 10));
        assert!(is_hard(Some(EARLY + 1), 10));
        assert!(is_hard(Some(1), CUT_BYTES + 1));
        assert!(!is_hard(Some(EARLY), CUT_BYTES));
    }
}
