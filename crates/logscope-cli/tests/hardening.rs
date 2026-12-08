//! M13 hardening through the binaries: concurrent MCP calls on one server and concurrent
//! processes on one state directory; live snapshots taken while a followed file rotates its
//! segments stay exact and never change afterwards; disk failures (a state directory that
//! is a file, a segment that cannot be created) end with an error, never a panic.

mod common;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::McpChild;
use serde_json::{Value, json};

struct Env {
    _root: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
}

impl Env {
    fn new() -> Env {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let project = root.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        Env {
            home,
            project,
            _root: root,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_logscope"));
        command
            .args(args)
            .current_dir(&self.project)
            .env("CLAUDE_PROJECT_DIR", &self.project)
            .env("LOGSCOPE_HOME", &self.home)
            .env("LOGSCOPE_CONFIG", self.home.join("no-config.toml"))
            .env("LOGSCOPE_PROFILES_DIR", self.home.join("no-profiles"));
        command
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = self.command(args).output().unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// Starts a live session in the background; the child and its session id.
    fn start(&self, args: &[&str]) -> (Child, String) {
        let mut child = self
            .command(args)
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
        std::thread::spawn(move || std::io::copy(&mut errors, &mut std::io::sink()));
        (child, session)
    }

    fn status(&self, session: &str) -> Value {
        let (code, out, err) = self.run(&["live", "status", session, "--json"]);
        assert_eq!(code, 0, "{out}{err}");
        json_of(&out)
    }

    fn session_dir(&self, session: &str) -> PathBuf {
        self.home.join("live").join(session)
    }

    /// Waits until the session's journal exists: the followed file is open at its end.
    fn wait_journal(&self, session: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.session_dir(session).join("session.json").exists() {
            assert!(Instant::now() < deadline, "no journal");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn json_of(text: &str) -> Value {
    serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{e}: {text}"))
}

fn assert_no_panic(stderr: &str) {
    assert!(!stderr.contains("panicked"), "{stderr}");
}

/// A logcat line of fixed width, numbered.
fn line(i: usize) -> String {
    format!("11-20 10:00:00.000  1000  1001 I Comp    : line {i:06}\n")
}

fn line_len() -> usize {
    line(0).len()
}

fn append(path: &Path, text: &str) {
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

#[test]
fn concurrent_mcp_calls_are_each_answered_once() {
    let env = Env::new();
    let text: String = (0..2_000).map(line).collect();
    std::fs::write(env.project.join("app.log"), text).unwrap();
    let mut server = McpChild::spawn(Some(&env.project), Some(&env.home));
    server.initialize();
    let (open, _) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "app.log"}]}),
    );
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    let requests = [
        (
            "search_events",
            json!({"investigation_id": inv, "terms": ["line"], "limit": 5, "order": "file"}),
        ),
        (
            "inspect",
            json!({"investigation_id": inv, "view": "overview"}),
        ),
        (
            "search_events",
            json!({"investigation_id": inv, "terms": ["000042"], "order": "file"}),
        ),
    ];
    // Every request is sent before any answer is read.
    let calls = 24u64;
    for id in 0..calls {
        let (name, arguments) = &requests[id as usize % requests.len()];
        server.send(&json!({
            "jsonrpc": "2.0",
            "id": 1000 + id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }));
    }
    let mut answers: BTreeMap<u64, Value> = BTreeMap::new();
    while answers.len() < calls as usize {
        let message = server.recv();
        let Some(id) = message.get("id").and_then(Value::as_u64) else {
            continue;
        };
        assert!(answers.insert(id, message).is_none(), "{id} answered twice");
    }
    let mut first: BTreeMap<usize, Value> = BTreeMap::new();
    for (id, message) in &answers {
        let result = &message["result"];
        let text = result["content"][0]["text"].as_str().unwrap();
        assert_ne!(result["isError"], json!(true), "{id}: {text}");
        let mut body = json_of(text);
        // Budget and query counters differ from call to call; the results must not.
        for volatile in ["budget", "query_id", "investigation_budget", "warnings"] {
            body.as_object_mut().unwrap().remove(volatile);
        }
        let kind = (id - 1000) as usize % requests.len();
        // A row already sent by an earlier call comes back as a reference to it (`=qN`,
        // ADR-0011): compare the rows' positions.
        let rows: Vec<Value> = body["data"]
            .as_array()
            .map(|rows| rows.iter().map(|r| r[0].clone()).collect())
            .unwrap_or_default();
        let body = if rows.is_empty() { body } else { json!(rows) };
        match first.get(&kind) {
            Some(expected) => assert_eq!(&body, expected, "{id}"),
            None => {
                first.insert(kind, body);
            }
        }
    }
    assert!(server.close().success());
}

#[test]
fn concurrent_processes_share_one_state_directory() {
    let env = Env::new();
    let text: String = (0..20_000).map(line).collect();
    std::fs::write(env.project.join("app.log"), text).unwrap();
    let children: Vec<_> = (0..6)
        .map(|_| {
            env.command(&["overview", "app.log", "--json"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let outputs: Vec<_> = children
        .into_iter()
        .map(|c| c.wait_with_output().unwrap())
        .collect();
    let mut data = Vec::new();
    for out in &outputs {
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_no_panic(&stderr);
        // With `--json`, an error is reported on stdout.
        assert_eq!(
            out.status.code(),
            Some(0),
            "{stderr}{}",
            String::from_utf8_lossy(&out.stdout)
        );
        data.push(json_of(&String::from_utf8_lossy(&out.stdout))["data"].clone());
    }
    assert!(data.iter().all(|d| d == &data[0]), "{data:?}");
    assert_eq!(data[0][0]["events"], 20_000);
    // The cache holds one index of the file, reused from now on.
    let (code, out, err) = env.run(&["overview", "app.log", "--json"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(json_of(&out)["index"]["cache"]["status"], "hit", "{out}");
}

/// Snapshots taken while a followed file is written fast enough to rotate segments: each is
/// an exact copy of the stream at the positions it names, rotated ranges are listed as gaps
/// of the right size, and nothing in a snapshot changes once it was taken.
#[test]
fn snapshots_stay_exact_while_segments_rotate() {
    let env = Env::new();
    let log = env.project.join("app.log");
    std::fs::write(&log, "").unwrap();
    let path = log.to_string_lossy().into_owned();
    let (child, session) = env.start(&[
        "live",
        "file",
        &path,
        "--format",
        "logcat",
        "--segment-size",
        "4k",
        "--max-size",
        "16k",
        "--duration",
        "120s",
        "--json",
    ]);
    env.wait_journal(&session);
    let total = 6_000;
    let writer = {
        let log = log.clone();
        std::thread::spawn(move || {
            for batch in (0..total).collect::<Vec<_>>().chunks(40) {
                let text: String = batch.iter().map(|&i| line(i)).collect();
                append(&log, &text);
                std::thread::sleep(Duration::from_millis(2));
            }
        })
    };
    let mut snapshots = Vec::new();
    while !writer.is_finished() {
        let (code, out, err) = env.run(&["live", "snapshot", &session, "--json"]);
        assert_eq!(code, 0, "{out}{err}");
        snapshots.push(json_of(&out)["snapshot"].as_str().unwrap().to_owned());
        std::thread::sleep(Duration::from_millis(30));
    }
    writer.join().unwrap();
    let bytes = (total * line_len()) as u64;
    let deadline = Instant::now() + Duration::from_secs(30);
    while env.status(&session)["written"] != bytes {
        assert!(Instant::now() < deadline, "not all written");
        std::thread::sleep(Duration::from_millis(50));
    }
    let (code, out, _) = env.run(&["live", "snapshot", &session, "--json"]);
    assert_eq!(code, 0);
    snapshots.push(json_of(&out)["snapshot"].as_str().unwrap().to_owned());
    assert!(snapshots.len() >= 3, "{snapshots:?}");

    let read = |name: &str| -> (Value, BTreeMap<String, Vec<u8>>) {
        let dir = env.session_dir(&session).join("snapshots").join(name);
        let record = json_of(&std::fs::read_to_string(dir.join("snapshot.json")).unwrap());
        let files = record["segments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let file = s["file"].as_str().unwrap().to_owned();
                let bytes = std::fs::read(dir.join(&file)).unwrap();
                (file, bytes)
            })
            .collect();
        (record, files)
    };
    let taken: Vec<_> = snapshots.iter().map(|s| read(s)).collect();
    let mut rotated = 0;
    for (name, (record, files)) in snapshots.iter().zip(&taken) {
        let mut position = 0u64;
        let gaps = record["gaps"].as_array().cloned().unwrap_or_default();
        for segment in record["segments"].as_array().unwrap() {
            let start = segment["start"].as_u64().unwrap();
            if start > position {
                // The range before this segment was rotated away: one gap of that size.
                let gap = gaps
                    .iter()
                    .filter(|g| g["kind"] == "rotated")
                    .filter(|g| {
                        let at = g["offset"].as_u64().unwrap();
                        at >= position && at < start
                    })
                    .map(|g| g["bytes"].as_u64().unwrap())
                    .sum::<u64>();
                assert_eq!(gap, start - position, "{name}: {record}");
                rotated += 1;
            }
            let content = &files[segment["file"].as_str().unwrap()];
            assert_eq!(content.len() as u64, segment["bytes"].as_u64().unwrap());
            let expected: String = (start as usize / line_len()..)
                .take(content.len() / line_len())
                .map(line)
                .collect();
            assert_eq!(start as usize % line_len(), 0, "{name}");
            assert_eq!(content, expected.as_bytes(), "{name}");
            position = start + content.len() as u64;
        }
        assert_eq!(position, record["written"].as_u64().unwrap(), "{name}");
    }
    assert!(rotated > 0, "no rotation happened");
    // Nothing changed in the earlier snapshots while the session went on.
    for (name, (_, files)) in snapshots.iter().zip(&taken) {
        assert_eq!(&read(name).1, files, "{name}");
    }
    let (code, _, _) = env.run(&["live", "stop", &session]);
    assert_eq!(code, 0);
    assert_eq!(child.wait_with_output().unwrap().status.code(), Some(0));
}

#[test]
fn an_unusable_state_directory_is_a_clean_error() {
    let env = Env::new();
    std::fs::write(env.project.join("app.log"), line(0)).unwrap();
    // A file where the state directory should be.
    std::fs::write(&env.home, b"not a directory").unwrap();
    for args in [
        vec!["overview", "app.log", "--json"],
        vec!["live", "file", "app.log", "--duration", "1s", "--json"],
        vec!["captures", "list", "--json"],
    ] {
        let (code, out, err) = env.run(&args);
        assert_no_panic(&err);
        assert_ne!(code, 0, "{args:?}");
        assert_eq!(
            json_of(&out)["error"]["code"],
            "IO_ERROR",
            "{args:?}: {out}"
        );
    }
}

/// A segment that cannot be created ends the session with the reason; what was written
/// before stays readable and can be frozen.
#[test]
fn a_segment_that_cannot_be_written_ends_the_session() {
    let env = Env::new();
    let log = env.project.join("app.log");
    std::fs::write(&log, "").unwrap();
    let path = log.to_string_lossy().into_owned();
    let (child, session) = env.start(&[
        "live",
        "file",
        &path,
        "--format",
        "logcat",
        "--segment-size",
        "4k",
        "--duration",
        "60s",
        "--json",
    ]);
    env.wait_journal(&session);
    // The second segment's name is taken by a directory; the first segment fills up.
    std::fs::create_dir(env.session_dir(&session).join("seg-000002.log")).unwrap();
    let first: String = (0..100).map(line).collect();
    append(&log, &first);
    let deadline = Instant::now() + Duration::from_secs(20);
    while env.status(&session)["written"] != first.len() {
        assert!(Instant::now() < deadline, "first batch not written");
        std::thread::sleep(Duration::from_millis(20));
    }
    let second: String = (100..200).map(line).collect();
    append(&log, &second);
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_no_panic(&stderr);
    assert_ne!(out.status.code(), Some(0), "{stderr}");
    let journal = env.status(&session);
    assert_eq!(journal["state"], "failed", "{journal}");
    assert!(
        journal["end_reason"]
            .as_str()
            .is_some_and(|r| r.contains("seg-000002.log")),
        "{journal}"
    );
    assert_eq!(journal["segments"][0]["bytes"], first.len(), "{journal}");
    let (code, out, err) = env.run(&["live", "snapshot", &session, "--json"]);
    assert_eq!(code, 0, "{out}{err}");
}
