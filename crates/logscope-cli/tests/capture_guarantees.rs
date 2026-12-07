//! M13 capture guarantees through the binaries (spec section 16, M13): permissions, exit
//! status preservation, retention, fallback and absence of double execution. The host side
//! (whether Claude Code applies the hook answers) needs a live run; see
//! docs/compatibility.md.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

struct Env {
    root: tempfile::TempDir,
    project: PathBuf,
    home: PathBuf,
    config: PathBuf,
}

impl Env {
    fn new(config: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let home = root.path().join("home");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(root.path().join("claude-user")).unwrap();
        let config_path = root.path().join("config.toml");
        std::fs::write(&config_path, config).unwrap();
        Env {
            project,
            home,
            config: config_path,
            root,
        }
    }

    /// `logscope` in `project`, with `fixture-cmd` first on `PATH`.
    fn command(&self, project: &Path, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_logscope"));
        c.args(args)
            .current_dir(project)
            .env("CLAUDE_PROJECT_DIR", project)
            // Never the real user's Claude Code settings.
            .env("CLAUDE_CONFIG_DIR", self.root.path().join("claude-user"))
            .env("LOGSCOPE_HOME", &self.home)
            .env("LOGSCOPE_CONFIG", &self.config)
            .env("LOGSCOPE_PROFILES_DIR", self.home.join("no-profiles"));
        if let Some(fixture) = fixture() {
            let mut paths = vec![fixture.parent().unwrap().to_path_buf()];
            paths.extend(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            ));
            c.env("PATH", std::env::join_paths(paths).unwrap());
        }
        c
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        let out = self.command(&self.project, args).output().unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    }

    /// `logscope hook <event>` with `input` on stdin: (exit code, stdout).
    fn hook(&self, event: &str, input: &[u8]) -> (i32, String) {
        let mut child = self
            .command(&self.project, &["hook", event])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    }

    /// Executions recorded by `fixture-cmd count --file runs.txt`.
    fn runs(&self) -> usize {
        std::fs::read_to_string(self.project.join("runs.txt"))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }
}

fn pre(command: &str, permission_mode: &str, background: bool) -> Value {
    json!({
        "session_id": "sess-1",
        "transcript_path": "/dev/null",
        "cwd": ".",
        "permission_mode": permission_mode,
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_use_id": "toolu_1",
        "tool_input": {"command": command, "description": "tests", "timeout": 120000, "run_in_background": background}
    })
}

fn post(command: &str, stdout: &str) -> Value {
    json!({
        "session_id": "sess-1",
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_use_id": "toolu_1",
        "tool_input": {"command": command, "description": "tests"},
        "tool_response": {"stdout": stdout, "stderr": "", "interrupted": false, "isImage": false}
    })
}

const WRAP_COUNT: &str = "[capture]\ntransparent_mode = \"wrap\"\n[[capture.wrap_candidates]]\nprogram = \"fixture-cmd\"\nargs_prefix = [\"count\"]\n";

fn big_output() -> String {
    (0..400)
        .map(|i| {
            format!(
                "11-30 10:00:{:02}.000  100  200 I Worker: step {i}\n",
                i % 60
            )
        })
        .collect()
}

