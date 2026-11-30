//! `logscope-corpus`: deterministic incident corpus and M0 baselines.

#![allow(clippy::print_stdout)]

mod baseline;
mod generate;
mod incidents;
mod model;
mod noise;
mod render;
mod rng;

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "logscope-corpus",
    about = "Deterministic incident corpus and M0 baselines"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Generates the incidents and the reference noise; writes the digests if asked.
    Generate {
        #[arg(long, default_value = "corpus/generated")]
        out: PathBuf,
        /// Extra noise sizes in MiB (10 is always generated).
        #[arg(long, value_delimiter = ',')]
        noise_mib: Vec<u64>,
        /// Writes the digests of the reference set to this file.
        #[arg(long)]
        write_checksums: Option<PathBuf>,
    },
    /// Regenerates the reference set and compares it with the versioned digests.
    Verify {
        #[arg(long, default_value = "corpus/generated")]
        out: PathBuf,
        #[arg(long, default_value = "corpus/checksums.sha256")]
        expected: PathBuf,
    },
    /// grep/ripgrep baseline: performance on noise and evidence recall per incident.
    BaselineGrep {
        #[arg(long, default_value = "corpus/generated")]
        corpus: PathBuf,
        #[arg(long)]
        grep: Option<String>,
        #[arg(long)]
        rg: Option<String>,
        #[arg(long, value_delimiter = ',', default_value = "10,100")]
        noise_mib: Vec<u64>,
        #[arg(long, default_value_t = 5)]
        runs: usize,
        #[arg(long)]
        machine: String,
        #[arg(long, default_value = "bench-out/baseline-grep.json")]
        out: PathBuf,
    },
    /// Fixture command baseline: native run and redirect + grep.
    BaselineCommands {
        #[arg(long)]
        fixture: String,
        #[arg(long)]
        grep: Option<String>,
        #[arg(long, default_value_t = 3)]
        runs: usize,
        #[arg(long)]
        machine: String,
        #[arg(long, default_value = "bench-out/baseline-commands.json")]
        out: PathBuf,
    },
}

fn write_json(path: &PathBuf, value: &impl serde::Serialize) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    fs::write(path, text).with_context(|| path.display().to_string())?;
    println!("wrote {}", path.display());
    Ok(())
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Cmd::Generate {
            out,
            noise_mib,
            write_checksums,
        } => {
            let sums = generate::generate_reference_set(&out)?;
            for mib in noise_mib.into_iter().filter(|m| *m != 10) {
                let path = generate::write_noise(&out.join("noise"), mib)?;
                println!("wrote {}", path.display());
            }
            if let Some(path) = write_checksums {
                fs::write(&path, &sums)?;
                println!("wrote {}", path.display());
            }
            print!("{sums}");
        }
        Cmd::Verify { out, expected } => {
            let actual = generate::generate_reference_set(&out)?;
            let expected_text = fs::read_to_string(&expected)
                .with_context(|| expected.display().to_string())?
                .replace("\r\n", "\n");
            if actual != expected_text {
                bail!(
                    "corpus differs from {}:\n--- expected\n{expected_text}--- actual\n{actual}",
                    expected.display()
                );
            }
            println!("corpus OK ({} files)", actual.lines().count());
        }
        Cmd::BaselineGrep {
            corpus,
            grep,
            rg,
            noise_mib,
            runs,
            machine,
            out,
        } => {
            let mut tools = Vec::new();
            if let Some(g) = grep {
                tools.push(("grep".to_owned(), g));
            }
            if let Some(r) = rg {
                tools.push(("rg".to_owned(), r));
            }
            if tools.is_empty() {
                bail!("give --grep and/or --rg");
            }
            let report = baseline::grep_baseline(&corpus, &tools, &noise_mib, runs, &machine)?;
            write_json(&out, &report)?;
        }
        Cmd::BaselineCommands {
            fixture,
            grep,
            runs,
            machine,
            out,
        } => {
            let scratch = out
                .parent()
                .map(|p| p.join("commands-scratch"))
                .unwrap_or_else(|| PathBuf::from("commands-scratch"));
            let report =
                baseline::command_baseline(&fixture, grep.as_deref(), runs, &machine, &scratch)?;
            write_json(&out, &report)?;
        }
    }
    Ok(())
}
