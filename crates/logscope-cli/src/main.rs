//! `logscope` entry point.
//!
//! Analysis commands (`overview`, `search`, `evidence`) print a bounded, redacted page on
//! stdout and use the exit codes of spec section 10.3: 0 success, 1 usage error or invalid
//! query, 2 unreadable/modified source or unsupported format, 3 resource limit, 4 permission
//! denied, 5 cancelled, 10 internal error. `mcp` serves MCP on stdio.

mod analysis;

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
    /// Time window around anchor events: raw, compact (grouped) or summary.
    Timeline(Box<analysis::TimelineArgs>),
    /// Lists the available domain profiles.
    Profiles(analysis::OutputArgs),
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
    let registry = FormatRegistry::with_builtin();
    let cancel = CancelToken::new();
    match &cli.command {
        Command::Version => return print(&format!("logscope {VERSION}\n")),
        Command::Mcp => return run_mcp(),
        _ => {}
    }
    if let Err(e) = setup() {
        let json_output = match &cli.command {
            Command::Overview(a) => a.output.json,
            Command::Search(a) => a.output.json,
            Command::Evidence(a) => a.output.json,
            Command::Rank(a) => a.output.json,
            Command::Timeline(a) => a.output.json,
            Command::Profiles(o) => o.json,
            Command::Version | Command::Mcp => false,
        };
        return report_error(&e, json_output);
    }
    let (result, json_output) = match &cli.command {
        Command::Version | Command::Mcp => unreachable!("handled above"),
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
