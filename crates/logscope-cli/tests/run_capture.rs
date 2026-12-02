//! M5.1 acceptance through the binaries: `logscope run` keeps the bytes and the exit code of
//! a native run, records the capture for other processes, previews it bounded and
//! redacted, and the MCP server attaches it to an investigation.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::McpChild;
use serde_json::{Value, json};

/// `fixture-cmd`, built next to `logscope` by a workspace build.
fn fixture() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_BIN_EXE_logscope"))
        .with_file_name(format!("fixture-cmd{}", std::env::consts::EXE_SUFFIX));
    if path.exists() {
        Some(path)
    } else {
        eprintln!("skipped: fixture-cmd is not built (run the workspace tests)");
        None
    }
}

struct Out {
    code: i32,
    stdout: String,
}

fn logscope(project: &Path, home: &Path, args: &[&str]) -> Out {
    let out = Command::new(env!("CARGO_BIN_EXE_logscope"))
        .args(args)
        .current_dir(project)
        .env("CLAUDE_PROJECT_DIR", project)
        .env("LOGSCOPE_HOME", home)
        .env("LOGSCOPE_CONFIG", home.join("no-config.toml"))
        .env("LOGSCOPE_PROFILES_DIR", home.join("no-profiles"))
        .output()
        .expect("run logscope");
    Out {
        code: out.status.code().expect("exit code"),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
    }
}

fn json_of(out: &Out) -> Value {
    serde_json::from_str(out.stdout.trim()).unwrap_or_else(|e| panic!("{e}: {}", out.stdout))
}

struct Dirs {
    _root: tempfile::TempDir,
    project: PathBuf,
    home: PathBuf,
}

fn dirs() -> Dirs {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    let home = root.path().join("home");
    std::fs::create_dir_all(&project).unwrap();
    Dirs {
        project,
        home,
        _root: root,
    }
}

