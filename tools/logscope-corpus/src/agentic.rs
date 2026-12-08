//! Scoring of live Claude Code investigations from their transcripts (M3.5 benchmark).
//!
//! Reads a Claude Code transcript — a session file (`~/.claude/projects/.../<id>.jsonl`) or
//! the output of `claude -p --output-format stream-json --verbose` — and measures what was
//! actually observed: tool calls by name, bytes of tool results returned to the model, model
//! usage reported per message, whether the raw log was read directly, and which essential
//! evidence the final answer cites (line numbers or event ids).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;

use crate::bench_mcp::Annotation;

#[derive(Debug, Default, Serialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Serialize)]
pub struct AgenticResult {
    pub incident: String,
    pub condition: String,
    pub transcript: String,
    pub tool_calls: BTreeMap<String, usize>,
    pub tool_result_bytes: usize,
    pub largest_tool_result_bytes: usize,
    /// Tool calls whose input names the log file outside LogScope (Read, Bash, Grep...).
    pub direct_log_accesses: usize,
    pub usage: Usage,
    /// Reported by the client in its final `result` event (`claude -p` stream output).
    pub cost_usd: Option<f64>,
    pub num_turns: Option<u64>,
    pub duration_ms: Option<u64>,
    pub final_answer_bytes: usize,
    pub essential_total: usize,
    pub essential_cited: Vec<u64>,
    pub cause_keywords_cited: Vec<String>,
}

fn text_len(content: &Value) -> usize {
    match content {
        Value::String(s) => s.len(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|b| b["text"].as_str().map_or(0, str::len))
            .sum(),
        _ => 0,
    }
}

/// Numbers written in the text, as candidate line numbers.
fn numbers(text: &str) -> BTreeSet<u64> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|t| !t.is_empty() && t.len() <= 9)
        .filter_map(|t| t.parse().ok())
        .collect()
}

/// Scores a transcript; `log_name` is the log's file name in the run's working directory.
pub fn score(
    transcript: &Path,
    ann: &Annotation,
    log_name: &str,
    condition: &str,
    cause_keywords: &[String],
) -> Result<AgenticResult> {
    let text =
        std::fs::read_to_string(transcript).with_context(|| transcript.display().to_string())?;
    let mut tool_calls: BTreeMap<String, usize> = BTreeMap::new();
    let mut tool_result_bytes = 0;
    let mut largest = 0;
    let mut direct = 0;
    let mut usage = Usage::default();
    let mut final_answer = String::new();
    let mut seen_messages = BTreeSet::new();
    let (mut cost_usd, mut num_turns, mut duration_ms) = (None, None, None);
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let message = &event["message"];
        match event["type"].as_str() {
            Some("assistant") => {
                // Stream outputs repeat a message once per content block: count usage once.
                let id = message["id"].as_str().unwrap_or_default().to_owned();
                if seen_messages.insert(id.clone()) || id.is_empty() {
                    let u = &message["usage"];
                    usage.input_tokens += u["input_tokens"].as_u64().unwrap_or(0);
                    usage.cache_creation_input_tokens +=
                        u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                    usage.cache_read_input_tokens +=
                        u["cache_read_input_tokens"].as_u64().unwrap_or(0);
                    usage.output_tokens += u["output_tokens"].as_u64().unwrap_or(0);
                }
                for block in message["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("tool_use") => {
                            let name = block["name"].as_str().unwrap_or("?").to_owned();
                            let input = block["input"].to_string();
                            if !name.starts_with("mcp__") && input.contains(log_name) {
                                direct += 1;
                            }
                            *tool_calls.entry(name).or_default() += 1;
                        }
                        Some("text") => {
                            final_answer = block["text"].as_str().unwrap_or_default().to_owned();
                        }
                        _ => {}
                    }
                }
            }
            Some("user") => {
                for block in message["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_result" {
                        let n = text_len(&block["content"]);
                        tool_result_bytes += n;
                        largest = largest.max(n);
                    }
                }
            }
            Some("result") => {
                if let Some(r) = event["result"].as_str() {
                    final_answer = r.to_owned();
                }
                cost_usd = event["total_cost_usd"].as_f64();
                num_turns = event["num_turns"].as_u64();
                duration_ms = event["duration_ms"].as_u64();
            }
            _ => {}
        }
    }
    let cited = numbers(&final_answer);
    let essential = ann.essential();
    let lower = final_answer.to_lowercase();
    Ok(AgenticResult {
        incident: ann.id.clone(),
        condition: condition.to_owned(),
        transcript: transcript
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        tool_calls,
        tool_result_bytes,
        largest_tool_result_bytes: largest,
        direct_log_accesses: direct,
        usage,
        cost_usd,
        num_turns,
        duration_ms,
        final_answer_bytes: final_answer.len(),
        essential_total: essential.len(),
        essential_cited: essential.intersection(&cited).copied().collect(),
        cause_keywords_cited: cause_keywords
            .iter()
            .filter(|k| lower.contains(&k.to_lowercase()))
            .cloned()
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores_a_stream_transcript() {
        let ann: Annotation = toml::from_str(
            r#"id = "i9"
title = "t"
log_file = "logs/i9.log"
question = "q"
naive_queries = ["x"]
[[evidence]]
line = 120
role = "essential"
summary = "a"
[[evidence]]
line = 4000
role = "essential"
summary = "b"
"#,
        )
        .unwrap();
        let transcript = [
            r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":10,"output_tokens":5},"content":[{"type":"tool_use","name":"mcp__plugin_logscope_logscope__search_events","input":{}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":[{"type":"text","text":"abcdef"}]}]}}"#,
            r#"{"type":"assistant","message":{"id":"m2","usage":{"input_tokens":20,"output_tokens":7},"content":[{"type":"tool_use","name":"Read","input":{"file_path":"logs/i9.log"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"0123456789"}]}}"#,
            r#"{"type":"result","result":"Line 120 shows the pool shrinking; see also line 99.","total_cost_usd":0.25,"num_turns":3,"duration_ms":9000}"#,
        ]
        .join("\n");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        std::fs::write(&path, transcript).unwrap();
        let r = score(
            &path,
            &ann,
            "i9.log",
            "logscope",
            &["pool".into(), "redis".into()],
        )
        .unwrap();
        assert_eq!(r.tool_calls.values().sum::<usize>(), 2);
        assert_eq!(r.tool_result_bytes, 16);
        assert_eq!(r.direct_log_accesses, 1);
        assert_eq!(r.usage.input_tokens, 30);
        assert_eq!(r.essential_cited, [120]);
        assert_eq!(r.cause_keywords_cited, ["pool"]);
        assert_eq!(
            (r.cost_usd, r.num_turns, r.duration_ms),
            (Some(0.25), Some(3), Some(9000))
        );
    }
}
