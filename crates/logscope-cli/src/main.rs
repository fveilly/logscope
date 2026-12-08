//! `logscope` entry point.
//!
//! Analysis commands (`overview`, `search`, `evidence`, `code`...) print a bounded, redacted page on
//! stdout and use the exit codes of spec section 10.3: 0 success, 1 usage error or invalid
//! query, 2 unreadable/modified source or unsupported format, 3 resource limit, 4 permission
//! denied, 5 cancelled, 10 internal error. `mcp` serves MCP on stdio. `run` exits with the
//! wrapped command's code (spec section 11.4).

mod adb;
mod analysis;
mod code;
mod formats;
mod hook;
mod outcome;
mod purge;
mod run;

use std::io::Write as _;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use logscope_core::formats::FormatRegistry;
use logscope_model::{CancelToken, Error};
use serde_json::json;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Parser)]
#[command(name = "logscope", version = VERSION, about = "Context-efficient log and command output investigation engine")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Summary of a log file: format, time coverage, severities, top components.
    Overview(analysis::OverviewArgs),
    /// Search events with structured filters and terms; paginated and bounded.
    Search(Box<analysis::SearchArgs>),
    /// Exact original lines of events, with surrounding context.
    Evidence(analysis::EvidenceArgs),
    /// Ranks components (or processes) by relevance to symptoms, profiles and anchors.
    Rank(Box<analysis::RankArgs>),
    /// Time window around anchor events (or a record-order window, `--before-events`, for
    /// sources without timestamps): raw, compact (grouped) or summary.
    Timeline(Box<analysis::TimelineArgs>),
    /// Time histogram of a source (or of some components), with ASCII bars.
    Activity(Box<analysis::ActivityArgs>),
    /// Activity anomalies (bursts, rate changes, silences, new patterns) with evidence.
    Anomalies(Box<analysis::AnomaliesArgs>),
    /// Events sharing identifiers (session, request, segment ids...) with anchor events.
    Related(Box<analysis::RelatedArgs>),
    /// Compares a baseline (good run, capture before) with a target (failing run, capture
    /// after): new, missing, more and fewer patterns, changed components.
    Compare(Box<analysis::CompareArgs>),
    /// One timeline of several sources, their clocks aligned by offset, event pairs, UTC or
    /// shared identifiers; unaligned sources are reported, never interleaved.
    Merge(Box<analysis::MergeArgs>),
    /// Code statements that may have written a log message (with confidence and Git
    /// revision), or lines holding a literal: references and one-line excerpts.
    Code(Box<code::CodeArgs>),
    /// Lists the available domain profiles.
    Profiles(analysis::OutputArgs),
    /// Formats: the built-in ones and the mapping files, with the trust of project mapping
    /// files (`trust`, `untrust`).
    Formats(formats::FormatsArgs),
    /// Runs a command, captures stdout and stderr, prints a bounded preview; exits with the
    /// command's code (125/126/127: wrapper failure, not executable, not found).
    Run(Box<run::RunArgs>),
    /// Android devices (read-only): the attached devices, and a dump of one device's log
    /// buffers captured like `run`, with its properties as conditions.
    Adb(adb::AdbArgs),
    /// Live sessions following a file or the local journal into a segmented, rotating spool,
    /// and the commands on any session (mark, stop, status, snapshot, purge).
    Live(adb::LiveArgs),
    /// Captures of the project: list, status, purge.
    Captures(run::CapturesArgs),
    /// Persisted index cache: status, purge.
    Cache(run::CacheArgs),
    /// Removes what LogScope stored for the user (registry, captures, live sessions, index
    /// cache), before an uninstall. Lists it; `--yes` removes it.
    Purge(purge::PurgeArgs),
    /// Bytes captured, printed and delivered by the wrapper, the hooks and the investigations
    /// of the project (local registry only; estimates, not a bill).
    Stats(run::StatsArgs),
    /// Claude Code hook handler (reads the event on stdin); inert unless
    /// `[capture] transparent_mode` is `observe` or `wrap`.
    Hook(hook::HookArgs),
    /// Configuration helpers.
    Config(hook::ConfigArgs),
    /// Serves the MCP protocol on stdin/stdout (diagnostics go to stderr).
    Mcp,
    /// Prints the version.
    Version,
}

