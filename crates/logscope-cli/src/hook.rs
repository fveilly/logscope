//! `logscope hook <event>`: Claude Code hook handlers (spec section 11.5, ADR-0016), and
//! `logscope config permissions`.
//!
//! Hooks are context adapters, never a security boundary: they never answer a permission
//! decision, never run the command themselves and never re-run one. With
//! `[capture] transparent_mode = "off"` (the default) every handler returns nothing.
//!
//! - `pre-tool-use` (`wrap` mode): rewrites an allowlisted, simple Bash command to
//!   `logscope run -- <command>`, copying every other input field. Not when a deny or ask
//!   rule of the readable settings could match the original command, in auto mode, or for a
//!   background command.
//! - `post-tool-use` (`observe` and `wrap`): records the host session of a wrapped command's
//!   capture; imports a large output of another Bash command as a capture and replaces it
//!   with the bounded preview, keeping every other field of the response.
//! - `post-tool-use-failure`: points to the capture of a failed wrapped command.

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand, ValueEnum};
use logscope_core::config::{self, CaptureConfig, TransparentMode, is_plain_word};
use logscope_core::formats::FormatRegistry;
use logscope_mcp::state::project_root_from_env;
use logscope_model::{CancelToken, CaptureId, Error, Result};
use logscope_registry::{Registry, default_state_dir};
use serde_json::{Value, json};

/// Hook input larger than this is ignored (the hook then changes nothing).
pub const MAX_INPUT_BYTES: u64 = 64 << 20;
/// Stable form of a wrapped command (spec section 11.5).
pub const WRAP_PREFIX: &str = "logscope run -- ";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    /// Not a host event: `logscope hook explain -- <command>` prints what the hooks would do
    /// with a Bash command. Writes nothing.
    Explain,
}

#[derive(Debug, Args)]
pub struct HookArgs {
    pub event: HookEvent,
    /// The command to explain (`explain` only), after `--`.
    #[arg(last = true)]
    pub command: Vec<String>,
}

/// `LOGSCOPE_HOOKS=off` (or `0`) turns every hook handler off, whatever the configuration.
pub fn disabled_by_env() -> bool {
    std::env::var("LOGSCOPE_HOOKS").is_ok_and(|v| v.eq_ignore_ascii_case("off") || v.trim() == "0")
}

fn mode_name(mode: TransparentMode) -> &'static str {
    match mode {
        TransparentMode::Off => "off",
        TransparentMode::Observe => "observe",
        TransparentMode::Wrap => "wrap",
    }
}

#[derive(Debug, Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub action: ConfigAction,
}

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// Suggests the Claude Code permission rules matching the wrap candidates; writes nothing.
    Permissions,
}

/// Words of a simple command, or `None` for anything else: only plain words, single-quoted
/// strings and double-quoted strings without expansion or escapes, separated by blanks. No
/// pipeline, redirection, substitution, glob, variable, job or leading assignment.
pub fn parse_simple(command: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut chars = command.trim().chars().peekable();
    while chars.peek().is_some() {
        let mut word = String::new();
        while let Some(&c) = chars.peek() {
            match c {
                ' ' | '\t' => break,
                '\'' => {
                    chars.next();
                    loop {
                        match chars.next()? {
                            '\'' => break,
                            '\n' | '\r' => return None,
                            c => word.push(c),
                        }
                    }
                }
                '"' => {
                    chars.next();
                    loop {
                        match chars.next()? {
                            '"' => break,
                            '$' | '`' | '\\' | '!' | '\n' | '\r' => return None,
                            c => word.push(c),
                        }
                    }
                }
                c if c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c) => {
                    chars.next();
                    word.push(c);
                }
                _ => return None,
            }
        }
        words.push(word);
        while matches!(chars.peek(), Some(' ' | '\t')) {
            chars.next();
        }
    }
    let program = words.first()?;
    if !is_plain_word(program) || program.contains('=') || program.contains('/') {
        return None;
    }
    Some(words)
}

/// Whether the words match one of the wrap candidates (exact program, leading arguments).
pub fn is_candidate(words: &[String], cfg: &CaptureConfig) -> bool {
    cfg.wrap_candidates
        .iter()
        .any(|c| words[0] == c.program && words[1..].starts_with(&c.args_prefix))
}

