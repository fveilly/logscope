//! Read-only source code awareness (M11, spec section 13.3): bounded literal search in the
//! allowed roots with ripgrep's ignore rules, and the Git version of every file found.
//!
//! - Walk: `.gitignore`, `.ignore`, `.git/info/exclude` and hidden files as ripgrep does;
//!   no ignore file above a root and no global Git excludes (nothing outside the roots is
//!   read for the walk); symbolic links are not followed; files sorted by name.
//! - Files: binary files (a NUL byte in the first 8 KiB) and files over the size limit are
//!   skipped and counted. Text is matched as bytes; columns are 1-based byte columns.
//! - Bounds: matches, files read, bytes read and time; the first one reached stops the search
//!   and is reported. Cancellation is checked between files.
//! - Git: each file is compared with the index of the nearest working tree inside its root
//!   ([`git`]); each root states its `HEAD` revision.
//!
//! The results hold raw excerpts: the adapters render them through the shared renderer
//! (redaction, byte cap) like any other output, with the items of [`view`].

pub mod git;
pub mod locate;
pub mod statement;
pub mod view;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use logscope_model::{CancelToken, Error, Result};
use serde::Serialize;

use git::{FileStatus, Repository, Revision};

/// Longest literal accepted.
pub const MAX_LITERAL_LEN: usize = 1024;
/// Longest excerpt of a matching line, in bytes (cut around the match).
pub const MAX_EXCERPT_LEN: usize = 240;
const BINARY_PROBE_LEN: usize = 8 * 1024;

/// A literal search and its bounds.
#[derive(Debug, Clone)]
pub struct CodeQuery {
    pub literal: String,
    pub ignore_case: bool,
    pub max_matches: usize,
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub timeout: Duration,
}

impl CodeQuery {
    pub fn new(literal: impl Into<String>) -> Self {
        Self {
            literal: literal.into(),
            ignore_case: false,
            max_matches: 50,
            max_files: 20_000,
            max_file_bytes: 2 * 1024 * 1024,
            max_total_bytes: 256 * 1024 * 1024,
            timeout: Duration::from_secs(5),
        }
    }
}

/// The bound that stopped a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    Matches,
    Files,
    Bytes,
    Time,
}

/// A searched root and the revision of its working tree, when the root is one.
#[derive(Debug, Clone, Serialize)]
pub struct CodeRoot {
    pub path: PathBuf,
    pub revision: Option<Revision>,
}

/// A matching line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodeLine {
    pub line: u64,
    pub column: u64,
    pub excerpt: String,
}

/// A file with matches.
#[derive(Debug, Clone, Serialize)]
pub struct CodeFile {
    /// Index of the root in [`CodeSearch::roots`].
    pub root: usize,
    /// Path relative to the root, with `/` separators.
    pub path: String,
    pub bytes: u64,
    pub status: FileStatus,
    /// Git blob id: the index's when unchanged, else the id of the content as read.
    pub blob: String,
    pub lines: Vec<CodeLine>,
}

/// Result of a search.
#[derive(Debug, Clone, Serialize)]
pub struct CodeSearch {
    pub roots: Vec<CodeRoot>,
    pub files: Vec<CodeFile>,
    pub matches: usize,
    pub files_read: usize,
    pub bytes_read: u64,
    pub skipped_binary: usize,
    pub skipped_large: usize,
    pub unreadable: usize,
    /// The bound that stopped the search: results are then incomplete.
    pub limit: Option<Limit>,
}

/// Searches `query.literal` in the files under `roots` (canonical paths, already allowed by
/// the caller). A root inside an earlier one is searched once; missing roots are skipped.
pub fn search(roots: &[PathBuf], query: &CodeQuery, cancel: &CancelToken) -> Result<CodeSearch> {
    let literal = &query.literal;
    if literal.trim().is_empty() || literal.len() > MAX_LITERAL_LEN || literal.contains('\n') {
        return Err(Error::InvalidQuery(format!(
            "the literal must be one non-blank line of at most {MAX_LITERAL_LEN} bytes"
        )));
    }
    let matcher = regex::bytes::RegexBuilder::new(&regex::escape(literal))
        .case_insensitive(query.ignore_case)
        .build()
        .map_err(|e| Error::InvalidQuery(e.to_string()))?;
    let deadline = Instant::now() + query.timeout;
    let mut out = CodeSearch {
        roots: Vec::new(),
        files: Vec::new(),
        matches: 0,
        files_read: 0,
        bytes_read: 0,
        skipped_binary: 0,
        skipped_large: 0,
        unreadable: 0,
        limit: None,
    };
    let mut searched: Vec<&PathBuf> = Vec::new();
    for root in roots {
        if !root.is_dir() || searched.iter().any(|r| root.starts_with(r)) {
            continue;
        }
        searched.push(root);
        let index = out.roots.len();
        let mut repositories = vec![(root.clone(), Repository::open(root))];
        out.roots.push(CodeRoot {
            path: root.clone(),
            revision: repositories[0].1.as_ref().map(|r| r.revision.clone()),
        });
        let walk = ignore::WalkBuilder::new(root)
            .parents(false)
            .git_global(false)
            .require_git(false)
            .follow_links(false)
            .sort_by_file_name(|a, b| a.cmp(b))
            .build();
        for entry in walk {
            cancel.check()?;
            if Instant::now() >= deadline {
                out.limit = Some(Limit::Time);
                return Ok(out);
            }
            let Ok(entry) = entry else {
                out.unreadable += 1;
                continue;
            };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            if out.files_read >= query.max_files {
                out.limit = Some(Limit::Files);
                return Ok(out);
            }
            let path = entry.path();
            let Some(content) = read_bounded(path, query.max_file_bytes) else {
                out.unreadable += 1;
                continue;
            };
            let Some(content) = content else {
                out.skipped_large += 1;
                continue;
            };
            if out.bytes_read + content.len() as u64 > query.max_total_bytes {
                out.limit = Some(Limit::Bytes);
                return Ok(out);
            }
            out.files_read += 1;
            out.bytes_read += content.len() as u64;
            if memchr::memchr(0, &content[..content.len().min(BINARY_PROBE_LEN)]).is_some() {
                out.skipped_binary += 1;
                continue;
            }
            let room = query.max_matches - out.matches;
            let (lines, more) = find_lines(&matcher, &content, room);
            if lines.is_empty() {
                continue;
            }
            out.matches += lines.len();
            let (status, blob) = match repository(&mut repositories, root, path) {
                Some(repo) => repo.status(path, &content),
                None => (FileStatus::NoRepository, String::new()),
            };
            out.files.push(CodeFile {
                root: index,
                path: relative(root, path),
                bytes: content.len() as u64,
                status,
                blob,
                lines,
            });
            if more || out.matches >= query.max_matches {
                out.limit = Some(Limit::Matches);
                return Ok(out);
            }
        }
    }
    Ok(out)
}

