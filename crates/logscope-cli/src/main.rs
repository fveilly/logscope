//! Point d'entrée `logscope`.
//!
//! M0 : seules les sous-commandes `mcp` (serveur stdio minimal) et `version` existent.

use std::io::Write as _;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Parser)]
#[command(name = "logscope", version = VERSION, about = "Context-efficient log and command output investigation engine")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Sert le protocole MCP sur stdin/stdout (diagnostics sur stderr).
    Mcp,
    /// Affiche la version.
    Version,
}

fn init_stderr_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("LOGSCOPE_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    // stdout est réservé au protocole MCP : le diagnostic va exclusivement sur stderr.
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Version => {
            let mut out = std::io::stdout().lock();
            if writeln!(out, "logscope {VERSION}").is_err() {
                return ExitCode::from(10);
            }
            ExitCode::SUCCESS
        }
        Command::Mcp => {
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
    }
}
