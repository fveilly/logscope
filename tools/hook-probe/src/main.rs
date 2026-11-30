//! `hook-probe` : sonde du spike hooks de M0 (spec section 11.5).
//!
//! Usage dans la configuration de hooks Claude Code : `hook-probe <pre|post|failure>`.
//!
//! - Journalise chaque entrée reçue (une ligne JSON) dans `$LOGSCOPE_SPIKE_OUT`, ou à défaut
//!   `$CLAUDE_PROJECT_DIR/spikes/hooks/out/events.jsonl`.
//! - N'agit **que** sur les commandes contenant un marqueur explicite :
//!   - `pre` + `LOGSCOPE_SPIKE_REWRITE` : remplace le marqueur par `REWRITTEN_BY_HOOK` via
//!     `updatedInput`, en recopiant tous les autres champs ; aucune décision de permission.
//!   - `post` + `LOGSCOPE_SPIKE_REPLACE` : remplace `stdout` via `updatedToolOutput`, en partant
//!     de la réponse originale et en conservant tous ses autres champs.
//! - Ne bloque jamais : code de sortie 0 dans tous les cas, même sur erreur interne.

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
        "pre" if command.contains(REWRITE_MARKER) => {
            let mut updated = input.get("tool_input")?.clone();
            updated["command"] = json!(command.replace(REWRITE_MARKER, "REWRITTEN_BY_HOOK"));
            Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "updatedInput": updated,
                }
            }))
        }
        "post" if command.contains(REPLACE_MARKER) => {
            let original = input.get("tool_response")?;
            let original_stdout = original.get("stdout")?.as_str()?;
            let mut updated = original.clone();
            updated["stdout"] = json!(format!(
                "[replaced by logscope hook-probe; original stdout was {} bytes]",
                original_stdout.len()
            ));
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
