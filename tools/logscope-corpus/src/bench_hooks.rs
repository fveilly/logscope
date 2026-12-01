//! M8.1: per-call overhead of `logscope hook` (ADR-0024). Each sample is one hook process,
//! timed from spawn to exit with its input written on stdin, as the host runs it. Claude
//! Code's own settings are never read: `CLAUDE_CONFIG_DIR` points to an empty directory.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};

use crate::baseline::{Environment, environment, tool_version};

#[derive(Debug, Serialize)]
pub struct HookCase {
    pub case: String,
    pub event: String,
    pub mode: String,
    pub runs: usize,
    pub median_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub input_bytes: usize,
    /// Bytes the hook answered on stdout (0: the host keeps its own behaviour).
    pub output_bytes: usize,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Serialize)]
pub struct HookReport {
    pub schema_version: u32,
    pub environment: Environment,
    pub cases: Vec<HookCase>,
}

fn pre(command: &str) -> Value {
    json!({
        "session_id": "bench",
        "hook_event_name": "PreToolUse",
        "permission_mode": "default",
        "tool_name": "Bash",
        "tool_use_id": "t1",
        "tool_input": {"command": command, "description": "bench", "timeout": 120000, "run_in_background": false}
    })
}

fn post(command: &str, stdout: &str) -> Value {
    json!({
        "session_id": "bench",
        "hook_event_name": "PostToolUse",
        "permission_mode": "default",
        "tool_name": "Bash",
        "tool_use_id": "t1",
        "tool_input": {"command": command, "description": "bench"},
        "tool_response": {"stdout": stdout, "stderr": "", "interrupted": false, "isImage": false}
    })
}

/// Logcat-like output of `lines` lines (about 100 bytes each).
fn large_output(lines: usize) -> String {
    (0..lines)
        .map(|i| {
            format!(
                "12-01 10:{:02}:{:02}.{:03}  1234  5678 {} Bench{}: request {i} completed in {} ms\n",
                (i / 60_000) % 60,
                (i / 1000) % 60,
                i % 1000,
                if i % 97 == 0 { 'E' } else { 'I' },
                i % 7,
                i % 250
            )
        })
        .collect()
}

pub fn hook_benchmark(
    logscope: &str,
    runs: usize,
    machine: &str,
    scratch: &Path,
) -> Result<HookReport> {
    // Absolute: the hook runs in the project directory.
    fs::create_dir_all(scratch)?;
    let scratch = &fs::canonicalize(scratch)?;
    let project = scratch.join("project");
    let home = scratch.join("home");
    let claude = scratch.join("claude-config");
    for dir in [&project, &home, &claude] {
        fs::create_dir_all(dir)?;
    }
    let wrap = scratch.join("wrap.toml");
    fs::write(
        &wrap,
        "[capture]\ntransparent_mode = \"wrap\"\n[[capture.wrap_candidates]]\nprogram = \"cargo\"\nargs_prefix = [\"test\"]\n",
    )?;
    let observe = scratch.join("observe.toml");
    fs::write(&observe, "[capture]\ntransparent_mode = \"observe\"\n")?;
    let off = scratch.join("off.toml");
    fs::write(&off, "")?;
    let large = large_output(4_000);

    let cases: Vec<(&str, &str, &Path, Value, bool)> = vec![
        (
            "off",
            "pre-tool-use",
            &off,
            pre("cargo test -p core"),
            false,
        ),
        (
            "pre-not-eligible",
            "pre-tool-use",
            &wrap,
            pre("git status"),
            false,
        ),
        (
            "pre-wrapped",
            "pre-tool-use",
            &wrap,
            pre("cargo test -p core"),
            false,
        ),
        (
            "post-small",
            "post-tool-use",
            &observe,
            post("git status", "On branch main\nnothing to commit\n"),
            false,
        ),
        (
            "post-import",
            "post-tool-use",
            &observe,
            post("adb logcat -d", &large),
            false,
        ),
        (
            "post-import-disabled",
            "post-tool-use",
            &observe,
            post("adb logcat -d", &large),
            true,
        ),
    ];
    let mut results = Vec::new();
    for (case, event, config, input, disabled) in cases {
        let input = input.to_string();
        let mut samples = Vec::with_capacity(runs);
        let mut last = None;
        for _ in 0..runs {
            let mut cmd = Command::new(logscope);
            cmd.args(["hook", event])
                .current_dir(&project)
                .env("CLAUDE_PROJECT_DIR", &project)
                .env("CLAUDE_CONFIG_DIR", &claude)
                .env("LOGSCOPE_HOME", &home)
                .env("LOGSCOPE_CONFIG", config)
                .env_remove("LOGSCOPE_HOOKS")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if disabled {
                cmd.env("LOGSCOPE_HOOKS", "off");
            }
            let start = Instant::now();
            let mut child = cmd.spawn().context("spawn logscope hook")?;
            child
                .stdin
                .take()
                .context("stdin")?
                .write_all(input.as_bytes())?;
            let out = child.wait_with_output()?;
            samples.push(start.elapsed().as_secs_f64() * 1000.0);
            last = Some(out);
        }
        let out = last.context("no run")?;
        samples.sort_by(f64::total_cmp);
        let p95 = samples[(samples.len() * 95).div_ceil(100).saturating_sub(1)];
        let mode = config
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        println!(
            "{case:22} median {:7.1} ms  p95 {:7.1} ms  answer {} bytes",
            samples[samples.len() / 2],
            p95,
            out.stdout.len()
        );
        results.push(HookCase {
            case: case.to_owned(),
            event: event.to_owned(),
            mode,
            runs,
            median_ms: samples[samples.len() / 2],
            p95_ms: p95,
            max_ms: samples[samples.len() - 1],
            input_bytes: input.len(),
            output_bytes: out.stdout.len(),
            exit_code: out.status.code(),
        });
    }
    Ok(HookReport {
        schema_version: 1,
        environment: environment(machine, vec![tool_version("logscope", logscope)]),
        cases: results,
    })
}
