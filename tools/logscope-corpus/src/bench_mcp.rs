//! M3.5 benchmark: scripted investigations through the MCP server (spec section 16, M3.5).
//!
//! A minimal MCP client starts `logscope mcp` on the corpus and replays fixed strategies on
//! every incident, each in a fresh investigation. For every strategy it records the calls,
//! the bytes and estimated tokens actually returned, and which essential evidence lines
//! appeared in a response (search items, evidence excerpts or context lines).
//!
//! The strategies are mechanical stand-ins for an assistant: they measure what bounded,
//! file-ordered search gives without ranking (M4) or compression (M5). The same naive queries
//! as the M0 grep baseline are used, so both can be compared. Live Claude Code runs are
//! measured separately from their transcripts (`agentic-report`).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::baseline::{Environment, environment, tool_version};

const TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Deserialize)]
pub struct EvidenceAnn {
    pub line: u64,
    #[serde(default)]
    pub byte_offset: Option<u64>,
    #[serde(default)]
    pub byte_len: Option<u64>,
    pub role: String,
    pub summary: String,
    #[serde(default)]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Annotation {
    pub id: String,
    #[serde(default = "development")]
    pub split: String,
    pub log_file: String,
    #[serde(default)]
    pub baseline_file: Option<String>,
    #[serde(default)]
    pub companion_file: Option<String>,
    #[serde(default)]
    pub companion_note: Option<String>,
    pub question: String,
    #[serde(default)]
    pub status: String,
    pub naive_queries: Vec<String>,
    #[serde(default)]
    pub relevant_components: Vec<String>,
    pub evidence: Vec<EvidenceAnn>,
}

fn development() -> String {
    "development".to_owned()
}

impl Annotation {
    pub fn essential(&self) -> BTreeSet<u64> {
        self.evidence
            .iter()
            .filter(|e| e.role == "essential")
            .map(|e| e.line)
            .collect()
    }

    /// Line → text of the essential evidence, read from the incident's log.
    pub fn essential_texts(&self, corpus: &Path) -> Result<BTreeMap<u64, String>> {
        let log = std::fs::read(corpus.join(&self.log_file))
            .with_context(|| format!("read {}", self.log_file))?;
        Ok(self
            .evidence
            .iter()
            .filter(|e| e.role == "essential")
            .filter_map(|e| {
                let start = usize::try_from(e.byte_offset?).ok()?;
                let bytes = log.get(start..start + usize::try_from(e.byte_len?).ok()?)?;
                Some((e.line, String::from_utf8_lossy(bytes).into_owned()))
            })
            .collect())
    }

    /// Byte offset → line of the essential evidence, to score event ids.
    pub fn essential_offsets(&self) -> BTreeMap<u64, u64> {
        self.evidence
            .iter()
            .filter(|e| e.role == "essential")
            .filter_map(|e| e.byte_offset.map(|o| (o, e.line)))
            .collect()
    }
}

/// Mechanical keywords of a naive query: its alphanumeric words of 3 characters or more.
pub fn keywords(query: &str) -> Vec<String> {
    query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| w.chars().count() >= 3)
        .map(str::to_owned)
        .collect()
}

/// Annotations of the corpus, sorted by id.
pub fn annotations(corpus: &Path) -> Result<Vec<Annotation>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(corpus.join("annotations"))
        .context("corpus annotations missing; run `generate` first")?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| {
            toml::from_str(&std::fs::read_to_string(p)?).with_context(|| p.display().to_string())
        })
        .collect()
}

/// Event references `[offset, line, time, ...]` anywhere in a value: compact rows, group
/// ends, metric extremes, transitions, first errors, gaps. A compact row of a multi-line
/// event shows its first line; each later line of its message is credited to the following
/// line of the event when that line's text, in `texts`, contains it.
fn referenced_lines(value: &Value, texts: &BTreeMap<u64, String>, lines: &mut BTreeSet<u64>) {
    match value {
        Value::Array(a) => {
            let offset_like = a.first().is_some_and(|o| {
                o.is_u64()
                    || o.as_str()
                        .is_some_and(|s| s.split('.').all(|p| p.parse::<u64>().is_ok()))
            });
            if a.len() >= 3
                && offset_like
                && (a[2].is_string() || a[2].is_null())
                && let Some(line) = a[1].as_u64()
            {
                lines.insert(line);
                if let Some(message) = a.get(7).and_then(Value::as_str) {
                    for (k, part) in (1..).zip(message.split('\n').skip(1)) {
                        let part = part.trim();
                        if !part.is_empty()
                            && texts.get(&(line + k)).is_some_and(|t| t.contains(part))
                        {
                            lines.insert(line + k);
                        }
                    }
                }
            }
            for v in a {
                referenced_lines(v, texts, lines);
            }
        }
        Value::Object(m) => {
            for v in m.values() {
                referenced_lines(v, texts, lines);
            }
        }
        _ => {}
    }
}