fn init_stderr_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("LOGSCOPE_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    // stdout is reserved for the MCP protocol: diagnostics go to stderr only.
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
}

fn print(text: &str) -> ExitCode {
    let mut out = std::io::stdout().lock();
    if out
        .write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .is_err()
    {
        return ExitCode::from(10);
    }
    ExitCode::SUCCESS
}

fn report_error(error: &Error, json_output: bool) -> ExitCode {
    let code = analysis::exit_code(error);
    // Error messages never contain raw log lines; they are still redacted for safety.
    let raw_message = error.to_string();
    let (message, _) = logscope_core::render::redact(&raw_message);
    if json_output {
        let body = json!({
            "schema_version": analysis::OUTPUT_SCHEMA_VERSION,
            "error": {"code": error.code(), "message": message},
        });
        // A failure to write the error body still ends with the error's own exit code.
        let _ = print(&format!("{body}\n"));
    } else {
        eprintln!("logscope: error [{}]: {message}", error.code());
    }
    ExitCode::from(code)
}

fn run_mcp() -> ExitCode {
    init_stderr_tracing();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("logscope: cannot start async runtime: {err}");
            return ExitCode::from(10);
        }
    };
    match runtime.block_on(logscope_mcp::serve_stdio(VERSION)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("logscope: MCP server error: {err:#}");
            ExitCode::from(10)
        }
    }
}

/// Loads the user configuration, the project's extra redaction rules (current directory)
/// and the redaction salt, and installs them for this process.
fn setup() -> Result<(), Error> {
    use logscope_core::config;
    let config = config::load(config::config_path().as_deref())?;
    let project = std::env::current_dir().map_err(|e| Error::io("<current directory>", e))?;
    let rules = config::load_project_rules(&project)?;
    let salt = if config.redaction.stable_substitutions {
        Some(logscope_registry::load_or_create_salt(
            &logscope_registry::default_state_dir()?,
        )?)
    } else {
        None
    };
    config::install_process(config, &rules, salt)
}

/// Ctrl-C (and SIGTERM on Unix) cancels the running command instead of killing the wrapper,
/// so that the child's process group is stopped and the capture recorded as cancelled.
fn cancel_on_signals(cancel: CancelToken) {
    std::thread::spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        runtime.block_on(async {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{SignalKind, signal};
                match signal(SignalKind::terminate()) {
                    Ok(mut term) => {
                        tokio::select! {
                            _ = tokio::signal::ctrl_c() => {}
                            _ = term.recv() => {}
                        }
                    }
                    Err(_) => {
                        let _ = tokio::signal::ctrl_c().await;
                    }
                }
            }
            #[cfg(not(unix))]
            {
                let _ = tokio::signal::ctrl_c().await;
            }
        });
        cancel.cancel();
    });
}

/// A hook never blocks the tool call: exit 0 with an optional JSON answer, or exit 1 (a
/// non-blocking error for the host) with the reason on stderr. Exit code 2 is never used.
fn run_hook(event: hook::HookEvent, registry: &FormatRegistry, cancel: &CancelToken) -> ExitCode {
    use std::io::Read as _;
    let fail = |e: &Error| {
        let raw = e.to_string();
        let (message, _) = logscope_core::render::redact(&raw);
        eprintln!("logscope hook: [{}] {message}", e.code());
        ExitCode::from(1)
    };
    let mut input = String::new();
    let read = std::io::stdin()
        .take(hook::MAX_INPUT_BYTES + 1)
        .read_to_string(&mut input);
    if read.is_err() || input.len() as u64 > hook::MAX_INPUT_BYTES {
        return fail(&Error::ResourceLimit(
            "hook input unreadable or too large; nothing changed".into(),
        ));
    }
    if hook::disabled_by_env() {
        return ExitCode::SUCCESS;
    }
    if let Err(e) = setup() {
        return fail(&e);
    }
    match hook::handle(event, &input, registry, cancel) {
        Ok(Some(answer)) => print(&format!("{answer}\n")),
        Ok(None) => ExitCode::SUCCESS,
        Err(e) => fail(&e),
    }
}

