//! Items of the source view, shared by the CLI and the MCP server (M11): references to
//! statements and matching lines (root, path, line, column, a one-line excerpt), never whole
//! files. Every text taken from the sources or from the log goes through the redaction.
//!
//! The roots state their Git revision; given the revision of the binary that wrote the log,
//! the view says which roots are not at it, and warns when candidates sit in files changed
//! since their commit (spec section 13.3).

use std::path::Path;

use logscope_model::{Error, Result};
use serde_json::{Map, Value, json};

use super::git::FileStatus;
use super::locate::{Candidate, Located};
use super::{CodeFile, CodeRoot, CodeSearch, Limit};
use crate::render::Redactions;

/// Characters shown of a commit or blob id.
pub const SHORT_ID: usize = 12;

fn short(id: &str) -> &str {
    &id[..id.len().min(SHORT_ID)]
}

/// The revision of a binary as given by a caller: a commit id or prefix of 4 to 64
/// hexadecimal characters, lowercased.
pub fn parse_revision(text: &str) -> Result<String> {
    let t = text.trim().to_ascii_lowercase();
    if (4..=64).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(t)
    } else {
        Err(Error::InvalidQuery(
            "revision must be a commit id or prefix of 4 to 64 hexadecimal characters".into(),
        ))
    }
}

/// The searched roots with their revision, and the warnings about versions: roots not at
/// `expected` (the binary's revision) or without a Git revision. `label` names a root without
/// its full path.
pub fn roots(
    roots: &[CodeRoot],
    expected: Option<&str>,
    label: &dyn Fn(&Path) -> String,
    redactions: &mut Redactions,
) -> (Vec<Value>, Vec<String>) {
    let mut warnings = Vec::new();
    let items = roots
        .iter()
        .map(|r| {
            let name = redactions.clean(&label(&r.path));
            let commit = r.revision.as_ref().and_then(|v| v.commit.as_deref());
            let mut o = Map::new();
            o.insert("root".into(), json!(name));
            o.insert("commit".into(), json!(commit.map(short)));
            if let Some(branch) = r.revision.as_ref().and_then(|v| v.branch.as_deref()) {
                o.insert("branch".into(), json!(redactions.clean(branch)));
            }
            if let Some(expected) = expected {
                let state = match commit {
                    Some(c) if c.starts_with(expected) => "matches",
                    Some(c) => {
                        warnings.push(format!(
                            "root `{name}` is at commit {}, not at the binary's revision {}: its code may differ from the binary",
                            short(c),
                            short(expected)
                        ));
                        "differs"
                    }
                    None => {
                        warnings.push(format!(
                            "root `{name}` has no Git revision: its code cannot be compared with the binary's"
                        ));
                        "unknown"
                    }
                };
                o.insert("revision".into(), json!(state));
            }
            Value::Object(o)
        })
        .collect();
    (items, warnings)
}

fn changed(status: FileStatus) -> bool {
    matches!(status, FileStatus::Modified | FileStatus::Untracked)
}

fn limit_warning(limit: Option<Limit>) -> Option<String> {
    limit.map(|l| {
        format!(
            "the search stopped at its {} bound: results may be missing",
            json!(l).as_str().unwrap_or_default()
        )
    })
}

/// A candidate statement: where it is, what it calls, its confidence and reasons.
pub fn candidate_item(c: &Candidate, redactions: &mut Redactions) -> Value {
    let mut o = Map::new();
    o.insert("root".into(), json!(c.root));
    o.insert("path".into(), json!(redactions.clean(&c.path)));
    o.insert("line".into(), json!(c.line));
    o.insert("column".into(), json!(c.column));
    o.insert("confidence".into(), json!(c.confidence));
    o.insert("reasons".into(), json!(c.reasons));
    o.insert("kind".into(), json!(c.kind));
    if let Some(call) = &c.call {
        o.insert("call".into(), json!(redactions.clean(call)));
    }
    if let Some(api) = c.api {
        o.insert("api".into(), json!(api));
    }
    if let Some(level) = c.level {
        o.insert("level".into(), json!(level));
    }
    if let Some(tag) = &c.tag {
        o.insert("tag".into(), json!(redactions.clean(tag)));
    }
    o.insert("status".into(), json!(c.status));
    if !c.blob.is_empty() {
        o.insert("blob".into(), json!(short(&c.blob)));
    }
    o.insert("excerpt".into(), json!(redactions.clean(&c.excerpt)));
    if let Some(w) = &c.wrapper {
        o.insert(
            "wrapper".into(),
            json!({"path": redactions.clean(&w.path), "line": w.line, "call": redactions.clean(&w.call)}),
        );
    }
    Value::Object(o)
}

