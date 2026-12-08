//! M13 privacy audit: redaction of the outputs added after the M3 and M5 leak tests
//! (`related`, `compare`, `merge`, `code`, live sessions, captures), in text and JSON.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::McpChild;
use serde_json::{Value, json};

const SECRETS: &[&str] = &[
    "SECRETTOKEN123",
    "SECRETBEARER456",
    "SECRETCOOKIE789",
    "SECRETPASS000",
    "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
    "jane.doe@example.com",
];

/// Lines holding every secret, with a shared request id.
fn secret_lines(minute: u32) -> String {
    [
        "I Http    : GET https://api.example.net/v1?token=SECRETTOKEN123 request_id=r-17",
        "E Http    : Authorization: Bearer SECRETBEARER456 rejected request_id=r-17",
        "W Http    : Cookie: sid=SECRETCOOKIE789 request_id=r-17",
        "W Auth    : login password=SECRETPASS000 user=bob request_id=r-17",
        "I Jwt     : got eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
        "I Device  : owner jane.doe@example.com request_id=r-17",
    ]
    .iter()
    .enumerate()
    .map(|(i, line)| format!("11-20 10:{minute:02}:0{i}.000     1     1 {line}\n"))
    .collect()
}

struct Env {
    _root: tempfile::TempDir,
    home: PathBuf,
    dir: PathBuf,
}