fn glob_match(pattern: &[char], text: &[char]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some(('*', rest)) => (0..=text.len()).any(|i| glob_match(rest, &text[i..])),
        Some((p, rest)) => text
            .split_first()
            .is_some_and(|(t, tail)| t == p && glob_match(rest, tail)),
    }
}

/// Whether a permission rule could match a Bash command, erring towards yes: a bare `Bash`
/// rule matches everything; `:*` and a trailing ` *` also match the bare prefix.
pub fn rule_matches(rule: &str, command: &str) -> bool {
    let rule = rule.trim();
    if rule == "Bash" {
        return true;
    }
    let Some(spec) = rule.strip_prefix("Bash(").and_then(|r| r.strip_suffix(')')) else {
        return false;
    };
    let spec = match spec.strip_suffix(":*") {
        Some(prefix) => format!("{prefix} *"),
        None => spec.to_owned(),
    };
    let text: Vec<char> = command.trim().chars().collect();
    let pattern: Vec<char> = spec.chars().collect();
    if glob_match(&pattern, &text) {
        return true;
    }
    match spec.strip_suffix(" *") {
        Some(prefix) => command.trim() == prefix,
        None => false,
    }
}

/// Claude Code settings files readable by the hook: user, project, project local. Managed
/// settings are not read (their location is not documented): a limit of `wrap` mode.
fn settings_files(project: &Path) -> Vec<PathBuf> {
    let user_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|h| PathBuf::from(h).join(".claude"))
        });
    let mut files: Vec<PathBuf> = user_dir
        .map(|d| d.join("settings.json"))
        .into_iter()
        .collect();
    files.push(project.join(".claude").join("settings.json"));
    files.push(project.join(".claude").join("settings.local.json"));
    files
}

/// Permission rules of the given kinds (`allow`, `deny`, `ask`) from the readable settings.
/// A settings file that exists but cannot be read or parsed is an error.
pub fn settings_rules(project: &Path, kinds: &[&str]) -> Result<Vec<String>> {
    let mut rules = Vec::new();
    for path in settings_files(project) {
        let Some(text) = config::read_bounded(&path)? else {
            continue;
        };
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| Error::InvalidQuery(format!("{}: {e}", path.display())))?;
        for kind in kinds {
            if let Some(list) = value["permissions"][kind].as_array() {
                rules.extend(list.iter().filter_map(Value::as_str).map(str::to_owned));
            }
        }
    }
    Ok(rules)
}

/// Why a Bash command is not wrapped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotWrapped {
    ModeNotWrap,
    AlreadyWrapped,
    NotSimple,
    NotCandidate,
    GuardRule(String),
}

impl std::fmt::Display for NotWrapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotWrapped::ModeNotWrap => write!(f, "transparent_mode is not `wrap`"),
            NotWrapped::AlreadyWrapped => write!(f, "already a `logscope run` command"),
            NotWrapped::NotSimple => write!(
                f,
                "not a simple command (pipeline, redirection, substitution, glob, variable, assignment, path or unsupported quoting)"
            ),
            NotWrapped::NotCandidate => {
                write!(f, "no [[capture.wrap_candidates]] entry matches")
            }
            NotWrapped::GuardRule(rule) => write!(
                f,
                "the deny/ask rule `{rule}` could match it, and would not match the wrapped form"
            ),
        }
    }
}

/// The wrapped form of a Bash command, or why it is not wrapped. `guard_rules` are the deny
/// and ask rules: a command they could match is never wrapped, since the rewritten command
/// would no longer match them.
pub fn wrap_command(
    command: &str,
    cfg: &CaptureConfig,
    guard_rules: &[String],
) -> std::result::Result<String, NotWrapped> {
    if cfg.transparent_mode != TransparentMode::Wrap {
        return Err(NotWrapped::ModeNotWrap);
    }
    if is_wrapped(command) {
        return Err(NotWrapped::AlreadyWrapped);
    }
    let words = parse_simple(command).ok_or(NotWrapped::NotSimple)?;
    if !is_candidate(&words, cfg) {
        return Err(NotWrapped::NotCandidate);
    }
    if let Some(rule) = guard_rules.iter().find(|r| rule_matches(r, command)) {
        return Err(NotWrapped::GuardRule(rule.clone()));
    }
    Ok(format!("{WRAP_PREFIX}{}", command.trim()))
}

