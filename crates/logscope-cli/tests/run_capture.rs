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
    assert!(
        preview.contains("1 events"),
        "one output line, nothing injected: {preview}"
    );
    assert!(preview.contains("%PATH%"), "no expansion: {preview}");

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