/// Line numbers covered by a response: compact rows and every event reference in them, item
/// line ranges, evidence context lines and ranking references whose offset is known. `texts`
/// holds the essential lines' text, to credit the later lines of a multi-line compact row.
/// With `coverage` (an inconclusive incident, whose capture misses the incident), the first
/// and last events of a source's time coverage too: their time is the fact. Elsewhere these
/// references show no text, so they credit nothing.
pub fn covered_lines(
    envelope: &Value,
    offsets: &BTreeMap<u64, u64>,
    texts: &BTreeMap<u64, String>,
    coverage: bool,
) -> BTreeSet<u64> {
    let mut lines = BTreeSet::new();
    for item in envelope["data"].as_array().into_iter().flatten() {
        if item.is_array() || (item.get("kind").is_some() && item.get("evidence").is_none()) {
            referenced_lines(item, texts, &mut lines);
            continue;
        }
        if coverage {
            referenced_lines(&item["time"], texts, &mut lines);
        }
        if let (Some(a), Some(b)) = (item["lines"][0].as_u64(), item["lines"][1].as_u64()) {
            lines.extend(a..=b.min(a + 1_000));
        }
        for r in item["refs"].as_array().into_iter().flatten() {
            let offset = r
                .as_str()
                .and_then(|id| id.split_once(':'))
                .and_then(|(_, o)| o.parse::<u64>().ok());
            if let Some(line) = offset.and_then(|o| offsets.get(&o)) {
                lines.insert(*line);
            }
        }
        // Anomalies: evidence offsets of the response's snapshot.
        for o in item["evidence"].as_array().into_iter().flatten() {
            if let Some(line) = o.as_u64().and_then(|o| offsets.get(&o)) {
                lines.insert(*line);
            }
        }
        for side in ["before", "after"] {
            for l in item[side].as_array().into_iter().flatten() {
                if let Some(n) = l["line"].as_u64() {
                    lines.insert(n);
                }
            }
        }
    }
    lines
}