/// `PreToolUse` answer for `wrap` mode, or `None` to leave the call unchanged.
pub fn wrap_decision(input: &Value, cfg: &CaptureConfig, guard_rules: &[String]) -> Option<Value> {
    if input["tool_name"] != "Bash" {
        return None;
    }
    // Auto mode may deny a call whose input a hook changed after its review.
    if input["permission_mode"] == "auto" {
        return None;
    }
    let tool_input = input["tool_input"].as_object()?;
    if tool_input.get("run_in_background") == Some(&Value::Bool(true)) {
        return None;
    }
    let command = tool_input.get("command")?.as_str()?;
    let wrapped = wrap_command(command, cfg, guard_rules).ok()?;
    let mut updated = tool_input.clone();
    updated.insert("command".into(), json!(wrapped));
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "updatedInput": updated,
        }
    }))
}

/// Capture id announced by a `logscope run` preview (`logscope capture cap_...:`).
pub fn announced_capture(text: &str) -> Option<CaptureId> {
    const MARK: &str = "logscope capture cap_";
    let start = text.find(MARK)? + MARK.len() - "cap_".len();
    let id: String = text[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    id.parse().ok()
}

fn is_wrapped(command: &str) -> bool {
    command.trim_start().starts_with(WRAP_PREFIX)
}

/// Records the host session of a capture of this project (audit and cleanup only).
fn associate(session: Option<&str>, capture: &CaptureId) -> Result<()> {
    let Some(session) = session else {
        return Ok(());
    };
    let project = project_root_from_env()?.key();
    let mut registry = Registry::open_in(&default_state_dir()?)?;
    if registry.capture(capture)?.project_root != project {
        return Err(Error::PermissionDenied(format!(
            "capture {capture} belongs to another project"
        )));
    }
    registry.record_host_session(session, capture)
}

/// The full output Claude Code saved for a large Bash result (`persistedOutputPath`,
/// `persistedOutputSize`). It is imported only if it is a regular file of the declared
/// size in a `tool-results` directory one level below the directory of the session's
/// transcript: a hook input naming any other file never makes LogScope read it.
fn saved_output(input: &Value) -> Option<crate::run::SavedOutput> {
    let response = &input["tool_response"];
    let size = response["persistedOutputSize"].as_u64()?;
    let file = match (
        response["persistedOutputPath"].as_str(),
        input["transcript_path"].as_str(),
    ) {
        (Some(path), Some(transcript)) => check_saved(Path::new(path), Path::new(transcript), size),
        _ => Err("no saved file or transcript path given".into()),
    };
    Some(crate::run::SavedOutput { size, file })
}

fn check_saved(path: &Path, transcript: &Path, size: u64) -> std::result::Result<PathBuf, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("cannot read it ({e})"))?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    if meta.len() != size {
        return Err(format!("{} bytes on disk, {size} declared", meta.len()));
    }
    let file = std::fs::canonicalize(path).map_err(|e| format!("cannot resolve it ({e})"))?;
    let project = transcript
        .parent()
        .and_then(|d| std::fs::canonicalize(d).ok())
        .ok_or("cannot resolve the transcript directory")?;
    let dir = file.parent();
    let placed = dir.is_some_and(|d| d.file_name().is_some_and(|n| n == "tool-results"))
        && dir.and_then(Path::parent).and_then(Path::parent) == Some(project.as_path());
    if !placed {
        return Err("not in a tool-results directory of the session's project".into());
    }
    Ok(file)
}

/// Whether an output is large enough for `observe` (either threshold).
pub fn is_large(stdout: &str, stderr: &str, cfg: &CaptureConfig) -> bool {
    let bytes = (stdout.len() + stderr.len()) as u64;
    let lines = (stdout.matches('\n').count() + stderr.matches('\n').count()) as u64;
    bytes >= cfg.thresholds.min_output_bytes || lines >= cfg.thresholds.min_output_lines
}

