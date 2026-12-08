//! `hook-probe`: probe for the M0 hooks spike (spec section 11.5).
//!
//! Usage in the Claude Code hooks configuration: `hook-probe <pre|post|failure>`.
//!
//! - Logs every input received (one JSON line) to `$LOGSCOPE_SPIKE_OUT`, or by default
//!   `$CLAUDE_PROJECT_DIR/spikes/hooks/out/events.jsonl`.
//! - Acts **only** on commands containing an explicit marker:
//!   - `pre` + `LOGSCOPE_SPIKE_REWRITE`: replaces the marker with `REWRITTEN_BY_HOOK` through
//!     `updatedInput`, copying every other field; no permission decision.
//!   - `post` + `LOGSCOPE_SPIKE_REPLACE`: replaces `stdout` through `updatedToolOutput`,
//!     starting from the original response and keeping all its other fields.
//! - Never blocks: exit code 0 in every case, even on internal errors.

use std::io::{Read, Write};
use std::path::PathBuf;

use serde_json::{Value, json};

const REWRITE_MARKER: &str = "LOGSCOPE_SPIKE_REWRITE";
const REPLACE_MARKER: &str = "LOGSCOPE_SPIKE_REPLACE";

fn log_path() -> PathBuf {
    if let Some(p) = std::env::var_os("LOGSCOPE_SPIKE_OUT") {
        return PathBuf::from(p);
    }
    let root =
        std::env::var_os("CLAUDE_PROJECT_DIR").map_or_else(|| PathBuf::from("."), PathBuf::from);
    root.join("spikes")
        .join("hooks")
        .join("out")
        .join("events.jsonl")
}

fn record(phase: &str, input: &Value, response: Option<&Value>) {
    let path = log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let entry = json!({
        "probe_phase": phase,
        "probe_version": env!("CARGO_PKG_VERSION"),
        "env": {
            "CLAUDE_PROJECT_DIR_set": std::env::var_os("CLAUDE_PROJECT_DIR").is_some(),
        },
        "input": input,
        "probe_response": response,
    });
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(file, "{entry}");
    }
}

fn command_of(input: &Value) -> Option<&str> {
    input.get("tool_input")?.get("command")?.as_str()
}

fn respond(phase: &str, input: &Value) -> Option<Value> {
    let command = command_of(input)?;
    match phase {
        // `pre-alt`: a second, different rewrite of the same input (spike H12).
        "pre" | "pre-alt" if command.contains(REWRITE_MARKER) => {
            let to = if phase == "pre" {
                "REWRITTEN_BY_HOOK"
            } else {
                "REWRITTEN_BY_SECOND_HOOK"
            };
            let mut updated = input.get("tool_input")?.clone();
            updated["command"] = json!(command.replace(REWRITE_MARKER, to));
            Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "updatedInput": updated,
                }
            }))
        }
        // `post-noschema`: the same replacement without `interrupted`, a value outside the
        // tool's output schema (spike H7).
        "post" | "post-noschema" if command.contains(REPLACE_MARKER) => {
            let original = input.get("tool_response")?;
            let original_stdout = original.get("stdout")?.as_str()?;
            let mut updated = original.clone();
            updated["stdout"] = json!(format!(
                "[replaced by logscope hook-probe; original stdout was {} bytes]",
                original_stdout.len()
            ));
            if phase == "post-noschema" {
                updated.as_object_mut()?.remove("interrupted");
            }
            Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PostToolUse",
                    "updatedToolOutput": updated,
                }
            }))
        }
        _ => None,
    }
}

fn main() {
    let phase = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "unknown".to_owned());
    let mut raw = String::new();
    if std::io::stdin().read_to_string(&mut raw).is_err() {
        return;
    }
    let input: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "unparsed": raw }));
    let response = respond(&phase, &input);
    record(&phase, &input, response.as_ref());
    if let Some(response) = response {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{response}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_commands_without_marker() {
        let input = json!({"tool_input": {"command": "cargo test", "description": "x"}});
        assert!(respond("pre", &input).is_none());
        assert!(respond("post", &input).is_none());
    }

    #[test]
    fn rewrite_keeps_every_other_field() {
        let input = json!({"tool_input": {
            "command": "echo LOGSCOPE_SPIKE_REWRITE", "description": "d", "timeout": 5000,
            "run_in_background": false
        }});
        let out = respond("pre", &input).unwrap();
        let updated = &out["hookSpecificOutput"]["updatedInput"];
        assert_eq!(updated["command"], "echo REWRITTEN_BY_HOOK");
        assert_eq!(updated["description"], "d");
        assert_eq!(updated["timeout"], 5000);
        assert_eq!(updated["run_in_background"], false);
        assert!(
            out["hookSpecificOutput"]
                .get("permissionDecision")
                .is_none()
        );
    }

    #[test]
    fn variants_rewrite_differently_and_drop_a_required_field() {
        let pre = json!({"tool_input": {"command": "echo LOGSCOPE_SPIKE_REWRITE"}});
        let alt = respond("pre-alt", &pre).unwrap();
        assert_eq!(
            alt["hookSpecificOutput"]["updatedInput"]["command"],
            "echo REWRITTEN_BY_SECOND_HOOK"
        );
        let post = json!({
            "tool_input": {"command": "echo LOGSCOPE_SPIKE_REPLACE"},
            "tool_response": {"stdout": "abc", "stderr": "", "interrupted": false, "isImage": false}
        });
        let out = respond("post-noschema", &post).unwrap();
        let updated = &out["hookSpecificOutput"]["updatedToolOutput"];
        assert!(updated.get("interrupted").is_none());
        assert!(updated["stdout"].as_str().unwrap().contains("3 bytes"));
    }

    #[test]
    fn replace_starts_from_original_response() {
        let input = json!({
            "tool_input": {"command": "echo LOGSCOPE_SPIKE_REPLACE"},
            "tool_response": {"stdout": "abc", "stderr": "e", "interrupted": false, "isImage": false, "extra": 1}
        });
        let out = respond("post", &input).unwrap();
        let updated = &out["hookSpecificOutput"]["updatedToolOutput"];
        assert_eq!(updated["stderr"], "e");
        assert_eq!(updated["interrupted"], false);
        assert_eq!(updated["extra"], 1);
        assert!(updated["stdout"].as_str().unwrap().contains("3 bytes"));
    }
}
