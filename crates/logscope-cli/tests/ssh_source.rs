//! M12.1 items 2 and 3 through the binaries: `logscope live ssh` with `fake-ssh` (fixed
//! options and the exact remote script, a remote file and journal, a stop that ends the
//! remote command, a refused connection, a remote command that exits, arguments refused
//! before any connection, and lost connections: the journal resumed after its last cursor
//! without a duplicate, a file followed again from its end, a host that does not come back).
//! Item 4: the host's clock probed once, recorded in the conditions, and used by `merge`.
//! Item 5: a source declared in the user configuration, started by its name.
//! Item 6: the opt-in `source_live` MCP tool, which starts declared sources by name only.
//! Item 7: a remote file rotated and truncated under `tail -F`, a refused authentication,
//! sources never read from the project, and the host redacted in every output.
//! M13: a session started by the MCP server that fails on its spool stops its `ssh`.
//! On Unix, the real remote script also runs through `sh` and `tail`.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::McpChild;
use serde_json::{Value, json};

const PROBE: &str = "sh -c 'date -u +%s.%N; read x; date -u +%s.%N; date +%z'";
const OPTIONS: &str = "-T\t-o\tBatchMode=yes\t-o\tConnectTimeout=10\t-o\tServerAliveInterval=15\t-o\tServerAliveCountMax=3";

/// The remote script of ADR-0055 around `command`.
fn script(command: &str) -> String {
    format!(
        "sh -c 'exec 3<&0; {command} & p=$!; {{ cat <&3 >/dev/null 2>&1; kill $p 2>/dev/null; }} 2>/dev/null & w=$!; exec 3<&-; wait $p; s=$?; kill $w 2>/dev/null; exit $s'"
    )
}

/// A fixture program built next to `logscope` by a workspace build.
fn fixture(name: &str) -> Option<String> {
    let path = Path::new(env!("CARGO_BIN_EXE_logscope"))
        .with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    if path.exists() {
        Some(path.to_string_lossy().into_owned())
    } else {
        eprintln!("skipped: {name} is not built (run the workspace tests)");
        None
    }
}

struct Env {
    _root: tempfile::TempDir,
    project: PathBuf,
    home: PathBuf,
    /// What `fake-ssh` was given, one line per call.
    argv: PathBuf,
}