fn post_tool_use(
    input: &Value,
    cfg: &CaptureConfig,
    formats: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<Option<Value>> {
    let Some(command) = input["tool_input"]["command"].as_str() else {
        return Ok(None);
    };
    let session = input["session_id"].as_str();
    let response = &input["tool_response"];
    let (Some(stdout), Some(stderr), Some(interrupted), Some(false)) = (
        response["stdout"].as_str(),
        response["stderr"].as_str(),
        response["interrupted"].as_bool(),
        response["isImage"].as_bool(),
    ) else {
        // Not the documented Bash response shape: never replace what we do not understand.
        return Ok(None);
    };
    if input["tool_name"] == "Bash" && is_wrapped(command) {
        if let Some(capture) = announced_capture(stdout) {
            associate(session, &capture)?;
        }
        return Ok(None);
    }
    if !is_large(stdout, stderr, cfg) {
        return Ok(None);
    }
    let saved = saved_output(input);
    let (capture, preview, full_output) = crate::run::import_output(
        command,
        stdout,
        stderr,
        saved.as_ref(),
        interrupted,
        formats,
        cancel,
    )?;
    associate(session, &capture)?;
    if full_output {
        // The preview would not be shorter than the output: keep the host's (never worse).
        return Ok(None);
    }
    let mut updated = response.clone();
    updated["stdout"] = json!(preview);
    updated["stderr"] = json!("");
    Ok(Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "PostToolUse",
            "updatedToolOutput": updated,
        }
    })))
}

fn post_tool_use_failure(input: &Value) -> Result<Option<Value>> {
    let Some(command) = input["tool_input"]["command"].as_str() else {
        return Ok(None);
    };
    if !is_wrapped(command) {
        return Ok(None);
    }
    let Some(capture) = input["error"].as_str().and_then(announced_capture) else {
        return Ok(None);
    };
    associate(input["session_id"].as_str(), &capture)?;
    Ok(Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "PostToolUseFailure",
            "additionalContext": format!(
                "LogScope: the full output of this failed command is capture {capture} (its exit code is the command's). Attach it with manage_captures to search it; do not re-run the command only to see its output."
            ),
        }
    })))
}