/// Fields of a lookup (resolution, fragments searched, files read, bound reached) and its
/// warnings: bound reached, candidates in files changed since their commit.
pub fn located_fields(
    found: &Located,
    redactions: &mut Redactions,
) -> (Map<String, Value>, Vec<String>) {
    let mut o = Map::new();
    o.insert("resolution".into(), json!(found.resolution));
    o.insert(
        "fragments".into(),
        json!(
            found
                .fragments
                .iter()
                .map(|f| redactions.clean(f))
                .collect::<Vec<_>>()
        ),
    );
    o.insert(
        "stats".into(),
        json!({"candidates": found.candidates.len(), "files_read": found.files_read}),
    );
    o.insert("limit".into(), json!(found.limit));
    let mut warnings: Vec<String> = limit_warning(found.limit).into_iter().collect();
    let changed = found
        .candidates
        .iter()
        .filter(|c| changed(c.status))
        .count();
    if changed > 0 {
        warnings.push(format!(
            "{changed} candidate(s) in files modified or untracked since their commit: the binary may have been built from other code"
        ));
    }
    (o, warnings)
}

/// A file with literal matches: `lines` holds `[line, column, excerpt]` rows.
pub fn file_item(f: &CodeFile, redactions: &mut Redactions) -> Value {
    let mut o = Map::new();
    o.insert("root".into(), json!(f.root));
    o.insert("path".into(), json!(redactions.clean(&f.path)));
    o.insert("status".into(), json!(f.status));
    if !f.blob.is_empty() {
        o.insert("blob".into(), json!(short(&f.blob)));
    }
    o.insert(
        "lines".into(),
        json!(
            f.lines
                .iter()
                .map(|l| json!([l.line, l.column, redactions.clean(&l.excerpt)]))
                .collect::<Vec<_>>()
        ),
    );
    Value::Object(o)
}

/// Fields of a literal search (counts, files skipped, bound reached) and its warnings.
pub fn search_fields(found: &CodeSearch) -> (Map<String, Value>, Vec<String>) {
    let mut o = Map::new();
    o.insert(
        "stats".into(),
        json!({
            "matches": found.matches,
            "files": found.files.len(),
            "files_read": found.files_read,
            "bytes_read": found.bytes_read,
            "skipped_binary": found.skipped_binary,
            "skipped_large": found.skipped_large,
            "unreadable": found.unreadable,
        }),
    );
    o.insert("limit".into(), json!(found.limit));
    let mut warnings: Vec<String> = limit_warning(found.limit).into_iter().collect();
    let changed = found.files.iter().filter(|f| changed(f.status)).count();
    if changed > 0 {
        warnings.push(format!(
            "{changed} file(s) modified or untracked since their commit"
        ));
    }
    (o, warnings)
}

/// The first line of a log message, which is what is located (a stack trace or a
/// continuation follows it).
pub fn first_line(message: &str) -> &str {
    message.lines().next().unwrap_or("").trim_end()
}

#[cfg(test)]
mod tests {
    use super::super::git::Revision;
    use super::*;

    fn root(commit: Option<&str>) -> CodeRoot {
        CodeRoot {
            path: "/work/app".into(),
            revision: Some(Revision {
                commit: commit.map(str::to_owned),
                branch: Some("main".into()),
            }),
        }
    }

    #[test]
    fn revisions_are_compared_by_prefix() {
        let label = |_: &Path| "app".to_owned();
        let mut r = Redactions::default();
        let head = "721aad4c0ffee0000000000000000000000000ab";
        let (items, warnings) = roots(&[root(Some(head))], Some("721aad4"), &label, &mut r);
        assert_eq!(items[0]["revision"], "matches");
        assert_eq!(items[0]["commit"], "721aad4c0ffe");
        assert!(warnings.is_empty());
        let (items, warnings) = roots(&[root(Some(head))], Some("38a44bc"), &label, &mut r);
        assert_eq!(items[0]["revision"], "differs");
        assert!(warnings[0].contains("may differ"), "{warnings:?}");
        let (items, warnings) = roots(&[root(None)], Some("38a44bc"), &label, &mut r);
        assert_eq!(items[0]["revision"], "unknown");
        assert_eq!(warnings.len(), 1);
        let (items, warnings) = roots(&[root(Some(head))], None, &label, &mut r);
        assert!(items[0].get("revision").is_none() && warnings.is_empty());
    }

    #[test]
    fn revision_syntax() {
        assert_eq!(parse_revision(" 721AAD4 ").unwrap(), "721aad4");
        for bad in ["abc", "main", "721aad4~1", &"a".repeat(65)] {
            assert!(parse_revision(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn first_line_of_a_stack_trace() {
        assert_eq!(first_line("boom\n\tat a.b(C.java:1)"), "boom");
        assert_eq!(first_line(""), "");
    }
}