impl Env {
    fn new() -> Env {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let home = root.path().join("home");
        std::fs::create_dir_all(&project).unwrap();
        Env {
            argv: project.join("argv.txt"),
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
            .env("LOGSCOPE_PROFILES_DIR", self.home.join("no-profiles"))
            .env("FAKE_SSH_LOG", &self.argv)
            .env("FAKE_SSH_ROOT", self.project.join("remote"));
        for (k, _) in std::env::vars() {
            if k.starts_with("FAKE_SSH_") && k != "FAKE_SSH_LOG" && k != "FAKE_SSH_ROOT" {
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

    /// Runs a session to its end; its exit code and final journal.
    fn run(&self, args: &[&str], vars: &[(&str, &str)]) -> (i32, Value) {
        let out = self.command(args, vars).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        (out.status.code().unwrap(), json_of(&stdout))
    }

    /// Starts a session in the background; returns the child and the session id it printed.
    fn start(&self, args: &[&str], vars: &[(&str, &str)]) -> (Child, String) {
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
        (child, session)
    }

    fn status(&self, session: &str) -> Value {
        let (code, out) = self.logscope(&["live", "status", session, "--json"]);
        assert_eq!(code, 0, "{out}");
        json_of(&out)
    }

    /// Waits until `check` holds for the session's status.
    fn wait_status(&self, session: &str, check: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let status = self.status(session);
            if check(&status) {
                return status;
            }
            assert!(Instant::now() < deadline, "{status}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// How many times `fake-ssh` logged `line`.
    fn logged(&self, line: &str) -> usize {
        std::fs::read_to_string(&self.argv)
            .unwrap_or_default()
            .lines()
            .filter(|l| *l == line)
            .count()
    }

    /// Waits until `fake-ssh` logged `line`.
    fn wait_logged(&self, line: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !std::fs::read_to_string(&self.argv)
            .unwrap_or_default()
            .lines()
            .any(|l| l == line)
        {
            assert!(Instant::now() < deadline, "fake-ssh did not log {line}");
            std::thread::sleep(Duration::from_millis(20));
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
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

fn logcat_lines(from: usize, count: usize) -> String {
    (from..from + count)
        .map(|i| {
            let level = if i == 3 { "E" } else { "I" };
            format!("11-20 10:00:{i:02}.000  1000  1001 {level} Player  : frame {i}\n")
        })
        .collect()
}

#[test]
fn a_remote_file_is_followed_and_stopped() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    let dir = env.project.join("remote/var/log/app");
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("app.log");
    std::fs::write(&log, "an old line, before the session\n").unwrap();
    let (child, session) = env.start(
        &[
            "live",
            "ssh",
            "admin@box-1",
            "--file",
            "/var/log/app/app.log",
            "--format",
            "logcat",
            "--ssh",
            &ssh,
            "--duration",
            "60s",
            "--json",
        ],
        &[],
    );
    env.wait_logged("opened");
    let lines = logcat_lines(0, 6);
    append(&log, &lines);
    let status = env.wait_status(&session, |s| s["written"] == lines.len());
    assert_eq!(status["source"], "ssh", "{status}");
    assert_eq!(status["host"], "admin@box-1", "{status}");
    assert_eq!(status["file"], "app.log", "{status}");
    assert_eq!(env.kept(&status), lines);

    let (code, out) = env.logscope(&["live", "snapshot", &session, "--json"]);
    assert_eq!(code, 0, "{out}");
    let snapshot = json_of(&out);
    assert_eq!(snapshot["data"][0]["events"], 6, "{snapshot}");

    let (code, _) = env.logscope(&["live", "stop", &session]);
    assert_eq!(code, 0);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let journal = json_of(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(journal["state"], "stopped", "{journal}");
    // The remote command ended through the end of stdin, not a kill of `ssh`.
    assert_eq!(journal["exit_code"], 143, "{journal}");
    assert_eq!(
        std::fs::read_to_string(&env.argv).unwrap(),
        format!(
            "{OPTIONS}\tadmin@box-1\t{PROBE}\n{OPTIONS}\tadmin@box-1\t{}\nopened\n",
            script("tail -F -n 0 -- \"/var/log/app/app.log\"")
        )
    );
}

#[test]
fn a_remote_journal_is_followed_as_journald() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    let (child, session) = env.start(
        &[
            "live",
            "ssh",
            "box",
            "--journal",
            "--unit",
            "worker.service",
            "--ssh",
            &ssh,
            "--duration",
            "60s",
            "--json",
        ],
        &[],
    );
    env.wait_status(&session, |s| {
        s["segments"]
            .as_array()
            .is_some_and(|segments| !segments.is_empty())
            && env.kept(s).lines().count() == 20
    });
    let (code, out) = env.logscope(&["live", "snapshot", &session, "--json"]);
    assert_eq!(code, 0, "{out}");
    let snapshot = json_of(&out);
    let source = snapshot["data"][0]["source"].as_str().unwrap().to_owned();
    let (code, out) = env.logscope(&["search", &source, "--term", "crashed", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(json_of(&out)["source"]["format"], "journald", "{out}");

    let (code, _) = env.logscope(&["live", "stop", &session]);
    assert_eq!(code, 0);
    assert_eq!(child.wait_with_output().unwrap().status.code(), Some(0));
    assert_eq!(
        std::fs::read_to_string(&env.argv).unwrap(),
        format!(
            "{OPTIONS}\tbox\t{PROBE}\n{OPTIONS}\tbox\t{}\n",
            script(
                "journalctl --follow --output=json --since=now --quiet --unit=\"worker.service\""
            )
        )
    );
}

#[test]
fn refused_lost_and_ended_connections_end_the_session() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    let args = ["live", "ssh", "box", "--journal", "--ssh", &ssh, "--json"];

    let (code, journal) = env.run(&args, &[("FAKE_SSH_EXIT", "255")]);
    assert_eq!(code, 1);
    assert_eq!(journal["state"], "failed", "{journal}");
    assert_eq!(journal["exit_code"], 255, "{journal}");
    assert!(
        journal["end_reason"]
            .as_str()
            .unwrap()
            .contains("could not connect to `box`"),
        "{journal}"
    );

    // Lost after 3 entries, then refused until the reconnection timeout.
    // Calls are counted from this run.
    std::fs::remove_file(&env.argv).unwrap();
    let mut lost = args.to_vec();
    lost.extend(["--reconnect-timeout", "2s"]);
    let (code, journal) = env.run(
        &lost,
        &[("FAKE_SSH_DROP_AFTER", "3"), ("FAKE_SSH_REFUSE_FROM", "2")],
    );
    assert_eq!(code, 1);
    assert_eq!(journal["state"], "device_lost", "{journal}");
    assert!(
        journal["end_reason"]
            .as_str()
            .unwrap()
            .contains("connection to `box` was lost and is not back after 2 s"),
        "{journal}"
    );
    assert_eq!(env.kept(&journal).lines().count(), 3);
    assert!(journal["connections"].as_u64().unwrap() >= 2, "{journal}");
    let gap = &journal["gaps"][0];
    assert_eq!(gap["kind"], "disconnected", "{journal}");
    assert!(gap["until_ms"].is_null(), "never reconnected: {journal}");

    let (code, journal) = env.run(&args, &[("FAKE_SSH_EXIT_AFTER", "3")]);
    assert_eq!(code, 1, "the remote command's code");
    assert_eq!(journal["state"], "exited", "{journal}");
    assert_eq!(journal["exit_code"], 1, "{journal}");
}

#[test]
fn unsafe_arguments_are_refused_before_any_connection() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    for args in [
        vec!["-oProxyCommand=calc", "--file", "/var/log/a.log"],
        vec!["box", "--file", "var/log/a.log"],
        vec!["box", "--file", "/var/log/$(id).log"],
        vec!["box", "--file", "/var/log/it's.log"],
        vec!["box", "--journal", "--unit=-x"],
        vec!["box", "--file", "/var/log/a.log", "--journal"],
        vec!["box"],
    ] {
        let mut argv = vec!["live", "ssh"];
        argv.extend(&args);
        argv.extend(["--ssh", ssh.as_str()]);
        let out = env.command(&argv, &[]).output().unwrap();
        assert_ne!(out.status.code(), Some(0), "{args:?}");
        assert!(!env.argv.exists(), "{args:?} reached ssh");
    }
    let sessions = std::fs::read_dir(env.home.join("live"))
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(sessions, 0);
}

/// The real script through `sh`, with the system's `tail`: a stop ends `tail` through the
/// end of stdin, and no `tail` of the session is left.
#[cfg(unix)]
#[test]
fn the_remote_script_ends_tail_on_stop() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    let log = env.project.join("app.log");
    std::fs::write(&log, "").unwrap();
    let path = log.to_string_lossy().into_owned();
    let (child, session) = env.start(
        &[
            "live",
            "ssh",
            "box",
            "--file",
            &path,
            "--ssh",
            &ssh,
            "--duration",
            "60s",
            "--json",
        ],
        &[("FAKE_SSH_SHELL", "1")],
    );
    // `tail` starts at the end: lines are appended until some arrive.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut i = 0;
    loop {
        append(&log, &logcat_lines(i % 60, 1));
        i += 1;
        if env.status(&session)["written"].as_u64().unwrap_or(0) > 0 {
            break;
        }
        assert!(Instant::now() < deadline, "tail never delivered a line");
        std::thread::sleep(Duration::from_millis(100));
    }
    let (code, _) = env.logscope(&["live", "stop", &session]);
    assert_eq!(code, 0);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let journal = json_of(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(journal["state"], "stopped", "{journal}");
    assert_eq!(journal["exit_code"], 143, "{journal}");
    assert!(env.kept(&journal).ends_with('\n'));
    if let Ok(procs) = std::fs::read_dir("/proc") {
        for p in procs.flatten() {
            let cmdline = std::fs::read(p.path().join("cmdline")).unwrap_or_default();
            assert!(
                !String::from_utf8_lossy(&cmdline).contains(&path),
                "a process still follows {path}"
            );
        }
    }
}

#[test]
fn a_lost_journal_resumes_after_its_last_entry() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    // Lost after 8 entries; the first attempt to reconnect is refused; lost again after 8
    // more; then the last 4 entries.
    let (child, session) = env.start(
        &[
            "live",
            "ssh",
            "box",
            "--journal",
            "--ssh",
            &ssh,
            "--duration",
            "60s",
            "--json",
        ],
        &[("FAKE_SSH_DROP_AFTER", "8"), ("FAKE_SSH_REFUSE", "2")],
    );
    let status = env.wait_status(&session, |s| {
        s["state"] == "running" && env.kept(s).lines().count() == 20
    });
    // Each entry once, in order.
    for (i, line) in env.kept(&status).lines().enumerate() {
        assert!(
            line.contains(&format!("\"__CURSOR\":\"s=1a2b;i={i:x};b=3c\"")),
            "{i}: {line}"
        );
    }
    assert_eq!(status["connections"], 4, "{status}");
    let gaps = status["gaps"].as_array().unwrap();
    assert_eq!(gaps.len(), 2, "{status}");
    for gap in gaps {
        assert_eq!(gap["kind"], "disconnected", "{status}");
        assert!(gap["until_ms"].is_i64(), "{status}");
        assert!(
            gap["detail"]
                .as_str()
                .unwrap()
                .contains("the journal resumes after the last entry received"),
            "{status}"
        );
    }
    let calls: Vec<String> = std::fs::read_to_string(&env.argv)
        .unwrap()
        .lines()
        .filter(|l| !l.ends_with(PROBE))
        .map(str::to_owned)
        .collect();
    assert!(calls[0].contains("--since=now"), "{calls:?}");
    assert!(
        calls[2].contains("--after-cursor=\"s=1a2b;i=7;b=3c\""),
        "{calls:?}"
    );
    assert!(
        calls[3].contains("--after-cursor=\"s=1a2b;i=f;b=3c\""),
        "{calls:?}"
    );

    let (code, _) = env.logscope(&["live", "stop", &session]);
    assert_eq!(code, 0);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        json_of(&String::from_utf8_lossy(&out.stdout))["state"],
        "stopped"
    );
}

#[test]
fn a_lost_file_is_followed_again_from_its_end() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    let dir = env.project.join("remote/var/log");
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("app.log");
    std::fs::write(&log, "").unwrap();
    let (child, session) = env.start(
        &[
            "live",
            "ssh",
            "box",
            "--file",
            "/var/log/app.log",
            "--ssh",
            &ssh,
            "--duration",
            "60s",
            "--json",
        ],
        &[("FAKE_SSH_DROP_AFTER", "4")],
    );
    env.wait_logged("opened");
    let first = logcat_lines(0, 4);
    append(&log, &first);
    // The connection is lost after these lines; the file is opened again at its end.
    let deadline = Instant::now() + Duration::from_secs(20);
    while env.logged("opened") < 2 {
        assert!(Instant::now() < deadline, "not reconnected");
        std::thread::sleep(Duration::from_millis(20));
    }
    let second = logcat_lines(10, 3);
    append(&log, &second);
    let status = env.wait_status(&session, |s| s["written"] == first.len() + second.len());
    assert_eq!(env.kept(&status), format!("{first}{second}"));
    assert_eq!(status["state"], "running", "{status}");
    let gap = &status["gaps"][0];
    assert_eq!(gap["kind"], "disconnected", "{status}");
    assert_eq!(gap["offset"], first.len(), "{status}");
    assert!(gap["until_ms"].is_i64(), "{status}");
    assert!(
        gap["detail"]
            .as_str()
            .unwrap()
            .contains("followed again from its end"),
        "{status}"
    );

    let (code, _) = env.logscope(&["live", "stop", &session]);
    assert_eq!(code, 0);
    assert_eq!(child.wait_with_output().unwrap().status.code(), Some(0));
}

/// The host's clock is probed once and recorded; `merge` then aligns the remote journal on a
/// local one with it, though both carry UTC times.
#[test]
fn the_host_clock_is_probed_and_aligns_merges() {
    let (Some(ssh), Some(journalctl)) = (fixture("fake-ssh"), fixture("fake-journalctl")) else {
        return;
    };
    let env = Env::new();
    // The same 20 entries, on this machine and on a host whose clock is 90 s ahead.
    let (local, local_session) = env.start(
        &[
            "live",
            "journal",
            "--journalctl",
            &journalctl,
            "--duration",
            "60s",
            "--json",
        ],
        &[],
    );
    let (remote, remote_session) = env.start(
        &[
            "live",
            "ssh",
            "box",
            "--journal",
            "--ssh",
            &ssh,
            "--duration",
            "60s",
            "--json",
        ],
        &[("FAKE_SSH_CLOCK_MS", "90000"), ("FAKE_SSH_ZONE", "+0100")],
    );
    let mut segments = Vec::new();
    for session in [&local_session, &remote_session] {
        env.wait_status(session, |s| {
            s["segments"]
                .as_array()
                .is_some_and(|segments| !segments.is_empty())
                && env.kept(s).lines().count() == 20
        });
        let (code, out) = env.logscope(&["live", "snapshot", session, "--json"]);
        assert_eq!(code, 0, "{out}");
        segments.push(
            json_of(&out)["data"][0]["source"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let status = env.status(&remote_session);
    let conditions = &status["conditions"];
    let offset: i64 = conditions["clock_offset_ms"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let uncertainty: i64 = conditions["clock_uncertainty_ms"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((offset - 90_000).abs() <= uncertainty + 50, "{conditions}");
    assert_eq!(conditions["clock_utc_offset"], "+0100", "{conditions}");

    let (code, out) = env.logscope(&["merge", &segments[0], &segments[1], "--json"]);
    assert_eq!(code, 0, "{out}");
    let merged = json_of(&out);
    let alignment = &merged["sources"][1]["alignment"];
    assert_eq!(alignment["method"], "host_clock", "{merged}");
    let aligned = alignment["offset_ns"].as_f64().unwrap() / 1e6;
    assert!((aligned + offset as f64).abs() < 1.0, "{merged}");

    for (child, session) in [(local, local_session), (remote, remote_session)] {
        let (code, _) = env.logscope(&["live", "stop", &session]);
        assert_eq!(code, 0);
        assert_eq!(child.wait_with_output().unwrap().status.code(), Some(0));
    }
}

/// A source declared in the user configuration starts by its name, as `live ssh` would; an
/// unknown name lists the declared ones and starts nothing.
#[test]
fn a_named_source_starts_from_the_user_configuration() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    std::fs::create_dir_all(&env.home).unwrap();
    let config = env.home.join("config.toml");
    std::fs::write(
        &config,
        "[[live.sources]]\nname = \"api\"\nssh = \"admin@box-1\"\nfile = \"/var/log/app/app.log\"\nformat = \"logcat\"\n\n[[live.sources]]\nname = \"worker\"\nssh = \"box\"\njournal = true\nunit = \"worker.service\"\n",
    )
    .unwrap();
    let config = config.to_string_lossy().into_owned();
    let vars = [("LOGSCOPE_CONFIG", config.as_str())];
    let dir = env.project.join("remote/var/log/app");
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("app.log");
    std::fs::write(&log, "").unwrap();

    let (child, session) = env.start(
        &[
            "live",
            "source",
            "api",
            "--ssh",
            &ssh,
            "--duration",
            "60s",
            "--json",
        ],
        &vars,
    );
    env.wait_logged("opened");
    let lines = logcat_lines(0, 4);
    append(&log, &lines);
    let status = env.wait_status(&session, |s| s["written"] == lines.len());
    assert_eq!(status["host"], "admin@box-1", "{status}");
    assert_eq!(status["format"], "logcat", "{status}");
    assert_eq!(status["conditions"]["live_source"], "api", "{status}");
    let (code, _) = env.logscope(&["live", "stop", &session]);
    assert_eq!(code, 0);
    assert_eq!(child.wait_with_output().unwrap().status.code(), Some(0));
    let follow = format!(
        "{OPTIONS}\tadmin@box-1\t{}",
        script("tail -F -n 0 -- \"/var/log/app/app.log\"")
    );
    assert!(
        std::fs::read_to_string(&env.argv)
            .unwrap()
            .lines()
            .any(|l| l == follow),
        "{follow}"
    );

    let calls = std::fs::read_to_string(&env.argv).unwrap();
    let out = env
        .command(&["live", "source", "nope", "--ssh", &ssh], &vars)
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("declared: api, worker"), "{stderr}");
    assert_eq!(std::fs::read_to_string(&env.argv).unwrap(), calls);
}

fn mcp_tool_names(server: &mut McpChild) -> Vec<String> {
    server.send(&json!({"jsonrpc": "2.0", "id": 7, "method": "tools/list"}));
    server.response(7)["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

/// `source_live` is listed only when the user enables it, starts a declared source by its
/// name and never takes a host, a path or a program from the client.
#[test]
fn mcp_starts_named_sources_only() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    std::fs::create_dir_all(&env.home).unwrap();
    let sources = "[[live.sources]]\nname = \"api\"\nssh = \"admin@box-1\"\nfile = \"/var/log/app/app.log\"\nformat = \"logcat\"\n\n[[live.sources]]\nname = \"worker\"\nssh = \"box\"\njournal = true\n";
    let config = env.home.join("config.toml");
    std::fs::write(&config, sources).unwrap();
    let root = env.project.join("remote");
    let vars = [
        ("FAKE_SSH_LOG", env.argv.as_os_str()),
        ("FAKE_SSH_ROOT", root.as_os_str()),
    ];
    // Declared sources alone do not list the tool.
    let mut server = McpChild::spawn_env(Some(&env.project), Some(&env.home), Some(&config), &vars);
    server.initialize();
    assert!(!mcp_tool_names(&mut server).contains(&"source_live".to_owned()));
    assert!(server.close().success());

    std::fs::write(
        &config,
        format!(
            "[ssh]\nprogram = '{ssh}'\n\n[live]\nmcp_tool = true\nmax_duration_secs = 120\n\n[[redaction.rules]]\nname = \"internal_host\"\npattern = 'box-1'\n\n{sources}"
        ),
    )
    .unwrap();
    let dir = root.join("var/log/app");
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("app.log");
    std::fs::write(&log, "").unwrap();
    let mut server = McpChild::spawn_env(Some(&env.project), Some(&env.home), Some(&config), &vars);
    let init = server.initialize();
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("source_live")
    );
    assert!(mcp_tool_names(&mut server).contains(&"source_live".to_owned()));
    let (open, _) = server.ok("open_investigation", json!({"sources": []}));
    let inv = open["investigation_id"].as_str().unwrap().to_owned();

    // The client cannot name a host, a path or a program, and only declared names start.
    for extra in [
        json!({"host": "evil"}),
        json!({"file": "/etc/shadow"}),
        json!({"program": "sh"}),
    ] {
        let mut args = json!({"investigation_id": inv, "action": "start", "source": "api"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (is_error, text, _) = server.call("source_live", args);
        assert!(is_error, "{text}");
    }
    assert_eq!(
        server.err(
            "source_live",
            json!({"investigation_id": inv, "action": "start", "source": "nope"})
        ),
        "NOT_FOUND"
    );
    assert!(
        !env.argv.exists(),
        "ssh ran before a declared source was named"
    );

    let (listed, _) = server.ok(
        "source_live",
        json!({"investigation_id": inv, "action": "sources"}),
    );
    assert_eq!(
        listed["data"],
        json!([{"name": "api", "kind": "file"}, {"name": "worker", "kind": "journal"}]),
        "{listed}"
    );

    let (started, _) = server.ok(
        "source_live",
        json!({"investigation_id": inv, "action": "start", "source": "api", "duration_secs": 999}),
    );
    assert_eq!(started["duration_secs"], 120, "{started}");
    assert!(started["warnings"][0].as_str().unwrap().contains("capped"));
    let session = started["data"][0]["session"].as_str().unwrap().to_owned();
    env.wait_logged("opened");
    let lines = logcat_lines(0, 4);
    append(&log, &lines);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (status, _) = server.ok(
            "source_live",
            json!({"investigation_id": inv, "action": "status", "session": session}),
        );
        if status["data"][0]["written"] == lines.len() {
            assert_eq!(status["data"][0]["source"], "ssh", "{status}");
            assert!(!status.to_string().contains("box-1"), "{status}");
            break;
        }
        assert!(Instant::now() < deadline, "{status}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let (marked, _) = server.ok(
        "source_live",
        json!({"investigation_id": inv, "action": "mark", "session": session, "label": "tap play"}),
    );
    assert_eq!(
        marked["data"][0]["markers"][0]["label"], "tap play",
        "{marked}"
    );

    let (snapshot, _) = server.ok(
        "source_live",
        json!({"investigation_id": inv, "action": "snapshot", "session": session}),
    );
    assert_eq!(snapshot["conditions"]["live_source"], "api", "{snapshot}");
    assert!(snapshot.get("serial").is_none(), "{snapshot}");
    let segment = snapshot["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "segment")
        .unwrap()
        .clone();
    assert_eq!(segment["events"], 4, "{snapshot}");

    let (stopped, _) = server.ok(
        "source_live",
        json!({"investigation_id": inv, "action": "stop", "session": session}),
    );
    assert_eq!(stopped["data"][0]["state"], "stopped", "{stopped}");
    assert!(server.close().success());
    let follow = format!(
        "{OPTIONS}\tadmin@box-1\t{}",
        script("tail -F -n 0 -- \"/var/log/app/app.log\"")
    );
    let calls = std::fs::read_to_string(&env.argv).unwrap();
    assert!(calls.lines().any(|l| l == follow), "{calls}");
}

/// `tail -F` follows the remote path across a rotation and a truncation: every line arrives
/// once, in order, on one connection and without a gap; `tail`'s notices stay in
/// `stderr.log`, out of the segments.
#[test]
fn a_remote_file_is_followed_across_rotation_and_truncation() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    let dir = env.project.join("remote/var/log/app");
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("app.log");
    std::fs::write(&log, "").unwrap();
    let (child, session) = env.start(
        &[
            "live",
            "ssh",
            "box",
            "--file",
            "/var/log/app/app.log",
            "--format",
            "logcat",
            "--ssh",
            &ssh,
            "--duration",
            "60s",
            "--json",
        ],
        &[],
    );
    env.wait_logged("opened");
    let mut expected = logcat_lines(0, 6);
    append(&log, &expected);
    env.wait_status(&session, |s| s["written"] == expected.len());

    // Rotated: the old file moves away and a new, smaller one takes its path.
    std::fs::rename(&log, dir.join("app.log.1")).unwrap();
    let rotated = logcat_lines(6, 2);
    std::fs::write(&log, &rotated).unwrap();
    expected.push_str(&rotated);
    env.wait_status(&session, |s| s["written"] == expected.len());

    // Truncated in place, then written again.
    std::fs::write(&log, "").unwrap();
    let after = logcat_lines(8, 1);
    append(&log, &after);
    expected.push_str(&after);
    let status = env.wait_status(&session, |s| s["written"] == expected.len());
    assert_eq!(env.kept(&status), expected);
    assert_eq!(status["connections"], 1, "{status}");
    assert_eq!(status["gaps"], serde_json::json!([]), "{status}");

    let (code, _) = env.logscope(&["live", "stop", &session]);
    assert_eq!(code, 0);
    assert_eq!(child.wait_with_output().unwrap().status.code(), Some(0));
    let stderr =
        std::fs::read_to_string(env.home.join("live").join(&session).join("stderr.log")).unwrap();
    assert!(stderr.contains("has been replaced"), "{stderr}");
    assert!(stderr.contains("file truncated"), "{stderr}");
}

/// A refused authentication fails at once: no password prompt (`BatchMode=yes` on every
/// call), no retry, the clock left unknown, and OpenSSH's message kept in `stderr.log`.
#[test]
fn a_refused_authentication_fails_without_a_prompt_or_a_retry() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    let (code, journal) = env.run(
        &[
            "live",
            "ssh",
            "admin@box-1",
            "--file",
            "/var/log/app/app.log",
            "--ssh",
            &ssh,
            "--json",
        ],
        &[("FAKE_SSH_DENY", "1")],
    );
    assert_eq!(code, 1);
    assert_eq!(journal["state"], "failed", "{journal}");
    assert_eq!(journal["exit_code"], 255, "{journal}");
    assert_eq!(journal["connections"], 1, "{journal}");
    assert_eq!(
        journal["conditions"]["clock_offset_ms"], "unknown",
        "{journal}"
    );
    let calls = std::fs::read_to_string(&env.argv).unwrap();
    assert_eq!(
        calls.lines().count(),
        2,
        "the probe and one connection: {calls}"
    );
    assert!(
        calls
            .lines()
            .all(|l| l.starts_with(&format!("{OPTIONS}\tadmin@box-1\t"))),
        "{calls}"
    );
    let session = journal["session"].as_str().unwrap();
    let stderr =
        std::fs::read_to_string(env.home.join("live").join(session).join("stderr.log")).unwrap();
    assert!(
        stderr.contains("Permission denied (publickey)."),
        "{stderr}"
    );
}

/// Named sources come from the user configuration only: a project cannot declare one.
#[test]
fn a_project_cannot_declare_a_named_source() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    let declared = "[[live.sources]]\nname = \"api\"\nssh = \"box\"\njournal = true\n";
    for path in [".logscope/config.toml", "logscope.toml"] {
        let file = env.project.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, declared).unwrap();
    }
    let source = |env: &Env| {
        let out = env
            .command(&["live", "source", "api", "--ssh", &ssh], &[])
            .output()
            .unwrap();
        assert_ne!(out.status.code(), Some(0));
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let stderr = source(&env);
    assert!(stderr.contains("no live source `api`"), "{stderr}");
    // The one project file LogScope reads holds redaction rules only.
    std::fs::write(env.project.join(".logscope/redaction.toml"), declared).unwrap();
    let stderr = source(&env);
    assert!(stderr.contains("unknown field `live`"), "{stderr}");
    assert!(!env.argv.exists(), "ssh ran");
}

/// A host the user's redaction rules mask never appears in the outputs of a session: not in
/// its first line, its status, the reason it ended, its gaps or its snapshot.
#[test]
fn the_host_is_redacted_in_every_output() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    std::fs::create_dir_all(&env.home).unwrap();
    let config = env.home.join("config.toml");
    std::fs::write(
        &config,
        "[[redaction.rules]]\nname = \"internal_host\"\npattern = '\\b[a-z0-9-]+\\.corp\\.example\\b'\n\n[[live.sources]]\nname = \"db\"\nssh = \"admin@db-1.corp.example\"\njournal = true\n",
    )
    .unwrap();
    let config = config.to_string_lossy().into_owned();
    let out = env
        .command(
            &[
                "live",
                "source",
                "db",
                "--ssh",
                &ssh,
                "--reconnect-timeout",
                "2s",
                "--json",
            ],
            &[
                ("LOGSCOPE_CONFIG", config.as_str()),
                ("FAKE_SSH_DROP_AFTER", "3"),
                ("FAKE_SSH_REFUSE_FROM", "2"),
            ],
        )
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let journal = json_of(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(journal["state"], "device_lost", "{journal}");
    let session = journal["session"].as_str().unwrap().to_owned();
    let mut outputs = vec![
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ];
    for args in [
        vec!["live", "status", &session],
        vec!["live", "status", &session, "--json"],
        vec!["live", "snapshot", &session],
        vec!["live", "snapshot", &session, "--json"],
    ] {
        let out = env
            .command(&args, &[("LOGSCOPE_CONFIG", config.as_str())])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        outputs.push(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let all = outputs.join("\n");
    assert!(all.contains("was lost"), "{all}");
    assert!(all.contains("disconnected"), "{all}");
    assert!(!all.contains("corp.example"), "{all}");
    // The ssh calls themselves name the real host.
    assert!(
        std::fs::read_to_string(&env.argv)
            .unwrap()
            .contains("admin@db-1.corp.example")
    );
}

/// A session that fails on its spool (a segment that cannot be created) records why, and
/// stops its `ssh` while the MCP server that started it goes on.
#[test]
fn a_failed_session_stops_its_ssh_in_the_server() {
    let Some(ssh) = fixture("fake-ssh") else {
        return;
    };
    let env = Env::new();
    std::fs::create_dir_all(&env.home).unwrap();
    let config = env.home.join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[ssh]\nprogram = '{ssh}'\n\n[live]\nmcp_tool = true\n\n[[live.sources]]\nname = \"api\"\nssh = \"box\"\nfile = \"/var/log/app.log\"\nformat = \"logcat\"\n"
        ),
    )
    .unwrap();
    let root = env.project.join("remote");
    std::fs::create_dir_all(root.join("var/log")).unwrap();
    let log = root.join("var/log/app.log");
    std::fs::write(&log, "").unwrap();
    let ended = env.project.join("ended.txt");
    let vars = [
        ("FAKE_SSH_LOG", env.argv.as_os_str()),
        ("FAKE_SSH_ROOT", root.as_os_str()),
        ("FAKE_SSH_ENDED", ended.as_os_str()),
    ];
    let mut server = McpChild::spawn_env(Some(&env.project), Some(&env.home), Some(&config), &vars);
    server.initialize();
    let (open, _) = server.ok("open_investigation", json!({"sources": []}));
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    let (started, _) = server.ok(
        "source_live",
        json!({"investigation_id": inv, "action": "start", "source": "api"}),
    );
    let session = started["data"][0]["session"].as_str().unwrap().to_owned();
    env.wait_logged("opened");
    // Segments are 16 MiB here: the second one's name is taken before the first fills up.
    std::fs::create_dir(env.home.join("live").join(&session).join("seg-000002.log")).unwrap();
    let status = |server: &mut McpChild| {
        server
            .ok(
                "source_live",
                json!({"investigation_id": inv, "action": "status", "session": session}),
            )
            .0["data"][0]
            .clone()
    };
    let line = logcat_lines(0, 1);
    let big = line.repeat((17 << 20) / line.len() + 1);
    append(&log, &big);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let s = status(&mut server);
        if s["state"] == "failed" {
            assert!(
                s["end_reason"]
                    .as_str()
                    .is_some_and(|r| r.contains("seg-000002.log")),
                "{s}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "{s}");
        std::thread::sleep(Duration::from_millis(100));
    }
    // The server is still running, and `ssh` was told to stop.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !std::fs::read_to_string(&ended).is_ok_and(|t| t.contains("ended")) {
        assert!(Instant::now() < deadline, "ssh still running");
        std::thread::sleep(Duration::from_millis(50));
    }
    let (open, _) = server.ok("open_investigation", json!({"sources": []}));
    assert!(open["investigation_id"].is_string());
    assert!(server.close().success());
}
