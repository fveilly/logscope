//! M13 versioned API: the CLI commands and options, and the MCP tools with their input
//! schemas, are compared with the reference files under `docs/api/`. A change to either
//! surface fails here until the reference is regenerated and reviewed, together with the
//! schema versions and the changelog (`docs/api.md`):
//!
//! ```text
//! LOGSCOPE_UPDATE_API=1 cargo test -p logscope-cli --test api_contract
//! ```

mod common;

use std::path::PathBuf;
use std::process::Command;

use common::McpChild;
use serde_json::{Value, json};

fn docs() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs")
}

/// Compares with a reference file, or rewrites it when `LOGSCOPE_UPDATE_API` is set.
fn check(name: &str, actual: &str) {
    let path = docs().join("api").join(name);
    if std::env::var_os("LOGSCOPE_UPDATE_API").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        expected == actual,
        "docs/api/{name} differs from the binary: review the change, bump the schema version \
         if it is incompatible, note it in CHANGELOG.md, then regenerate with \
         LOGSCOPE_UPDATE_API=1"
    );
}

fn help(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_logscope"))
        .args(args)
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}");
    // The usage line names the executable, `logscope.exe` on Windows.
    String::from_utf8(out.stdout)
        .unwrap()
        .replace("\r\n", "\n")
        .replace("Usage: logscope.exe", "Usage: logscope")
}

/// Subcommand names listed under `Commands:`, without `help`.
fn subcommands(text: &str) -> Vec<String> {
    text.split("\nCommands:\n")
        .nth(1)
        .map(|rest| {
            rest.lines()
                .take_while(|l| !l.is_empty())
                .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
                .filter_map(|l| l.split_whitespace().next())
                .filter(|name| *name != "help")
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The help of every command and subcommand, depth first.
fn walk(path: &mut Vec<String>, out: &mut String) {
    let args: Vec<&str> = path.iter().map(String::as_str).collect();
    let text = help(&args);
    let command: Vec<&str> = std::iter::once("logscope")
        .chain(args.iter().copied())
        .collect();
    out.push_str(&format!("$ {} --help\n", command.join(" ")));
    out.push_str(&text);
    out.push('\n');
    for name in subcommands(&text) {
        path.push(name);
        walk(path, out);
        path.pop();
    }
}

#[test]
fn the_cli_matches_its_reference() {
    let mut out = String::new();
    walk(&mut Vec::new(), &mut out);
    assert!(out.contains("$ logscope purge --help"), "{out}");
    check("cli.txt", &out);
}

#[test]
fn the_mcp_tools_match_their_reference() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let config = root.path().join("config.toml");
    // Every tool, the opt-in ones included.
    std::fs::write(
        &config,
        "[adb]\nmcp_tool = true\n\n[live]\nmcp_tool = true\n",
    )
    .unwrap();
    let mut server = McpChild::spawn_with(
        Some(&project),
        Some(&root.path().join("home")),
        Some(&config),
    );
    server.initialize();
    server.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}));
    let mut tools = server.response(2)["result"]["tools"]
        .as_array()
        .unwrap()
        .clone();
    tools.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    assert_eq!(tools.len(), 10);
    let reference = json!({
        "schema_version": logscope_mcp::SCHEMA_VERSION,
        "tools": tools,
    });
    check(
        "mcp-tools.json",
        &(serde_json::to_string_pretty(&reference).unwrap() + "\n"),
    );
    assert!(server.close().success());
}

/// `docs/api.md` states the current schema versions.
#[test]
fn the_api_document_states_the_schema_versions() {
    let doc = std::fs::read_to_string(docs().join("api.md")).unwrap();
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("a.log");
    std::fs::write(&log, "2026-12-07 10:00:00 INFO app: started\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_logscope"))
        .args(["overview", "--json", "--no-cache"])
        .arg(&log)
        .env("LOGSCOPE_HOME", root.path().join("home"))
        .env("LOGSCOPE_CONFIG", root.path().join("no-config.toml"))
        .output()
        .unwrap();
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    let cli = body["schema_version"].as_u64().unwrap();
    for row in [
        format!("| CLI JSON output (`--json`) | `schema_version` | {cli} |"),
        format!(
            "| MCP tool results | `schema_version` | {} |",
            logscope_mcp::SCHEMA_VERSION
        ),
    ] {
        assert!(doc.contains(&row), "{row}");
    }
}