/// A wrapped command runs once, keeps its exit code, and no hook runs it again: neither
/// the success nor the failure handler, nor `observe` on its output.
#[test]
fn wrapped_commands_run_once_and_keep_their_exit_code() {
    if fixture().is_none() {
        return;
    }
    let e = Env::new(WRAP_COUNT);
    for (n, code) in [0u8, 3, 101, 255].into_iter().enumerate() {
        let original = format!("fixture-cmd count --file runs.txt --code {code}");
        let (status, stdout) = e.hook(
            "pre-tool-use",
            pre(&original, "default", false).to_string().as_bytes(),
        );
        assert_eq!(status, 0);
        let answer: Value = serde_json::from_str(stdout.trim()).unwrap();
        let rewritten = answer["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(rewritten, format!("logscope run -- {original}"));

        // What Bash runs: the rewritten words (no shell syntax by construction).
        let words: Vec<&str> = rewritten.split(' ').collect();
        let (status, preview) = e.run(&words[1..]);
        assert_eq!(status, i32::from(code), "exit status kept: {preview}");
        assert_eq!(e.runs(), n + 1, "one execution per call");

        let event = if code == 0 {
            post(&rewritten, &preview)
        } else {
            json!({
                "session_id": "sess-1",
                "hook_event_name": "PostToolUseFailure",
                "tool_name": "Bash",
                "tool_use_id": "toolu_1",
                "tool_input": {"command": rewritten},
                "error": format!("Exit code {code}\n{preview}"),
            })
        };
        let name = if code == 0 {
            "post-tool-use"
        } else {
            "post-tool-use-failure"
        };
        let (status, _) = e.hook(name, event.to_string().as_bytes());
        assert_eq!(status, 0);
        assert_eq!(e.runs(), n + 1, "{name} does not run the command again");
    }

    // `observe` imports an output; it never runs the command that produced it.
    std::fs::write(&e.config, "[capture]\ntransparent_mode = \"observe\"\n").unwrap();
    let (status, stdout) = e.hook(
        "post-tool-use",
        post("fixture-cmd count --file runs.txt", &big_output())
            .to_string()
            .as_bytes(),
    );
    assert_eq!(status, 0);
    assert!(stdout.contains("updatedToolOutput"), "{stdout}");
    assert_eq!(e.runs(), 4);
}

/// A wrapper that cannot record the capture fails before the launch: the command does not
/// run, so running it natively afterwards is not a second execution.
#[test]
fn a_wrapper_that_cannot_capture_does_not_run_the_command() {
    if fixture().is_none() {
        return;
    }
    let e = Env::new("");
    // The state directory is a file: nothing can be recorded.
    std::fs::write(&e.home, "not a directory").unwrap();
    let (status, stdout) = e.run(&["run", "--", "fixture-cmd", "count", "--file", "runs.txt"]);
    assert_ne!(status, 0, "{stdout}");
    assert_eq!(e.runs(), 0, "the command must not run");
}

/// Hooks never block (exit 2) and never take a permission decision. Whatever the input or
/// the state, they either answer one JSON object, answer nothing, or fail without effect
/// (exit 1, empty stdout), and the host then keeps the original command and output.
#[test]
fn hooks_never_block_and_fall_back_to_the_original() {
    let malformed: [&[u8]; 6] = [
        b"",
        b"not json",
        b"[1, 2]",
        b"{\"tool_name\": \"Bash\"}",
        b"{\"tool_name\": \"Bash\", \"tool_input\": {\"command\": 42}}",
        b"\xff\xfe invalid utf-8",
    ];
    for config in [
        "",
        "[capture]\ntransparent_mode = \"observe\"\n",
        WRAP_COUNT,
        "[capture]\ntransparent_mode = \"bogus\"\n",
    ] {
        let e = Env::new(config);
        for event in ["pre-tool-use", "post-tool-use", "post-tool-use-failure"] {
            for input in malformed {
                let (status, stdout) = e.hook(event, input);
                assert!(matches!(status, 0 | 1), "{config:?} {event}: exit {status}");
                if status == 1 {
                    assert!(stdout.is_empty(), "{stdout}");
                }
                if !stdout.trim().is_empty() {
                    let a: Value = serde_json::from_str(stdout.trim()).unwrap();
                    assert!(
                        a["hookSpecificOutput"].get("permissionDecision").is_none(),
                        "{a}"
                    );
                }
            }
        }
    }

    // `observe` with an unusable state directory leaves the output untouched.
    let e = Env::new("[capture]\ntransparent_mode = \"observe\"\n");
    std::fs::write(&e.home, "not a directory").unwrap();
    let (status, stdout) = e.hook(
        "post-tool-use",
        post("adb logcat -d", &big_output()).to_string().as_bytes(),
    );
    assert_eq!((status, stdout.as_str()), (1, ""));
}

/// `wrap` leaves alone the calls whose permission review could differ from the rewritten
/// command: auto mode, background runs, and commands under a deny or ask rule. A rewrite
/// keeps every other field and never decides on permissions.
#[test]
fn wrap_defers_to_the_permission_system() {
    let e = Env::new(WRAP_COUNT);
    let command = "fixture-cmd count --file runs.txt";
    for input in [pre(command, "auto", false), pre(command, "default", true)] {
        let (status, stdout) = e.hook("pre-tool-use", input.to_string().as_bytes());
        assert_eq!((status, stdout.as_str()), (0, ""), "{input}");
    }
    for mode in ["default", "acceptEdits", "plan", "bypassPermissions"] {
        let (status, stdout) = e.hook(
            "pre-tool-use",
            pre(command, mode, false).to_string().as_bytes(),
        );
        assert_eq!(status, 0);
        let a: Value = serde_json::from_str(stdout.trim()).unwrap();
        let o = &a["hookSpecificOutput"];
        assert!(o.get("permissionDecision").is_none(), "{a}");
        assert_eq!(o["updatedInput"]["description"], "tests");
        assert_eq!(o["updatedInput"]["timeout"], 120_000);
    }
    let rules = e.project.join(".claude");
    std::fs::create_dir_all(&rules).unwrap();
    for rule in [
        r#"{"permissions": {"deny": ["Bash(fixture-cmd count:*)"]}}"#,
        r#"{"permissions": {"ask": ["Bash(fixture-cmd *)"]}}"#,
        r#"{"permissions": {"deny": ["Bash"]}}"#,
    ] {
        std::fs::write(rules.join("settings.json"), rule).unwrap();
        let (status, stdout) = e.hook(
            "pre-tool-use",
            pre(command, "default", false).to_string().as_bytes(),
        );
        assert_eq!((status, stdout.as_str()), (0, ""), "{rule}");
    }
    assert_eq!(e.runs(), 0, "a hook never runs the command");
}

/// Captures older than `[capture] retention_days` are deleted, spool included, when the
/// next capture of the same project starts; other projects and recent captures are kept,
/// and `retention_days = 0` keeps everything.
#[test]
fn old_captures_are_purged_at_the_next_run() {
    if fixture().is_none() {
        return;
    }
    let e = Env::new("");
    let other = e.root.path().join("other-project");
    std::fs::create_dir_all(&other).unwrap();
    let capture = |project: &Path| -> String {
        let out = e
            .command(
                project,
                &["run", "--json", "--", "fixture-cmd", "exit", "--code", "0"],
            )
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["capture_id"].as_str().unwrap().to_owned()
    };
    let age = |id: &str, days: i64| {
        let db = rusqlite::Connection::open(e.home.join("registry.sqlite3")).unwrap();
        let changed = db
            .execute(
                "UPDATE captures SET created_at_ms = created_at_ms - ?1 WHERE id = ?2",
                rusqlite::params![days * 86_400_000, id],
            )
            .unwrap();
        assert_eq!(changed, 1);
    };
    let listed = |project: &Path| -> Vec<String> {
        let out = e
            .command(project, &["captures", "list", "--json"])
            .output()
            .unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["capture_id"].as_str().unwrap().to_owned())
            .collect()
    };
    let spool = |id: &str| e.home.join("captures").join(id);

    let old = capture(&e.project);
    let recent = capture(&e.project);
    let elsewhere = capture(&other);
    assert!(spool(&old).is_dir());
    age(&old, 15);
    age(&recent, 13);
    age(&elsewhere, 15);

    let new = capture(&e.project);
    let kept = listed(&e.project);
    assert!(!kept.contains(&old), "{kept:?}");
    assert!(!spool(&old).exists(), "spool removed");
    assert!(kept.contains(&recent) && kept.contains(&new), "{kept:?}");
    assert_eq!(listed(&other), [elsewhere], "another project's capture");

    // retention_days = 0 never deletes.
    std::fs::write(&e.config, "[capture]\nretention_days = 0\n").unwrap();
    age(&recent, 365);
    capture(&e.project);
    assert!(listed(&e.project).contains(&recent));
}

