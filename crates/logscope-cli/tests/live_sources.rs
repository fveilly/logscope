//! M12 items 5 and 7 through the binaries: a followed file (appends, rotation by rename,
//! truncation in place, a missing file), the local journal through `fake-journalctl` (fixed
//! arguments, segments read as journald, a stop, and `journalctl` ending on its own), and
//! long-running commands run as jobs with `fixture-cmd` (stop, exit code, stdout and stderr
//! merged line by line, descendant cleanup).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

/// A fixture program built next to `logscope` by a workspace build.
fn fixture(name: &str) -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_BIN_EXE_logscope"))
        .with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    if path.exists() {
        Some(path)
    } else {
        eprintln!("skipped: {name} is not built (run the workspace tests)");
        None
    }
}

struct Env {
    _root: tempfile::TempDir,
    project: PathBuf,
    home: PathBuf,
}

impl Env {
    fn new() -> Env {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let home = root.path().join("home");
        std::fs::create_dir_all(&project).unwrap();
        Env {
            project,
            home,
            _root: root,
        }
    }

    fn command(&self, args: &[&str], vars: &[(&str, &str)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_logscope"));
        command
            .args(args)
            .current_dir(&self.project)
            .env("CLAUDE_PROJECT_DIR", &self.project)
            .env("LOGSCOPE_HOME", &self.home)
            .env("LOGSCOPE_CONFIG", self.home.join("no-config.toml"))
            .env("LOGSCOPE_PROFILES_DIR", self.home.join("no-profiles"));
        for (k, _) in std::env::vars() {
            if k.starts_with("FAKE_JOURNAL_") {
                command.env_remove(k);
            }
        }
        for (k, v) in vars {
            command.env(k, v);
        }
        command
    }

    fn logscope(&self, args: &[&str]) -> (i32, String) {
        let out = self.command(args, &[]).output().expect("run logscope");
        (
            out.status.code().expect("exit code"),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    }

    /// Starts a session in the background; returns the child and the session id it printed.
    fn start(
        &self,
        args: &[&str],
        vars: &[(&str, &str)],
    ) -> (Child, BufReader<std::process::ChildStderr>, String) {
        let mut child = self
            .command(args, vars)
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
        (child, errors, session)
    }

    fn status(&self, session: &str) -> Value {
        let (code, out) = self.logscope(&["live", "status", session, "--json"]);
        assert_eq!(code, 0, "{out}");
        json_of(&out)
    }

    /// Waits until the session has written `bytes`.
    fn wait_written(&self, session: &str, bytes: usize) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let status = self.status(session);
            if status["written"] == bytes {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "written {} of {bytes}",
                status["written"]
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The bytes kept in the session's segments, in stream order.
    fn kept(&self, status: &Value) -> String {
        let dir = self
            .home
            .join("live")
            .join(status["session"].as_str().unwrap());
        status["segments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| std::fs::read_to_string(dir.join(s["file"].as_str().unwrap())).unwrap())
            .collect()
    }
}

fn json_of(stdout: &str) -> Value {
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{e}: {stdout}"))
}

fn append(path: &Path, text: &str) {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    f.write_all(text.as_bytes()).unwrap();
}

fn line(i: u32) -> String {
    format!("2026-12-03 10:00:{i:02} INFO app: step {i}\n")
}

#[test]
fn a_followed_file_survives_rotation_and_truncation() {
    let env = Env::new();
    let log = env.project.join("app.log");
    std::fs::write(&log, "2026-12-03 09:59:59 INFO app: before the session\n").unwrap();
    let (mut child, _errors, session) = env.start(
        &[
            "live",
            "file",
            "app.log",
            "--segment-size",
            "4k",
            "--duration",
            "60s",
            "--json",
        ],
        &[],
    );
    // Only what is written from now on is captured.
    let mut expected = String::new();
    for i in 0..5 {
        append(&log, &line(i));
        expected += &line(i);
    }
    env.wait_written(&session, expected.len());

    // Rotation by rename: the writer finishes the old file, then starts a new one.
    let rotated = env.project.join("app.log.1");
    std::fs::rename(&log, &rotated).unwrap();
    append(&rotated, &line(5));
    expected += &line(5);
    let mut fresh = String::new();
    for i in 6..9 {
        fresh += &line(i);
    }
    std::fs::write(&log, &fresh).unwrap();
    expected += &fresh;
    env.wait_written(&session, expected.len());
    assert_eq!(env.status(&session)["connections"], 2);

    // Truncation in place: a gap, then the file from its start.
    std::fs::write(&log, line(20)).unwrap();
    expected += &line(20);
    env.wait_written(&session, expected.len());

    let (code, out) = env.logscope(&["live", "mark", &session, "after truncation"]);
    assert_eq!(code, 0, "{out}");
    let deadline = Instant::now() + Duration::from_secs(20);
    while env.status(&session)["markers"]
        .as_array()
        .unwrap()
        .is_empty()
    {
        assert!(Instant::now() < deadline, "marker not recorded");
        std::thread::sleep(Duration::from_millis(50));
    }
    append(&log, &line(21));
    expected += &line(21);
    env.wait_written(&session, expected.len());

    let (code, out) = env.logscope(&["live", "snapshot", &session, "--json"]);
    assert_eq!(code, 0, "{out}");
    let snapshot = json_of(&out);
    let data = snapshot["data"].as_array().unwrap();
    let gap = data.iter().find(|i| i["kind"] == "gap").expect("a gap");
    assert_eq!(gap["gap"], "truncated", "{snapshot}");
    let segment = data.iter().find(|i| i["kind"] == "segment").unwrap();
    assert_eq!(segment["events"], 11, "{snapshot}");
    let event = segment["markers"][0]["event"].as_str().unwrap();
    let source = segment["source"].as_str().unwrap();
    let (code, out) = env.logscope(&["evidence", source, "-e", event, "--json"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("step 21"), "{out}");

    let (code, out) = env.logscope(&["live", "stop", &session]);
    assert_eq!(code, 0, "{out}");
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    let mut stdout = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
    let journal = json_of(&stdout);
    assert_eq!(journal["state"], "stopped");
    assert_eq!(journal["source"], "file");
    assert_eq!(journal["file"], "app.log");
    assert_eq!(env.kept(&journal), expected);
}

#[test]
fn a_missing_file_starts_no_session() {
    let env = Env::new();
    let out = env
        .command(&["live", "file", "missing.log", "--json"], &[])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let body = json_of(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(body["error"]["code"], "IO_ERROR", "{body}");
    let sessions = std::fs::read_dir(env.home.join("live"))
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(sessions, 0);
}

/// `fake-journalctl`'s entry `i`.
fn entry(i: u64) -> String {
    let (priority, message) = if i == 7 {
        ("3", format!("worker crashed: job {i} failed"))
    } else {
        ("6", format!("job {i} done"))
    };
    format!(
        "{{\"MESSAGE\":\"{message}\",\"PRIORITY\":\"{priority}\",\"SYSLOG_IDENTIFIER\":\"worker\",\"_PID\":\"4100\",\"_SYSTEMD_UNIT\":\"worker.service\",\"__REALTIME_TIMESTAMP\":\"{}\"}}\n",
        1_795_165_800_000_000u64 + i * 250_000
    )
}

#[test]
fn the_journal_is_followed_with_fixed_arguments() {
    let Some(journalctl) = fixture("fake-journalctl") else {
        return;
    };
    let env = Env::new();
    let argv = env.project.join("argv.txt");
    let journalctl = journalctl.to_string_lossy().into_owned();
    let argv_text = argv.to_string_lossy().into_owned();
    let vars = [("FAKE_JOURNAL_LOG", argv_text.as_str())];
    let (mut child, _errors, session) = env.start(
        &[
            "live",
            "journal",
            "--journalctl",
            &journalctl,
            "--duration",
            "60s",
            "--json",
        ],
        &vars,
    );
    let total: usize = (0..20).map(|i| entry(i).len()).sum();
    env.wait_written(&session, total);
    let (code, out) = env.logscope(&["live", "snapshot", &session, "--json"]);
    assert_eq!(code, 0, "{out}");
    let snapshot = json_of(&out);
    let segment = &snapshot["data"][0];
    assert_eq!(segment["events"], 20, "{snapshot}");
    let source = segment["source"].as_str().unwrap();
    let (code, out) = env.logscope(&["search", source, "--term", "crashed", "--json"]);
    assert_eq!(code, 0, "{out}");
    let page = json_of(&out);
    assert_eq!(page["source"]["format"], "journald", "{page}");
    assert!(out.contains("worker crashed"), "{out}");

    let (code, _) = env.logscope(&["live", "stop", &session]);
    assert_eq!(code, 0);
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert_eq!(
        std::fs::read_to_string(&argv).unwrap(),
        "--follow --output=json --since=now --quiet\n"
    );

    // journalctl ending on its own fails the session.
    let vars = [
        ("FAKE_JOURNAL_LOG", argv_text.as_str()),
        ("FAKE_JOURNAL_EXIT", "1"),
        ("FAKE_JOURNAL_LINES", "3"),
    ];
    let out = env
        .command(
            &["live", "journal", "--journalctl", &journalctl, "--json"],
            &vars,
        )
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let journal = json_of(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(journal["state"], "failed", "{journal}");
    assert!(
        journal["end_reason"]
            .as_str()
            .unwrap()
            .contains("journalctl ended")
    );
    assert_eq!(journal["source"], "journal");
}

fn alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let out = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    }
    #[cfg(not(windows))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    }
}

/// Whether the process is gone within a few seconds (a killed process may take a moment to
/// disappear).
fn gone(pid: u32) -> bool {
    (0..50).any(|_| {
        let alive = alive(pid);
        if alive {
            std::thread::sleep(Duration::from_millis(100));
        }
        !alive
    })
}

impl Env {
    /// Waits until the session's kept bytes hold `what`; returns them.
    fn wait_kept(&self, session: &str, what: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let kept = self.kept(&self.status(session));
            if kept.contains(what) {
                return kept;
            }
            assert!(Instant::now() < deadline, "{what:?} not in {kept:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The pid printed after `prefix` in a fixture's output.
fn pid_after(text: &str, prefix: &str) -> u32 {
    text.lines()
        .find_map(|l| l.strip_prefix(prefix))
        .and_then(|p| p.trim().parse().ok())
        .unwrap_or_else(|| panic!("no {prefix:?} in {text:?}"))
}

#[test]
fn a_job_is_stopped_with_its_descendants() {
    let Some(fixture) = fixture("fixture-cmd") else {
        return;
    };
    let env = Env::new();
    let fixture = fixture.to_string_lossy().into_owned();
    let (child, _errors, session) = env.start(
        &[
            "live",
            "run",
            "--duration",
            "60s",
            "--json",
            "--",
            &fixture,
            "parent",
            "--lines",
            "600",
        ],
        &[],
    );
    // Its stderr and its stdout are both kept.
    let kept = env.wait_kept(&session, "serving 2\n");
    let descendant = pid_after(&kept, "child pid ");
    assert!(alive(descendant));
    let status = env.status(&session);
    assert_eq!(status["state"], "running");
    assert_eq!(status["source"], "command");
    assert!(
        status["file"].as_str().unwrap().starts_with("fixture-cmd"),
        "{status}"
    );
    assert_eq!(status["command"][1], "parent");

    let (code, out) = env.logscope(&["live", "stop", &session]);
    assert_eq!(code, 0, "{out}");
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    let j = json_of(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(j["state"], "stopped");
    assert_eq!(j["end_reason"], "stop requested");
    assert!(j["exit_code"].is_i64(), "{j}");
    assert!(gone(descendant), "descendant {descendant} outlived the job");

    // The job's lines stay queryable.
    let (code, out) = env.logscope(&["live", "snapshot", &session, "--json"]);
    assert_eq!(code, 0, "{out}");
    let (code, out) = env.logscope(&["live", "purge", &session]);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn a_job_that_exits_keeps_whole_lines_and_its_code() {
    let Some(fixture) = fixture("fixture-cmd") else {
        return;
    };
    let env = Env::new();
    let fixture = fixture.to_string_lossy().into_owned();
    // Lines alternate between stdout and stderr: each is kept whole, each stream in order.
    let out = env
        .command(
            &[
                "live",
                "run",
                "--json",
                "--",
                &fixture,
                "interleave",
                "--lines",
                "2000",
            ],
            &[],
        )
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let j = json_of(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(j["state"], "exited", "{j}");
    assert_eq!(j["exit_code"], 0);
    assert_eq!(j["end_reason"], "the command exited with code 0");
    let kept = env.kept(&j);
    let (mut next_out, mut next_err, mut count) = (0, 1, 0);
    for line in kept.lines() {
        if let Some(i) = line.strip_prefix("out ") {
            assert_eq!(i.parse::<u32>().unwrap(), next_out, "{line:?}");
            next_out += 2;
        } else if let Some(i) = line.strip_prefix("err ") {
            assert_eq!(i.parse::<u32>().unwrap(), next_err, "{line:?}");
            next_err += 2;
        } else {
            panic!("not a whole line: {line:?}");
        }
        count += 1;
    }
    assert_eq!(count, 2000);
    assert_eq!(j["received"], kept.len());

    // The wrapper exits with the command's code.
    let out = env
        .command(
            &[
                "live", "run", "--json", "--", &fixture, "exit", "--code", "3", "--lines", "3",
            ],
            &[],
        )
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let j = json_of(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(j["state"], "exited");
    assert_eq!(j["exit_code"], 3);
    let kept = env.kept(&j);
    assert!(kept.contains("step 2 done\n") && kept.contains("exiting with code 3\n"));
}

#[test]
fn descendants_holding_the_output_are_terminated() {
    let Some(fixture) = fixture("fixture-cmd") else {
        return;
    };
    let env = Env::new();
    let fixture = fixture.to_string_lossy().into_owned();
    // The command exits at once; its descendant would write for a minute.
    let started = Instant::now();
    let out = env
        .command(
            &[
                "live", "run", "--json", "--", &fixture, "orphan", "--lines", "600",
            ],
            &[],
        )
        .output()
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(0));
    let j = json_of(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(j["state"], "exited", "{j}");
    assert_eq!(
        j["end_reason"],
        "the command exited with code 0; descendant processes kept the output open and were terminated"
    );
    let kept = env.kept(&j);
    let orphan = pid_after(&kept, "orphan pid ");
    assert!(gone(orphan), "descendant {orphan} outlived the job");
}

#[test]
fn a_missing_program_starts_no_job() {
    let env = Env::new();
    let out = env
        .command(
            &["live", "run", "--json", "--", "logscope-no-such-program"],
            &[],
        )
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let body = json_of(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(body["error"]["code"], "NOT_FOUND", "{body}");
    let sessions = std::fs::read_dir(env.home.join("live"))
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(sessions, 0);
}

/// On Windows, the Job Object is closed with the collector: a killed collector takes its job
/// with it. On Unix the job's process group outlives a killed collector (not covered).
#[cfg(windows)]
#[test]
fn a_killed_collector_takes_its_job_with_it() {
    let Some(fixture) = fixture("fixture-cmd") else {
        return;
    };
    let env = Env::new();
    let fixture = fixture.to_string_lossy().into_owned();
    let (mut child, _errors, session) = env.start(
        &[
            "live",
            "run",
            "--duration",
            "60s",
            "--",
            &fixture,
            "parent",
            "--lines",
            "600",
        ],
        &[],
    );
    let kept = env.wait_kept(&session, "serving 1\n");
    let descendant = pid_after(&kept, "child pid ");
    child.kill().unwrap();
    let _ = child.wait();
    assert!(
        gone(descendant),
        "descendant {descendant} outlived the collector"
    );
}
