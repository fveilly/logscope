//! M13: `logscope purge` lists, then removes, only what LogScope created in its state
//! directory; it refuses while a live session runs and works with a broken configuration.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::Value;

struct Env {
    _root: tempfile::TempDir,
    project: PathBuf,
    home: PathBuf,
    config: PathBuf,
}

impl Env {
    fn new() -> Env {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let home = root.path().join("home");
        std::fs::create_dir_all(&project).unwrap();
        let config = root.path().join("config.toml");
        Env {
            project,
            home,
            config,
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
            .env("LOGSCOPE_CONFIG", &self.config)
            .env("LOGSCOPE_PROFILES_DIR", self.home.join("no-profiles"));
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok_json(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(stdout.trim()).unwrap()
    }

    /// Names in the state directory, sorted.
    fn entries(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.home)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A capture, an index and a finished live session.
    fn populate(&self) {
        let echo: &[&str] = if cfg!(windows) {
            &["run", "--", "cmd", "/C", "echo", "hello"]
        } else {
            &["run", "--", "sh", "-c", "echo hello"]
        };
        assert_eq!(self.run(echo).status.code(), Some(0));
        let log = self.project.join("app.log");
        std::fs::write(&log, "2026-12-07 10:00:00 INFO app: started\n").unwrap();
        assert_eq!(self.run(&["overview", "app.log"]).status.code(), Some(0));
        let (mut child, session) = self.start_session();
        self.stop(&mut child, &session);
    }

    fn start_session(&self) -> (std::process::Child, String) {
        let mut child = self
            .command(&["live", "file", "app.log", "--duration", "60s", "--json"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut first = String::new();
        BufReader::new(child.stderr.take().unwrap())
            .read_line(&mut first)
            .unwrap();
        let session = first
            .split_whitespace()
            .find(|w| w.starts_with("live_"))
            .unwrap_or_else(|| panic!("{first}"))
            .to_owned();
        (child, session)
    }

    fn stop(&self, child: &mut std::process::Child, session: &str) {
        assert_eq!(self.run(&["live", "stop", session]).status.code(), Some(0));
        assert!(child.wait().unwrap().success());
    }
}

#[test]
fn purge_lists_then_removes_only_what_logscope_created() {
    let env = Env::new();
    env.populate();
    std::fs::write(env.home.join("notes.txt"), "mine").unwrap();
    for name in ["captures", "index", "live", "registry.sqlite3"] {
        assert!(env.entries().contains(&name.to_owned()), "{name}");
    }
    let before = env.entries();

    // Without --yes, nothing goes.
    let out = env.run(&["purge"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("would remove: captures ("), "{text}");
    assert!(
        text.contains("kept (not created by logscope): notes.txt"),
        "{text}"
    );
    assert!(text.contains("logscope purge --yes"), "{text}");
    let plan = env.ok_json(&["purge", "--json"]);
    assert_eq!(plan["removed"], false);
    assert_eq!(plan["kept"], serde_json::json!(["notes.txt"]));
    let listed: Vec<&str> = plan["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    let expected: Vec<&str> = before
        .iter()
        .map(String::as_str)
        .filter(|n| *n != "notes.txt")
        .collect();
    assert_eq!(listed, expected);
    assert!(plan["bytes"].as_u64().unwrap() > 0);
    assert_eq!(env.entries(), before);

    // A running session is stopped first, by the user.
    let (mut child, session) = env.start_session();
    let out = env.run(&["purge", "--yes"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(10), "{stderr}");
    assert!(stderr.contains(&session), "{stderr}");
    assert!(env.entries().contains(&"live".to_owned()));
    env.stop(&mut child, &session);

    let done = env.ok_json(&["purge", "--yes", "--json"]);
    assert_eq!(done["removed"], true);
    assert_eq!(done["state_dir_removed"], false);
    assert_eq!(env.entries(), ["notes.txt"]);

    // Once only LogScope's entries were there, the state directory goes too.
    std::fs::remove_file(env.home.join("notes.txt")).unwrap();
    env.populate();
    let done = env.ok_json(&["purge", "--yes", "--json"]);
    assert_eq!(done["state_dir_removed"], true);
    assert!(!env.home.exists());
    let out = env.run(&["purge"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("would remove: nothing"));
}

#[test]
fn purge_works_with_a_broken_configuration() {
    let env = Env::new();
    env.populate();
    std::fs::write(&env.config, "this is [not toml").unwrap();
    assert_ne!(env.run(&["overview", "app.log"]).status.code(), Some(0));
    let done = env.ok_json(&["purge", "--yes", "--json"]);
    assert_eq!(done["state_dir_removed"], true);
    assert!(!env.home.exists());
    // The configuration is the user's: never removed.
    assert!(env.config.exists());
}
