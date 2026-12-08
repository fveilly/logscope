//! M6.1 through the binary: `logscope hook <event>` reads hook-shaped JSON on stdin and
//! answers as the Claude Code hooks reference describes. These tests check our side of the
//! contract; whether the host applies the answers needs a live Claude Code run.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

struct Env {
    _root: tempfile::TempDir,
    project: PathBuf,
    home: PathBuf,
    claude: PathBuf,
    config: PathBuf,
}

fn env(config: &str) -> Env {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    let home = root.path().join("home");
    let claude = root.path().join("claude-user");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&claude).unwrap();
    let config_path = root.path().join("config.toml");
    std::fs::write(&config_path, config).unwrap();
    Env {
        _root: root,
        project,
        home,
        claude,
        config: config_path,
    }
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

fn command(e: &Env, args: &[&str], path_extra: Option<&Path>) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_logscope"));
    c.args(args)
        .current_dir(&e.project)
        .env("CLAUDE_PROJECT_DIR", &e.project)
        // Never the real user's Claude Code settings.
        .env("CLAUDE_CONFIG_DIR", &e.claude)
        .env("LOGSCOPE_HOME", &e.home)
        .env("LOGSCOPE_CONFIG", &e.config)
        .env("LOGSCOPE_PROFILES_DIR", e.home.join("no-profiles"));
    if let Some(dir) = path_extra {
        let mut paths = vec![dir.to_path_buf()];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        c.env("PATH", std::env::join_paths(paths).unwrap());
    }
    c
}