impl Env {
    fn new() -> Env {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let dir = root.path().join("work");
        std::fs::create_dir_all(&dir).unwrap();
        Env {
            home,
            dir,
            _root: root,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_logscope"));
        command
            .args(args)
            .current_dir(&self.dir)
            .env("CLAUDE_PROJECT_DIR", &self.dir)
            .env("LOGSCOPE_HOME", &self.home)
            .env("LOGSCOPE_PROFILES_DIR", self.home.join("no-profiles"))
            .env("LOGSCOPE_CONFIG", self.home.join("no-config.toml"));
        command
    }

    /// Runs a command in text and JSON modes; both outputs, after checking the exit code.
    fn both(&self, args: &[&str]) -> Vec<(Vec<String>, String)> {
        let mut outputs = Vec::new();
        for json in [false, true] {
            let mut argv: Vec<&str> = args.to_vec();
            if json {
                argv.push("--json");
            }
            let out = self.command(&argv).output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(out.status.code(), Some(0), "{argv:?}: {stdout}{stderr}");
            outputs.push((
                argv.iter().map(|a| a.to_string()).collect(),
                stdout + &stderr,
            ));
        }
        outputs
    }

    fn write(&self, name: &str, content: &str) -> String {
        let path = self.dir.join(name);
        std::fs::write(&path, content).unwrap();
        path.to_string_lossy().into_owned()
    }
}

fn json_of(text: &str) -> Value {
    serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
}

fn assert_no_secret(outputs: &[(Vec<String>, String)]) {
    for (args, out) in outputs {
        for secret in SECRETS {
            assert!(!out.contains(secret), "{secret} leaked by {args:?}:\n{out}");
        }
    }
}

#[test]
fn analysis_commands_added_after_m5_redact() {
    let env = Env::new();
    let quiet: String = (0..20)
        .map(|i| format!("11-20 10:00:{i:02}.500     1     1 I Player  : tick {i}\n"))
        .collect();
    let baseline = env.write("baseline.log", &quiet);
    let target = env.write("target.log", &(quiet.clone() + &secret_lines(1)));
    let other = env.write("other.log", &secret_lines(2));
    let anchor = json_of(&String::from_utf8_lossy(
        &env.command(&["search", &target, "-t", "rejected", "--json"])
            .output()
            .unwrap()
            .stdout,
    ))["data"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut outputs = Vec::new();
    outputs.extend(env.both(&["related", &target, "--anchor", &anchor, "--depth", "2"]));
    outputs.extend(env.both(&["compare", &baseline, &target]));
    outputs.extend(env.both(&["merge", &target, &other]));
    outputs.extend(env.both(&["merge", &target, &other, "-t", "request_id"]));
    assert_no_secret(&outputs);
    let all: String = outputs.iter().map(|(_, o)| o.as_str()).collect();
    assert!(all.contains("[REDACTED:"), "redaction markers expected");
}

#[test]
fn source_excerpts_redact() {
    let env = Env::new();
    let src = env.dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("Client.java"),
        "class Client {\n  void call() {\n    Log.e(TAG, \"request rejected, token=SECRETTOKEN123\");\n    String auth = \"Authorization: Bearer SECRETBEARER456\";\n  }\n}\n",
    )
    .unwrap();
    let root = src.to_string_lossy().into_owned();
    let mut outputs = Vec::new();
    outputs.extend(env.both(&["code", "request rejected, token=x", "--root", &root]));
    outputs.extend(env.both(&["code", "--literal", "Authorization", "--root", &root]));
    assert_no_secret(&outputs);
}

#[test]
fn live_sessions_and_captures_redact() {
    let env = Env::new();
    let log = env.write("app.log", "");
    // A session with a secret in its conditions and in a marker's label.
    let mut child = env
        .command(&[
            "live",
            "file",
            &log,
            "--format",
            "logcat",
            "--duration",
            "60s",
            "--condition",
            "password=SECRETPASS000",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut errors = BufReader::new(child.stderr.take().unwrap());
    let mut first = String::new();
    errors.read_line(&mut first).unwrap();
    let session = first
        .split_whitespace()
        .find(|w| w.starts_with("live_"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    // The file is opened at its end once the journal exists.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !env
        .home
        .join("live")
        .join(&session)
        .join("session.json")
        .exists()
    {
        assert!(Instant::now() < deadline, "no journal");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::OpenOptions::new()
        .append(true)
        .open(&log)
        .unwrap()
        .write_all(secret_lines(1).as_bytes())
        .unwrap();
    let out = env
        .command(&["live", "mark", &session, "retry with token=SECRETTOKEN123"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let out = env
            .command(&["live", "status", &session, "--json"])
            .output()
            .unwrap();
        let status = json_of(&String::from_utf8_lossy(&out.stdout));
        if status["markers"].as_array().is_some_and(|m| !m.is_empty())
            && status["written"].as_u64() == Some(secret_lines(1).len() as u64)
        {
            break;
        }
        assert!(Instant::now() < deadline, "{status}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut outputs = Vec::new();
    outputs.extend(env.both(&["live", "status", &session]));
    outputs.extend(env.both(&["live", "snapshot", &session]));
    let out = env.command(&["live", "stop", &session]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let output = child.wait_with_output().unwrap();
    outputs.push((
        vec!["live".into(), "file".into()],
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ));

    // A capture with a secret in its conditions.
    let fixture = Path::new(env!("CARGO_BIN_EXE_logscope"))
        .with_file_name(format!("fixture-cmd{}", std::env::consts::EXE_SUFFIX));
    if fixture.exists() {
        let fixture = fixture.to_string_lossy().into_owned();
        let out = env
            .command(&[
                "run",
                "--json",
                "--condition",
                "password=SECRETPASS000",
                "--",
                &fixture,
                "exit",
                "--code",
                "0",
            ])
            .output()
            .unwrap();
        let preview = String::from_utf8_lossy(&out.stdout).into_owned();
        let id = json_of(&preview)["capture_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{preview}"))
            .to_owned();
        outputs.push((vec!["run".into()], preview));
        outputs.extend(env.both(&["captures", "status", &id]));
        outputs.extend(env.both(&["captures", "list"]));
    }
    assert_no_secret(&outputs);
}

/// The state directory is private even when an analysis command is the first to create it
/// (its index cache holds the log's text).
#[cfg(unix)]
#[test]
fn the_index_cache_lives_in_a_private_directory() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    let file = env.write("app.log", &secret_lines(1));
    let out = env.command(&["overview", &file]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(env.home.join("index").is_dir());
    let mode = std::fs::metadata(&env.home).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
}

/// Ended sessions older than `[capture] retention_days` (14 by default) are deleted when the
/// next session starts, as captures are.
#[test]
fn ended_live_sessions_are_purged_after_the_retention() {
    let env = Env::new();
    let fixture = Path::new(env!("CARGO_BIN_EXE_logscope"))
        .with_file_name(format!("fixture-cmd{}", std::env::consts::EXE_SUFFIX));
    if !fixture.exists() {
        return;
    }
    let fixture = fixture.to_string_lossy().into_owned();
    let job = || -> String {
        let out = env
            .command(&[
                "live", "run", "--json", "--", &fixture, "exit", "--code", "0",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
        json_of(&String::from_utf8_lossy(&out.stdout))["session"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let live = env.home.join("live");
    let old = job();
    let recent = job();
    // The first session ended 15 days ago.
    let journal = live.join(&old).join("session.json");
    let mut value = json_of(&std::fs::read_to_string(&journal).unwrap());
    value["updated_at_ms"] = (value["updated_at_ms"].as_i64().unwrap() - 15 * 86_400_000).into();
    std::fs::write(&journal, value.to_string()).unwrap();
    let new = job();
    assert!(!live.join(&old).exists(), "{old} kept");
    assert!(live.join(&recent).exists() && live.join(&new).exists());
}

/// Secrets injected into one fixture per format, in a message or an attribute value. The
/// text holds no quote, `<` or `&`, so JSON and XML stay valid.
const INJECTED: &str =
    " password=SECRETPASS000 Authorization: Bearer SECRETBEARER456 owner jane.doe@example.com ";

/// (fixture, text after which the secrets go; `\n`: the end of the first line).
const FORMATS: &[(&str, &str)] = &[
    ("logcat/threadtime.log", "\n"),
    ("syslog/rfc3164.log", "\n"),
    ("syslog/rfc5424.log", "\n"),
    ("text/ci-levels.log", "\n"),
    ("chromium/chrome_debug.log", "\n"),
    ("containers/cri.log", "\n"),
    ("containers/docker-payloads.log", r#"\"msg\":\""#),
    ("jsonl/service.jsonl", r#""msg":""#),
    ("jsonl/journalctl.jsonl", r#""MESSAGE":""#),
    ("otlp/collector.jsonl", r#""body":{"stringValue":""#),
    (
        "otlp/collector.jsonl",
        r#"{"key":"order.id","value":{"stringValue":""#,
    ),
    ("winevt/events.jsonl", r#""Message":""#),
    ("winevt/system.xml", "<Data Name='param1'>"),
    ("cargo-json/build-errors.jsonl", r#""rendered":""#),
    ("diagnostics/gcc.txt", "\n"),
    ("tests/junit-suites.xml", "<failure message=\""),
    ("tests/cargo-test.txt", "\n"),
    ("ffmpeg/encode-progress.log", "\n"),
];

fn fixture_with_secrets(env: &Env, case: usize, fixture: &str, carrier: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let text = std::fs::read_to_string(root.join(fixture)).unwrap();
    let at = text
        .find(carrier)
        .unwrap_or_else(|| panic!("{fixture}: no {carrier:?}"));
    let at = if carrier == "\n" {
        at
    } else {
        at + carrier.len()
    };
    let content = format!("{}{INJECTED}{}", &text[..at], &text[at..]);
    let name = Path::new(fixture).file_name().unwrap().to_str().unwrap();
    env.write(&format!("case{case}-{name}"), &content)
}

/// Every adapter's outputs redact secrets in messages and attribute values, in the CLI and
/// through MCP (spec section 14.2).
#[test]
fn every_format_redacts_messages_and_attributes() {
    let env = Env::new();
    let mut mcp = McpChild::spawn(Some(&env.dir), Some(&env.home));
    mcp.initialize();
    for (case, (fixture, carrier)) in FORMATS.iter().enumerate() {
        let file = fixture_with_secrets(&env, case, fixture, carrier);
        let mut outputs = Vec::new();
        outputs.extend(env.both(&["overview", &file]));
        outputs.extend(env.both(&["search", &file]));
        let found = env.both(&["search", &file, "-t", "password"]);
        let ids: Vec<String> = json_of(&found[1].1)["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["id"].as_str().map(str::to_owned))
            .collect();
        assert!(
            !ids.is_empty(),
            "{fixture}: the injected event is not found"
        );
        outputs.extend(found);
        outputs.extend(env.both(&["evidence", &file, "-e", &ids[0]]));

        let (opened, _) = mcp.ok("open_investigation", json!({"sources": [{"path": file}]}));
        let inv = opened["investigation_id"].as_str().unwrap().to_owned();
        for (tool, arguments) in [
            (
                "search_events",
                json!({"investigation_id": inv, "terms": ["password"]}),
            ),
            (
                "search_events",
                json!({"investigation_id": inv, "include_seen": true}),
            ),
            (
                "read_evidence",
                json!({"investigation_id": inv, "events": [ids[0]]}),
            ),
        ] {
            let (is_error, text, _) = mcp.call(tool, arguments);
            assert!(!is_error, "{fixture}: {tool}: {text}");
            outputs.push((vec![tool.to_owned(), (*fixture).to_owned()], text));
        }
        let (_, text, _) = mcp.call("close_investigation", json!({"investigation_id": inv}));
        outputs.push((vec!["close_investigation".into()], text));
        assert_no_secret(&outputs);
    }
    assert!(mcp.close().success());
}

/// Key material of the multi-line and prefixed forms: a PEM body inside one record (a JSON
/// string with escaped line breaks) and prefixed tokens. A key logged one line per event is
/// a documented limit: its body lines are events of their own.
const KEY_SECRETS: &[&str] = &[
    "u1SU1LfVLPHCozMxH2Mo4lgOEePzNm0t",
    "AKIAIOSFODNN7EXAMPLE",
    "ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789",
];

#[test]
fn multi_line_keys_and_prefixed_tokens_redact() {
    let env = Env::new();
    let text = env.write(
        "app.log",
        "2026-11-20 10:00:00.000 INFO Tls - starting\n\
         2026-11-20 10:00:02.000 WARN Cloud - using AKIAIOSFODNN7EXAMPLE and ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789\n",
    );
    let json = env.write(
        "app.jsonl",
        "{\"ts\":\"2026-11-20T10:00:00Z\",\"level\":\"error\",\"msg\":\"bad key -----BEGIN RSA PRIVATE KEY-----\\nu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0t\\n-----END RSA PRIVATE KEY-----\"}\n",
    );
    let mut mcp = McpChild::spawn(Some(&env.dir), Some(&env.home));
    mcp.initialize();
    for file in [&text, &json] {
        let mut outputs = Vec::new();
        outputs.extend(env.both(&["search", file]));
        let ids: Vec<String> = json_of(&env.both(&["search", file])[1].1)["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["id"].as_str().map(str::to_owned))
            .collect();
        for id in &ids {
            outputs.extend(env.both(&["evidence", file, "-e", id]));
        }
        let (opened, _) = mcp.ok("open_investigation", json!({"sources": [{"path": file}]}));
        let inv = opened["investigation_id"].as_str().unwrap().to_owned();
        let (_, text, _) = mcp.call("search_events", json!({"investigation_id": inv}));
        outputs.push((vec!["search_events".into()], text));
        let (_, text, _) = mcp.call(
            "read_evidence",
            json!({"investigation_id": inv, "events": ids}),
        );
        outputs.push((vec!["read_evidence".into()], text));
        for (args, out) in &outputs {
            for secret in KEY_SECRETS {
                assert!(!out.contains(secret), "{secret} leaked by {args:?}:\n{out}");
            }
        }
    }
    assert!(mcp.close().success());
}

/// A secret spread over several arguments (`--token X`, `Authorization: Bearer X`) is
/// redacted in the stored command line and wherever it is shown.
#[test]
fn secrets_spanning_command_arguments_redact() {
    let env = Env::new();
    let secrets = [
        "--token",
        "SECRETTOKEN123",
        "Authorization:",
        "Bearer",
        "SECRETBEARER456",
        "--password",
        "SECRETPASS000",
    ];
    let mut args = vec!["run", "--json", "--"];
    if cfg!(windows) {
        args.extend(["cmd", "/c", "exit", "0"]);
    } else {
        args.extend(["sh", "-c", "exit 0", "sh"]);
    }
    args.extend(secrets);
    let out = env.command(&args).output().unwrap();
    let preview = String::from_utf8_lossy(&out.stdout).into_owned();
    let id = json_of(&preview)["capture_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{preview}"))
        .to_owned();
    let mut outputs = vec![(vec!["run".to_owned()], preview)];
    outputs.extend(env.both(&["captures", "status", &id]));
    outputs.extend(env.both(&["captures", "list"]));
    let mut mcp = McpChild::spawn(Some(&env.dir), Some(&env.home));
    mcp.initialize();
    let log = env.write("app.log", &secret_lines(0));
    let (opened, _) = mcp.ok("open_investigation", json!({"sources": [{"path": log}]}));
    let inv = opened["investigation_id"].as_str().unwrap().to_owned();
    for arguments in [
        json!({"investigation_id": inv, "action": "list"}),
        json!({"investigation_id": inv, "action": "status", "capture_ids": [id]}),
    ] {
        let (is_error, text, _) = mcp.call("manage_captures", arguments);
        assert!(!is_error, "{text}");
        outputs.push((vec!["manage_captures".into()], text));
    }
    assert!(mcp.close().success());
    assert_no_secret(&outputs);
}
