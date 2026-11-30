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

use std::collections::BTreeSet;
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
    pub role: String,
    pub summary: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Annotation {
    pub id: String,
    pub log_file: String,
    pub question: String,
    pub naive_queries: Vec<String>,
    pub evidence: Vec<EvidenceAnn>,
}

impl Annotation {
    pub fn essential(&self) -> BTreeSet<u64> {
        self.evidence
            .iter()
            .filter(|e| e.role == "essential")
            .map(|e| e.line)
            .collect()
    }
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

/// Line numbers covered by a response: item line ranges and evidence context lines.
pub fn covered_lines(envelope: &Value) -> BTreeSet<u64> {
    let mut lines = BTreeSet::new();
    for item in envelope["data"].as_array().into_iter().flatten() {
        if let (Some(a), Some(b)) = (item["lines"][0].as_u64(), item["lines"][1].as_u64()) {
            lines.extend(a..=b.min(a + 1_000));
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

struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl Client {
    fn start(logscope: &str, project: &Path, home: &Path) -> Result<Self> {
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

    /// Calls a tool; returns the envelope text and whether it failed.
    fn call(&mut self, name: &str, arguments: Value) -> Result<(bool, String)> {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}))?;
        let result = &response["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .with_context(|| format!("no text content: {response}"))?
            .to_owned();
        Ok((result["isError"] == json!(true), text))
    }

    fn close(mut self) {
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
    pub essential_found: Vec<u64>,
}

#[derive(Debug, Serialize)]
pub struct StrategyResult {
    pub incident: String,
    pub strategy: String,
    pub calls: usize,
    pub total_bytes: usize,
    pub total_estimated_tokens: u64,
    pub essential_total: usize,
    pub essential_found: usize,
    pub essential_missed: Vec<String>,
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
    found: BTreeSet<u64>,
    log: Vec<CallRecord>,
    investigation: Option<String>,
}

impl Run<'_> {
    fn call(&mut self, tool: &str, mut arguments: Value) -> Result<Value> {
        if let Some(inv) = &self.investigation {
            arguments["investigation_id"] = json!(inv);
        }
        let (is_error, text) = self.client.call(tool, arguments.clone())?;
        let envelope: Value = serde_json::from_str(&text)?;
        let covered = covered_lines(&envelope);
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
            essential_found: hits,
        });
        if is_error {
            bail!("{tool} failed: {text}");
        }
        Ok(envelope)
    }
}

fn first_id(envelope: &Value) -> Option<String> {
    envelope["data"][0]["id"].as_str().map(str::to_owned)
}

/// Strategy names, in report order.
pub const STRATEGIES: &[&str] = &[
    "same-queries",
    "same-queries-warn",
    "same-queries-exhaustive",
    "symptom-window",
];

fn run_strategy(run: &mut Run<'_>, strategy: &str, ann: &Annotation) -> Result<()> {
    run.call(
        "open_investigation",
        json!({"sources": [{"path": ann.log_file}], "goal": ann.question}),
    )?;
    match strategy {
        // The M0 naive queries, first page each, no other filter.
        "same-queries" => {
            for q in &ann.naive_queries {
                run.call("search_events", json!({"terms": [q], "regex": true}))?;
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
        for strategy in STRATEGIES {
            let started = Instant::now();
            let mut run = Run {
                client: &mut client,
                essential: essential.clone(),
                found: BTreeSet::new(),
                log: Vec::new(),
                investigation: None,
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
                strategy: (*strategy).to_owned(),
                calls: run.log.len(),
                total_bytes: run.log.iter().map(|c| c.bytes).sum(),
                total_estimated_tokens: run.log.iter().map(|c| c.estimated_tokens).sum(),
                essential_total: essential.len(),
                essential_found: run.found.len(),
                essential_missed: missed,
                elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                log: run.log,
            });
        }
    }
    client.close();
    Ok(McpReport {
        schema_version: 1,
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
            {"id": "a:2", "seen_in": "q1"},
            {"id": "a:3", "lines": [40, 40], "before": [{"line": 38}, {"line": 39}], "after": [{"line": 41}]}
        ]});
        let lines: Vec<u64> = covered_lines(&envelope).into_iter().collect();
        assert_eq!(lines, [10, 11, 12, 38, 39, 40, 41]);
    }
}