#[test]
fn run_keeps_bytes_and_exit_codes_and_is_visible_to_other_processes() {
    let Some(fixture) = fixture() else { return };
    let fx = fixture.to_string_lossy().into_owned();
    let d = dirs();
    for (args, code) in [
        (vec!["failing-test"], 101),
        (vec!["exit", "--code", "3"], 3),
        (vec!["flood", "--bytes", "300000", "--stream", "both"], 0),
        (vec!["binary"], 0),
    ] {
        let mut argv = vec!["run", "--json", "--", fx.as_str()];
        argv.extend(&args);
        let out = logscope(&d.project, &d.home, &argv);
        assert_eq!(out.code, code, "{args:?}: {}", out.stdout);
        let preview = json_of(&out);
        assert!(out.stdout.len() <= 6_100, "{}", out.stdout.len());
        assert_eq!(preview["exit_code"], code);
        assert_eq!(preview["capture_completeness"]["kind"], "complete");
        let id = preview["capture_id"].as_str().unwrap().to_owned();

        // A second process finds it, with its spool; the bytes are those of a native run.
        let status = json_of(&logscope(
            &d.project,
            &d.home,
            &["captures", "status", &id, "--json"],
        ));
        let item = &status["data"][0];
        assert_eq!(item["exit_code"], code);
        let spool = PathBuf::from(item["spool"].as_str().unwrap());
        let native = Command::new(&fixture).args(&args).output().unwrap();
        assert_eq!(
            std::fs::read(spool.join("stdout.log")).unwrap(),
            native.stdout
        );
        assert_eq!(
            std::fs::read(spool.join("stderr.log")).unwrap(),
            native.stderr
        );
        if args[0] == "binary" {
            assert!(
                out.stdout.contains("skipped: binary"),
                "binary output is kept but not indexed: {}",
                out.stdout
            );
        }
    }
    let list = json_of(&logscope(
        &d.project,
        &d.home,
        &["captures", "list", "--json"],
    ));
    assert_eq!(list["data"].as_array().unwrap().len(), 4);

    // Timeout and missing program use the reserved codes.
    let timeout = logscope(
        &d.project,
        &d.home,
        &[
            "run",
            "--timeout",
            "300ms",
            "--",
            &fx,
            "slow",
            "--lines",
            "100",
            "--interval-ms",
            "50",
        ],
    );
    assert_eq!(timeout.code, 124, "{}", timeout.stdout);
    assert!(timeout.stdout.contains("timed out"));
    let missing = logscope(
        &d.project,
        &d.home,
        &["run", "--", "logscope-no-such-program"],
    );
    assert_eq!(missing.code, 127, "{}", missing.stdout);

    // Another project can neither see nor read these captures.
    let other = d.project.parent().unwrap().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let id = list["data"][0]["capture_id"].as_str().unwrap();
    let denied = logscope(&other, &d.home, &["captures", "status", id, "--json"]);
    assert_eq!(denied.code, 4, "{}", denied.stdout);
    let empty = json_of(&logscope(&other, &d.home, &["captures", "list", "--json"]));
    assert!(empty["data"].as_array().unwrap().is_empty());

    // Purge deletes the spool and the record.
    let purged = json_of(&logscope(
        &d.project,
        &d.home,
        &["captures", "purge", "--older-than", "0m", "--json"],
    ));
    assert!(purged["purged"].as_u64().unwrap() >= 6);
    assert!(
        json_of(&logscope(
            &d.project,
            &d.home,
            &["captures", "list", "--json"]
        ))["data"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn preview_is_redacted() {
    let d = dirs();
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        ("cmd", vec!["/C", "echo", "login", "password=SECRETPASS000"])
    } else {
        ("sh", vec!["-c", "echo login password=SECRETPASS000"])
    };
    let mut argv = vec!["run", "--", program];
    argv.extend(&args);
    let out = logscope(&d.project, &d.home, &argv);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(!out.stdout.contains("SECRETPASS000"), "{}", out.stdout);
    assert!(out.stdout.contains("[REDACTED:credential"));
}

#[test]
fn captures_attach_to_investigations_through_cli_and_mcp() {
    let Some(fixture) = fixture() else { return };
    let fx = fixture.to_string_lossy().into_owned();
    let d = dirs();
    let mut server = McpChild::spawn(Some(&d.project), Some(&d.home));
    server.initialize();
    let (open, _) = server.ok("open_investigation", json!({"goal": "failing test"}));
    let inv = open["investigation_id"].as_str().unwrap().to_owned();

    // Unattached capture, attached through MCP.
    let first = json_of(&logscope(
        &d.project,
        &d.home,
        &["run", "--json", "--", &fx, "failing-test"],
    ));
    let cap = first["capture_id"].as_str().unwrap().to_owned();
    let (listed, _) = server.ok(
        "manage_captures",
        json!({"investigation_id": inv, "action": "list"}),
    );
    assert_eq!(listed["data"][0]["capture_id"], cap);
    assert_eq!(listed["data"][0]["exit_code"], 101);
    assert!(
        !listed.to_string().contains(&*d.home.to_string_lossy()),
        "no local path"
    );
    let (attached, _) = server.ok(
        "manage_captures",
        json!({"investigation_id": inv, "action": "attach", "capture_ids": [cap]}),
    );
    let sources = attached["data"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|i| i["capture_sources"].as_array().cloned())
        .unwrap();
    assert_eq!(sources.len(), 2, "{attached}");
    let stdout_source = sources
        .iter()
        .find(|s| s["file"].as_str().unwrap().ends_with("stdout.log"))
        .unwrap()["source"]
        .as_str()
        .unwrap()
        .to_owned();
    let (found, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "source": stdout_source, "terms": ["FAILED"]}),
    );
    // Case-insensitive: the two `FAILED` lines and "assertion ... failed".
    assert_eq!(found["stats"]["matched"], 3, "{found}");

    // Attached directly by the wrapper (`--investigation`), then seen by a new session.
    let second = json_of(&logscope(
        &d.project,
        &d.home,
        &[
            "run",
            "--json",
            "--investigation",
            &inv,
            "--",
            &fx,
            "exit",
            "--code",
            "3",
        ],
    ));
    assert_eq!(second["investigation_id"], inv.as_str());
    assert!(server.close().success());
    let mut server = McpChild::spawn(Some(&d.project), Some(&d.home));
    server.initialize();
    let (reopened, _) = server.ok("open_investigation", json!({"investigation_id": inv}));
    let files: Vec<&str> = reopened["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["file"].as_str())
        .collect();
    assert_eq!(files.len(), 4, "{reopened}");
    assert!(files.iter().all(|f| f.starts_with("cap_")));
    assert!(server.close().success());
}

/// Windows (M6.2): batch files found through PATHEXT run through the standard library's
/// cmd.exe escaping, so arguments arrive literally; an argument it cannot escape is refused
/// before the launch (125); PowerShell scripts are never run implicitly (126).
#[cfg(windows)]
#[test]
fn windows_batch_files_and_scripts() {
    let d = dirs();
    let bin = d.project.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        bin.join("tool.cmd"),
        "@echo off\r\necho tool says [%1] [%2]\r\nexit /b 3\r\n",
    )
    .unwrap();
    std::fs::write(bin.join("deploy.ps1"), "Write-Output 'should not run'\r\n").unwrap();
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let path = std::env::join_paths(paths).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_logscope"))
            .arg("run")
            .arg("--")
            .args(args)
            .current_dir(&d.project)
            .env("PATH", &path)
            .env("CLAUDE_PROJECT_DIR", &d.project)
            .env("LOGSCOPE_HOME", &d.home)
            .env("LOGSCOPE_CONFIG", d.home.join("no-config.toml"))
            .env("LOGSCOPE_PROFILES_DIR", d.home.join("no-profiles"))
            .output()
            .unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };

    let (code, preview) = run(&["tool", "a\"&echo INJECTED", "%PATH%"]);
    assert_eq!(code, 3, "{preview}");
    // The output is shorter than a preview, so it is printed in full after the header.
    let body: Vec<&str> = preview.lines().skip(1).collect();
    assert_eq!(
        body.len(),
        1,
        "one output line, nothing injected: {preview}"
    );
    assert!(body[0].starts_with("tool says"), "{preview}");
    assert!(body[0].contains("%PATH%"), "no expansion: {preview}");

    let (code, preview) = run(&["tool", "line\nbreak"]);
    assert_eq!(code, 125, "{preview}");
    assert!(preview.contains("cannot be passed safely"), "{preview}");

    for args in [&["deploy.ps1"][..], &["deploy"][..]] {
        let (code, preview) = run(args);
        assert!(code == 126 || code == 127, "{args:?}: {code} {preview}");
        assert!(!preview.contains("should not run"), "{preview}");
    }
    let (code, preview) = run(&["deploy.ps1"]);
    assert_eq!(code, 126, "{preview}");
    assert!(preview.contains("pwsh -File"), "{preview}");
}