/// `mark`, `stop`, `status`, `snapshot` and `purge`, under `adb` or `live`.
fn run_session_action(
    action: &adb::SessionAction,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> ExitCode {
    if let adb::SessionAction::Snapshot {
        session,
        json,
        max_tokens,
    } = action
    {
        return match adb::run_snapshot(session, *max_tokens, *json, registry, cancel) {
            Ok(page) if page.text.ends_with('\n') => print(&page.text),
            Ok(page) => print(&format!("{}\n", page.text)),
            Err(e) => report_error(&e, *json),
        };
    }
    match adb::run_session(action) {
        Ok(text) => print(&format!("{text}\n")),
        Err(e) => report_error(&e, action.json()),
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            // Help and version requests succeed; any other parse error is a usage error (1).
            return match e.kind() {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    ExitCode::SUCCESS
                }
                _ => ExitCode::from(1),
            };
        }
    };
    let cancel = CancelToken::new();
    match &cli.command {
        Command::Version => return print(&format!("logscope {VERSION}\n")),
        Command::Mcp => return run_mcp(),
        // No configuration needed: a purge works even when the configuration is broken.
        Command::Purge(args) => {
            return match purge::run_purge(args) {
                Ok(text) => print(&format!("{text}\n")),
                Err(e) => report_error(&e, args.json),
            };
        }
        _ => {}
    }
    let registry = formats::format_registry();
    if let Command::Hook(args) = &cli.command {
        if args.event == hook::HookEvent::Explain {
            if let Err(e) = setup() {
                return report_error(&e, false);
            }
            return match hook::explain(&args.command) {
                Ok(text) => print(&format!(
                    "{text}
"
                )),
                Err(e) => report_error(&e, false),
            };
        }
        return run_hook(args.event, &registry, &cancel);
    }
    if let Err(e) = setup() {
        if let Command::Run(_)
        | Command::Adb(adb::AdbArgs {
            action: adb::AdbAction::Dump(_),
        }) = &cli.command
        {
            // The wrapper failed before the launch: reserved code 125, the command never ran.
            let raw = e.to_string();
            let (message, _) = logscope_core::render::redact(&raw);
            eprintln!(
                "logscope run: error before launch [{}]: {message}",
                e.code()
            );
            std::process::exit(logscope_process::EXIT_WRAPPER);
        }
        let json_output = match &cli.command {
            Command::Overview(a) => a.output.json,
            Command::Search(a) => a.output.json,
            Command::Evidence(a) => a.output.json,
            Command::Rank(a) => a.output.json,
            Command::Timeline(a) => a.output.json,
            Command::Activity(a) => a.output.json,
            Command::Anomalies(a) => a.output.json,
            Command::Related(a) => a.output.json,
            Command::Compare(a) => a.output.json,
            Command::Merge(a) => a.output.json,
            Command::Code(a) => a.output.json,
            Command::Profiles(o) => o.json,
            Command::Formats(a) => a.json,
            Command::Captures(c) => match &c.action {
                run::CapturesAction::List { json, .. }
                | run::CapturesAction::Status { json, .. }
                | run::CapturesAction::Purge { json, .. } => *json,
            },
            Command::Cache(c) => c.action.json(),
            Command::Stats(a) => a.json,
            Command::Adb(a) => a.action.json(),
            Command::Live(a) => a.action.json(),
            Command::Version
            | Command::Mcp
            | Command::Purge(_)
            | Command::Run(_)
            | Command::Hook(_)
            | Command::Config(_) => false,
        };
        return report_error(&e, json_output);
    }
    if let Command::Run(args) = &cli.command {
        cancel_on_signals(cancel.clone());
        let (text, code) = run::run_command(args, &registry, &cancel);
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(text.as_bytes());
        if !text.ends_with('\n') {
            let _ = out.write_all(b"\n");
        }
        let _ = out.flush();
        // The command's own exit code, whatever its range on the platform.
        std::process::exit(code);
    }
    let follow = match &cli.command {
        Command::Adb(adb::AdbArgs {
            action: action @ (adb::AdbAction::Dump(_) | adb::AdbAction::Follow(_)),
        }) => Some((action.json(), action)),
        _ => None,
    };
    let live_follow = match &cli.command {
        Command::Live(adb::LiveArgs {
            action:
                action @ (adb::LiveAction::File(_)
                | adb::LiveAction::Journal(_)
                | adb::LiveAction::Run(_)
                | adb::LiveAction::Ssh(_)
                | adb::LiveAction::Source(_)),
        }) => Some(action),
        _ => None,
    };
    if follow.is_some() || live_follow.is_some() {
        cancel_on_signals(cancel.clone());
        let (done, json_output) = match (follow, live_follow) {
            (Some((json_output, adb::AdbAction::Dump(args))), _) => {
                (adb::run_dump(args, &registry, &cancel), json_output)
            }
            (Some((json_output, adb::AdbAction::Follow(args))), _) => {
                (adb::run_follow(args, &cancel), json_output)
            }
            (_, Some(action)) => (adb::run_live_follow(action, &cancel), action.json()),
            _ => unreachable!("matched above"),
        };
        let (text, code) = match done {
            Ok(done) => done,
            Err(e) => return report_error(&e, json_output),
        };
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(text.as_bytes());
        if !text.ends_with('\n') {
            let _ = out.write_all(b"\n");
        }
        let _ = out.flush();
        std::process::exit(code);
    }
    let (result, json_output) = match &cli.command {
        Command::Version
        | Command::Mcp
        | Command::Purge(_)
        | Command::Run(_)
        | Command::Hook(_) => {
            unreachable!("handled above")
        }
        Command::Config(args) => match args.action {
            hook::ConfigAction::Permissions => {
                return match hook::permissions_report() {
                    Ok(text) => print(&format!("{text}\n")),
                    Err(e) => report_error(&e, false),
                };
            }
        },
        Command::Formats(args) => {
            return match formats::run_formats(args) {
                Ok(text) if text.ends_with('\n') => print(&text),
                Ok(text) => print(&format!("{text}\n")),
                Err(e) => report_error(&e, args.json),
            };
        }
        Command::Captures(args) => {
            let json_output = match &args.action {
                run::CapturesAction::List { json, .. }
                | run::CapturesAction::Status { json, .. }
                | run::CapturesAction::Purge { json, .. } => *json,
            };
            (run::run_captures(args), json_output)
        }
        Command::Cache(args) => (run::run_cache(args), args.action.json()),
        Command::Stats(args) => (run::run_stats(args), args.json),
        Command::Adb(args) => match &args.action {
            adb::AdbAction::Devices { adb, json } => (adb::run_devices(adb, *json), *json),
            adb::AdbAction::Dump(_) | adb::AdbAction::Follow(_) => {
                unreachable!("handled above")
            }
            adb::AdbAction::Session(action) => {
                return run_session_action(action, &registry, &cancel);
            }
        },
        Command::Live(args) => match &args.action {
            adb::LiveAction::File(_)
            | adb::LiveAction::Journal(_)
            | adb::LiveAction::Run(_)
            | adb::LiveAction::Ssh(_)
            | adb::LiveAction::Source(_) => {
                unreachable!("handled above")
            }
            adb::LiveAction::Session(action) => {
                return run_session_action(action, &registry, &cancel);
            }
        },
        Command::Overview(args) => (
            analysis::run_overview(args, &registry, &cancel),
            args.output.json,
        ),
        Command::Search(args) => (
            analysis::run_search(args, &registry, &cancel),
            args.output.json,
        ),
        Command::Evidence(args) => (
            analysis::run_evidence(args, &registry, &cancel),
            args.output.json,
        ),
        Command::Rank(args) => (
            analysis::run_rank(args, &registry, &cancel),
            args.output.json,
        ),
        Command::Timeline(args) => (
            analysis::run_timeline(args, &registry, &cancel),
            args.output.json,
        ),
        Command::Activity(args) => (
            analysis::run_activity(args, &registry, &cancel),
            args.output.json,
        ),
        Command::Anomalies(args) => (
            analysis::run_anomalies(args, &registry, &cancel),
            args.output.json,
        ),
        Command::Related(args) => (
            analysis::run_related(args, &registry, &cancel),
            args.output.json,
        ),
        Command::Compare(args) => (
            analysis::run_compare(args, &registry, &cancel),
            args.output.json,
        ),
        Command::Merge(args) => (
            analysis::run_merge(args, &registry, &cancel),
            args.output.json,
        ),
        Command::Code(args) => (code::run_code(args, &cancel), args.output.json),
        Command::Profiles(output) => (analysis::run_profiles(output), output.json),
    };
    match result {
        Ok(page) => {
            let mut text = page.text;
            if !text.ends_with('\n') {
                text.push('\n');
            }
            print(&text)
        }
        Err(e) => report_error(&e, json_output),
    }
}