/// The file's bytes; `Some(None)` when larger than `max`, `None` when unreadable.
fn read_bounded(path: &Path, max: u64) -> Option<Option<Vec<u8>>> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > max {
        return Some(None);
    }
    let mut content = Vec::new();
    file.take(max + 1).read_to_end(&mut content).ok()?;
    Some((content.len() as u64 <= max).then_some(content))
}

/// The repository of a file: the nearest directory holding `.git`, between the file and its
/// root (never above the root).
fn repository<'a>(
    cache: &'a mut Vec<(PathBuf, Option<Repository>)>,
    root: &Path,
    file: &Path,
) -> Option<&'a Repository> {
    let mut dir = file.parent()?;
    let found = loop {
        if let Some(i) = cache.iter().position(|(d, _)| d == dir) {
            break i;
        }
        if dir.join(".git").exists() || dir == root {
            cache.push((dir.to_path_buf(), Repository::open(dir)));
            break cache.len() - 1;
        }
        dir = dir.parent()?;
    };
    cache[found].1.as_ref()
}

fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Matching lines (one per line, at the first match), at most `room`; `true` when more
/// matches remain.
fn find_lines(matcher: &regex::bytes::Regex, content: &[u8], room: usize) -> (Vec<CodeLine>, bool) {
    let mut lines = Vec::new();
    let (mut pos, mut line, mut counted) = (0, 1u64, 0);
    while let Some(m) = matcher.find_at(content, pos) {
        if lines.len() == room {
            return (lines, true);
        }
        line += memchr::memchr_iter(b'\n', &content[counted..m.start()]).count() as u64;
        counted = m.start();
        let start = memchr::memrchr(b'\n', &content[..m.start()]).map_or(0, |p| p + 1);
        let end =
            memchr::memchr(b'\n', &content[m.start()..]).map_or(content.len(), |p| m.start() + p);
        lines.push(CodeLine {
            line,
            column: (m.start() - start + 1) as u64,
            excerpt: excerpt(&content[start..end], m.start() - start, m.len()),
        });
        if end >= content.len() {
            break;
        }
        pos = end + 1;
    }
    (lines, false)
}

/// The line without its terminator, cut to [`MAX_EXCERPT_LEN`] bytes around the match, with
/// `...` where it is cut.
fn excerpt(line: &[u8], at: usize, len: usize) -> String {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.len() <= MAX_EXCERPT_LEN {
        return String::from_utf8_lossy(line).trim_end().to_owned();
    }
    let before = (MAX_EXCERPT_LEN.saturating_sub(len) / 2).min(at);
    let mut start = at - before;
    let mut end = (start + MAX_EXCERPT_LEN).min(line.len());
    start = end.saturating_sub(MAX_EXCERPT_LEN).min(start);
    // Whole UTF-8 characters only.
    while start > 0 && line[start] & 0xc0 == 0x80 {
        start += 1;
    }
    while end < line.len() && line[end] & 0xc0 == 0x80 {
        end -= 1;
    }
    let mut out = String::new();
    if start > 0 {
        out.push_str("...");
    }
    out.push_str(&String::from_utf8_lossy(&line[start..end]));
    if end < line.len() {
        out.push_str("...");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_columns() {
        let m = regex::bytes::Regex::new("needle").unwrap();
        let text = b"a needle\r\nno\nneedle needle\nend";
        let (lines, more) = find_lines(&m, text, 10);
        assert!(!more);
        assert_eq!(
            lines,
            [
                CodeLine {
                    line: 1,
                    column: 3,
                    excerpt: "a needle".into()
                },
                CodeLine {
                    line: 3,
                    column: 1,
                    excerpt: "needle needle".into()
                },
            ]
        );
        assert!(find_lines(&m, text, 1).1);
    }

    #[test]
    fn long_lines_are_cut_around_the_match() {
        let line = format!("{}needle{}", "é".repeat(200), "x".repeat(300));
        let at = line.find("needle").unwrap();
        let e = excerpt(line.as_bytes(), at, 6);
        assert!(e.starts_with("...") && e.ends_with("...") && e.contains("needle"));
        assert!(e.len() <= MAX_EXCERPT_LEN + 6);
    }
}
