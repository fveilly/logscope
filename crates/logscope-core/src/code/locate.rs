//! From a log message to the statements that may have written it (M11): constant fragments
//! of the message are searched literally, then each match is read as a statement:
//!
//! - the logging call around it ([`statement`]) and its level;
//! - its tag, resolved from a literal or a constant of the file (`TAG = "..."`,
//!   `#define LOG_TAG "..."`, `Foo::class.java.simpleName`, `getLogger(Foo.class)`), or for
//!   Rust from `target: "..."` or the module path (`crate::module`, as `log` and `tracing`
//!   print it);
//! - a project logging wrapper (a function or macro whose body calls a logging API), with the
//!   tag it forwards from its parameters;
//! - the message template, matched against the whole message.
//!
//! Each candidate gets a confidence level with its reasons, and the result says whether one
//! statement stands out ([`Resolution`]); when several do, all of them are returned. Matches
//! outside a string literal (comments, identifiers) in Kotlin, Java, C, C++ and Rust are
//! dropped.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Instant;

use logscope_model::{CancelToken, Error, Result, Severity};
use serde::Serialize;

use super::git::FileStatus;
use super::statement::{
    self, Api, Call, Language, Piece, TemplateMatch, Tok, Token, classify, enclosing_calls,
    tokenize,
};
use super::{CodeQuery, CodeRoot, Limit, search};

/// Most candidates returned.
pub const MAX_CANDIDATES: usize = 20;
/// Fragments searched, longest first.
const MAX_FRAGMENTS: usize = 3;
/// Distinct wrapper names looked up.
const MAX_WRAPPERS: usize = 4;
/// Lines read before and after a match to find its statement.
const LINES_BEFORE: usize = 6;
const LINES_AFTER: usize = 12;
/// Lines of a wrapper's body read.
const WRAPPER_LINES: usize = 25;

/// A log line to locate: its message, and its tag and level when the format has them.
#[derive(Debug, Clone)]
pub struct LogLine<'a> {
    pub message: &'a str,
    pub tag: Option<&'a str>,
    pub severity: Option<Severity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateKind {
    /// A call of a known logging API.
    LogCall,
    /// A call of a project function or macro that calls a logging API.
    Wrapper,
    /// Another statement (an exception, a string constant, a file of another language).
    Other,
}

/// How likely a candidate is to have written the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

/// Whether the lookup points to one statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// One candidate has high confidence.
    Unique,
    /// Several candidates have high confidence (duplicated or similar statements): all are
    /// returned, none is preferred.
    Ambiguous,
    /// No candidate has high confidence.
    Weak,
    /// No candidate.
    NotFound,
}

/// Share of the message that a template's texts must cover for a high confidence.
const MIN_COVERAGE_PERCENT: usize = 30;