/// Handles one hook event; `None` leaves the host's behaviour unchanged.
pub fn handle(
    event: HookEvent,
    input: &str,
    formats: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<Option<Value>> {
    let cfg = &config::current().capture;
    if cfg.transparent_mode == TransparentMode::Off {
        return Ok(None);
    }
    let input: Value = serde_json::from_str(input)
        .map_err(|e| Error::InvalidQuery(format!("hook input is not JSON: {e}")))?;
    // PowerShell (M6.2): observe only, when its response has the Bash shape; never wrapped,
    // since permission equivalence is not demonstrated for it.
    let observe_only = input["tool_name"] == "PowerShell";
    if input["tool_name"] != "Bash" && !observe_only {
        return Ok(None);
    }
    if observe_only && !matches!(event, HookEvent::PostToolUse) {
        return Ok(None);
    }
    match event {
        HookEvent::PreToolUse => {
            if cfg.transparent_mode != TransparentMode::Wrap {
                return Ok(None);
            }
            let project = project_root_from_env()?;
            let guard = settings_rules(&project.canonical, &["deny", "ask"])?;
            Ok(wrap_decision(&input, cfg, &guard))
        }
        HookEvent::PostToolUse => post_tool_use(&input, cfg, formats, cancel),
        HookEvent::PostToolUseFailure => post_tool_use_failure(&input),
        HookEvent::Explain => Ok(None),
    }
}

/// `logscope hook explain -- <command>`: what `pre-tool-use` and `post-tool-use` would do
/// with this Bash command under the current configuration and settings. Writes nothing.
pub fn explain(command: &[String]) -> Result<String> {
    let cfg = &config::current().capture;
    let command = command.join(" ");
    let mut out = vec![format!(
        "transparent_mode = {}",
        mode_name(cfg.transparent_mode)
    )];
    if disabled_by_env() {
        out.push("LOGSCOPE_HOOKS=off: every hook handler does nothing".into());
    }
    out.push(format!(
        "command: `{}`",
        logscope_core::render::redact(command.trim()).0
    ));
    let project = project_root_from_env()?;
    let wrapped = match settings_rules(&project.canonical, &["deny", "ask"]) {
        Err(e) => {
            out.push(format!(
                "pre-tool-use: not wrapped: the settings cannot be read ({e}); the hook fails and changes nothing"
            ));
            false
        }
        Ok(guard) => match wrap_command(&command, cfg, &guard) {
            Ok(w) => {
                out.push(format!(
                    "pre-tool-use: rewritten to `{}`, except in auto permission mode or for a background command",
                    logscope_core::render::redact(&w).0
                ));
                true
            }
            Err(reason) => {
                out.push(format!("pre-tool-use: not wrapped: {reason}"));
                false
            }
        },
    };
    out.push(if cfg.transparent_mode == TransparentMode::Off {
        "post-tool-use: nothing (transparent_mode is off)".to_owned()
    } else if wrapped {
        "post-tool-use: records the host session of the wrapped command's capture".to_owned()
    } else {
        format!(
            "post-tool-use: an output of at least {} bytes or {} lines is imported as a capture and replaced by its preview, unless the preview is not shorter",
            cfg.thresholds.min_output_bytes, cfg.thresholds.min_output_lines
        )
    });
    Ok(out.join("\n"))
}

/// `logscope config permissions`: the allow rules to add for wrapped commands, and the deny
/// or ask rules that keep a candidate from being wrapped. Writes nothing.
pub fn permissions_report() -> Result<String> {
    let cfg = &config::current().capture;
    let project = project_root_from_env()?;
    let allow = settings_rules(&project.canonical, &["allow"])?;
    let guard = settings_rules(&project.canonical, &["deny", "ask"])?;
    let mut out = vec![format!(
        "transparent_mode = {}",
        mode_name(cfg.transparent_mode)
    )];
    if cfg.wrap_candidates.is_empty() {
        out.push("no [[capture.wrap_candidates]]: wrap mode rewrites nothing".into());
    }
    for c in &cfg.wrap_candidates {
        let mut prefix = vec![c.program.clone()];
        prefix.extend(c.args_prefix.iter().cloned());
        let prefix = prefix.join(" ");
        out.push(format!("\ncandidate `{prefix}`"));
        let related: Vec<&String> = allow
            .iter()
            .filter(|r| {
                r.strip_prefix("Bash(")
                    .is_some_and(|s| s.starts_with(&prefix))
            })
            .collect();
        if related.is_empty() {
            out.push(format!(
                "  suggested allow rule: Bash({WRAP_PREFIX}{prefix} *)"
            ));
        }
        for r in related {
            let spec = r.trim_start_matches("Bash(");
            out.push(format!(
                "  allow {r} -> suggested: Bash({WRAP_PREFIX}{spec}"
            ));
        }
        for r in guard.iter().filter(|r| {
            r.trim() == "Bash"
                || r.strip_prefix("Bash(").is_some_and(|s| {
                    let literal = s.split('*').next().unwrap_or("");
                    literal.starts_with(&c.program) || c.program.starts_with(literal.trim())
                })
        }) {
            out.push(format!(
                "  deny/ask {r}: commands it could match are never wrapped"
            ));
        }
    }
    out.push(
        "\nRules are suggestions: add them yourself to permissions.allow. Managed settings are not read."
            .into(),
    );
    Ok(out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use logscope_core::config::WrapCandidate;

    fn cfg(mode: TransparentMode) -> CaptureConfig {
        CaptureConfig {
            transparent_mode: mode,
            wrap_candidates: vec![
                WrapCandidate {
                    program: "cargo".into(),
                    args_prefix: vec!["test".into()],
                },
                WrapCandidate {
                    program: "adb".into(),
                    args_prefix: vec!["logcat".into(), "-d".into()],
                },
            ],
            ..CaptureConfig::default()
        }
    }

    fn pre(command: &str) -> Value {
        json!({
            "session_id": "s1",
            "hook_event_name": "PreToolUse",
            "permission_mode": "default",
            "tool_name": "Bash",
            "tool_use_id": "t1",
            "tool_input": {"command": command, "description": "run tests", "timeout": 120000, "run_in_background": false}
        })
    }

    #[test]
    fn parser_accepts_only_simple_commands() {
        assert_eq!(
            parse_simple("cargo test -p a  --  --nocapture").unwrap(),
            ["cargo", "test", "-p", "a", "--", "--nocapture"]
        );
        assert_eq!(
            parse_simple("cargo test 'name with space' \"x y\"").unwrap(),
            ["cargo", "test", "name with space", "x y"]
        );
        for bad in [
            "cargo test | tee out",
            "cargo test > out",
            "cargo test && rm x",
            "cargo test; ls",
            "cargo test &",
            "cargo test $(id)",
            "cargo test `id`",
            "cargo test \"$HOME\"",
            "cargo test *",
            "cargo test ~/x",
            "RUST_LOG=1 cargo test",
            "./cargo test",
            "cargo test 'unterminated",
            "cargo test\nls",
            "",
        ] {
            assert!(parse_simple(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn wrap_rewrites_candidates_and_keeps_every_field() {
        let c = cfg(TransparentMode::Wrap);
        let out = wrap_decision(&pre("cargo test -p core"), &c, &[]).unwrap();
        let o = &out["hookSpecificOutput"];
        assert_eq!(o["hookEventName"], "PreToolUse");
        assert!(o.get("permissionDecision").is_none());
        let u = &o["updatedInput"];
        assert_eq!(u["command"], "logscope run -- cargo test -p core");
        assert_eq!(u["description"], "run tests");
        assert_eq!(u["timeout"], 120000);
        assert_eq!(u["run_in_background"], false);
        assert!(wrap_decision(&pre("adb logcat -d -v threadtime"), &c, &[]).is_some());
    }

    #[test]
    fn wrap_leaves_everything_else_unchanged() {
        let c = cfg(TransparentMode::Wrap);
        for command in [
            "cargo build",
            "adb logcat",
            "cargo test | head",
            "logscope run -- cargo test",
            "cargo-test",
        ] {
            assert!(wrap_decision(&pre(command), &c, &[]).is_none(), "{command}");
        }
        let mut background = pre("cargo test");
        background["tool_input"]["run_in_background"] = json!(true);
        assert!(wrap_decision(&background, &c, &[]).is_none());
        let mut auto = pre("cargo test");
        auto["permission_mode"] = json!("auto");
        assert!(wrap_decision(&auto, &c, &[]).is_none());
        let mut other_tool = pre("cargo test");
        other_tool["tool_name"] = json!("PowerShell");
        assert!(wrap_decision(&other_tool, &c, &[]).is_none());
        assert!(wrap_decision(&pre("cargo test"), &cfg(TransparentMode::Observe), &[]).is_none());
        assert!(wrap_decision(&pre("cargo test"), &cfg(TransparentMode::Off), &[]).is_none());
    }

    #[test]
    fn deny_and_ask_rules_prevent_wrapping() {
        let c = cfg(TransparentMode::Wrap);
        for rule in [
            "Bash",
            "Bash(*)",
            "Bash(cargo test:*)",
            "Bash(cargo test *)",
            "Bash(cargo *)",
            "Bash(cargo test -p core)",
            "Bash(* -p core)",
        ] {
            assert!(
                wrap_decision(&pre("cargo test -p core"), &c, &[rule.into()]).is_none(),
                "{rule}"
            );
        }
        for rule in ["Bash(cargo build:*)", "Bash(npm *)", "Read(./.env)"] {
            assert!(
                wrap_decision(&pre("cargo test -p core"), &c, &[rule.into()]).is_some(),
                "{rule}"
            );
        }
        assert!(rule_matches("Bash(cargo test *)", "cargo test"));
        assert!(rule_matches("Bash(cargo test:*)", "cargo test"));
        assert!(!rule_matches("Bash(cargo test)", "cargo test -p x"));
    }

    #[test]
    fn announced_capture_ids() {
        let id = announced_capture(
            "logscope capture cap_8d2e71f0a3c94b15: `cargo test` exited with code 1 in 5 ms",
        )
        .unwrap();
        assert_eq!(id.as_str(), "cap_8d2e71f0a3c94b15");
        assert!(announced_capture("some output mentioning cap_8d2e71f0a3c94b15").is_none());
        assert!(announced_capture("logscope capture cap_xyz").is_none());
    }

    #[test]
    fn thresholds() {
        let c = cfg(TransparentMode::Observe);
        assert!(!is_large("short\n", "", &c));
        assert!(is_large(&"x".repeat(9000), "", &c));
        assert!(is_large(&"l\n".repeat(200), "", &c));
    }
}