fn run(e: &Env, args: &[&str], stdin: &str) -> Out {
    let mut child = command(e, args, None)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    Out {
        code: out.status.code().unwrap(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn hook(e: &Env, event: &str, input: &Value) -> Out {
    run(e, &["hook", event], &input.to_string())
}

fn answer(out: &Out) -> Value {
    assert_eq!(out.code, 0, "{}", out.stderr);
    serde_json::from_str(out.stdout.trim()).unwrap_or_else(|e| panic!("{e}: {}", out.stdout))
}

fn pre(command: &str) -> Value {
    json!({
        "session_id": "sess-1",
        "transcript_path": "/dev/null",
        "cwd": ".",
        "permission_mode": "default",
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_use_id": "toolu_1",
        "tool_input": {"command": command, "description": "tests", "timeout": 120000, "run_in_background": false}
    })
}

fn post(command: &str, stdout: &str, stderr: &str) -> Value {
    json!({
        "session_id": "sess-1",
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_use_id": "toolu_1",
        "tool_input": {"command": command, "description": "tests"},
        "tool_response": {"stdout": stdout, "stderr": stderr, "interrupted": false, "isImage": false, "noOutputExpected": false}
    })
}

const WRAP: &str = "[capture]\ntransparent_mode = \"wrap\"\n[[capture.wrap_candidates]]\nprogram = \"cargo\"\nargs_prefix = [\"test\"]\n";

fn big_log() -> String {
    (0..300)
        .map(|i| {
            let level = if i == 150 { "E" } else { "I" };
            format!(
                "11-30 10:00:{:02}.000  100  200 {level} Worker: step {i}\n",
                i % 60
            )
        })
        .collect()
}

#[test]
fn off_by_default_changes_nothing() {
    let e = env("");
    for (event, input) in [
        ("pre-tool-use", pre("cargo test")),
        ("post-tool-use", post("cargo build", &big_log(), "")),
    ] {
        let out = hook(&e, event, &input);
        assert_eq!(out.code, 0, "{}", out.stderr);
        assert!(out.stdout.is_empty(), "{}", out.stdout);
    }
    // Even garbage input is ignored when the mode is off.
    let out = run(&e, &["hook", "post-tool-use"], "not json");
    assert_eq!((out.code, out.stdout.as_str()), (0, ""));
}

#[test]
fn wrap_rewrites_and_respects_deny_rules() {
    let e = env(WRAP);
    let a = answer(&hook(&e, "pre-tool-use", &pre("cargo test -p core")));
    let o = &a["hookSpecificOutput"];
    assert_eq!(o["hookEventName"], "PreToolUse");
    assert!(o.get("permissionDecision").is_none(), "{a}");
    assert_eq!(
        o["updatedInput"],
        json!({"command": "logscope run -- cargo test -p core", "description": "tests", "timeout": 120000, "run_in_background": false})
    );
    for command in [
        "cargo build",
        "cargo test | tail",
        "logscope run -- cargo test",
    ] {
        let out = hook(&e, "pre-tool-use", &pre(command));
        assert_eq!((out.code, out.stdout.as_str()), (0, ""), "{command}");
    }

    // A project deny rule on the original command keeps it unwrapped.
    std::fs::create_dir_all(e.project.join(".claude")).unwrap();
    std::fs::write(
        e.project.join(".claude").join("settings.local.json"),
        r#"{"permissions": {"deny": ["Bash(cargo test:*)"]}}"#,
    )
    .unwrap();
    let out = hook(&e, "pre-tool-use", &pre("cargo test -p core"));
    assert_eq!((out.code, out.stdout.as_str()), (0, ""));
    // So does a user ask rule; an unreadable settings file is an error, never a rewrite.
    std::fs::remove_file(e.project.join(".claude").join("settings.local.json")).unwrap();
    std::fs::write(
        e.claude.join("settings.json"),
        r#"{"permissions": {"ask": ["Bash(cargo *)"]}}"#,
    )
    .unwrap();
    let out = hook(&e, "pre-tool-use", &pre("cargo test"));
    assert_eq!((out.code, out.stdout.as_str()), (0, ""));
    std::fs::write(e.claude.join("settings.json"), "{ not json").unwrap();
    let out = hook(&e, "pre-tool-use", &pre("cargo test"));
    assert_eq!(out.code, 1);
    assert!(out.stdout.is_empty());
}

#[test]
fn observe_imports_large_outputs_and_keeps_the_response_shape() {
    let e = env("[capture]\ntransparent_mode = \"observe\"\n");
    // Small outputs pass through.
    let out = hook(&e, "post-tool-use", &post("cargo build", "ok\n", ""));
    assert_eq!((out.code, out.stdout.as_str()), (0, ""));
    // An unknown response shape is never replaced.
    let mut odd = post("cargo build", &big_log(), "");
    odd["tool_response"] = json!("Exit code 1");
    let out = hook(&e, "post-tool-use", &odd);
    assert_eq!((out.code, out.stdout.as_str()), (0, ""));

    let a = answer(&hook(
        &e,
        "post-tool-use",
        &post("adb logcat -d", &big_log(), "warning: something\n"),
    ));
    let o = &a["hookSpecificOutput"];
    assert_eq!(o["hookEventName"], "PostToolUse");
    let u = &o["updatedToolOutput"];
    let preview = u["stdout"].as_str().unwrap();
    assert!(preview.starts_with("logscope capture cap_"), "{preview}");
    assert!(preview.contains("not proven"), "{preview}");
    assert!(
        preview.contains("step 150"),
        "the first error is shown: {preview}"
    );
    assert!(preview.len() < 6_000, "{}", preview.len());
    assert_eq!(u["stderr"], "");
    assert_eq!(u["interrupted"], false);
    assert_eq!(u["isImage"], false);
    assert_eq!(u["noOutputExpected"], false, "unknown fields are kept");

    // The capture is visible to `captures list`, as an unknown outcome.
    let list = run(&e, &["captures", "list", "--json"], "");
    assert_eq!(list.code, 0, "{}", list.stderr);
    let list: Value = serde_json::from_str(list.stdout.trim()).unwrap();
    assert_eq!(list["data"].as_array().unwrap().len(), 1);
    assert_eq!(list["data"][0]["outcome"]["kind"], "unknown");
    // No exit code is known; 125 would claim the wrapper failed before launch.
    assert!(list["data"][0]["exit_code"].is_null(), "{list}");
    let text = run(&e, &["captures", "list"], "");
    assert!(text.stdout.contains("exit unknown"), "{}", text.stdout);
}

#[test]
fn wrapped_command_round_trip() {
    let fixture = Path::new(env!("CARGO_BIN_EXE_logscope"))
        .with_file_name(format!("fixture-cmd{}", std::env::consts::EXE_SUFFIX));
    if !fixture.exists() {
        eprintln!("skipped: fixture-cmd is not built (run the workspace tests)");
        return;
    }
    let e = env(
        "[capture]\ntransparent_mode = \"wrap\"\n[[capture.wrap_candidates]]\nprogram = \"fixture-cmd\"\nargs_prefix = [\"failing-test\"]\n",
    );
    let a = answer(&hook(&e, "pre-tool-use", &pre("fixture-cmd failing-test")));
    let rewritten = a["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(rewritten, "logscope run -- fixture-cmd failing-test");

    // What Bash would run: the rewritten words (no shell syntax by construction).
    let words: Vec<&str> = rewritten.split(' ').collect();
    assert_eq!(words[0], "logscope");
    let out = command(&e, &words[1..], fixture.parent()).output().unwrap();
    assert_eq!(out.status.code(), Some(101), "the command's own exit code");
    let preview = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(preview.starts_with("logscope capture cap_"), "{preview}");
    let capture = preview
        .split(':')
        .next()
        .unwrap()
        .trim_start_matches("logscope capture ")
        .to_owned();

    // A failing command goes to PostToolUseFailure: the hook points to the capture.
    let failure = json!({
        "session_id": "sess-1",
        "hook_event_name": "PostToolUseFailure",
        "tool_name": "Bash",
        "tool_use_id": "toolu_1",
        "tool_input": {"command": rewritten},
        "error": format!("Exit code 101\n{preview}"),
    });
    let a = answer(&hook(&e, "post-tool-use-failure", &failure));
    let context = a["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(context.contains(&capture), "{context}");
    assert_eq!(
        a["hookSpecificOutput"]["hookEventName"],
        "PostToolUseFailure"
    );

    // A successful wrapped command is only associated, never replaced.
    let out = hook(&e, "post-tool-use", &post(&rewritten, &preview, ""));
    assert_eq!((out.code, out.stdout.as_str()), (0, ""), "{}", out.stderr);
}

#[test]
fn config_permissions_suggests_without_writing() {
    let e = env(WRAP);
    std::fs::create_dir_all(e.project.join(".claude")).unwrap();
    let settings = e.project.join(".claude").join("settings.json");
    std::fs::write(
        &settings,
        r#"{"permissions": {"allow": ["Bash(cargo test:*)"], "deny": ["Bash(cargo test --release:*)"]}}"#,
    )
    .unwrap();
    let before = std::fs::read(&settings).unwrap();
    let out = run(&e, &["config", "permissions"], "");
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stdout.contains("transparent_mode = wrap"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout
            .contains("suggested: Bash(logscope run -- cargo test:*)"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("Bash(cargo test --release:*)"),
        "{}",
        out.stdout
    );
    assert_eq!(std::fs::read(&settings).unwrap(), before);
}

#[test]
fn powershell_is_observed_but_never_wrapped() {
    let e = env(
        "[capture]\ntransparent_mode = \"wrap\"\n[[capture.wrap_candidates]]\nprogram = \"cargo\"\nargs_prefix = [\"test\"]\n",
    );
    let mut input = pre("cargo test");
    input["tool_name"] = json!("PowerShell");
    let out = hook(&e, "pre-tool-use", &input);
    assert_eq!((out.code, out.stdout.as_str()), (0, ""));

    let mut input = post("Get-Content big.log", &big_log(), "");
    input["tool_name"] = json!("PowerShell");
    let a = answer(&hook(&e, "post-tool-use", &input));
    let stdout = a["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
        .as_str()
        .unwrap();
    assert!(stdout.starts_with("logscope capture cap_"), "{stdout}");
}

/// M8.1: `hook explain` says what the hooks would do; `LOGSCOPE_HOOKS=off` turns them off.
#[test]
fn explain_and_environment_switch() {
    let e = env(WRAP);
    let explain = |args: &[&str]| {
        let mut argv = vec!["hook", "explain", "--"];
        argv.extend(args);
        let out = run(&e, &argv, "");
        assert_eq!(out.code, 0, "{}", out.stderr);
        out.stdout
    };
    let text = explain(&["cargo", "test", "-p", "core"]);
    assert!(text.contains("transparent_mode = wrap"), "{text}");
    assert!(
        text.contains("rewritten to `logscope run -- cargo test -p core`"),
        "{text}"
    );
    assert!(
        explain(&["cargo test | tail"]).contains("not wrapped: not a simple command"),
        "pipeline"
    );
    assert!(explain(&["git", "status"]).contains("no [[capture.wrap_candidates]] entry matches"));
    assert!(
        explain(&["logscope", "run", "--", "cargo", "test"]).contains("already a `logscope run`")
    );
    std::fs::create_dir_all(e.project.join(".claude")).unwrap();
    std::fs::write(
        e.project.join(".claude").join("settings.json"),
        r#"{"permissions": {"deny": ["Bash(cargo test:*)"]}}"#,
    )
    .unwrap();
    let text = explain(&["cargo", "test"]);
    assert!(
        text.contains("deny/ask rule `Bash(cargo test:*)`"),
        "{text}"
    );
    std::fs::remove_file(e.project.join(".claude").join("settings.json")).unwrap();

    // The switch turns every handler off, whatever the configuration.
    let mut child = command(&e, &["hook", "pre-tool-use"], None)
        .env("LOGSCOPE_HOOKS", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(pre("cargo test").to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
    let out = command(&e, &["hook", "explain", "--", "cargo", "test"], None)
        .env("LOGSCOPE_HOOKS", "off")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("LOGSCOPE_HOOKS=off"));
}

/// M8.1: an imported output that is not longer than its preview is left as the host has it;
/// the capture is still recorded.
#[test]
fn observe_keeps_outputs_shorter_than_their_preview() {
    let e = env(
        "[capture]\ntransparent_mode = \"observe\"\n[capture.thresholds]\nmin_output_bytes = 4\n",
    );
    let out = hook(
        &e,
        "post-tool-use",
        &post("cargo build", "Finished dev profile\n", ""),
    );
    assert_eq!((out.code, out.stdout.as_str()), (0, ""), "{}", out.stderr);
    let list = run(&e, &["captures", "list", "--json"], "");
    let list: Value = serde_json::from_str(list.stdout.trim()).unwrap();
    assert_eq!(list["data"].as_array().unwrap().len(), 1);
}