/// Where a wrapper is defined.
#[derive(Debug, Clone, Serialize)]
pub struct WrapperRef {
    pub path: String,
    pub line: u64,
    /// The logging call in its body.
    pub call: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub root: usize,
    pub path: String,
    pub line: u64,
    pub column: u64,
    pub status: FileStatus,
    pub blob: String,
    pub language: Language,
    pub kind: CandidateKind,
    /// The callee as written (`Log.w`, `ALOGW`, `logw`).
    pub call: Option<String>,
    /// The logging API (`android.util.Log`, `Timber`, `logger`, `ALOG`, `LOG`...).
    pub api: Option<&'static str>,
    pub level: Option<Severity>,
    pub tag: Option<String>,
    /// The matched line, cut like a search excerpt.
    pub excerpt: String,
    pub template_match: Option<TemplateMatch>,
    /// `None` when the tag of the line or of the statement is unknown.
    pub tag_match: Option<bool>,
    pub level_match: Option<bool>,
    pub wrapper: Option<WrapperRef>,
    pub confidence: Confidence,
    /// Why: `full_template`, `partial_template`, `fragment_only`, `little_constant_text`,
    /// `log_call`, `wrapper`, `not_a_log_call`, `tag_agrees`, `tag_differs`, `tag_unknown`,
    /// `level_agrees`, `level_differs`, `file_modified`, `file_untracked`.
    pub reasons: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Located {
    pub roots: Vec<CodeRoot>,
    /// Fragments of the message that were searched.
    pub fragments: Vec<String>,
    pub candidates: Vec<Candidate>,
    pub files_read: usize,
    /// A bound reached by one of the searches: candidates may be missing.
    pub limit: Option<Limit>,
    pub resolution: Resolution,
}

/// Locates the statements that may have written `line`, within `roots` and the bounds of
/// `bounds` (its literal is ignored; its time limit covers the whole lookup).
pub fn locate(
    roots: &[PathBuf],
    line: &LogLine<'_>,
    bounds: &CodeQuery,
    cancel: &CancelToken,
) -> Result<Located> {
    let (runs, words) = fragments(line.message);
    if runs.is_empty() && words.is_empty() {
        return Err(Error::InvalidQuery(
            "the message has no constant text to search".into(),
        ));
    }
    let deadline = Instant::now() + bounds.timeout;
    let mut out = Located {
        roots: Vec::new(),
        fragments: Vec::new(),
        candidates: Vec::new(),
        files_read: 0,
        limit: None,
        resolution: Resolution::NotFound,
    };
    // Hits: (root, path, line, column, excerpt, status, blob).
    type Hit = (usize, String, u64, u64, String, FileStatus, String);
    let mut hits: Vec<Hit> = Vec::new();
    let run = |fragment: &str, out: &mut Located, hits: &mut Vec<Hit>| -> Result<()> {
        let mut query = bounds.clone();
        query.literal = fragment.to_owned();
        query.timeout = deadline.saturating_duration_since(Instant::now());
        let found = search(roots, &query, cancel)?;
        out.fragments.push(fragment.to_owned());
        out.files_read += found.files_read;
        out.limit = out.limit.or(found.limit);
        if out.roots.is_empty() {
            out.roots = found.roots;
        }
        for f in found.files {
            for l in f.lines {
                if !hits
                    .iter()
                    .any(|h| h.0 == f.root && h.1 == f.path && h.2 == l.line)
                {
                    hits.push((
                        f.root,
                        f.path.clone(),
                        l.line,
                        l.column,
                        l.excerpt,
                        f.status,
                        f.blob.clone(),
                    ));
                }
            }
        }
        Ok(())
    };
    for fragment in &runs {
        run(fragment, &mut out, &mut hits)?;
    }
    if hits.is_empty() {
        // Words the message's variables split from their neighbours.
        for word in &words {
            run(word, &mut out, &mut hits)?;
        }
    }

    let mut files: HashMap<(usize, String), Option<String>> = HashMap::new();
    let mut wrappers: HashMap<String, Option<Wrapper>> = HashMap::new();
    let mut seen: Vec<(usize, String, usize)> = Vec::new();
    for (root, path, line_no, column, excerpt, status, blob) in hits {
        cancel.check()?;
        let root_path = &out.roots[root].path;
        let content = files
            .entry((root, path.clone()))
            .or_insert_with(|| read_text(&root_path.join(&path), bounds.max_file_bytes))
            .clone();
        let language = Language::of(&path);
        let mut candidate = Candidate {
            root,
            path: path.clone(),
            line: line_no,
            column,
            status,
            blob,
            language,
            kind: CandidateKind::Other,
            call: None,
            api: None,
            level: None,
            tag: None,
            excerpt,
            template_match: None,
            tag_match: None,
            level_match: None,
            wrapper: None,
            confidence: Confidence::Low,
            reasons: Vec::new(),
        };
        let Some(content) = content.filter(|_| language != Language::Other) else {
            assess(&mut candidate, line, None);
            out.candidates.push(candidate);
            continue;
        };
        let Some(s) = statement_at(&content, line_no, column, language) else {
            // Not in a string literal: a comment or an identifier.
            continue;
        };
        let key = (
            root,
            path.clone(),
            s.window_start + s.toks[s.calls.last().map_or(s.hit, |c| c.start)].start,
        );
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        // The logging call: the first enclosing call that is not a formatter.
        let log_call = s.calls.iter().find(|c| !statement::is_formatter(c));
        let api = log_call.and_then(|c| classify(&s.toks, c));
        let mut pieces: Vec<Piece> = if let Some(inner) = s.calls.first() {
            match inner.stream {
                // Every `<<` operand is part of the message.
                Some(first) => inner.args[first..]
                    .iter()
                    .flat_map(|a| statement::template(&s.toks, a.clone(), language))
                    .collect(),
                None => inner
                    .args
                    .iter()
                    .find(|a| a.contains(&s.hit))
                    .map(|a| statement::template(&s.toks, a.clone(), language))
                    .unwrap_or_default(),
            }
        } else {
            statement::literal(str_of(&s.toks[s.hit]), language)
        };
        // `tracing` prints the event's fields after the message.
        if api
            .as_ref()
            .is_some_and(|a| matches!(a.name, "log" | "tracing"))
            && pieces.iter().any(|p| matches!(p, Piece::Text(_)))
            && !matches!(pieces.last(), Some(Piece::Hole))
        {
            pieces.push(Piece::Hole);
        }
        let mut coverage = None;
        if !pieces.is_empty() {
            candidate.template_match = Some(statement::matches(&pieces, line.message));
            let texts: usize = pieces
                .iter()
                .map(|p| match p {
                    Piece::Text(t) => t.trim().len(),
                    Piece::Hole => 0,
                })
                .sum();
            coverage = Some(texts * 100 / line.message.trim().len().max(1));
        }
        if let Some(call) = log_call {
            candidate.call = Some(if call.bang {
                format!("{}!", call.chain.join("::"))
            } else {
                call.name()
            });
            if let Some(api) = api {
                candidate.kind = CandidateKind::LogCall;
                candidate.api = Some(api.name);
                candidate.level = api.level;
                candidate.tag = call_tag(&content, &s.toks, call, &api, &path, None);
                if candidate.tag.is_none() && matches!(api.name, "log" | "tracing") {
                    candidate.tag =
                        rust_module(&out.roots[root].path, &path, bounds.max_file_bytes);
                }
            } else if language == Language::Rust {
                // Rust wrappers (functions, `macro_rules!`) are not looked up.
            } else if wrappers.len() < MAX_WRAPPERS || wrappers.contains_key(call.method()) {
                let name = call.method().to_owned();
                if !wrappers.contains_key(&name) {
                    let found = find_wrapper(
                        roots, &out.roots, &path, &content, &name, bounds, deadline, cancel,
                    )?;
                    wrappers.insert(name.clone(), found);
                }
                if let Some(w) = &wrappers[&name] {
                    candidate.kind = CandidateKind::Wrapper;
                    candidate.api = Some(w.api.name);
                    candidate.level = w.api.level;
                    candidate.tag = wrapper_tag(w, &content, &s.toks, call, &path);
                    candidate.wrapper = Some(WrapperRef {
                        path: w.path.clone(),
                        line: w.line,
                        call: w.inner.name(),
                    });
                } else if let Some(level) = native_logx(&name) {
                    // `LOGW(...)`-style macros defined outside the roots.
                    candidate.kind = CandidateKind::LogCall;
                    candidate.api = Some("ALOG");
                    candidate.level = Some(level);
                    candidate.tag = define(&content, "LOG_TAG");
                }
            }
        }
        candidate.tag_match = match (line.tag, &candidate.tag) {
            (Some(a), Some(b)) => Some(same_tag(a, b)),
            _ => None,
        };
        candidate.level_match = match (line.severity, candidate.level) {
            (Some(a), Some(b)) => Some(a == b),
            _ => None,
        };
        assess(&mut candidate, line, coverage);
        out.candidates.push(candidate);
    }
    out.candidates.sort_by_key(|c| {
        let template = match c.template_match {
            Some(TemplateMatch::Full) => 1000,
            Some(TemplateMatch::Partial { matched, total }) => matched * 100 / total.max(1),
            None => 0,
        };
        let three = |m: Option<bool>| match m {
            Some(true) => 2,
            None => 1,
            Some(false) => 0,
        };
        let kind = u8::from(c.kind != CandidateKind::Other);
        (
            Reverse((
                c.confidence,
                template,
                three(c.tag_match),
                three(c.level_match),
                kind,
            )),
            c.path.clone(),
            c.line,
        )
    });
    out.resolution = resolution(&out.candidates);
    out.candidates.truncate(MAX_CANDIDATES);
    Ok(out)
}

/// The confidence of a candidate and its reasons. `coverage` is the share of the message, in
/// percent, that the template's texts cover.
///
/// - High: the whole message has the template's form, the template's texts cover enough of
///   the message, the statement is a logging call or wrapper, its level and tag do not
///   contradict the line, and its tag is the line's when the line has one.
/// - Medium: the whole message matches otherwise (another statement, a contradiction, little
///   constant text, an unknown tag), or at least half of the template's texts appear in a
///   logging call that contradicts nothing.
/// - Low: the rest (a fragment in a statement whose form does not match).
fn assess(c: &mut Candidate, line: &LogLine<'_>, coverage: Option<usize>) {
    let mut reasons = Vec::new();
    let (full, half) = match c.template_match {
        Some(TemplateMatch::Full) => {
            reasons.push("full_template");
            (true, true)
        }
        Some(TemplateMatch::Partial { matched, total }) if matched > 0 => {
            reasons.push("partial_template");
            (false, matched * 2 >= total)
        }
        _ => {
            reasons.push("fragment_only");
            (false, false)
        }
    };
    let enough_text = coverage.is_some_and(|p| p >= MIN_COVERAGE_PERCENT);
    if coverage.is_some() && !enough_text {
        reasons.push("little_constant_text");
    }
    let logging = c.kind != CandidateKind::Other;
    reasons.push(match c.kind {
        CandidateKind::LogCall => "log_call",
        CandidateKind::Wrapper => "wrapper",
        CandidateKind::Other => "not_a_log_call",
    });
    match (c.tag_match, line.tag) {
        (Some(true), _) => reasons.push("tag_agrees"),
        (Some(false), _) => reasons.push("tag_differs"),
        (None, Some(_)) => reasons.push("tag_unknown"),
        (None, None) => {}
    }
    match c.level_match {
        Some(true) => reasons.push("level_agrees"),
        Some(false) => reasons.push("level_differs"),
        None => {}
    }
    match c.status {
        FileStatus::Modified => reasons.push("file_modified"),
        FileStatus::Untracked => reasons.push("file_untracked"),
        _ => {}
    }
    let contradicts = c.tag_match == Some(false) || c.level_match == Some(false);
    let tag_known = line.tag.is_none() || c.tag_match == Some(true);
    c.confidence = if full && logging && !contradicts && enough_text && tag_known {
        Confidence::High
    } else if full || (half && logging && !contradicts) {
        Confidence::Medium
    } else {
        Confidence::Low
    };
    c.reasons = reasons;
}

/// Unique when one candidate has high confidence, ambiguous when several do.
fn resolution(candidates: &[Candidate]) -> Resolution {
    let high = candidates
        .iter()
        .filter(|c| c.confidence == Confidence::High)
        .count();
    match (high, candidates.is_empty()) {
        (1, _) => Resolution::Unique,
        (0, true) => Resolution::NotFound,
        (0, false) => Resolution::Weak,
        _ => Resolution::Ambiguous,
    }
}

/// Constant runs of the message (longest first, at most three) followed by the heads of those
/// that hold `key=value` words (the message before structured fields, as `tracing` prints
/// them), and the longest word of each run, searched when no fragment is found.
pub fn fragments(message: &str) -> (Vec<String>, Vec<String>) {
    let mut runs: Vec<Range<usize>> = Vec::new();
    let mut current: Option<Range<usize>> = None;
    let mut at = 0;
    for word in message.split_whitespace() {
        let start = at + message[at..].find(word).unwrap_or(0);
        let end = start + word.len();
        at = end;
        let keep = constant_prefix(word);
        if keep > 0 {
            let r = current
                .take()
                .map_or(start..start + keep, |r| r.start..start + keep);
            current = Some(r);
        }
        if keep < word.len() {
            runs.extend(current.take());
        }
    }
    runs.extend(current);
    let useful = |s: &str| s.len() >= 8 && s.chars().filter(|c| c.is_alphabetic()).count() >= 4;
    let mut texts: Vec<String> = Vec::new();
    for r in runs {
        let t = message[r].trim().to_owned();
        if useful(&t) && !texts.contains(&t) {
            texts.push(t);
        }
    }
    texts.sort_by_key(|t| Reverse(t.len()));
    texts.truncate(MAX_FRAGMENTS);
    let mut words: Vec<String> = Vec::new();
    for t in &texts {
        if let Some(w) = t
            .split_whitespace()
            .filter(|w| w.len() >= 6 && w.chars().all(|c| c.is_alphanumeric() || c == '_'))
            .max_by_key(|w| w.len())
            && !texts.contains(&w.to_owned())
            && !words.iter().any(|x| x == w)
        {
            words.push(w.to_owned());
        }
    }
    let heads: Vec<String> = texts
        .iter()
        .filter_map(|t| {
            let n = t
                .split_whitespace()
                .position(|w| w.find('=').is_some_and(|p| p > 0 && p + 1 < w.len()))?;
            Some(t.split_whitespace().take(n).collect::<Vec<_>>().join(" "))
        })
        .collect();
    for head in heads {
        if useful(&head) && !texts.contains(&head) {
            texts.push(head);
        }
    }
    (texts, words)
}

fn variable(w: &str) -> bool {
    w.bytes().any(|b| b.is_ascii_digit())
        || w.contains("://")
        || w.contains('/')
        || w.contains('\\')
        || w.starts_with(['"', '\'', '[', '{', '<'])
        || w.len() > 40
}

/// Bytes of a word that are constant text: all of it, none of it, or a `key=` / `key:` before
/// a variable value.
fn constant_prefix(w: &str) -> usize {
    if !variable(w) {
        return w.len();
    }
    match w.find(['=', ':']) {
        Some(p) if p > 0 && p + 1 < w.len() && !variable(&w[..=p]) => p + 1,
        _ => 0,
    }
}

fn read_text(path: &Path, max: u64) -> Option<String> {
    if std::fs::metadata(path).ok()?.len() > max {
        return None;
    }
    std::fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Byte offset of a 1-based line.
fn line_offset(content: &str, line: u64) -> usize {
    if line <= 1 {
        return 0;
    }
    memchr::memchr_iter(b'\n', content.as_bytes())
        .nth(line as usize - 2)
        .map_or(content.len(), |p| p + 1)
}

/// Tokens of a window around a match, the index of the string token holding the match, and
/// the calls enclosing it.
struct Statement {
    toks: Vec<Token>,
    window_start: usize,
    hit: usize,
    calls: Vec<Call>,
}

fn statement_at(content: &str, line: u64, column: u64, lang: Language) -> Option<Statement> {
    let at = line_offset(content, line) + column as usize - 1;
    let mut start = line_offset(content, line.saturating_sub(LINES_BEFORE as u64).max(1));
    let mut end = line_offset(content, line + LINES_AFTER as u64 + 1);
    while !content.is_char_boundary(start) {
        start -= 1;
    }
    while !content.is_char_boundary(end) {
        end += 1;
    }
    let toks = tokenize(&content[start..end], lang);
    let rel = at.checked_sub(start)?;
    let hit = toks
        .iter()
        .position(|t| t.start <= rel && rel < t.end && matches!(t.tok, Tok::Str(_)))?;
    let calls = enclosing_calls(&toks, hit);
    Some(Statement {
        toks,
        window_start: start,
        hit,
        calls,
    })
}

fn str_of(t: &Token) -> &str {
    match &t.tok {
        Tok::Str(s) => s,
        _ => "",
    }
}

/// The text of an argument made of string literals only.
fn literal_arg(toks: &[Token], range: &Range<usize>) -> Option<String> {
    let parts = &toks[range.clone()];
    if parts.is_empty() || !parts.iter().all(|t| matches!(t.tok, Tok::Str(_))) {
        return None;
    }
    Some(
        parts
            .iter()
            .flat_map(|t| statement::literal(str_of(t), Language::Java))
            .filter_map(|p| match p {
                Piece::Text(t) => Some(t),
                Piece::Hole => None,
            })
            .collect(),
    )
}

fn file_stem(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.split('.').next().unwrap_or(name).to_owned()
}

/// `#define NAME "value"`.
fn define(content: &str, name: &str) -> Option<String> {
    let re = regex::Regex::new(&format!(
        r#"(?m)^\s*#\s*define\s+{}\s+"([^"\\]*)""#,
        regex::escape(name)
    ))
    .ok()?;
    re.captures(content).map(|c| c[1].to_owned())
}

/// The value of a tag constant of the file.
fn constant(content: &str, name: &str, path: &str) -> Option<String> {
    let n = regex::escape(name);
    if let Some(v) = define(content, name) {
        return Some(v);
    }
    let literal = regex::Regex::new(&format!(
        r#"\b{n}\s*(?:\[\s*\])?\s*(?::\s*String\??\s*)?=\s*"([^"\\]*)""#
    ))
    .ok()?;
    if let Some(c) = literal.captures(content) {
        return Some(c[1].to_owned());
    }
    let class = regex::Regex::new(&format!(
        r"\b{n}\s*(?::\s*String\??\s*)?=\s*(?:([A-Z]\w*)(?:::class\.java\.simpleName|::class\.simpleName|\.class\.getSimpleName\(\))|(javaClass\.simpleName|getClass\(\)\.getSimpleName\(\)))"
    ))
    .ok()?;
    let c = class.captures(content)?;
    Some(
        c.get(1)
            .map_or_else(|| file_stem(path), |m| m.as_str().to_owned()),
    )
}

/// The tag an argument names: a literal, a constant of the file, or a class name.
fn arg_tag(content: &str, toks: &[Token], range: &Range<usize>, path: &str) -> Option<String> {
    if let Some(text) = literal_arg(toks, range) {
        return Some(text);
    }
    let ids: Vec<&str> = toks[range.clone()]
        .iter()
        .filter_map(|t| match &t.tok {
            Tok::Ident(s) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    match ids.as_slice() {
        [.., class, "class", "getSimpleName" | "simpleName"]
        | [.., class, "class", "java", "simpleName"] => Some((*class).to_owned()),
        ["javaClass", "simpleName"] => Some(file_stem(path)),
        [.., last] => constant(content, last, path),
        [] => None,
    }
}

/// The name of the logger a receiver variable holds: `getLogger("name")`,
/// `getLogger(Foo.class)`, `getLogger(javaClass)`.
fn logger_name(content: &str, receiver: &str, path: &str) -> Option<String> {
    let re = regex::Regex::new(&format!(
        r#"\b{}\b[^=\n]*=\s*[\w.]*(?:getLogger|logger)\s*\(\s*(?:"([^"\\]*)"|([A-Z]\w*)(?:\.class|::class)|(javaClass|this::class|getClass\(\)))"#,
        regex::escape(receiver)
    ))
    .ok()?;
    let c = re.captures(content)?;
    c.get(1)
        .or(c.get(2))
        .map(|m| m.as_str().to_owned())
        .or_else(|| c.get(3).map(|_| file_stem(path)))
}

/// Maps a wrapper's parameter name to the tag the call site passes for it.
type Forward<'a> = dyn Fn(&str) -> Option<String> + 'a;

/// The tag of a logging call written in `content`. `forward` maps a wrapper's parameters to
/// the call site's tags (see [`wrapper_tag`]).
fn call_tag(
    content: &str,
    toks: &[Token],
    call: &Call,
    api: &Api,
    path: &str,
    forward: Option<&Forward<'_>>,
) -> Option<String> {
    if let Some(i) = api.tag_arg {
        let range = call.args.get(i)?;
        if let (Some(forward), [t]) = (forward, &toks[range.clone()])
            && let Tok::Ident(param) = &t.tok
            && let Some(tag) = forward(param)
        {
            return Some(tag);
        }
        return arg_tag(content, toks, range, path);
    }
    match api.name {
        "ALOG" => define(content, "LOG_TAG"),
        "Timber" => call.chained_tag.clone().or_else(|| Some(file_stem(path))),
        "logger" => logger_name(content, call.receiver(), path),
        "log" | "tracing" => call.args.iter().find_map(|a| match &toks[a.clone()] {
            [name, colon, rest @ ..]
                if matches!(&name.tok, Tok::Ident(n) if n == "target")
                    && matches!(colon.tok, Tok::Punct(":")) =>
            {
                literal_arg(toks, &(a.start + 2..a.start + 2 + rest.len()))
            }
            _ => None,
        }),
        _ => None,
    }
}

/// The module path of a Rust file, the default target of `log` and `tracing`:
/// `crate::module`, the crate named by the `[package]` of the `Cargo.toml` above `src/` (its
/// directory's name otherwise, `-` as `_`). `None` outside a `src/` directory under the root.
fn rust_module(root: &Path, path: &str, max: u64) -> Option<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let src = parts.iter().rposition(|p| *p == "src")?;
    let crate_dir = root.join(parts[..src].join("/"));
    let mut modules: Vec<&str> = parts[src + 1..].to_vec();
    let file = modules.pop()?.strip_suffix(".rs")?;
    let name = if modules.first() == Some(&"bin") {
        // `src/bin/tool.rs` and `src/bin/tool/main.rs` are crates of their own.
        let bin = modules.get(1).copied().unwrap_or(file).to_owned();
        modules.clear();
        bin
    } else {
        if !matches!(file, "lib" | "main" | "mod") {
            modules.push(file);
        }
        package_name(&crate_dir.join("Cargo.toml"), max).or_else(|| {
            crate_dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })?
    };
    let mut out = name.replace('-', "_");
    for m in modules {
        out.push_str("::");
        out.push_str(m);
    }
    Some(out)
}

/// `name` of the `[package]` table of a `Cargo.toml`.
fn package_name(manifest: &Path, max: u64) -> Option<String> {
    let text = read_text(manifest, max)?;
    let mut in_package = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package
            && let Some(value) = line.strip_prefix("name")
            && let Some(value) = value.trim_start().strip_prefix('=')
        {
            return Some(value.trim().trim_matches('"').to_owned());
        }
    }
    None
}

fn same_tag(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
    a == b
        || a.ends_with(&format!(".{b}"))
        || b.ends_with(&format!(".{a}"))
        || a.ends_with(&format!("::{b}"))
        || b.ends_with(&format!("::{a}"))
}

/// `LOGV` to `LOGE`, the usual names of native logging macros.
fn native_logx(name: &str) -> Option<Severity> {
    Some(match name.strip_prefix("LOG")? {
        "V" => Severity::Trace,
        "D" => Severity::Debug,
        "I" => Severity::Info,
        "W" => Severity::Warn,
        "E" => Severity::Error,
        "F" => Severity::Fatal,
        _ => return None,
    })
}

/// A project logging wrapper.
#[derive(Debug, Clone)]
struct Wrapper {
    path: String,
    line: u64,
    macro_def: bool,
    params: Vec<String>,
    inner: Call,
    api: Api,
    toks: Vec<Token>,
    content: String,
}

/// The definition of `name` (a function or macro) whose body calls a logging API: in the
/// file first, then in the roots.
#[allow(clippy::too_many_arguments)]
fn find_wrapper(
    roots: &[PathBuf],
    searched: &[CodeRoot],
    path: &str,
    content: &str,
    name: &str,
    bounds: &CodeQuery,
    deadline: Instant,
    cancel: &CancelToken,
) -> Result<Option<Wrapper>> {
    if let Some(w) = wrapper_in(content, path, name) {
        return Ok(Some(w));
    }
    for literal in [
        format!("fun {name}("),
        format!("#define {name}("),
        format!("void {name}("),
    ] {
        let mut query = bounds.clone();
        query.literal = literal;
        query.max_matches = 3;
        query.timeout = deadline.saturating_duration_since(Instant::now());
        if query.timeout.is_zero() {
            break;
        }
        let found = search(roots, &query, cancel)?;
        for f in found.files {
            let Some(root_path) = searched.get(f.root).map(|r| &r.path) else {
                continue;
            };
            let Some(text) = read_text(&root_path.join(&f.path), bounds.max_file_bytes) else {
                continue;
            };
            if let Some(w) = wrapper_in(&text, &f.path, name) {
                return Ok(Some(w));
            }
        }
    }
    Ok(None)
}

fn wrapper_in(content: &str, path: &str, name: &str) -> Option<Wrapper> {
    let n = regex::escape(name);
    let def = regex::Regex::new(&format!(
        r"(?m)^\s*#\s*define\s+{n}\s*\(|\bfun\s+(?:[\w.<>]+\.)?{n}\s*\(|^[^;=\n]*\b(?:void|int|bool|static|inline|public|private|protected|internal|final|override)\b[^;=\n]*\b{n}\s*\([^;\n]*$"
    ))
    .ok()?;
    let m = def.find(content)?;
    let line = memchr::memchr_iter(b'\n', &content.as_bytes()[..m.start()]).count() as u64 + 1;
    let macro_def = content[m.start()..m.end()].trim_start().starts_with('#');
    let start = line_offset(content, line);
    let end = if macro_def {
        // The definition and its `\` continuation lines.
        let mut end = start;
        loop {
            let next = memchr::memchr(b'\n', &content.as_bytes()[end..])
                .map_or(content.len(), |p| end + p);
            let continued = content[end..next].trim_end().ends_with('\\');
            end = (next + 1).min(content.len());
            if !continued || end >= content.len() {
                break end;
            }
        }
    } else {
        line_offset(content, line + WRAPPER_LINES as u64)
    };
    let lang = if macro_def {
        Language::C
    } else {
        Language::of(path)
    };
    let toks = tokenize(&content[start..end], lang);
    let calls = statement::calls_in(&toks);
    let def_call = calls.iter().find(|c| c.method() == name)?;
    let params = def_call
        .args
        .iter()
        .filter_map(|a| {
            let mut ids = toks[a.clone()].iter().filter_map(|t| match &t.tok {
                Tok::Ident(s) => Some(s.clone()),
                _ => None,
            });
            if lang == Language::Kotlin {
                ids.next()
            } else {
                ids.next_back()
            }
        })
        .collect();
    let (inner, api) = calls
        .iter()
        .filter(|c| c.start > def_call.start)
        .find_map(|c| classify(&toks, c).map(|api| (c.clone(), api)))?;
    Some(Wrapper {
        path: path.to_owned(),
        line,
        macro_def,
        params,
        inner,
        api,
        toks,
        content: content.to_owned(),
    })
}

/// The tag of a wrapper call: a tag parameter forwarded to the inner call takes the call
/// site's argument; otherwise the inner call's tag, resolved in the wrapper's file (or at the
/// call site for a macro, which expands there).
fn wrapper_tag(
    w: &Wrapper,
    content: &str,
    toks: &[Token],
    call: &Call,
    path: &str,
) -> Option<String> {
    let forward = |param: &str| {
        let i = w.params.iter().position(|p| p == param)?;
        arg_tag(content, toks, call.args.get(i)?, path)
    };
    let (file, file_path) = if w.macro_def {
        (content, path)
    } else {
        (w.content.as_str(), w.path.as_str())
    };
    call_tag(file, &w.toks, &w.inner, &w.api, file_path, Some(&forward))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragments_keep_constant_runs() {
        let (runs, words) = fragments(
            "Request failed url=https://cdn.example.net/live/seg_00015.m4s net::ERR_TIMED_OUT after 8000ms retry=1/3",
        );
        assert_eq!(runs, ["net::ERR_TIMED_OUT after", "Request failed url="]);
        assert_eq!(words, ["Request"]);
        let (runs, _) = fragments("pool orders exhausted (20/20 in use)");
        assert_eq!(runs, ["pool orders exhausted"]);
        assert!(fragments("12 34 0x7f").0.is_empty());
    }

    #[test]
    fn tags_from_constants() {
        let java = "class P { private static final String TAG = \"Cronet\"; }";
        assert_eq!(constant(java, "TAG", "P.java").as_deref(), Some("Cronet"));
        let kt = "companion object { private val TAG = PlayerService::class.java.simpleName }";
        assert_eq!(
            constant(kt, "TAG", "x.kt").as_deref(),
            Some("PlayerService")
        );
        let c = "#define LOG_TAG \"MediaCodec\"\n#include <log/log.h>\n";
        assert_eq!(define(c, "LOG_TAG").as_deref(), Some("MediaCodec"));
        let slf = "private static final Logger log = LoggerFactory.getLogger(PoolManager.class);";
        assert_eq!(logger_name(slf, "log", "x").as_deref(), Some("PoolManager"));
        assert!(same_tag("db.pool", "POOL"));
        assert!(!same_tag("db.pool", "cache"));
        assert!(same_tag("logscope_mcp::state", "state"));
    }

    #[test]
    fn fields_after_a_message_give_a_run_head() {
        let (runs, words) =
            fragments("logscope MCP server starting on stdio claude_project_dir_set=false roots=1");
        assert_eq!(
            runs,
            [
                "logscope MCP server starting on stdio claude_project_dir_set=false roots=",
                "logscope MCP server starting on stdio"
            ]
        );
        assert_eq!(words, ["starting"]);
    }

    #[test]
    fn rust_module_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("crates/net-core/src")).unwrap();
        std::fs::write(
            root.join("crates/net-core/Cargo.toml"),
            "[package]\nname = \"netcore\"\nversion = \"0.1.0\"\n\n[dependencies]\nname = \"x\"\n",
        )
        .unwrap();
        let module = |path: &str| rust_module(root, path, 1 << 20);
        assert_eq!(
            module("crates/net-core/src/tls/handshake.rs").as_deref(),
            Some("netcore::tls::handshake")
        );
        assert_eq!(
            module("crates/net-core/src/tls/mod.rs").as_deref(),
            Some("netcore::tls")
        );
        assert_eq!(
            module("crates/net-core/src/lib.rs").as_deref(),
            Some("netcore")
        );
        assert_eq!(
            module("crates/net-core/src/bin/probe.rs").as_deref(),
            Some("probe")
        );
        // Without a manifest: the directory's name.
        assert_eq!(
            module("tools/my-tool/src/main.rs").as_deref(),
            Some("my_tool")
        );
        assert_eq!(module("crates/net-core/tests/it.rs"), None);
    }
}