/// `observe` imports the whole output Claude Code saved for a large result, but only from
/// a `tool-results` directory of the session's project and at the declared size; otherwise
/// the capture keeps what the hook received and is marked partial.
#[test]
fn observe_imports_the_saved_output_only_from_the_session() {
    let e = Env::new("[capture]\ntransparent_mode = \"observe\"\n");
    let project_dir = e.root.path().join("claude-user").join("projects").join("p");
    let results = project_dir.join("other-id").join("tool-results");
    std::fs::create_dir_all(&results).unwrap();
    let full = big_output().repeat(20);
    let head = &full[..30_000];
    let saved = results.join("b1.txt");
    std::fs::write(&saved, &full).unwrap();
    let elsewhere = e.root.path().join("elsewhere.txt");
    std::fs::write(&elsewhere, &full).unwrap();

    let stdout_stream = |path: &Path, size: usize| -> Value {
        let mut input = post("fixture-cmd flood", head);
        input["transcript_path"] = json!(project_dir.join("sess-1.jsonl"));
        input["tool_response"]["persistedOutputPath"] = json!(path);
        input["tool_response"]["persistedOutputSize"] = json!(size);
        let (status, out) = e.hook("post-tool-use", input.to_string().as_bytes());
        assert_eq!(status, 0, "{out}");
        let answer: Value = serde_json::from_str(&out).unwrap();
        let preview = answer["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
            .as_str()
            .unwrap();
        let id = preview
            .split_whitespace()
            .find(|w| w.starts_with("cap_"))
            .unwrap()
            .trim_end_matches(':');
        let (code, status) = e.run(&["captures", "status", id, "--json"]);
        assert_eq!(code, 0, "{status}");
        let v: Value = serde_json::from_str(&status).unwrap();
        v["data"][0]["streams"][0].clone()
    };

    let whole = stdout_stream(&saved, full.len());
    assert_eq!(whole["bytes"], full.len(), "{whole}");
    assert_eq!(whole["completeness"], "complete", "{whole}");

    for (path, size, why) in [
        (elsewhere.as_path(), full.len(), "outside tool-results"),
        (saved.as_path(), full.len() + 1, "size differs"),
        (results.as_path(), full.len(), "not a file"),
    ] {
        let s = stdout_stream(path, size);
        assert_eq!(s["bytes"], head.len(), "{why}: {s}");
        assert_ne!(s["completeness"], "complete", "{why}: {s}");
    }
}
