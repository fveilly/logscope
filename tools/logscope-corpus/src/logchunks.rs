//! Real failing build logs: the LogChunks data set (Brandt, Panichella and Beller, "LogChunks:
//! A Data Set for Build Log Analysis", MSR 2020; Zenodo record 3632351, CC BY 4.0).
//!
//! 797 Travis CI logs of failed builds from 80 repositories, each with the chunk a person
//! labelled as the reason of the failure, and the keywords they would search it with. This
//! module turns the labels into `bench-mcp` annotations next to the data, so the scripted
//! strategies run on real logs unchanged:
//!
//! - the chunk is located in its log: its first non-empty line in one line, then each next
//!   line within 50 lines, after removing colour codes (the labels lost their escape byte)
//!   and carriage returns. Only chunks found whole are kept; every chunk line is essential;
//! - the naive queries are the labeller's keywords (one alternation), then `error|fail`;
//! - the split is drawn from the repository (SHA-256 of `owner@name`, about 30 % holdout),
//!   so that no repository is in both sets, before any result is looked at.
//!
//! The data is fetched by `corpus/fetch-logchunks.{sh,ps1}` and never committed.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const QUESTION: &str = "This Travis CI build failed. Why?";
/// Lines searched after a matched chunk line for the next one.
const MAX_STEP: usize = 50;
/// First byte of SHA-256(repository) below which the repository is in the holdout (77/256).
const HOLDOUT_BELOW: u8 = 77;

#[derive(Debug, Clone, PartialEq)]
pub struct Example {
    pub log: String,
    pub keywords: Vec<String>,
    pub category: String,
    pub chunk: String,
}

#[derive(Debug, Serialize)]
struct EvidenceOut {
    line: u64,
    byte_offset: u64,
    role: &'static str,
    summary: String,
}