pub(crate) struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl Client {
    pub(crate) fn start(logscope: &str, project: &Path, home: &Path) -> Result<Self> {
        let mut child = Command::new(logscope)
            .arg("mcp")
            .env("CLAUDE_PROJECT_DIR", project)
            .env("LOGSCOPE_HOME", home)
            .env_remove("LOGSCOPE_ALLOWED_ROOTS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("start {logscope} mcp"))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().context("stdout")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            stdin,
            lines: rx,
            next_id: 0,
        };
        client.request(
            "initialize",
            json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "logscope-bench", "version": "0"}}),
        )?;
        client.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        Ok(client)
    }

    fn send(&mut self, message: &Value) -> Result<()> {
        let stdin = self.stdin.as_mut().context("stdin closed")?;
        let mut text = serde_json::to_string(message)?;
        text.push('\n');
        stdin.write_all(text.as_bytes())?;
        stdin.flush()?;
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        loop {
            let line = self.lines.recv_timeout(TIMEOUT).context("MCP timeout")?;
            let message: Value = serde_json::from_str(&line)
                .with_context(|| format!("non-JSON line on MCP stdout: {line:?}"))?;
            if message.get("id") == Some(&json!(id)) {
                return Ok(message);
            }
        }
    }

    fn tools_list_bytes(&mut self) -> Result<usize> {
        let list = self.request("tools/list", json!({}))?;
        Ok(serde_json::to_string(&list["result"])?.len())
    }

    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Calls a tool; returns the envelope text and whether it failed.
    pub(crate) fn call(&mut self, name: &str, arguments: Value) -> Result<(bool, String)> {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}))?;
        let result = &response["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .with_context(|| format!("no text content: {response}"))?
            .to_owned();
        Ok((result["isError"] == json!(true), text))
    }

    pub(crate) fn close(mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

#[derive(Debug, Serialize)]
pub struct CallRecord {
    pub tool: String,
    pub arguments: Value,
    pub is_error: bool,
    pub bytes: usize,
    pub estimated_tokens: u64,
    pub returned: u64,
    pub matched: Option<u64>,
    /// Compact timelines: events represented by the returned rows (sum of `n`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub represented: Option<u64>,
    pub essential_found: Vec<u64>,
}

#[derive(Debug, Serialize)]
pub struct StrategyResult {
    pub incident: String,
    pub split: String,
    pub strategy: String,
    pub calls: usize,
    pub total_bytes: usize,
    pub total_estimated_tokens: u64,
    pub essential_total: usize,
    pub essential_found: usize,
    pub essential_missed: Vec<String>,
    /// `rank-evidence` only: annotated relevant components within the top 10.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relevant_components_in_top10: Option<(usize, usize)>,
    /// `rank-evidence` only: the ranked keys, exploratory ones marked with `*`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ranked_components: Option<Vec<String>>,
    pub elapsed_ms: f64,
    pub log: Vec<CallRecord>,
}

#[derive(Debug, Serialize)]
pub struct McpReport {
    pub schema_version: u32,
    pub environment: Environment,
    pub tools_list_bytes: usize,
    pub results: Vec<StrategyResult>,
}

/// Runs one strategy's calls, scoring every response.
struct Run<'a> {
    client: &'a mut Client,
    essential: BTreeSet<u64>,
    offsets: BTreeMap<u64, u64>,
    texts: BTreeMap<u64, String>,
    coverage: bool,
    found: BTreeSet<u64>,
    log: Vec<CallRecord>,
    investigation: Option<String>,
    component_recall: Option<(usize, usize)>,
    ranked: Option<Vec<String>>,
}

impl Run<'_> {
    fn call(&mut self, tool: &str, mut arguments: Value) -> Result<Value> {
        if let Some(inv) = &self.investigation {
            arguments["investigation_id"] = json!(inv);
        }
        let (is_error, text) = self.client.call(tool, arguments.clone())?;
        let envelope: Value = serde_json::from_str(&text)?;
        let covered = covered_lines(&envelope, &self.offsets, &self.texts, self.coverage);
        let hits: Vec<u64> = self.essential.intersection(&covered).copied().collect();
        self.found.extend(&hits);
        if tool == "open_investigation" && !is_error {
            self.investigation = envelope["investigation_id"].as_str().map(str::to_owned);
        }
        self.log.push(CallRecord {
            tool: tool.to_owned(),
            arguments,
            is_error,
            bytes: text.len(),
            estimated_tokens: envelope["budget"]["estimated_tokens"].as_u64().unwrap_or(0),
            returned: envelope["returned"].as_u64().unwrap_or(0),
            matched: envelope["stats"]["matched"].as_u64(),
            represented: (tool == "timeline" && envelope["mode"] == "compact").then(|| {
                envelope["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|row| row[8]["n"].as_u64().unwrap_or(1))
                    .sum()
            }),
            essential_found: hits,
        });
        // A time window on a source without timestamps (build and test outputs) is refused:
        // the call is recorded, and `timelines` asks for a record-order window instead.
        if is_error && envelope["error"]["code"] != "CLOCK_UNALIGNED" {
            bail!("{tool} failed: {text}");
        }
        Ok(envelope)
    }
}

/// Mechanical keywords of all naive queries of an incident, deduplicated.
fn mechanical_terms(ann: &Annotation) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for q in &ann.naive_queries {
        for k in keywords(q) {
            if !terms.iter().any(|t| t.eq_ignore_ascii_case(&k)) {
                terms.push(k);
            }
        }
    }
    terms
}