fn logscope_with_path(d: &Dirs, bin: &Path, args: &[&str]) -> Out {
    let mut paths = vec![bin.to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let out = Command::new(env!("CARGO_BIN_EXE_logscope"))
        .args(args)
        .current_dir(&d.project)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("CLAUDE_PROJECT_DIR", &d.project)
        .env("LOGSCOPE_HOME", &d.home)
        .env("LOGSCOPE_CONFIG", d.home.join("no-config.toml"))
        .env("LOGSCOPE_PROFILES_DIR", d.home.join("no-profiles"))
        .output()
        .expect("run logscope");
    Out {
        code: out.status.code().expect("exit code"),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
    }
}

/// A fake `cargo` printing 300 passing tests, one failure and Cargo's summary line.
fn fake_cargo(bin: &Path) {
    std::fs::create_dir_all(bin).unwrap();
    if cfg!(windows) {
        std::fs::write(
            bin.join("cargo.cmd"),
            "@echo off\r\nfor /L %%i in (1,1,300) do echo test m::t%%i ... ok\r\necho test m::broken ... FAILED\r\necho test result: FAILED. 300 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s\r\nexit /b 101\r\n",
        )
        .unwrap();
    } else {
        let path = bin.join("cargo");
        std::fs::write(
            &path,
            "#!/bin/sh\ni=1\nwhile [ $i -le 300 ]; do echo \"test m::t$i ... ok\"; i=$((i+1)); done\necho 'test m::broken ... FAILED'\necho 'test result: FAILED. 300 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s'\nexit 101\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

/// M8.1: a short output is printed in full (never worse than a preview), a recognised test
/// command gets an outcome line, and `stats` reports what was captured and printed.
#[test]
fn short_outputs_in_full_outcome_lines_and_stats() {
    let d = dirs();
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        ("cmd", vec!["/C", "echo", "hello"])
    } else {
        ("sh", vec!["-c", "echo hello"])
    };
    let mut argv = vec!["run", "--", program];
    argv.extend(&args);
    let out = logscope(&d.project, &d.home, &argv);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert!(
        lines[0].starts_with("logscope capture cap_"),
        "{}",
        out.stdout
    );
    assert_eq!(lines[1..].join("\n").trim(), "hello", "{}", out.stdout);
    assert!(!out.stdout.contains("next:"), "{}", out.stdout);

    let bin = d.project.join("bin");
    fake_cargo(&bin);
    let out = logscope_with_path(&d, &bin, &["run", "--", "cargo", "test"]);
    assert_eq!(out.code, 101, "{}", out.stdout);
    assert!(
        out.stdout
            .contains("outcome: tests 300 passed, 1 failed; failing: m::broken"),
        "{}",
        out.stdout
    );
    assert!(out.stdout.contains("next:"), "a preview: {}", out.stdout);
    let json = json_of(&logscope_with_path(
        &d,
        &bin,
        &["run", "--json", "--", "cargo", "test"],
    ));
    assert_eq!(
        json["outcome_summary"],
        "tests 300 passed, 1 failed; failing: m::broken"
    );

    let stats = json_of(&logscope(&d.project, &d.home, &["stats", "--json"]));
    assert_eq!(stats["captures"]["captures"], 3, "{stats}");
    assert_eq!(stats["captures"]["measured_captures"], 3, "{stats}");
    assert_eq!(stats["captures"]["full_outputs"], 1, "{stats}");
    let cargo = stats["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["program"] == "cargo")
        .unwrap();
    assert_eq!(cargo["captures"], 2);
    assert!(
        cargo["printed_bytes"].as_u64().unwrap() < cargo["captured_bytes"].as_u64().unwrap(),
        "{cargo}"
    );
    let text = logscope(&d.project, &d.home, &["stats", "--since", "1d"]);
    assert_eq!(text.code, 0, "{}", text.stdout);
    assert!(
        text.stdout.contains("3 capture(s) in the last 1d"),
        "{}",
        text.stdout
    );
    assert!(
        text.stdout.contains("cargo: 2 capture(s)"),
        "{}",
        text.stdout
    );
}

/// M9: two captures compared by id, with their outcome; another project cannot use them.
#[test]
fn compare_captures_before_and_after() {
    let Some(fixture) = fixture() else { return };
    let fx = fixture.to_string_lossy().into_owned();
    let d = dirs();
    let before = json_of(&logscope(
        &d.project,
        &d.home,
        &["run", "--json", "--", &fx, "failing-test"],
    ));
    let after = json_of(&logscope(
        &d.project,
        &d.home,
        &["run", "--json", "--", &fx, "exit", "--code", "0"],
    ));
    let (a, b) = (
        before["capture_id"].as_str().unwrap().to_owned(),
        after["capture_id"].as_str().unwrap().to_owned(),
    );
    let out = logscope(&d.project, &d.home, &["compare", &a, &b]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(
        out.stdout.contains(&format!("capture {a}:")),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("exited with code 101"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.contains(&format!("capture {b}:")),
        "{}",
        out.stdout
    );
    let stderr = logscope(
        &d.project,
        &d.home,
        &[
            "compare",
            &format!("{a}:stderr"),
            &format!("{b}:stderr"),
            "--json",
        ],
    );
    assert_eq!(stderr.code, 0, "{}", stderr.stdout);
    assert_eq!(json_of(&stderr)["baseline"]["name"], format!("{a}:stderr"));
    assert_eq!(
        logscope(&d.project, &d.home, &["compare", &format!("{a}:both"), &b]).code,
        1
    );
    let other = d.project.parent().unwrap().join("other");
    std::fs::create_dir_all(&other).unwrap();
    assert_eq!(logscope(&other, &d.home, &["compare", &a, &b]).code, 4);
}

/// M9: run conditions recorded with captures and compared; incomplete captures and different
/// commands are comparability notes.
#[test]
fn conditions_and_incomplete_captures_in_comparisons() {
    let Some(fixture) = fixture() else { return };
    let fx = fixture.to_string_lossy().into_owned();
    let d = dirs();
    let run = |extra: &[&str], args: &[&str]| -> String {
        let mut argv = vec!["run", "--json"];
        argv.extend(extra);
        argv.push("--");
        argv.push(&fx);
        argv.extend(args);
        let out = json_of(&logscope(&d.project, &d.home, &argv));
        out["capture_id"].as_str().unwrap().to_owned()
    };
    let a = run(
        &["--condition", "version=1.2", "--condition", "device=pixel8"],
        &["exit", "--code", "0"],
    );
    // Another output (stdout is the same whatever the exit code).
    let b = run(
        &["--condition", "version=1.3"],
        &["exit", "--code", "0", "--lines", "5"],
    );
    let out = json_of(&logscope(
        &d.project,
        &d.home,
        &["compare", &a, &b, "--json"],
    ));
    let notes = out["notes"].to_string();
    assert!(
        notes.contains("conditions differ: device: pixel8 -> (not recorded); version: 1.2 -> 1.3"),
        "{out}"
    );
    assert!(
        out["baseline"]["capture"]
            .as_str()
            .unwrap()
            .contains("conditions: device=pixel8, version=1.2")
    );

    // A stream cut at 1 MiB makes an incomplete capture.
    std::fs::create_dir_all(&d.home).unwrap();
    std::fs::write(
        d.home.join("no-config.toml"),
        "[capture]\nmax_stream_bytes = 1048576\n",
    )
    .unwrap();
    let c = run(&[], &["flood", "--bytes", "2000000"]);
    let out = json_of(&logscope(
        &d.project,
        &d.home,
        &["compare", &a, &c, "--json"],
    ));
    let notes = out["notes"].to_string();
    assert!(
        notes.contains("the target capture is incomplete"),
        "{notes}"
    );
    assert!(notes.contains("different commands"), "{notes}");

    let bad = logscope(
        &d.project,
        &d.home,
        &[
            "run",
            "--condition",
            "bad key=1",
            "--",
            &fx,
            "exit",
            "--code",
            "0",
        ],
    );
    assert_eq!(bad.code, 125, "{}", bad.stdout);
}

/// M10 acceptance: a command-output backend makes the preview at least 20 % smaller than
/// the raw output. A Cargo build with 40 errors, read as compiler diagnostics.
#[test]
fn diagnostics_preview_is_at_least_20_percent_smaller() {
    let d = dirs();
    let mut build = String::from("   Compiling demo v0.1.0 (/work/demo)\n");
    for i in 0..40 {
        build.push_str(&format!(
            "error[E0425]: cannot find value `c{i}` in this scope\n --> src/lib.rs:{}:9\n  |\n{} |     a + c{i}\n  |         ^^ not found in this scope\n  |\nhelp: a local variable with a similar name exists\n  |\n{} -     a + c{i}\n{} +     a + a\n  |\n\n",
            i + 3,
            i + 3,
            i + 3,
            i + 3
        ));
    }
    build.push_str("error: could not compile `demo` (lib) due to 40 previous errors\n");
    let file = d.project.join("build.txt");
    std::fs::write(&file, &build).unwrap();
    let path = file.to_string_lossy().into_owned();
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        ("cmd", vec!["/C", "type", path.as_str()])
    } else {
        ("cat", vec![path.as_str()])
    };
    let mut argv = vec!["run", "--format", "diagnostics", "--", program];
    argv.extend(&args);
    let out = logscope(&d.project, &d.home, &argv);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(out.stdout.contains("diagnostics"), "{}", out.stdout);
    assert!(out.stdout.contains("cannot find value"), "{}", out.stdout);
    assert!(
        out.stdout.len() * 10 <= build.len() * 8,
        "preview {} bytes for {} raw",
        out.stdout.len(),
        build.len()
    );
}

/// M10 acceptance for test reports: `cargo test` output with 200 passing tests and two
/// failures, read with the Rust test harness backend.
#[test]
fn test_report_preview_is_at_least_20_percent_smaller() {
    let d = dirs();
    let mut report = String::from("\nrunning 202 tests\n");
    for i in 0..200 {
        report.push_str(&format!("test store::tests::case_{i:03} ... ok\n"));
    }
    report.push_str("test store::tests::broken ... FAILED\ntest store::tests::panics ... FAILED\n\nfailures:\n\n");
    for name in ["broken", "panics"] {
        report.push_str(&format!(
            "---- store::tests::{name} stdout ----\n\nthread 'store::tests::{name}' (4242) panicked at src/store.rs:17:9:\nassertion `left == right` failed\n  left: 2\n right: 3\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\n"
        ));
    }
    report.push_str("\nfailures:\n    store::tests::broken\n    store::tests::panics\n\ntest result: FAILED. 200 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n\n");
    let file = d.project.join("test.txt");
    std::fs::write(&file, &report).unwrap();
    let path = file.to_string_lossy().into_owned();
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        ("cmd", vec!["/C", "type", path.as_str()])
    } else {
        ("cat", vec![path.as_str()])
    };
    let mut argv = vec!["run", "--format", "libtest", "--", program];
    argv.extend(&args);
    let out = logscope(&d.project, &d.home, &argv);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(out.stdout.contains("libtest"), "{}", out.stdout);
    assert!(
        out.stdout.contains("store::tests::broken"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.len() * 10 <= report.len() * 8,
        "preview {} bytes for {} raw:\n{}",
        out.stdout.len(),
        report.len(),
        out.stdout
    );
}

/// M10 acceptance for Cargo JSON messages: the real `cargo build --message-format=json`
/// fixture with two errors.
#[test]
fn cargo_json_preview_is_at_least_20_percent_smaller() {
    let d = dirs();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/cargo-json/build-errors.jsonl");
    let raw = std::fs::read(&fixture).unwrap();
    let file = d.project.join("build.jsonl");
    std::fs::write(&file, &raw).unwrap();
    let path = file.to_string_lossy().into_owned();
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        ("cmd", vec!["/C", "type", path.as_str()])
    } else {
        ("cat", vec![path.as_str()])
    };
    let mut argv = vec!["run", "--", program];
    argv.extend(&args);
    let out = logscope(&d.project, &d.home, &argv);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(out.stdout.contains("cargo-json"), "{}", out.stdout);
    assert!(out.stdout.contains("E0425"), "{}", out.stdout);
    assert!(
        out.stdout.len() * 10 <= raw.len() * 8,
        "preview {} bytes for {} raw:\n{}",
        out.stdout.len(),
        raw.len(),
        out.stdout
    );
}

/// M10 acceptance for Gradle: the real `gradle build --continue` fixture with two failed
/// compile tasks and their failure report.
#[test]
fn gradle_preview_is_at_least_20_percent_smaller() {
    let d = dirs();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/diagnostics/gradle-continue.txt");
    let raw = std::fs::read(&fixture).unwrap();
    let file = d.project.join("gradle.txt");
    std::fs::write(&file, &raw).unwrap();
    let path = file.to_string_lossy().into_owned();
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        ("cmd", vec!["/C", "type", path.as_str()])
    } else {
        ("cat", vec![path.as_str()])
    };
    let mut argv = vec!["run", "--", program];
    argv.extend(&args);
    let out = logscope(&d.project, &d.home, &argv);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(out.stdout.contains("diagnostics"), "{}", out.stdout);
    assert!(
        out.stdout.contains("Task :a:compileJava FAILED"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.len() * 10 <= raw.len() * 8,
        "preview {} bytes for {} raw:\n{}",
        out.stdout.len(),
        raw.len(),
        out.stdout
    );
}

/// M10 acceptance for FFmpeg's `-progress` output: a 40-report stream on stdout.
#[test]
fn ffmpeg_progress_preview_is_at_least_20_percent_smaller() {
    let d = dirs();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/ffmpeg/progress-pipe.txt");
    let raw = std::fs::read(&fixture).unwrap();
    let file = d.project.join("progress.txt");
    std::fs::write(&file, &raw).unwrap();
    let path = file.to_string_lossy().into_owned();
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        ("cmd", vec!["/C", "type", path.as_str()])
    } else {
        ("cat", vec![path.as_str()])
    };
    let mut argv = vec!["run", "--", program];
    argv.extend(&args);
    let out = logscope(&d.project, &d.home, &argv);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(out.stdout.contains("ffmpeg-progress"), "{}", out.stdout);
    assert!(
        out.stdout.len() * 10 <= raw.len() * 8,
        "preview {} bytes for {} raw:\n{}",
        out.stdout.len(),
        raw.len(),
        out.stdout
    );
}