#[derive(Debug, Serialize)]
struct AnnotationOut {
    id: String,
    split: String,
    log_file: String,
    question: &'static str,
    naive_queries: Vec<String>,
    category: String,
    evidence: Vec<EvidenceOut>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub labelled: usize,
    pub found: usize,
    pub not_found: usize,
    pub development: usize,
    pub holdout: usize,
    pub essential_lines: usize,
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|&e| e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let decoded = match entity {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .map(|h| u32::from_str_radix(h, 16))
                .or_else(|| entity.strip_prefix('#').map(str::parse::<u32>))
                .and_then(|n| n.ok())
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Text of the first `<tag>...</tag>` of `block`, unescaped (empty for `<tag/>`).
fn element(block: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    match (block.find(&open), block.find(&close)) {
        (Some(a), Some(b)) if a + open.len() <= b => unescape(&block[a + open.len()..b]),
        _ => String::new(),
    }
}

/// The `<Example>` elements of one label file.
pub fn parse_examples(xml: &str) -> Vec<Example> {
    xml.split("<Example>")
        .skip(1)
        .map(|block| {
            let block = block.split("</Example>").next().unwrap_or(block);
            Example {
                log: element(block, "Log").trim().to_owned(),
                keywords: element(block, "Keywords")
                    .split(',')
                    .map(str::trim)
                    .filter(|k| !k.is_empty())
                    .map(str::to_owned)
                    .collect(),
                category: element(block, "Category").trim().to_owned(),
                chunk: element(block, "Chunk"),
            }
        })
        .collect()
}

/// A line without colour codes (with or without their escape byte), carriage returns and
/// surrounding blanks.
fn normalise(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let start = if b[i] == 0x1b { i + 1 } else { i };
        if b.get(start) == Some(&b'[') {
            let mut j = start + 1;
            while j < b.len() && (b[j].is_ascii_digit() || b[j] == b';') {
                j += 1;
            }
            if j < b.len() && matches!(b[j], b'm' | b'K') && (j > start + 1 || b[i] == 0x1b) {
                i = j + 1;
                continue;
            }
        }
        if b[i] != b'\r' {
            out.push(b[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).trim().to_owned()
}

/// 0-based line indexes of the chunk in the log, when every non-empty chunk line is found.
pub fn locate(log_lines: &[String], chunk: &str) -> Option<Vec<usize>> {
    let wanted: Vec<String> = chunk
        .lines()
        .map(normalise)
        .filter(|l| !l.is_empty())
        .collect();
    let first = wanted.first()?;
    for (i, line) in log_lines.iter().enumerate() {
        if !line.contains(first.as_str()) {
            continue;
        }
        let mut hits = vec![i];
        for w in &wanted[1..] {
            let last = hits[hits.len() - 1];
            let next = (last + 1..log_lines.len().min(last + 1 + MAX_STEP))
                .find(|&k| log_lines[k].contains(w.as_str()));
            match next {
                Some(k) => hits.push(k),
                None => break,
            }
        }
        if hits.len() == wanted.len() {
            return Some(hits);
        }
    }
    None
}

fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn split_of(repository: &str) -> &'static str {
    if Sha256::digest(repository.as_bytes())[0] < HOLDOUT_BELOW {
        "holdout"
    } else {
        "development"
    }
}

fn label_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for lang in std::fs::read_dir(dir.join("build-failure-reason"))
        .context("LogChunks labels missing; run corpus/fetch-logchunks first")?
    {
        let lang = lang?.path();
        if !lang.is_dir() {
            continue;
        }
        for f in std::fs::read_dir(&lang)? {
            let f = f?.path();
            if f.extension().is_some_and(|x| x == "xml") {
                files.push(f);
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Writes `<dir>/annotations/<id>.toml` for every chunk found whole in its log.
pub fn prepare(dir: &Path) -> Result<Summary> {
    let out = dir.join("annotations");
    if out.exists() {
        std::fs::remove_dir_all(&out)?;
    }
    std::fs::create_dir_all(&out)?;
    let mut summary = Summary::default();
    for file in label_files(dir)? {
        let xml = std::fs::read_to_string(&file).with_context(|| file.display().to_string())?;
        for ex in parse_examples(&xml) {
            summary.labelled += 1;
            let parts: Vec<&str> = ex.log.split('/').collect();
            let [lang, repository, _, name] = parts.as_slice() else {
                bail!("{}: unexpected log path {}", file.display(), ex.log);
            };
            let log_file = format!("logs/{}", ex.log);
            let bytes = std::fs::read(dir.join(&log_file)).with_context(|| log_file.clone())?;
            let text = String::from_utf8_lossy(&bytes);
            let raw_lines: Vec<&str> = text.split('\n').collect();
            let lines: Vec<String> = raw_lines.iter().map(|l| normalise(l)).collect();
            let Some(hits) = locate(&lines, &ex.chunk) else {
                summary.not_found += 1;
                continue;
            };
            summary.found += 1;
            let mut offsets = Vec::with_capacity(raw_lines.len());
            let mut offset = 0u64;
            for l in &raw_lines {
                offsets.push(offset);
                offset += l.len() as u64 + 1;
            }
            let split = split_of(repository);
            match split {
                "holdout" => summary.holdout += 1,
                _ => summary.development += 1,
            }
            let mut naive_queries = Vec::new();
            if !ex.keywords.is_empty() {
                let q: Vec<String> = ex.keywords.iter().map(|k| regex_escape(k)).collect();
                naive_queries.push(q.join("|"));
            }
            if naive_queries.first().map(String::as_str) != Some("error|fail") {
                naive_queries.push("error|fail".to_owned());
            }
            let n = hits.len();
            summary.essential_lines += n;
            let id = format!(
                "lc-{}-{}-{}",
                lang.to_ascii_lowercase().replace(['+', '#'], "x"),
                repository.replace('@', "-"),
                name.trim_end_matches(".log")
            );
            let annotation = AnnotationOut {
                id: id.clone(),
                split: split.to_owned(),
                log_file,
                question: QUESTION,
                naive_queries,
                category: ex.category.clone(),
                evidence: hits
                    .iter()
                    .enumerate()
                    .map(|(k, &i)| EvidenceOut {
                        line: i as u64 + 1,
                        byte_offset: offsets[i],
                        role: "essential",
                        summary: format!("labelled failure chunk, line {} of {n}", k + 1),
                    })
                    .collect(),
            };
            std::fs::write(
                out.join(format!("{id}.toml")),
                toml::to_string(&annotation)?,
            )?;
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn examples_are_read_with_their_entities() {
        let xml = "<Examples><Example><Log>Go/a@b/failed/1.log</Log><Keywords>FAIL, error, </Keywords>\
                   <Category>0</Category><Chunk>#include &lt;x.h&gt; &amp; &#65;</Chunk></Example>\
                   <Example><Log>C/c@d/failed/2.log</Log><Keywords/><Category/><Chunk>x</Chunk></Example></Examples>";
        let ex = parse_examples(xml);
        assert_eq!(ex.len(), 2);
        assert_eq!(ex[0].keywords, ["FAIL", "error"]);
        assert_eq!(ex[0].chunk, "#include <x.h> & A");
        assert!(ex[1].keywords.is_empty());
        assert_eq!(ex[1].category, "");
    }

    #[test]
    fn colour_codes_are_removed_with_or_without_their_escape_byte() {
        assert_eq!(normalise("\r\x1b[31mDubious\x1b[0m\r"), "Dubious");
        assert_eq!(normalise("x [31mDubious[0m"), "x Dubious");
        assert_eq!(normalise("a[2K b"), "a b");
        // Brackets that are not colour codes stay.
        assert_eq!(
            normalise("[ERROR] [12:45:05] [m]"),
            "[ERROR] [12:45:05] [m]"
        );
    }

    #[test]
    fn a_chunk_is_found_whole_or_not_at_all() {
        let log: Vec<String> = [
            "start",
            "FAIL: TestA (0.1s)",
            "noise",
            "  a_test.go:3: boom",
            "end",
        ]
        .iter()
        .map(|l| normalise(l))
        .collect();
        assert_eq!(
            locate(&log, "FAIL: TestA (0.1s)\n\n    a_test.go:3: boom"),
            Some(vec![1, 3])
        );
        assert_eq!(locate(&log, "FAIL: TestA (0.1s)\nmissing line"), None);
        assert_eq!(locate(&log, "\n  \n"), None);
    }

    #[test]
    fn keywords_become_one_escaped_alternation() {
        assert_eq!(regex_escape("[ERROR] a.b"), "\\[ERROR\\] a\\.b");
        assert_eq!(split_of("x"), split_of("x"));
    }
}