/// Event id of the first row of a search page (compact rows: `[offset, ...]`).
fn first_id(envelope: &Value) -> Option<String> {
    let snapshot = envelope["snapshot"].as_str()?;
    let offset = match &envelope["data"][0][0] {
        Value::Null => return None,
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    Some(format!("{snapshot}:{offset}"))
}

/// Strategy names, in report order.
pub const STRATEGIES: &[&str] = &[
    "same-queries-file",
    "same-queries",
    "same-queries-warn",
    "same-queries-exhaustive",
    "symptom-window",
    "rank-evidence",
    "symptom-timeline",
    "rank-timeline",
    "anomalies",
    "symptom-related",
    "symptom-rank",
];

/// Compact then summary timeline around `anchor` (60 s before, 10 s after), first page.
fn timelines(run: &mut Run<'_>, anchor: &str) -> Result<()> {
    let mut window = json!({"anchors": [anchor], "before_ms": 60_000, "after_ms": 10_000});
    let page = run.call("timeline", window.clone())?;
    // An anchor without timestamp: the record-order window the error points to (the
    // defaults of the CLI help and the MCP schema).
    if page["error"]["code"] == "CLOCK_UNALIGNED" {
        window = json!({"anchors": [anchor], "before_events": 30, "after_events": 20});
        run.call("timeline", window.clone())?;
    }
    window["mode"] = json!("summary");
    run.call("timeline", window)?;
    Ok(())
}

fn run_strategy(run: &mut Run<'_>, strategy: &str, ann: &Annotation) -> Result<()> {
    let open = run.call(
        "open_investigation",
        json!({"sources": [{"path": ann.log_file}], "goal": ann.question}),
    )?;
    match strategy {
        // The M0 naive queries, first page each, in file order (the M3.5 behaviour, with
        // compact rows and component matching).
        "same-queries-file" => {
            for q in &ann.naive_queries {
                run.call(
                    "search_events",
                    json!({"terms": [q], "regex": true, "order": "file"}),
                )?;
            }
        }
        // The same, in relevance order (the server's default).
        "same-queries" => {
            for q in &ann.naive_queries {
                run.call("search_events", json!({"terms": [q], "regex": true}))?;
            }
        }
        // The most relevant match of the symptom query as anchor, then its timelines.
        "symptom-timeline" => {
            let page = run.call(
                "search_events",
                json!({"terms": [ann.naive_queries[0]], "regex": true, "limit": 5}),
            )?;
            if let Some(anchor) = first_id(&page) {
                timelines(run, &anchor)?;
            }
        }
        // The first representative event of the top-ranked component as anchor, then its
        // timelines.
        "rank-timeline" => {
            let ranking = run.call(
                "rank_components",
                json!({"terms": mechanical_terms(ann), "profiles": open["data"][0]["profiles"].clone(), "top_k": 10}),
            )?;
            if let Some(anchor) = ranking["data"][0]["refs"][0].as_str() {
                let anchor = anchor.to_owned();
                timelines(run, &anchor)?;
            }
        }
        // Components ranked from the queries' words and the profiles the server suggests,
        // then the evidence of the top 5 components' representative events.
        "rank-evidence" => {
            let terms = mechanical_terms(ann);
            let profiles = open["data"][0]["profiles"].clone();
            let ranking = run.call(
                "rank_components",
                json!({"terms": terms, "profiles": profiles, "top_k": 10}),
            )?;
            let keys: Vec<&str> = ranking["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|g| g["key"].as_str())
                .collect();
            run.ranked = Some(
                ranking["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|g| {
                        let key = g["key"].as_str().unwrap_or("?");
                        if g["exploratory"] == json!(true) {
                            format!("{key}*")
                        } else {
                            key.to_owned()
                        }
                    })
                    .collect(),
            );
            run.component_recall = Some((
                ann.relevant_components
                    .iter()
                    .filter(|c| keys.contains(&c.as_str()))
                    .count(),
                ann.relevant_components.len(),
            ));
            let refs: Vec<String> = ranking["data"]
                .as_array()
                .into_iter()
                .flatten()
                .take(5)
                .flat_map(|g| g["refs"].as_array().cloned().unwrap_or_default())
                .filter_map(|r| r.as_str().map(str::to_owned))
                .take(15)
                .collect();
            if !refs.is_empty() {
                run.call("read_evidence", json!({"events": refs, "context_lines": 2}))?;
            }
        }
        // The same queries restricted to warnings and errors.
        "same-queries-warn" => {
            for q in &ann.naive_queries {
                run.call(
                    "search_events",
                    json!({"terms": [q], "regex": true, "severity_min": "warn"}),
                )?;
            }
        }
        // The same queries, every page (at most 30 per query) at the largest call size:
        // the cost of full coverage without ranking.
        "same-queries-exhaustive" => {
            for q in &ann.naive_queries {
                let mut cursor: Option<String> = None;
                for _ in 0..30 {
                    let mut args =
                        json!({"terms": [q], "regex": true, "limit": 100, "max_tokens": 4000});
                    if let Some(c) = &cursor {
                        args["cursor"] = json!(c);
                    }
                    let page = run.call("search_events", args)?;
                    match page["next_cursor"].as_str() {
                        Some(c) => cursor = Some(c.to_owned()),
                        None => break,
                    }
                }
            }
        }
        // Symptom first, then the warnings in the 60 s before it, then its evidence.
        "symptom-window" => {
            let symptom = &ann.naive_queries[0];
            let mut page = run.call(
                "search_events",
                json!({"terms": [symptom], "regex": true, "severity_min": "warn"}),
            )?;
            if first_id(&page).is_none() {
                page = run.call("search_events", json!({"terms": [symptom], "regex": true}))?;
            }
            if let Some(anchor) = first_id(&page) {
                let mut cursor: Option<String> = None;
                for _ in 0..3 {
                    let mut args = json!({"around": anchor, "before_ms": 60_000, "after_ms": 10_000, "severity_min": "warn"});
                    if let Some(c) = &cursor {
                        args["cursor"] = json!(c);
                    }
                    let window = run.call("search_events", args)?;
                    match window["next_cursor"].as_str() {
                        Some(c) => cursor = Some(c.to_owned()),
                        None => break,
                    }
                }
                run.call(
                    "read_evidence",
                    json!({"events": [anchor], "context_lines": 5}),
                )?;
            }
        }
        // M7: the activity anomalies alone, first page (no query, no profile).
        "anomalies" => {
            run.call("inspect", json!({"view": "anomalies"}))?;
        }
        // M7: the most relevant match of the symptom query, then the events sharing its
        // identifiers (two hops).
        "symptom-related" => {
            let page = run.call(
                "search_events",
                json!({"terms": [ann.naive_queries[0]], "regex": true, "limit": 5}),
            )?;
            if let Some(anchor) = first_id(&page) {
                run.call(
                    "inspect",
                    json!({"view": "related", "anchors": [anchor], "depth": 2}),
                )?;
            }
        }
        // M7: `rank-evidence` with the symptom's best match as anchor (time proximity and
        // shared identifiers), then the evidence of the top 5 components.
        "symptom-rank" => {
            let page = run.call(
                "search_events",
                json!({"terms": [ann.naive_queries[0]], "regex": true, "limit": 5}),
            )?;
            let mut args = json!({"terms": mechanical_terms(ann), "profiles": open["data"][0]["profiles"].clone(), "top_k": 10});
            if let Some(anchor) = first_id(&page) {
                args["anchors"] = json!([anchor]);
            }
            let ranking = run.call("rank_components", args)?;
            let refs: Vec<String> = ranking["data"]
                .as_array()
                .into_iter()
                .flatten()
                .take(5)
                .flat_map(|g| g["refs"].as_array().cloned().unwrap_or_default())
                .filter_map(|r| r.as_str().map(str::to_owned))
                .take(15)
                .collect();
            if !refs.is_empty() {
                run.call("read_evidence", json!({"events": refs, "context_lines": 2}))?;
            }
        }
        other => bail!("unknown strategy {other}"),
    }
    Ok(())
}

pub fn mcp_benchmark(
    logscope: &str,
    corpus: &Path,
    machine: &str,
    home: &Path,
) -> Result<McpReport> {
    let project = std::fs::canonicalize(corpus)?;
    if home.exists() {
        std::fs::remove_dir_all(home)?;
    }
    std::fs::create_dir_all(home)?;
    let anns = annotations(&project)?;
    let mut client = Client::start(logscope, &project, home)?;
    let tools_list_bytes = client.tools_list_bytes()?;
    let mut results = Vec::new();
    for ann in &anns {
        let essential = ann.essential();
        let texts = ann.essential_texts(&project)?;
        for strategy in STRATEGIES {
            let started = Instant::now();
            let mut run = Run {
                client: &mut client,
                essential: essential.clone(),
                offsets: ann.essential_offsets(),
                texts: texts.clone(),
                coverage: ann.status == "inconclusive",
                found: BTreeSet::new(),
                log: Vec::new(),
                investigation: None,
                component_recall: None,
                ranked: None,
            };
            run_strategy(&mut run, strategy, ann)
                .with_context(|| format!("{} / {strategy}", ann.id))?;
            let missed = ann
                .evidence
                .iter()
                .filter(|e| e.role == "essential" && !run.found.contains(&e.line))
                .map(|e| format!("{}: {}", e.line, e.summary))
                .collect();
            results.push(StrategyResult {
                incident: ann.id.clone(),
                split: ann.split.clone(),
                strategy: (*strategy).to_owned(),
                calls: run.log.len(),
                total_bytes: run.log.iter().map(|c| c.bytes).sum(),
                total_estimated_tokens: run.log.iter().map(|c| c.estimated_tokens).sum(),
                essential_total: essential.len(),
                essential_found: run.found.len(),
                essential_missed: missed,
                relevant_components_in_top10: run.component_recall,
                ranked_components: run.ranked,
                elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                log: run.log,
            });
        }
    }
    client.close();
    Ok(McpReport {
        schema_version: 2,
        environment: environment(machine, vec![tool_version("logscope", logscope)]),
        tools_list_bytes,
        results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covered_lines_include_ranges_and_context() {
        let envelope = json!({"data": [
            {"id": "a:1", "lines": [10, 12]},
            [7, "=q1"],
            [900, 77, "t", "W", "C", 1, 2, "m", {"n": 5, "last": [950, 88, "t2"], "values": [{"min": [0.0, 940]}]}],
            {"id": "a:3", "lines": [40, 40], "before": [{"line": 38}, {"line": 39}], "after": [{"line": 41}]},
            {"key": "C", "refs": ["abc:5000", "abc:6000"]},
            {"kind": "metric", "first_zero": [1000, 99, "t"], "min": [0.0, [1000, 99, "t"]]},
            {"kind": "transition", "changes": [[["1200.1", 120, null], "READY"]]}
        ]});
        let offsets: BTreeMap<u64, u64> = [(5000, 500)].into_iter().collect();
        let lines: Vec<u64> = covered_lines(&envelope, &offsets, &BTreeMap::new(), false)
            .into_iter()
            .collect();
        assert_eq!(lines, [10, 11, 12, 38, 39, 40, 41, 77, 88, 99, 120, 500]);
    }

    #[test]
    fn multi_line_rows_and_time_coverage_are_credited() {
        let message = "Process: app, PID: 1\njava.lang.UnsatisfiedLinkError: dlopen failed\n\tat a.b(C.java:1)";
        let envelope = json!({"data": [
            [700, 70, "t", "E", "AndroidRuntime", 1, 1, message],
            {"source": "s", "time": [{"kind": "absolute", "first": "10:16:30", "first_event": [58, 3, "10:16:30"], "last_event": [900, 90, "10:20:00"]}]}
        ]});
        let texts: BTreeMap<u64, String> = [
            (71, "11-20 08:07:00.380  1  1 E AndroidRuntime: java.lang.UnsatisfiedLinkError: dlopen failed".to_owned()),
            (72, "11-20 08:07:00.380  1  1 E AndroidRuntime: \tat a.b(D.java:1)".to_owned()),
        ]
        .into_iter()
        .collect();
        let lines: Vec<u64> = covered_lines(&envelope, &BTreeMap::new(), &texts, true)
            .into_iter()
            .collect();
        // Line 72's text differs from the row's third line: not credited.
        assert_eq!(lines, [3, 70, 71, 90]);
        let lines: Vec<u64> = covered_lines(&envelope, &BTreeMap::new(), &texts, false)
            .into_iter()
            .collect();
        assert_eq!(lines, [70, 71]);
    }

    #[test]
    fn keywords_are_words_of_three_characters() {
        assert_eq!(
            keywords(r"freeze|stall|29240|29\.24|ccid:12"),
            ["freeze", "stall", "29240", "ccid"]
        );
    }
}
